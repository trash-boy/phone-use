//! 任务 / 对话 tab: conversation log, confirmations, progress and the composer.

use super::progress::{continue_instruction, state_label, step_label, timing_text, tool_label, total_steps};
use super::*;

/// Conversation entries with consecutive actions of one task folded into one card.
fn groups(c: Console) -> Vec<Value> {
    let conversation = c.device.session.with(|s| s["conversation"].as_array().cloned().unwrap_or_default());
    crate::continuity::conversation_groups(conversation)
}

#[component]
fn Operations(entry: Memo<Value>) -> impl IntoView {
    let actions = move || {
        entry.with(|e| {
            keyed_rows(
                "chat:step",
                &[e["taskId"].as_str().unwrap_or_default()],
                e["actions"].as_array().cloned().unwrap_or_default(),
            )
        })
    };
    view! {
        <details class="operation-card">
            <summary>{move || UiText::count(actions().len() as u64, "执行了 1 步", "执行了 {} 步").render()}</summary>
            <ol class="step-list">
                <For each={move || actions().into_iter().map(|s| string(&s,"_key")).collect::<Vec<_>>()} key=|id| id.clone() children=move |id| {
                    let row_id=id.clone();
                    let step=Memo::new(move |_| actions().into_iter().find(|s| s["_key"]==row_id).unwrap_or(Value::Null));
                    view! { <li data-item-key=id>
                        <span class="step-number">{move || step.with(|s| s["number"].as_u64().unwrap_or(0))}</span>
                        <div><strong>{move || tool_label(&step.with(|s| string(s,"tool")))}{move || step.with(|s| (s["planned"] == true).then(|| tr(" · 连续执行")))}</strong>
                            <p>{move || step.with(|s| string(s,"text"))}</p>
                            <Show when=move || step.with(|s| !timing_text(&s["timings"]).is_empty())><small class="step-timing">{move || step.with(|s| timing_text(&s["timings"]))}</small></Show>
                        </div>
                        <span class=move || format!("step-state {}",step.with(|s| string(s,"state")))>{move || step_label(&step.with(|s| string(s,"state")))}</span>
                    </li> }
                } />
            </ol>
        </details>
    }
}

#[component]
fn ChatMessage(c: Console, id: String) -> impl IntoView {
    let entry = Memo::new(move |_| groups(c).into_iter().find(|g| g["_key"] == id).unwrap_or(Value::Null));
    let operations = entry.get_untracked()["kind"] == "operations";
    let resumable = move || matches!(entry.with(|e| string(e, "kind")).as_str(), "failed" | "stopped");
    view! {
        <article data-item-key=move || entry.with(|e| string(e,"_key")) class=move || format!("chat-message {}", entry.with(|e| string(e, "role")))>
            {if operations {
                view! { <Operations entry /> }.into_any()
            } else {
                view! {
                    <Show when=move || entry.with(|e| e["role"] == "system")>
                        <strong>{move || state_label(&entry.with(|e| string(e, "kind")))}</strong>
                    </Show>
                    <Show when=move || entry.with(|e| {
                        let text = string(e, "text");
                        !text.trim().is_empty() && (e["role"] != "system" || text.trim() != state_label(&string(e, "kind")))
                    })>
                        <p>{move || entry.with(|e| string(e, "text"))}</p>
                    </Show>
                    <div class="chat-attachments">
                        {move || entry.with(|e| e["attachments"].as_array().cloned().unwrap_or_default()).into_iter().map(|image| view! {
                            <figure>
                                <img src=string(&image, "url") alt=string(&image, "name") />
                                <figcaption>{string(&image, "name")}</figcaption>
                            </figure>
                        }).collect_view()}
                    </div>
                }.into_any()
            }}
            <Show when=resumable>
                <button
                    class="button secondary small"
                    disabled=move || c.running() || !c.device.can_control() || c.device.busy.get() || !c.ai_ready()
                    on:click=move |_| {
                        let task = entry.get_untracked()["task"].clone();
                        let context = c.device.client().message_context();
                        spawn_local(c.device.run(move |client| {
                            client.send_message_bound(continue_instruction(&task), Some(string(&task, "model")), JsValue::NULL, Some(task["autoConfirm"] == true), false, context)
                        }));
                    }
                >
                    {move || tr("继续任务")}
                </button>
            </Show>
        </article>
    }
}

