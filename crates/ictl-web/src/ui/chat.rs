use super::progress::{continue_instruction, state_label, step_label, timing_text, tool_label, total_steps};
use super::*;

fn backend_name(config: &Value) -> &'static str {
    match config["backend"].as_str() {
        Some("cc") => "Claude",
        Some("codex") => "Codex",
        _ => "AI",
    }
}

fn groups(ui: Ui) -> Vec<Value> {
    let conversation = ui.session.with(|session| session["conversation"].as_array().cloned().unwrap_or_default());
    let mut groups: Vec<Value> = Vec::new();
    for message in conversation {
        if message["kind"] == "action" {
            if let Some(last) =
                groups.last_mut().filter(|g| g["kind"] == "operations" && g["taskId"] == message["taskId"])
            {
                last["actions"].as_array_mut().unwrap().push(message);
            } else {
                groups.push(value!({"id":message["id"],"taskId":message["taskId"],"kind":"operations","role":"assistant","actions":[message]}));
            }
        } else {
            groups.push(message);
        }
    }
    groups
}

#[component]
fn ChatMessage(ui: Ui, id: String) -> impl IntoView {
    let entry = Memo::new(move |_| groups(ui).into_iter().find(|g| g["id"] == id).unwrap_or(Value::Null));
    let operations = entry.get_untracked()["kind"] == "operations";
    view! {
        <article class=move || format!("chat-message {}", string(&entry.get(), "role"))>
            <Show when=move || operations fallback=move || view! {
                <Show when=move || entry.get()["role"] == "system"><strong>{move || state_label(&string(&entry.get(), "kind"))}</strong></Show>
                <Show when=move || {
                    let message = entry.get();
                    let text = string(&message, "text");
                    !text.trim().is_empty()
                        && (message["role"] != "system" || text.trim() != state_label(&string(&message, "kind")))
                }><p>{move || string(&entry.get(), "text")}</p></Show>
                <div class="chat-attachments">
                    {move || entry.get()["attachments"].as_array().cloned().unwrap_or_default().into_iter().map(|image| view! {
                        <figure><img src=string(&image, "url") alt=string(&image, "name") /><figcaption>{string(&image, "name")}</figcaption></figure>
                    }).collect_view()}
                </div>
            }>
                <details class="operation-card">
                    <summary>{move || format!("执行了 {} 步", entry.get()["actions"].as_array().map_or(0, Vec::len))}</summary>
                    <ol class="step-list">{move || entry.get()["actions"].as_array().cloned().unwrap_or_default().into_iter().enumerate().map(|(index, step)| view! {
                        <li><span class="step-number">{step["number"].as_u64().unwrap_or(index as u64 + 1)}</span><div><strong>{tool_label(&string(&step,"tool"))}{(step["planned"] == true).then_some(" · 连续执行")}</strong>
                            <p>{string(&step,"text")}</p>{(!timing_text(&step["timings"]).is_empty()).then(|| view! { <small class="step-timing">{timing_text(&step["timings"])}</small> })}</div>
                            <span class=format!("step-state {}",string(&step,"state"))>{step_label(&string(&step,"state"))}</span></li>
                    }).collect_view()}</ol>
                </details>
            </Show>
            <Show when=move || matches!(entry.get()["kind"].as_str(), Some("failed" | "stopped"))>
                <button class="button secondary small" disabled=move || ui.running() || !ui.can_control() || ui.busy.get() || ui.ai.get()["aiReady"] != true
                    on:click=move |_| {
                        let task = entry.get()["task"].clone();
                        ui.run(move |client| client.send_message(continue_instruction(&task), Some(string(&task,"model")), JsValue::NULL, Some(task["autoConfirm"] == true)));
                    }>"继续任务"</button>
            </Show>
        </article>
    }
}

