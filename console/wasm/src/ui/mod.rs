//! Leptos console.
//!
//! State lives in [`session::DeviceSession`] (the phone) and [`console::Console`]
//! (login, AI tasks, MCP, panels, toasts); everything else is views.
//!
//! - `login`: access-token gate
//! - `stage`: device area: `connect` (platform picker, progress), `screen::LiveScreen`,
//!   hardware buttons and text input
//! - side panel tabs: `chat` (任务/对话), `mcp` (MCP 活动, takeover, 连接外部 AI), `device` (设备, with
//!   `apple`: the gateway's Apple ID for WDA signing)
//!
//! Desktop: stage left, side panel right. Phone: stage on top, panel as a bottom sheet.

mod apple;
mod attachments;
mod chat;
mod connect;
mod console;
mod device;
mod fleet;
mod guide;
mod icons;
mod local_panels;
mod local_setup;
mod local_tasks;
mod login;
mod mcp;
mod preferences;
mod progress;
mod screen;
mod session;
mod stage;
mod translations;

use crate::continuity::{item_key, keyed_rows};
use crate::{BrowserClient, actions::create_task_actions, js::*, polling::start_session_polling};
use console::{Console, Tab};
use icons::Icon;
use js_sys::Promise;
use leptos::prelude::*;
use preferences::{tr, trf};
use serde_json::{Value, json as value};
use translations::UiText;
use wasm_bindgen::{JsCast, prelude::*};
use wasm_bindgen_futures::{future_to_promise, spawn_local};

#[wasm_bindgen(module = "/src/ui/continuity.mjs")]
extern "C" {
    #[wasm_bindgen(js_name = readAccessToken)]
    fn read_access_token() -> String;
    #[wasm_bindgen(js_name = saveAccessToken)]
    fn save_access_token(token: &str, remember: bool);
    #[wasm_bindgen(js_name = clearAccessToken)]
    fn clear_access_token();
    #[wasm_bindgen(js_name = startContinuity)]
    fn start_continuity();
    #[wasm_bindgen(js_name = setPrincipal)]
    fn set_principal(token: &str) -> Promise;
    #[wasm_bindgen(js_name = rememberConnection)]
    fn remember_connection();
    #[wasm_bindgen(js_name = openDialog)]
    fn open_dialog(dialog: &JsValue);
    #[wasm_bindgen(js_name = fadeFrame)]
    fn fade_frame(image: &JsValue);
}

fn watch_principal(token: RwSignal<String>, c: Option<Console>) {
    Effect::new(move |_| {
        let current = token.get();
        if let Some(c) = c {
            untrack(|| c.reset_principal());
        }
        let pending = set_principal(&current);
        spawn_local(async move {
            let restored = resolved(pending.into()).await.is_ok_and(|v| truth(&v));
            if token.get_untracked() == current
                && let Some(c) = c
            {
                if restored {
                    c.device.recovery_review.set(true);
                    c.device.recovery_visible.set(true);
                }
                let path = text(&get(&global(), "location"), "pathname");
                if crate::mount::embedded()
                    && let Some(id) = path.strip_prefix("/console/session/")
                    && let Err(e) = resolved(c.device.client().open_session(id.to_owned(), None).into()).await
                {
                    c.toast(message(&e), true);
                }
            }
        });
    });
}

fn value_from_js(value: JsValue) -> Value {
    serde_wasm_bindgen::from_value(value).unwrap_or(Value::Null)
}
pub(super) fn string(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_string()
}

/// Copy text to the clipboard; false when the browser refuses.
pub(super) async fn copy_text(text: String) -> bool {
    let clipboard = get(&get(&global(), "navigator"), "clipboard");
    if clipboard.is_undefined() || clipboard.is_null() {
        return false;
    }
    match call(&clipboard, "writeText", &[text.into()]) {
        Ok(promise) => resolved(promise).await.is_ok(),
        Err(_) => false,
    }
}

#[wasm_bindgen]
pub fn mount(options: JsValue) -> Result<(), JsValue> {
    let root = web_sys::window()
        .ok_or_else(|| error("Browser window unavailable"))?
        .document()
        .ok_or_else(|| error("Document unavailable"))?
        .get_element_by_id("root")
        .ok_or_else(|| error("Missing #root"))?
        .dyn_into::<web_sys::HtmlElement>()?;
    // `/console`: the fleet console (every phone, the controller token); anything else: the device workbench
    start_continuity();
    set(&global(), "__PHONE_USE_STATIC_BASE__", &get(&options, "staticBase"));
    let pathname = text(&get(&global(), "location"), "pathname");
    let page_base = crate::mount::page_base();
    let path = pathname.strip_prefix(&page_base).unwrap_or(&pathname);
    let embedded = crate::mount::embedded();
    let fleet =
        if embedded { path.is_empty() || path == "/" } else { path == "/console" || path.starts_with("/console/") };
    if fleet {
        leptos::mount::mount_to(root, move || {
            preferences::init();
            view! { <fleet::FleetApp /> }
        })
        .forget();
    } else {
        leptos::mount::mount_to(root, move || {
            preferences::init();
            view! { <App options=options.clone() /> }
        })
        .forget();
    }
    Ok(())
}