#[component]
fn Confirmation(c: Console) -> impl IntoView {
    let confirmation = Memo::new(move |_| c.device.task.with(|t| t["confirmation"].clone()));
    view! {
        <Show when=move || !confirmation.with(Value::is_null)>
            <article class="chat-message assistant">
                <div class="confirmation" role="status" aria-live="polite" aria-atomic="true" tabindex="-1">
                    <strong>{move || tr("这一步需要你的确认")}</strong>
                    <p>{move || confirmation.with(|c| string(c, "reason"))}</p>
                    <code>{move || tool_label(&confirmation.with(|c| string(c, "tool")))}</code>
                    <pre>{move || confirmation.with(|c| serde_json::to_string_pretty(&c["args"]).unwrap_or_default())}</pre>
                    <guide::ConfirmationTarget c />
                    <div class="button-row">
                        <button class="button secondary" disabled=move || c.device.busy.get() || c.device.recovery_review.get() || !c.device.ready() || c.device.session.with(|s| s["canApprove"] == false) on:click=move |_| c.confirm(false)>{move || tr("拒绝并停止")}</button>
                        <button class="button primary" disabled=move || c.device.busy.get() || c.device.recovery_review.get() || !c.device.ready() || c.device.session.with(|s| s["canApprove"] == false) on:click=move |_| c.confirm(true)>{move || tr("确认这一步")}</button>
                    </div>
                </div>
            </article>
        </Show>
    }
}

/// Only while the single-device gateway panel is mounted. Do not reinterpret
/// held keys, IME cancellation or dialog dismissal as a request to stop.
fn bind_emergency_stop(c: Console) {
    let previous = std::cell::RefCell::new(None::<(String, String, f64)>);
    let listener = window_event_listener(leptos::ev::keydown, move |event| {
        if event.repeat() {
            return;
        }
        let first = previous.take();
        if event.key() != "Escape"
            || event.default_prevented()
            || event.is_composing()
            || event.alt_key()
            || event.ctrl_key()
            || event.meta_key()
            || event.shift_key()
            || document().query_selector("dialog[open]").ok().flatten().is_some()
            || !untrack(|| c.running() && !c.stop_pending() && !c.device.viewer_attached())
        {
            return;
        }
        let (session, task) = c.device.session.with_untracked(|s| (string(s, "id"), string(&s["task"], "id")));
        if session.is_empty() || task.is_empty() {
            return;
        }
        let at = now();
        if first.is_some_and(|(s, t, start)| s == session && t == task && (0.0..=1000.).contains(&(at - start))) {
            event.prevent_default();
            c.stop();
        } else {
            previous.replace(Some((session, task, at)));
        }
    });
    on_cleanup(move || listener.remove());
}

