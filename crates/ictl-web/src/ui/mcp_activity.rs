//! Live external MCP activity feed and human-in-the-loop takeover banner.

use super::*;

#[component]
pub(super) fn TakeoverBanner(ui: Ui) -> impl IntoView {
    let note = RwSignal::new(String::new());
    let submitting = RwSignal::new(false);
    let last_id = StoredValue::new_local(String::new());

    let takeover = Memo::new(move |_| ui.session.with(|s| s["mcpActivity"]["takeover"].clone()));
    Effect::new(move |_| {
        let tid = takeover.with(|t| string(t, "id"));
        if tid != last_id.get_value() {
            last_id.set_value(tid);
            note.set(String::new());
            submitting.set(false);
        }
    });

    let respond = move |approved: bool| {
        let tid = takeover.with_untracked(|t| string(t, "id"));
        if tid.is_empty() || submitting.get_untracked() {
            return;
        }
        let text = note.get_untracked().trim().to_string();
        submitting.set(true);
        let client = ui.client.get_value();
        spawn_local(async move {
            match resolved(client.resume_takeover(tid, approved, text).into()).await {
                Ok(_) => {
                    note.set(String::new());
                    let _ = resolved(client.refresh().into()).await;
                }
                Err(e) => ui.error.set(message(&e)),
            }
            submitting.set(false);
        });
    };

    view! {
        <Show when=move || !takeover.with(Value::is_null)>
            <section class="takeover-banner" role="alert" aria-labelledby="takeover-title">
                <div class="takeover-head">
                    <span class="takeover-badge">"外部 AI 请求人工接管"</span>
                    <h2 id="takeover-title">
                        {move || takeover.with(|t| string(t, "reason"))}
                    </h2>
                    <p class="takeover-hint">
                        "你现在可以直接点击、滑动或输入右侧手机屏幕；完成后点「已完成，交回给 AI」。"
                    </p>
                </div>
                <div class="takeover-controls">
                    <input
                        type="text"
                        class="takeover-note"
                        placeholder="可选附言（如：已输完短信验证码）"
                        maxlength="500"
                        prop:value=move || note.get()
                        disabled=move || submitting.get()
                        on:input=move |e| note.set(event_target_value(&e))
                    />
                    <div class="takeover-actions">
                        <button
                            class="button primary"
                            type="button"
                            disabled=move || submitting.get()
                            on:click=move |_| respond(true)
                        >
                            "已完成，交回给 AI"
                        </button>
                        <button
                            class="button secondary"
                            type="button"
                            disabled=move || submitting.get()
                            on:click=move |_| respond(false)
                        >
                            "取消接管"
                        </button>
                    </div>
                </div>
            </section>
        </Show>
    }
}

#[component]
pub(super) fn McpActivityPanel(ui: Ui) -> impl IntoView {
    let events = Memo::new(move |_| {
        ui.session.with(|s| {
            s["mcpActivity"]["events"]
                .as_array()
                .map(|arr| arr.iter().rev().take(15).cloned().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });

    view! {
        <Show when=move || !events.with(Vec::is_empty)>
            <section class="card mcp-activity-card" aria-labelledby="mcp-activity-heading">
                <div class="card-header">
                    <div>
                        <span class="section-label">"Remote MCP"</span>
                        <h2 id="mcp-activity-heading">"外部 AI 实时调用"</h2>
                    </div>
                    <span class="mcp-activity-count">
                        {move || format!("最近 {} 条", events.with(Vec::len))}
                    </span>
                </div>
                <ol class="mcp-activity-list">
                    <For
                        each=move || events.get()
                        key=|ev| format!("{}-{}", ev["id"], ev["status"])
                        children=move |ev| {
                            let status = string(&ev, "status");
                            let status_label = match status.as_str() {
                                "running" => "执行中".to_owned(),
                                "waiting_human" => "等待人工".to_owned(),
                                "ok" => "完成".to_owned(),
                                "error" => "失败".to_owned(),
                                _ => status.clone(),
                            };
                            let status_class = format!("mcp-status {status}");
                            let summary = string(&ev, "summary");
                            let tool = string(&ev, "tool");
                            let error = string(&ev, "error");
                            let duration = ev["durationMs"].as_u64().map(|ms| format!("{ms} ms")).unwrap_or_default();
                            view! {
                                <li class="mcp-activity-item">
                                    <div class="mcp-activity-row">
                                        <span class=status_class>{status_label}</span>
                                        <strong class="mcp-activity-summary">{summary}</strong>
                                        <span class="mcp-activity-meta">
                                            <code>{tool}</code>
                                            {(!duration.is_empty()).then(|| view! { <span>{format!(" · {duration}")}</span> })}
                                        </span>
                                    </div>
                                    {(!error.is_empty()).then(|| view! {
                                        <p class="mcp-activity-error">{error}</p>
                                    })}
                                </li>
                            }
                        }
                    />
                </ol>
            </section>
        </Show>
    }
}