#[component]
pub(super) fn ChatPanel(ui: Ui) -> impl IntoView {
    let instruction = RwSignal::new(String::new());
    let auto_confirm = RwSignal::new(false);
    let images = attachments::TaskImages::new(ui);
    let model = RwSignal::new(String::new());
    let list = NodeRef::<leptos::html::Div>::new();
    let follow = RwSignal::new(true);
    let composing = RwSignal::new(false);
    let models = move || ui.ai.get()["models"].as_array().cloned().unwrap_or_default();
    let selected = move || {
        if ui.running() {
            return string(&ui.task.get(), "model");
        }
        let chosen = model.get();
        if models().iter().any(|m| m == &chosen) { chosen } else { string(&ui.ai.get(), "model") }
    };
    let can_send = move || {
        (ui.running() || ui.ready())
            && ui.state.get()["phase"] == "connected"
            && ui.ai.get()["aiReady"] == true
            && !ui.busy.get()
            && !images.uploading.get()
            && !instruction.get().trim().is_empty()
    };
    let send = move || {
        if !can_send() {
            return;
        }
        let text = instruction.get_untracked();
        let chosen = selected();
        let attachments = images.ids();
        let session = string(&ui.session.get(), "id");
        ui.run(move |client| {
            let pending =
                client.send_message(text.clone(), Some(chosen), attachments, Some(auto_confirm.get_untracked()));
            future_to_promise(async move {
                let result = resolved(pending.into()).await?;
                if ui.current_session(&session) {
                    if instruction.get_untracked() == text {
                        instruction.set(String::new());
                    }
                    images.clear();
                    follow.set(true);
                }
                Ok(result)
            })
        });
    };
    Effect::new(move |_| {
        ui.session.track();
        ui.task.track();
        if follow.get_untracked() {
            // Let Leptos paint before measuring the new list height.
            spawn_local(async move {
                let _ = resolved(timeout(0.0).into()).await;
                if follow.get_untracked()
                    && let Some(node) = list.get_untracked()
                {
                    node.set_scroll_top(node.scroll_height());
                }
            });
        }
    });
    view! {
        <section class="chat-panel" aria-labelledby="chat-heading">
            <header class="chat-header"><h2 id="chat-heading">"与手机对话"</h2>
                <span class="ai-notice">{move || format!("{} · {}", backend_name(&ui.ai.get()), selected())}</span>
            </header>
            <div class="chat-messages" node_ref=list role="log" aria-label="聊天记录" on:scroll=move |_| {
                if let Some(node) = list.get_untracked() { follow.set(node.scroll_height() - node.scroll_top() - node.client_height() < 64); }
            }>
                <Show when=move || groups(ui).is_empty()>
                    <div class="empty-progress"><h3>"把想做的事，交给手机"</h3><p>{move || format!("描述一个目标，{} 会查看屏幕并一步步完成。", backend_name(&ui.ai.get()))}</p>
                        <div class="suggestions">{["打开设置，查看系统版本","打开时钟，查看已有闹钟","回到主屏幕"].into_iter().map(move |text| view! {
                            <button on:click=move |_| instruction.set(text.into())>{text}</button>
                        }).collect_view()}</div>
                    </div>
                </Show>
                <For each={move || groups(ui).into_iter().map(|g| string(&g,"id")).collect::<Vec<_>>()} key=|id| id.clone()
                    children=move |id| view! { <ChatMessage ui=ui id=id /> } />
                <Show when=move || !ui.task.get()["confirmation"].is_null()>
                    <article class="chat-message assistant"><div class="confirmation" role="alert">
                        <strong>"这一步需要你的确认"</strong><p>{move || string(&ui.task.get()["confirmation"],"reason")}</p>
                        <code>{move || tool_label(&string(&ui.task.get()["confirmation"],"tool"))}</code>
                        <pre>{move || serde_json::to_string_pretty(&ui.task.get()["confirmation"]["args"]).unwrap_or_default()}</pre>
                        <div class="button-row"><button class="button secondary" disabled=move || ui.busy.get() on:click=move |_| ui.confirm(false)>"拒绝并停止"</button>
                            <button class="button primary" disabled=move || ui.busy.get() on:click=move |_| ui.confirm(true)>"确认这一步"</button></div>
                    </div></article>
                </Show>
                <Show when=move || ui.running()>
                    <div class="chat-typing task-status" role="status"><span class="typing-dots" aria-hidden="true">"•••"</span>{move || state_label(&string(&ui.task.get(),"state"))}<span class="step-count">{move || format!("{} 步", total_steps(&ui.task.get()))}</span></div>
                    <Show when=move || ui.task.get()["state"] == "recovering"><p>{move || string(&ui.task.get(),"message")}</p></Show>
                </Show>
            </div>
            <form class="chat-composer" aria-label="发送消息" on:submit=move |e| { e.prevent_default(); send(); }
                on:dragover=move |e| e.prevent_default()
                on:drop=move |e| { e.prevent_default(); if let Some(files) = e.data_transfer().and_then(|d| d.files()) { images.add(ui,files); } }
                on:paste=move |e| { if let Some(files) = e.clipboard_data().and_then(|d| d.files()).filter(|f| f.length()>0) { e.prevent_default(); images.add(ui,files); } }>
                <div class="chat-composer-fields">
                <label class="sr-only" for="task-instruction">"消息"</label>
                <textarea id="task-instruction" maxlength="4000" rows="2" placeholder=move || format!("告诉 {}，你想做什么…", backend_name(&ui.ai.get())) prop:value=move || instruction.get()
                    disabled=move || ui.ai.get()["aiReady"] != true
                    on:compositionstart=move |_| composing.set(true) on:compositionend=move |_| composing.set(false)
                    on:keydown=move |e| {
                        if e.key() == "Enter" && !e.shift_key() && !e.is_composing() && e.key_code() != 229 && !composing.get_untracked() {
                            e.prevent_default(); send();
                        }
                    }
                    on:input=move |e| {
                        instruction.set(event_target_value(&e));
                        if let Some(target) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlTextAreaElement>().ok()) {
                            let _ = target.set_attribute("style", "height:auto");
                            let _ = target.set_attribute("style", &format!("height:{}px", target.scroll_height().min(180)));
                        }
                    } />
                <attachments::ImageInputs ui images />
                <Show when=move || ui.ai.get()["aiReady"] != true><p class="inline-error" role="status">{move || match ui.ai.get()["backend"].as_str() { Some("cc") => "Claude 暂不可用，请检查 CC 桥接服务", Some("codex") => "Codex 暂不可用，请检查 Codex 桥接服务", _ => "AI 尚未配置" }}</p></Show>
                </div>
                <div class="chat-toolbar">
                    <details class="task-options"><summary>"模型与确认设置"</summary>
                        <div class="chat-settings"><label for="task-model" class="sr-only">"任务模型"</label>
                        <select id="task-model" prop:value=selected disabled=move || ui.running() || ui.ai.get()["aiReady"] != true on:change=move |e| model.set(event_target_value(&e))>
                            {move || models().into_iter().map(|m| { let m = m.as_str().unwrap_or_default().to_owned(); view! { <option value=m.clone() selected=selected()==m>{m.clone()}</option> } }).collect_view()}
                        </select>
                        <label class="auto-confirm"><input type="checkbox" prop:checked=move || auto_confirm.get() disabled=move || ui.running() on:change=move |e| auto_confirm.set(event_target_checked(&e)) />"本次任务自动确认（付款、购买仍会询问）"</label>
                        <Show when=move || ui.ai.get()["backend"] == "openai"><button type="button" class="button secondary" on:click=move |_| ui.config_revision.update(|v| *v+=1)>"刷新列表"</button><p class="field-hint">"模型需要支持图片输入"</p></Show>
                    </div></details>
                    <div class="chat-send-actions">
                        <Show when=move || ui.running()><button type="button" class="button danger" disabled=move || ui.stop_key.get() == format!("{}/{}",string(&ui.session.get(),"id"),string(&ui.task.get(),"id")) on:click=move |_| ui.stop()>"停止任务"</button></Show>
                        <button type="submit" class="button primary" disabled=move || !can_send()>"发送"</button>
                    </div>
                </div>
            </form>
        </section>
    }
}