#[component]
pub(super) fn ChatPanel(c: Console) -> impl IntoView {
    bind_emergency_stop(c);
    let d = c.device;
    let instruction = RwSignal::new(String::new());
    let edits = StoredValue::new(0_u64);
    let edit = move |text| {
        edits.update_value(|revision| *revision += 1);
        instruction.set(text);
    };
    let auto_confirm = RwSignal::new(false);
    // Per submission, tied to the current WebUSB connection. Never persist it.
    let guarded_session = RwSignal::new(None::<String>);
    let live_guard = move || d.live() && d.stream_is_local() && !d.viewer_attached();
    let can_guard = move || {
        d.ready()
            && !d.viewer_attached()
            && !d.local_session().is_null()
            && match d.platform.get() {
                Some(session::Platform::Android) => live_guard(),
                Some(session::Platform::Ios | session::Platform::Harmony) => true,
                None => false,
            }
    };
    let images = attachments::TaskImages::new(c);
    let model = RwSignal::new(String::new());
    let list = NodeRef::<leptos::html::Div>::new();

    let composing = RwSignal::new(false);
    let models = move || c.ai.with(|ai| ai["models"].as_array().cloned().unwrap_or_default());
    let selected = move || {
        if c.running() {
            return d.task.with(|t| string(t, "model"));
        }
        let chosen = model.get();
        if models().iter().any(|m| m == &chosen) { chosen } else { c.ai.with(|ai| string(ai, "model")) }
    };
    // The OCR gate applies to new tasks. Existing tasks can still need a
    // reply or a stop while the next observation is unavailable.
    let composer_ready =
        move || c.ai_ready() || (c.running() && c.ai.with(|ai| ai["ocrRequired"] == true && ai["ocrReady"] == false));
    let can_send = move || {
        (c.running() || d.ready())
            && d.view.with(|v| v["phase"] == "connected")
            && !d.recovery_review.get()
            && composer_ready()
            && !d.busy.get()
            && !images.uploading.get()
            && !instruction.with(|i| i.trim().is_empty())
    };
    let send = move || {
        if !can_send() {
            return;
        }
        let text = instruction.get_untracked();
        let revision = edits.get_value();
        let chosen = selected();
        let submitted = images.ids();
        let attachments = if submitted.is_empty() { JsValue::UNDEFINED } else { json(value!(submitted)) };
        let session = d.session_id();
        let context = d.client().message_context();
        let auto = auto_confirm.get_untracked();
        let guard = !c.running() && guarded_session.get_untracked().as_ref() == Some(&session);
        spawn_local(d.run(move |client| {
            let pending = client.send_message_bound(text, Some(chosen), attachments, Some(auto), guard, context);
            future_to_promise(async move {
                let result = resolved(pending.into()).await?;
                if d.is_current(&session) {
                    if edits.get_value() == revision {
                        instruction.set(String::new());
                    }
                    images.acknowledge(&submitted);
                    guarded_session.set(None);
                }
                Ok(result)
            })
        }));
    };
    let unavailable = move || {
        c.ai.with(|ai| {
            if ai["ocrRequired"] == true && ai["ocrReady"] == false && ai["bridgeReady"] != false {
                return if ai["ocrStatus"] == "checking" {
                    tr("文字识别正在启动，请稍候。")
                } else {
                    tr("文字识别不可用，请检查网关的 OCR 程序和模型文件。")
                };
            }
            match ai["backend"].as_str() {
                Some("cc") => tr("Claude 暂不可用，请检查 CC 桥接服务"),
                Some("codex") => tr("Codex 暂不可用，请检查 Codex 桥接服务"),
                _ => tr("AI 尚未配置"),
            }
        })
    };
    view! {
        <section class="chat-panel" aria-labelledby="chat-heading">
            <header class="panel-header">
                <h2 id="chat-heading">{move || tr("与手机对话")}</h2>
                <span class="ai-notice">{move || format!("{} · {}", c.backend_name(), selected())}</span>
                <guide::Guide c model=Signal::derive(selected) />
            </header>
            <div
                class="chat-messages"
                node_ref=list
                role="log"
                aria-label=move || tr("聊天记录")
                data-reading-key=move || d.info.with(|i| if i.device_id.is_empty() { String::new() } else { format!("{}/chat",i.device_id) })
                aria-live="polite"
            >
                <Show when=move || groups(c).is_empty()>
                    <div class="empty-progress">
                        <h3>{move || tr("把想做的事交给手机")}</h3>
                        <p>{move || trf("描述一个目标，{} 会查看屏幕并一步步完成。", &[(c.backend_name()).to_string()])}</p>
                        <div class="suggestions">
                            {["打开设置，查看系统版本", "打开时钟，查看已有闹钟", "回到主屏幕"].into_iter().map(move |key| {
                                let label = Memo::new(move |_| tr(key));
                                view! { <button type="button" on:click=move |_| edit(label.get_untracked().into())>{move || label.get()}</button> }
                            }).collect_view()}
                        </div>
                    </div>
                </Show>
                <For
                    each={move || groups(c).into_iter().map(|g| string(&g, "_key")).collect::<Vec<_>>()}
                    key=|id| id.clone()
                    children={move |id| view! { <ChatMessage c=c id=id /> }}
                />
                <Confirmation c />
                <Show when=move || d.task.with(|t| t["persisted"] == false)>
                    <p class="inline-error" role="alert">{move || tr("任务已结束，但回执尚未保存。请检查网关存储。")}</p>
                </Show>
                <Show when=move || c.running()>
                    <div class="task-status" role="status">
                        <span class="typing-dots" aria-hidden="true"><i /><i /><i /></span>
                        {move || d.task.with(|t| state_label(&string(t, "state")))}
                        <span class="step-count">{move || d.task.with(|t| UiText::count(total_steps(t), "1 步", "{} 步").render())}</span>
                    </div>
                    <Show when=move || d.task.with(|t| t["state"] == "recovering")>
                        <p class="hint">{move || d.task.with(|t| string(t, "message"))}</p>
                    </Show>
                </Show>
            </div>
            <form
                class="composer"
                aria-label=move || tr("发送消息")
                on:submit=move |e| {
                    e.prevent_default();
                    send();
                }
                on:dragover=move |e| e.prevent_default()
                on:drop=move |e| {
                    e.prevent_default();
                    if let Some(files) = e.data_transfer().and_then(|d| d.files()) {
                        images.add(c, files);
                    }
                }
                on:paste=move |e| {
                    if let Some(files) = e.clipboard_data().and_then(|d| d.files()).filter(|f| f.length() > 0) {
                        e.prevent_default();
                        images.add(c, files);
                    }
                }
            >
                <Show when=move || !c.ai_ready()>
                    <p class="inline-error" role="status">
                        {move || if c.config_error.with(UiText::is_empty) { unavailable().to_string() } else { c.config_error.with(UiText::render) }}
                    </p>
                </Show>
                <Show when=move || c.ai.with(|ai| ai["aiReady"] == true && ai["observationMode"] == "hybrid" && ai["ocrReady"] == false)>
                    <p class="hint" role="status">{move || tr("文字识别暂不可用，混合模式将继续使用图片。")}</p>
                </Show>
                <attachments::Thumbnails c images />
                <label class="sr-only" for="task-instruction">{move || tr("消息")}</label>
                <textarea
                    id="task-instruction"
                    maxlength="4000"
                    rows="2"
                    placeholder=move || trf("告诉 {}，你想做什么…", &[(c.backend_name()).to_string()])
                    prop:value=move || instruction.get()
                    disabled=move || !composer_ready()
                    on:compositionstart=move |_| composing.set(true)
                    on:compositionend=move |_| composing.set(false)
                    on:keydown=move |e| {
                        if e.key() == "Enter" && !e.shift_key() && !e.is_composing() && e.key_code() != 229 && !composing.get_untracked() {
                            e.prevent_default();
                            send();
                        }
                    }
                    on:input=move |e| {
                        edit(event_target_value(&e));
                        if let Some(target) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlTextAreaElement>().ok()) {
                            let _ = target.set_attribute("style", "height:auto");
                            let _ = target.set_attribute("style", &format!("height:{}px", target.scroll_height().min(180)));
                        }
                    }
                />
                <div class="composer-bar">
                    <attachments::ImagePicker c images />
                    <details class="task-options">
                        <summary aria-label=move || tr("任务选项") title=move || tr("任务选项")><Icon name="settings" /></summary>
                        <div class="options-menu">
                            <label class="check">
                                <input
                                    type="checkbox"
                                    prop:checked=move || auto_confirm.get()
                                    disabled=move || c.running()
                                    on:change=move |e| auto_confirm.set(event_target_checked(&e))
                                />
                                {move || tr("本次任务自动确认（付款、购买仍会询问）")}
                            </label>
                            <Show when=move || can_guard() && !c.running()>
                                <label class="check">
                                    <input type="checkbox" data-testid="frame-guard"
                                        prop:checked=move || guarded_session.get().as_ref() == Some(&d.session_id())
                                        on:change=move |e| guarded_session.set(event_target_checked(&e).then(|| d.session_id())) />
                                    {move || if live_guard() { tr("本次任务持续观察（实验）") } else { tr("本次任务操作前复核（实验）") }}
                                </label>
                                <p class="hint">{move || if live_guard() { tr("在浏览器比对实时画面，拦截过期坐标。仅按原设置发送任务截图。") } else { tr("在浏览器重新截图比对后再按坐标操作。复核截图不上传。") }}</p>
                                <Show when=move || guarded_session.get().as_ref() == Some(&d.session_id()) && c.ai.with(|a|a["observationMode"]=="hybrid")>
                                    <p class="hint" data-testid="settings-row-hint">{move || if d.platform.get()==Some(session::Platform::Ios) {
                                        tr("在设置页可试：在设置中点击「通用」。本地定位后仍需确认。")
                                    } else {
                                        tr("在设置页可试：在设置中点击「关于手机」。本地定位后仍需确认。")
                                    }}</p>
                                </Show>
                                <Show when=move || auto_confirm.get() && guarded_session.get().as_ref() == Some(&d.session_id())>
                                    <p class="hint">{move || tr("实验模式下，检测到发送、删除或授权等操作仍会询问。")}</p>
                                </Show>
                            </Show>
                            <Show when=move || c.ai.with(|ai| ai["backend"] == "openai")>
                                <button type="button" class="button secondary small" on:click=move |_| c.config_revision.update(|v| *v += 1)>
                                    {move || tr("刷新列表")}
                                </button>
                                <p class="hint">{move || tr("模型需要支持图片输入")}</p>
                            </Show>
                        </div>
                    </details>
                    <span class="spacer" />
                    <label for="task-model" class="sr-only">{move || tr("任务模型")}</label>
                    <select
                        id="task-model"
                        class="model-picker"
                        prop:value=selected
                        disabled=move || c.running() || !c.ai_ready()
                        on:change=move |e| model.set(event_target_value(&e))
                    >
                        {move || models().into_iter().map(|m| {
                            let m = m.as_str().unwrap_or_default().to_owned();
                            view! { <option value=m.clone() selected=selected() == m>{m.clone()}</option> }
                        }).collect_view()}
                    </select>
                    <Show when=move || c.running()>
                        <button type="button" class="button danger" aria-label=move || tr("停止任务") title=move || tr("停止任务（1 秒内按两次 Esc）") disabled=move || c.stop_pending() on:click=move |_| c.stop()>
                            <Icon name="stop" />
                            <span class="hide-narrow">{move || tr("停止")}</span>
                        </button>
                    </Show>
                    <button type="submit" class="send-button" aria-label=move || tr("发送") title=move || tr("发送（Enter）") disabled=move || !can_send()>
                        <Icon name="send" />
                    </button>
                </div>
            </form>
        </section>
    }
}
