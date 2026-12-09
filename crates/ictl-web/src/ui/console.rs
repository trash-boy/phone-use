//! Console state that is not about the phone itself: login, server config, AI
//! tasks and chat, external MCP access, panel selection and toasts.

use super::session::{DeviceSession, Platform};
use super::*;
use std::rc::Rc;

const TOKEN_KEY: &str = "phone-use.access-token";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Task,
    Mcp,
    Device,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Toast {
    pub id: u64,
    pub error: bool,
    pub text: String,
}

#[derive(Clone, Copy)]
pub struct Console {
    pub device: DeviceSession,
    /// Server access token: page memory, plus localStorage only when the user opts in.
    pub token: RwSignal<String>,
    /// API origin; empty means this website.
    pub base: RwSignal<String>,
    pub ai: RwSignal<Value>,
    pub config_error: RwSignal<String>,
    pub config_revision: RwSignal<u64>,
    /// The server's build (`/api/config`'s `build`), checked again every minute: another than this page's means
    /// the page is stale
    pub server_build: RwSignal<String>,
    /// `session/task` whose stop request is in flight.
    pub stop_key: RwSignal<String>,
    pub tab: RwSignal<Tab>,
    /// Phone layout: the bottom sheet covers most of the screen.
    pub sheet_expanded: RwSignal<bool>,
    pub toasts: RwSignal<Vec<Toast>>,
    next_toast: StoredValue<u64, LocalStorage>,
}

fn storage() -> JsValue {
    // Throws in some privacy modes; treat that as "no storage".
    js_sys::Reflect::get(&global(), &"localStorage".into()).unwrap_or(JsValue::NULL)
}

impl Console {
    pub fn new(options: JsValue) -> Self {
        let client = BrowserClient::new(options);
        let busy = RwSignal::new(false);
        let toasts = RwSignal::new(Vec::<Toast>::new());
        let next_toast = StoredValue::new_local(0u64);
        let stop_key = RwSignal::new(String::new());
        let push = move |text: String| push_toast(toasts, next_toast, text, true);
        let actions = create_task_actions(
            client.clone().into(),
            obj(&[
                (
                    "onBusy",
                    callback(move |v| {
                        busy.set(truth(&v));
                        JsValue::UNDEFINED
                    }),
                ),
                (
                    "onError",
                    callback(move |v| {
                        push(v.as_string().unwrap_or_default());
                        JsValue::UNDEFINED
                    }),
                ),
                (
                    "onStopBusy",
                    callback(move |v| {
                        stop_key.set(v.as_string().unwrap_or_default());
                        JsValue::UNDEFINED
                    }),
                ),
            ]),
        );
        let device = DeviceSession::new(client, actions, busy, Rc::new(push));
        let remembered = call(&storage(), "getItem", &[TOKEN_KEY.into()]).ok().and_then(|v| v.as_string());
        let console = Self {
            device,
            token: RwSignal::new(remembered.unwrap_or_default()),
            base: RwSignal::new(String::new()),
            ai: RwSignal::new(Value::Null),
            config_error: RwSignal::new(String::new()),
            config_revision: RwSignal::new(0),
            server_build: RwSignal::new(String::new()),
            stop_key,
            tab: RwSignal::new(Tab::Task),
            sheet_expanded: RwSignal::new(false),
            toasts,
            next_toast,
        };
        watch_principal(console.token, Some(device));
        console.watch_config();
        console.watch_build();
        console
    }

    pub fn toast(self, text: impl Into<String>, error: bool) {
        push_toast(self.toasts, self.next_toast, text.into(), error);
    }
    pub fn dismiss(self, id: u64) {
        self.toasts.update(|list| list.retain(|t| t.id != id));
    }

    pub fn logged_in(self) -> bool {
        !self.token.with(String::is_empty)
    }
    pub fn login(self, token: String, remember: bool) {
        let store = storage();
        let _ = if remember {
            call(&store, "setItem", &[TOKEN_KEY.into(), token.clone().into()])
        } else {
            call(&store, "removeItem", &[TOKEN_KEY.into()])
        };
        self.token.set(token);
    }
    pub fn logout(self) {
        self.device.disconnect();
        let _ = call(&storage(), "removeItem", &[TOKEN_KEY.into()]);
        self.token.set(String::new());
    }
    /// Check the token against `GET /api/sessions`. Only an explicit 401/403 is
    /// treated as wrong; anything else is re-checked when a device connects.
    pub async fn check_token(self, token: &str) -> Result<(), String> {
        let url = format!("{}/api/sessions", self.base.get_untracked().trim_end_matches('/'));
        let init =
            obj(&[("method", "GET".into()), ("headers", obj(&[("Authorization", format!("Bearer {token}").into())]))]);
        let response = match apply(&self.device.client().fetch_impl(), &global(), &[url.into(), init]) {
            Ok(pending) => resolved(pending).await,
            Err(e) => Err(e),
        };
        match response {
            Ok(response) if [401.0, 403.0].contains(&number(&response, "status")) => {
                Err("访问令牌无效，请向服务器管理员确认。".into())
            }
            _ => Ok(()),
        }
    }
    /// Connect a phone with the current token. Call from the click handler.
    pub fn connect(self, platform: Platform) {
        self.device.recovery_visible.set(true);
        let pending = self.device.connect(platform, self.token.get_untracked(), self.base.get_untracked());
        spawn_local(async move {
            // The client reports its own failures in `view.error` (LinkState::Error).
            if let Err(e) = pending.await
                && !matches!(self.device.state.get_untracked(), super::session::LinkState::Error(_))
            {
                self.toast(e, true);
            }
        });
    }