#[component]
fn App(options: JsValue) -> impl IntoView {
    let c = Console::new(options);
    view! {
        <Show when=move || c.logged_in() fallback=move || view! { <login::Login c /> }>
            <Workspace c />
        </Show>
        <Toasts c />
    }
}

#[component]
fn Workspace(c: Console) -> impl IntoView {
    let d = c.device;
    let mcp_dialog = NodeRef::<leptos::html::Dialog>::new();
    let mcp_count = Memo::new(move |_| d.session.with(|s| s["mcpActivity"]["events"].as_array().map_or(0, Vec::len)));
    let tab_button = move |tab: Tab, label: &'static str, icon: &'static str| {
        view! {
            <button
                role="tab"
                id=format!("tab-{}", tab_id(tab))
                class="tab"
                aria-controls=format!("panel-{}", tab_id(tab))
                aria-selected=move || (c.tab.get() == tab).to_string()
                on:click=move |_| c.tab.set(tab)
            >
                <Icon name=icon />
                <span>{move || tr(label)}</span>
                {(tab == Tab::Mcp).then(|| view! {
                    <Show when=move || { mcp_count.get() > 0 }>
                        <span class="tab-badge">{move || mcp_count.get().min(99)}</span>
                    </Show>
                })}
            </button>
        }
    };
    view! {
        <div class="app" class:sheet-expanded=move || c.sheet_expanded.get()>
            <a class="skip-link" href="#workspace">{move || tr("跳到工作台")}</a>
            <header class="topbar">
                <div class="brand">
                    <span class="brand-mark"><Icon name="phone" /></span>
                    <h1>{move || tr("设备工作台")}</h1>
                    <span class="build-tag" title=move || {
                        let server = c.server_build.get();
                        if server.is_empty() { trf("页面版本 {}", &[(crate::BUILD).to_string()]) }
                        else { trf("页面版本 {}，服务器版本 {}", &[(crate::BUILD).to_string(), (server).to_string()]) }
                    }>{crate::BUILD}</span>
                </div>
                <span class=move || format!("status-pill {}", d.state.with(|s| s.tone())) role="status">
                    <span class="dot" aria-hidden="true" />
                    <span class="status-text">{move || d.state.with(|s| s.label())}</span>
                </span>
                <div class="topbar-actions"><preferences::Preferences />
                    <a class="button ghost" href=move || crate::mount::page_url(if crate::mount::embedded() { "/" } else { "/console" }) aria-label=move || tr("总控台")>
                        <Icon name="grid" />
                        <span class="hide-narrow">{move || tr("总控台")}</span>
                    </a>
                    <button
                        class="button ghost"
                        aria-label=move || tr("连接外部 AI")
                        on:click=move |_| {
                            if let Some(dialog) = mcp_dialog.get() {
                                open_dialog(&dialog.into());
                            }
                        }
                    >
                        <Icon name="plug" />
                        <span class="hide-narrow">{move || tr("连接外部 AI")}</span>
                    </button>
                </div>
            </header>
            <Show when=move || c.stale()>
                <div class="stale-banner" role="alert">
                    <span>{move || trf("页面是旧版本（{}），服务器已更新到 {}。请刷新页面后重新连接手机，否则手机仍按旧代码运行。", &[(crate::BUILD).to_string(), (c.server_build.get()).to_string()])}</span>
                    <button class="button" on:click=move |_| {
                        let _ = crate::js::call(&crate::js::get(&crate::js::global(), "location"), "reload", &[]);
                    }>{move || tr("刷新页面")}</button>
                </div>
            </Show>
            <Show when=move || d.viewer_attached()>
                <local_panels::UpdateBanner c />
                <local_panels::LocalAlert c />
            </Show>
            <RecoveryNotice c />
            <mcp::TakeoverBanner c />
            <main class="workspace" id="workspace" tabindex="-1">
                <stage::Stage c />
                <aside class="panel" aria-label=move || tr("控制面板")>
                    <button
                        class="sheet-handle"
                        aria-label=move || if c.sheet_expanded.get() { tr("收起面板") } else { tr("展开面板") }
                        aria-expanded=move || c.sheet_expanded.get().to_string()
                        on:click=move |_| c.sheet_expanded.update(|v| *v = !*v)
                    >
                        <span aria-hidden="true" />
                    </button>
                    <nav class="tabs" role="tablist" aria-label=move || tr("面板")>
                        {tab_button(Tab::Task, "任务", "sparkles")}
                        {tab_button(Tab::Mcp, "MCP 活动", "activity")}
                        {tab_button(Tab::Device, "设备", "phone")}
                    </nav>
                    <div class="tab-panel" role="tabpanel" id="panel-task" aria-labelledby="tab-task"
                        hidden=move || c.tab.get() != Tab::Task>
                        <Show when=move || d.viewer_attached() fallback=move || view! { <chat::ChatPanel c /> }>
                            <For each=move || d.info.with(|i| vec![(i.session_id.clone(), i.device_id.clone())])
                                key=|identity| identity.clone()
                                children=move |_| view! { <local_tasks::LocalTasks c /> } />
                        </Show>
                    </div>
                    <div class="tab-panel" role="tabpanel" id="panel-mcp" aria-labelledby="tab-mcp"
                        hidden=move || c.tab.get() != Tab::Mcp>
                        <mcp::McpPanel c dialog=mcp_dialog />
                    </div>
                    <div class="tab-panel" role="tabpanel" id="panel-device" aria-labelledby="tab-device"
                        hidden=move || c.tab.get() != Tab::Device>
                        <device::DevicePanel c />
                    </div>
                </aside>
            </main>
            <mcp::ConnectAiDialog c node=mcp_dialog />
        </div>
    }
}

