//! External AI over Remote MCP: activity feed, human takeover and the
//! "连接外部 AI" dialog with copyable `claude mcp add` commands.

use super::*;

#[component]
pub(super) fn TakeoverBanner(c: Console) -> impl IntoView {
    let note = RwSignal::new(String::new());
    let submitting = RwSignal::new(false);
    let last_id = StoredValue::new_local(String::new());
    let takeover = Memo::new(move |_| c.device.session.with(|s| s["mcpActivity"]["takeover"].clone()));
    Effect::new(move |_| {
        let id = takeover.with(|t| string(t, "id"));
        if id != last_id.get_value() {
            last_id.set_value(id);
            note.set(String::new());
            submitting.set(false);
        }
    });
    let respond = move |approved: bool| {
        let id = takeover.with_untracked(|t| string(t, "id"));
        if id.is_empty() || submitting.get_untracked() || c.device.recovery_review.get_untracked() || !c.device.ready()
        {
            return;
        }
        let text = note.get_untracked().trim().to_string();
        submitting.set(true);
        let client = c.device.client();
        spawn_local(async move {
            match resolved(client.resume_takeover(id, approved, text).into()).await {
                Ok(_) => {
                    note.set(String::new());
                    let _ = resolved(client.refresh().into()).await;
                }
                Err(e) => c.toast(message(&e), true),
            }
            submitting.set(false);
        });
    };
    view! {
        <Show when=move || !takeover.with(Value::is_null)>
            <section class="takeover" role="status" aria-live="polite" aria-atomic="true" tabindex="-1" aria-labelledby="takeover-title">
                <div class="takeover-text">
                    <span class="badge warn">{move || tr("外部 AI 请求人工接管")}</span>
                    <h2 id="takeover-title">{move || takeover.with(|t| string(t, "reason"))}</h2>
                    <p>{move || tr("现在可以直接点按、滑动或输入手机屏幕；完成后点「已完成，交回给 AI」。")}</p>
                </div>
                <form
                    class="takeover-controls"
                    on:submit=move |e| {
                        e.prevent_default();
                        respond(true);
                    }
                >
                    <label class="sr-only" for="takeover-note">{move || tr("给 AI 的附言")}</label>
                    <input
                        id="takeover-note"
                        type="text"
                        placeholder=move || tr("可选附言（如：已输完短信验证码）")
                        maxlength="500"
                        prop:value=move || note.get()
                        disabled=move || submitting.get()
                        on:input=move |e| note.set(event_target_value(&e))
                    />
                    <button class="button primary" type="submit" disabled=move || submitting.get() || c.device.recovery_review.get() || !c.device.ready()>
                        {move || tr("已完成，交回给 AI")}
                    </button>
                    <button class="button secondary" type="button" disabled=move || submitting.get() on:click=move |_| respond(false)>
                        {move || tr("取消接管")}
                    </button>
                </form>
            </section>
        </Show>
    }
}

fn status_label(status: &str) -> String {
    match status {
        "running" => tr("执行中"),
        "waiting_human" => tr("等待人工"),
        "ok" => tr("完成"),
        "error" => tr("失败"),
        other => other,
    }
    .to_string()
}