    pub fn running(self) -> bool {
        self.device.task_running()
    }
    pub fn ai_ready(self) -> bool {
        self.ai.with(|ai| ai["aiReady"] == true)
    }
    pub fn backend_name(self) -> &'static str {
        self.ai.with(|ai| match ai["backend"].as_str() {
            Some("cc") => "Claude",
            Some("codex") => "Codex",
            _ => "AI",
        })
    }
    pub fn stop(self) {
        let (session, task) = self.device.session.with_untracked(|s| (s["id"].clone(), s["task"]["id"].clone()));
        let _ = call(&self.device.actions(), "stop", &[json(session), json(task)]);
    }
    pub fn stop_pending(self) -> bool {
        let key = self.device.session.with(|s| format!("{}/{}", string(s, "id"), string(&s["task"], "id")));
        self.stop_key.with(|k| *k == key)
    }
    pub fn confirm(self, approved: bool) {
        let task = self.device.task.get_untracked();
        if task["confirmation"].is_null() || self.device.recovery_review.get_untracked() || !self.device.ready() {
            return;
        }
        spawn_local(self.device.run(move |client| {
            client.confirm_task(string(&task, "id"), string(&task["confirmation"], "actionId"), approved)
        }));
    }

    /// Origin serving `/mcp`.
    pub fn origin(self) -> String {
        let base = self.base.get();
        if base.trim().is_empty() {
            text(&get(&global(), "location"), "origin")
        } else {
            base.trim().trim_end_matches('/').to_string()
        }
    }
    /// `claude mcp add` for the global `/mcp` endpoint (server access token).
    pub fn global_mcp_command(self, reveal: bool) -> String {
        let token = if reveal { self.token.get() } else { "••••••••".into() };
        mcp_command(&format!("{}/mcp", self.origin()), &token)
    }
    /// `claude mcp add` scoped to the current session, token masked for display.
    pub fn session_mcp_display(self) -> Option<String> {
        self.device.view.track();
        self.device.client().mcp_endpoint().map(|url| mcp_command(&url, "••••••••"))
    }
    pub fn session_mcp_command(self) -> Option<String> {
        self.device.client().mcp_claude_command()
    }

    /// Load `/api/config` whenever the server address changes (debounced) or a
    /// refresh is requested.
    fn watch_config(self) {
        let epoch = StoredValue::new_local(0u64);
        Effect::new(move |_| {
            let base = self.base.get();
            let _ = self.config_revision.get();
            epoch.update_value(|e| *e += 1);
            let current = epoch.get_value();
            self.ai.set(Value::Null);
            self.config_error.set(String::new());
            spawn_local(async move {
                let _ = resolved(timeout(350.0).into()).await;
                if epoch.get_value() != current {
                    return;
                }
                let result = resolved(self.device.client().config(Some(base)).into()).await;
                if epoch.get_value() != current {
                    return;
                }
                match result {
                    Ok(value) => {
                        let value = value_from_js(value);
                        if let Some(build) = value["build"].as_str() {
                            self.server_build.set(build.to_owned());
                        }
                        self.ai.set(value)
                    }
                    Err(_) => self.config_error.set("无法读取服务器配置，请检查地址和服务状态。".into()),
                }
            });
        });
    }
}

impl Console {
    /// Whether the server runs another build than this page (an open tab across a deploy): the page should be
    /// reloaded, its device code is the old one
    pub fn stale(self) -> bool {
        self.server_build.with(|b| !b.is_empty() && b != crate::BUILD && crate::BUILD != "dev")
    }

    /// Reads the server's build every minute (a tab stays open for hours; deploys happen meanwhile)
    fn watch_build(self) {
        spawn_local(async move {
            loop {
                let _ = resolved(timeout(60_000.0).into()).await;
                let base = self.base.get_untracked();
                if let Ok(value) = resolved(self.device.client().config(Some(base)).into()).await
                    && let Some(build) = value_from_js(value)["build"].as_str()
                    && self.server_build.get_untracked() != build
                {
                    self.server_build.set(build.to_owned());
                }
            }
        });
    }
}

fn push_toast(toasts: RwSignal<Vec<Toast>>, next: StoredValue<u64, LocalStorage>, text: String, error: bool) {
    let text = text.trim().to_string();
    if text.is_empty() || toasts.with_untracked(|list| list.iter().any(|t| t.text == text)) {
        return;
    }
    next.update_value(|n| *n += 1);
    let id = next.get_value();
    toasts.update(|list| {
        list.push(Toast { id, error, text });
        // Keep the surface small on phones.
        if list.len() > 3 {
            list.remove(0);
        }
    });
    let delay = if error { 8000.0 } else { 3000.0 };
    spawn_local(async move {
        let _ = resolved(timeout(delay).into()).await;
        toasts.update(|list| list.retain(|t| t.id != id));
    });
}

/// Shell-quoted `claude mcp add` command (single quotes, as the session helper uses).
pub fn mcp_command(url: &str, token: &str) -> String {
    let esc = |s: &str| s.replace('\'', "'\\''");
    format!("claude mcp add --transport http phone '{}' --header 'Authorization: Bearer {}'", esc(url), esc(token))
}