fn tab_id(tab: Tab) -> &'static str {
    match tab {
        Tab::Task => "task",
        Tab::Mcp => "mcp",
        Tab::Device => "device",
    }
}

#[component]
fn Toasts(c: Console) -> impl IntoView {
    view! {
        <div class="toasts" aria-live="polite">
            <For each=move || c.toasts.get() key=|t| item_key("toast", &[&t.id.to_string()]) let:toast>
                <div class="toast" class:error=toast.error role=if toast.error { "alert" } else { "status" }>
                    <Icon name=if toast.error { "info" } else { "check" } />
                    <p>{let text = toast.text.clone(); move || text.render().trim().to_owned()}</p>
                    {
                        let claim = toast.text.render().to_lowercase();
                        (claim.contains("claim") || claim.contains("exclusive usb")).then(|| view! {
                            <p class="toast-hint">
                                {move || tr("请保持手机解锁，关闭占用设备的其他标签页或 adb / hdc，然后重新连接。")}
                            </p>
                        })
                    }
                    <button class="icon-button" aria-label=move || tr("关闭提示") on:click=move |_| c.dismiss(toast.id)>
                        <Icon name="close" />
                    </button>
                </div>
            </For>
        </div>
    }
}

#[component]
fn RecoveryNotice(c: Console) -> impl IntoView {
    let d = c.device;
    let stage = move || {
        crate::continuity::RecoveryEvidence {
            connected: d.occupied() && !d.view.with(|v| v["phase"] == "selecting"),
            hello: d.view.with(|v| v["recoveryTimings"]["hello"].is_number()),
            capabilities: d.ready(),
            fresh: !d.input.with(|s| s.stale),
            review: d.recovery_review.get(),
            authorized: d.control_available() && !d.input.with(|s| s.blocked),
        }
        .phase()
        .id()
    };

    view! {
        <Show when=move || d.recovery_visible.get()>
            <section class="recovery-notice" role="status" aria-live="polite" aria-atomic="true"
                data-recovery-stage=stage>
                <span>{move || match stage() {
                    "reconnect" => tr("正在重连…请连接设备；仅恢复阅读上下文"),
                    "hello" => tr("正在重连…等待 hello 身份"),
                    "capabilities" => tr("正在重连…等待能力快照"),
                    "observe" => tr("正在重新观察…旧画面不可操作"),
                    "review" => tr("已恢复，请先核对；任务不会自动续跑"),
                    _ => tr("新观察已核对；可操作性仍受控制权约束"),
                }}</span>
                <small>{move || d.recovery_timing_text()}</small>
                <Show when=move || stage() == "review" && d.recovery_review.get() && d.control_available() && !d.input.with(|s|s.blocked)>
                    <button class="button secondary small" on:click=move |_| {
                        if d.control_available() && !d.input.with(|s| s.stale || s.blocked)
                            && d.frame_at.get().is_some_and(|at| at >= d.frame_cutoff.get()) {
                            d.recovery_review.set(false);
                            d.recovery_visible.set(false);
                        }
                    }>{move || tr("已核对新画面")}</button>
                </Show>
            </section>
        </Show>
    }
}