#[component]
pub(super) fn McpPanel(c: Console, dialog: NodeRef<leptos::html::Dialog>) -> impl IntoView {
    let events = Memo::new(move |_| {
        c.device.session.with(|s| {
            keyed_rows(
                "mcp:log",
                &[s["id"].as_str().unwrap_or_default()],
                s["mcpActivity"]["events"]
                    .as_array()
                    .map(|events| events.iter().rev().take(30).cloned().collect())
                    .unwrap_or_default(),
            )
        })
    });
    view! {
        <section class="mcp-panel" aria-labelledby="mcp-heading">
            <header class="panel-header">
                <h2 id="mcp-heading">{move || tr("外部 AI 实时调用")}</h2>
                <button
                    class="button secondary small"
                    on:click=move |_| {
                        if let Some(dialog) = dialog.get() {
                            open_dialog(&dialog.into());
                        }
                    }
                >
                    <Icon name="plug" />
                    {move || tr("连接外部 AI")}
                </button>
            </header>
            <Show
                when=move || !events.with(Vec::is_empty)
                fallback=|| view! {
                    <div class="empty-progress">
                        <h3>{move || tr("还没有外部调用")}</h3>
                        <p>{move || tr("Claude Code、Codex 等通过 MCP 操作手机时，每次调用会出现在这里，屏幕上会用红点标出触点。")}</p>
                    </div>
                }
            >
                <ol class="mcp-list" role="log" aria-live="polite" data-reading-direction="newest" data-reading-key=move || c.device.info.with(|i| if i.device_id.is_empty() { String::new() } else { format!("{}/mcp",i.device_id) })>
                    <For each={move || events.get().into_iter().map(|e| string(&e,"_key")).collect::<Vec<_>>()} key=|id| id.clone() children=move |id| {
                        let row_id=id.clone();
                        let event=Memo::new(move |_| events.with(|es| es.iter().find(|e| e["_key"]==row_id).cloned().unwrap_or(Value::Null)));
                        view! { <li class="mcp-item" data-item-key=id>
                            <span class=move || format!("mcp-status {}",event.with(|e| string(e,"status")))>{move || status_label(&event.with(|e| string(e,"status")))}</span>
                            <div><strong>{move || event.with(|e| string(e,"summary"))}</strong>
                                <span class="mcp-meta"><code>{move || event.with(|e| string(e,"tool"))}</code>{move || event.with(|e| e["durationMs"].as_u64().map(|ms| format!(" · {ms} ms")).unwrap_or_default())}</span>
                                <p class="mcp-error">{move || event.with(|e| string(e,"error"))}</p>
                            </div>
                        </li> }
                    } />
                </ol>
            </Show>
        </section>
    }
}

/// One copyable command: shown with the secret masked, copied in full.
#[component]
fn CommandBlock(
    c: Console,
    title: &'static str,
    note: &'static str,
    display: Signal<Option<String>>,
    copy: Callback<(), Option<String>>,
) -> impl IntoView {
    let copied = RwSignal::new(false);
    view! {
        <div class="command-block">
            <div class="command-head">
                <strong>{move || tr(title)}</strong>
                <button
                    class="button secondary small"
                    type="button"
                    disabled=move || display.with(Option::is_none)
                    on:click=move |_| {
                        copied.set(false);
                        let Some(command) = copy.run(()) else { return };
                        spawn_local(async move {
                            if copy_text(command).await {
                                copied.set(true);
                            } else {
                                c.toast("复制失败，请检查浏览器剪贴板权限", true);
                            }
                        });
                    }
                >
                    {move || if copied.get() { tr("已复制") } else { tr("复制命令") }}
                </button>
            </div>
            <pre class="command"><code>{move || display.get().unwrap_or_else(|| tr("连接设备后可用").into())}</code></pre>
            <p class="hint">{move || tr(note)}</p>
        </div>
    }
}

#[component]
pub(super) fn ConnectAiDialog(c: Console, node: NodeRef<leptos::html::Dialog>) -> impl IntoView {
    view! {
        <dialog node_ref=node class="dialog" aria-labelledby="connect-ai-title">
            <header class="dialog-header">
                <h2 id="connect-ai-title">{move || tr("连接外部 AI")}</h2>
                <form method="dialog">
                    <button class="icon-button" aria-label=move || tr("关闭") autofocus type="submit"><Icon name="close" /></button>
                </form>
            </header>
            <p class="muted">
                {move || tr("在 Claude Code、Codex 等支持 MCP 的工具中运行下面的命令，即可让它们远程操作此页面连接的手机。命令中的令牌已隐藏，复制时会带上完整令牌。")}
            </p>
            <Show when=move || crate::mount::embedded()>
                <p class="hint">{move || tr("当前页面使用 HttpOnly 登录 Cookie。外部 MCP 客户端请用 phone-use viewer token 获取登录令牌；全局端点：")}{move || api_endpoint(c)}</p>
            </Show>
            <Show when=move || !crate::mount::embedded()>
            <CommandBlock
                c
                title="全局入口（推荐）"
                note="使用服务器访问令牌，手机重连后无需修改；多台设备时用 phone_select_device 切换。"
                display=Signal::derive(move || Some(c.global_mcp_command(false)))
                copy=Callback::new(move |_| Some(c.global_mcp_command(true)))
            />
            </Show>
            <CommandBlock
                c
                title="仅当前设备"
                note="只授权当前会话的这台设备，页面断开后立即失效。"
                display=Signal::derive(move || c.session_mcp_display())
                copy=Callback::new(move |_| c.session_mcp_command())
            />
        </dialog>
    }
}

fn api_endpoint(c: Console) -> String {
    crate::mount::api_url(&c.origin(), "/mcp")
}
