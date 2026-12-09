//! Fleet console (`/console`): every connected phone at once, for the controller token.
//!
//! - device wall: one card per phone (cached frame, state, its task's latest steps, pending confirmation, recent
//!   external MCP calls and takeover requests), refreshed every 2 s from `GET /api/fleet`
//! - one natural-language task for the selected phones (`POST /api/fleet/tasks`): each phone's AI runs it on its own
//! - an activity feed merging every phone's task steps and MCP calls
//!
//! Frames come from `frame.jpg`, the gateway's latest captured screen: watching never makes a phone take a picture.

use super::*;
use std::collections::{HashMap, HashSet};

const TOKEN_KEY: &str = "phone-use.access-token";
const POLL_MS: u64 = 2_000;
/// Activity feed length.
const FEED: usize = 60;

fn storage() -> JsValue {
    js_sys::Reflect::get(&global(), &"localStorage".into()).unwrap_or(JsValue::NULL)
}

/// `fetch` with the controller token; JSON in and out. Errors carry the gateway's message.
async fn api(token: &str, method: &str, path: &str, body: Option<Value>) -> Result<Value, String> {
    let headers = obj(&[("Authorization", format!("Bearer {token}").into())]);
    let init = obj(&[("method", method.into()), ("headers", headers.clone()), ("cache", "no-store".into())]);
    if let Some(body) = body {
        set(&headers, "Content-Type", &"application/json".into());
        set(&init, "body", &body.to_string().into());
    }
    let response = resolved(global_call("fetch", &[path.into(), init]).map_err(|e| message(&e))?)
        .await
        .map_err(|e| format!("网络错误：{}", message(&e)))?;
    let status = number(&response, "status") as u16;
    let value = match invoke(&response, "json", &[]).await {
        Ok(v) => value_from_js(v),
        Err(_) => Value::Null,
    };
    if (200..300).contains(&status) {
        Ok(value)
    } else if status == 401 || status == 403 {
        Err("访问令牌无效".into())
    } else {
        Err(value["error"].as_str().map(str::to_owned).unwrap_or_else(|| format!("服务器返回 {status}")))
    }
}

/// The frame as an object URL (the request needs the token header, so no plain `<img src>`).
async fn frame_url(token: &str, session: &str) -> Option<String> {
    let headers = obj(&[("Authorization", format!("Bearer {token}").into())]);
    let init = obj(&[("headers", headers), ("cache", "no-store".into())]);
    let path = format!("/api/sessions/{session}/frame.jpg");
    let response = resolved(global_call("fetch", &[path.into(), init]).ok()?).await.ok()?;
    if !truth(&get(&response, "ok")) {
        return None;
    }
    let blob = invoke(&response, "blob", &[]).await.ok()?;
    call(&get(&global(), "URL"), "createObjectURL", &[blob]).ok()?.as_string()
}

fn revoke(url: &str) {
    let _ = call(&get(&global(), "URL"), "revokeObjectURL", &[url.into()]);
}

fn platform_label(p: &str) -> &'static str {
    match p {
        "android" => "Android",
        "harmony" => "HarmonyOS",
        _ => "iPhone",
    }
}

fn task_label(state: &str) -> &'static str {
    match state {
        "observing" => "观察屏幕",
        "thinking" => "思考中",
        "executing" => "执行中",
        "awaiting_confirmation" => "等待确认",
        "awaiting_reply" => "等待回复",
        "recovering" => "恢复中",
        "completed" => "已完成",
        "failed" => "失败",
        "stopped" => "已停止",
        _ => "进行中",
    }
}

fn task_running(task: &Value) -> bool {
    task.is_object() && !matches!(task["state"].as_str().unwrap_or(""), "completed" | "failed" | "stopped")
}

/// "HH:MM:SS" of an RFC 3339 time, in local time.
fn clock(at: &str) -> String {
    let date = js_sys::Date::new(&at.into());
    if date.get_time().is_nan() {
        return String::new();
    }
    format!("{:02}:{:02}:{:02}", date.get_hours(), date.get_minutes(), date.get_seconds())
}

fn tool_name(tool: &Value) -> String {
    tool.as_str().map(str::to_owned).unwrap_or_else(|| tool["name"].as_str().unwrap_or("").to_owned())
}

#[derive(Clone, Copy)]
struct Fleet {
    token: RwSignal<String>,
    devices: RwSignal<Vec<Value>>,
    error: RwSignal<String>,
    selected: RwSignal<HashSet<String>>,
    /// session id → object URL of its latest fetched frame
    frames: RwSignal<HashMap<String, (String, u64)>>,
    notice: RwSignal<Option<(bool, String)>>,
    sending: RwSignal<bool>,
    updated_at: RwSignal<f64>,
    clock: RwSignal<f64>,
}

impl Fleet {
    fn device_name(self, id: &str) -> String {
        self.devices.with_untracked(|list| {
            list.iter()
                .find(|d| d["id"] == id)
                .map(|d| {
                    d["productName"].as_str().map(str::to_owned).unwrap_or_else(|| {
                        format!("{} {}", platform_label(d["platform"].as_str().unwrap_or("")), short(&d["deviceId"]))
                    })
                })
                .unwrap_or_else(|| id.chars().take(8).collect())
        })
    }

    async fn refresh(self) {
        self.clock.set(now());
        let token = self.token.get_untracked();
        if token.is_empty() {
            return;
        }
        let requested_at = now();
        match api(&token, "GET", "/api/fleet", None).await {
            Ok(fleet) => {
                let devices = fleet["devices"].as_array().cloned().unwrap_or_default();
                let ids: HashSet<String> = devices.iter().filter_map(|d| d["id"].as_str().map(str::to_owned)).collect();
                // forget phones that left
                self.selected.update(|s| s.retain(|id| ids.contains(id)));
                self.frames.update(|f| {
                    f.retain(|id, (url, _)| {
                        let keep = ids.contains(id);
                        if !keep {
                            revoke(url);
                        }
                        keep
                    })
                });
                // A frame missed during an outage still has a newer revision, however old it is now.
                let stale: Vec<(String, u64)> = devices
                    .iter()
                    .filter_map(|d| {
                        let id = d["id"].as_str()?;
                        let revision = d["frameRevision"].as_u64()?;
                        let downloaded = self.frames.with_untracked(|f| f.get(id).map(|(_, r)| *r));
                        crate::fleet::needs_frame(Some(revision), downloaded).then(|| (id.to_owned(), revision))
                    })
                    .collect();
                self.updated_at.set(requested_at);
                self.devices.set(devices);
                self.error.set(String::new());
                for (id, revision) in stale {
                    let token = token.clone();
                    spawn_local(async move {
                        if let Some(url) = frame_url(&token, &id).await {
                            self.frames.update(|f| {
                                if crate::fleet::needs_frame(Some(revision), f.get(&id).map(|(_, r)| *r)) {
                                    if let Some((old, _)) = f.insert(id, (url, revision)) {
                                        revoke(&old);
                                    }
                                } else {
                                    revoke(&url);
                                }
                            });
                        }
                    });
                }
            }
            Err(e) => {
                if e == "访问令牌无效" {
                    self.token.set(String::new());
                }
                self.error.set(e);
            }
        }
    }

    fn send(self, instruction: String, auto_confirm: bool) {
        let sessions: Vec<String> = self.selected.get_untracked().into_iter().collect();
        if instruction.trim().is_empty() || sessions.is_empty() || self.sending.get_untracked() {
            return;
        }
        self.sending.set(true);
        self.notice.set(None);
        spawn_local(async move {
            let body =
                serde_json::json!({"sessions": sessions, "instruction": instruction, "autoConfirm": auto_confirm});
            match api(&self.token.get_untracked(), "POST", "/api/fleet/tasks", Some(body)).await {
                Ok(out) => {
                    let results = out["results"].as_array().cloned().unwrap_or_default();
                    let started = results.iter().filter(|r| r["ok"] == true).count();
                    let failed: Vec<String> = results
                        .iter()
                        .filter(|r| r["ok"] != true)
                        .map(|r| {
                            format!(
                                "{}：{}",
                                self.device_name(r["session"].as_str().unwrap_or("")),
                                r["error"].as_str().unwrap_or("失败")
                            )
                        })
                        .collect();
                    let text = if failed.is_empty() {
                        format!("已下达给 {started} 台设备")
                    } else {
                        format!("已下达给 {started} 台；{} 台未开始 —— {}", failed.len(), failed.join("；"))
                    };
                    self.notice.set(Some((!failed.is_empty(), text)));
                }
                Err(e) => self.notice.set(Some((true, e))),
            }
            self.sending.set(false);
            self.refresh().await;
        });
    }

    fn task_action(self, session: String, path: String, body: Value) {
        spawn_local(async move {
            let route = format!("/api/sessions/{session}/{path}");
            if let Err(e) = api(&self.token.get_untracked(), "POST", &route, Some(body)).await {
                self.notice.set(Some((true, format!("{}：{e}", self.device_name(&session)))));
            }
            self.refresh().await;
        });
    }
}

fn short(id: &Value) -> String {
    let s = id.as_str().unwrap_or("");
    let s = s.rsplit(':').next().unwrap_or(s);
    if s.chars().count() > 8 {
        s.chars().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect()
    } else {
        s.into()
    }
}

#[component]
pub fn FleetApp() -> impl IntoView {
    let remembered = call(&storage(), "getItem", &[TOKEN_KEY.into()]).ok().and_then(|v| v.as_string());
    let f = Fleet {
        token: RwSignal::new(remembered.unwrap_or_default()),
        devices: RwSignal::new(Vec::new()),
        error: RwSignal::new(String::new()),
        selected: RwSignal::new(HashSet::new()),
        frames: RwSignal::new(HashMap::new()),
        notice: RwSignal::new(None),
        sending: RwSignal::new(false),
        updated_at: RwSignal::new(0.0),
        clock: RwSignal::new(now()),
    };
    spawn_local(async move {
        loop {
            f.refresh().await;
            wasmtimer::tokio::sleep(std::time::Duration::from_millis(POLL_MS)).await;
        }
    });
    spawn_local(async move {
        loop {
            f.clock.set(now());
            wasmtimer::tokio::sleep(std::time::Duration::from_millis(250)).await;
        }
    });
    view! {
        <Show when=move || !f.token.with(String::is_empty) fallback=move || view! { <FleetLogin f /> }>
            <FleetConsole f />
        </Show>
    }
}

#[component]
fn FleetLogin(f: Fleet) -> impl IntoView {
    let token = RwSignal::new(String::new());
    let checking = RwSignal::new(false);
    let submit = move || {
        let value = token.get_untracked().trim().to_string();
        if value.is_empty() || checking.get_untracked() {
            return;
        }
        checking.set(true);
        spawn_local(async move {
            match api(&value, "GET", "/api/fleet", None).await {
                Ok(_) => {
                    let _ = call(&storage(), "setItem", &[TOKEN_KEY.into(), value.clone().into()]);
                    f.error.set(String::new());
                    f.token.set(value);
                    f.refresh().await;
                }
                Err(e) => f.error.set(e),
            }
            checking.set(false);
        });
    };
    view! {
        <main class="login" id="workspace">
            <form class="login-card" aria-labelledby="fleet-login-title" on:submit=move |e| {
                e.prevent_default();
                submit();
            }>
                <span class="brand-mark large"><Icon name="grid" /></span>
                <h1 id="fleet-login-title">"总控台"</h1>
                <p class="muted">"同时查看所有已连接的手机，一句话下达给多台。"</p>
                <label class="field-label" for="fleet-token">"访问令牌"</label>
                <input id="fleet-token" type="password" placeholder="CONTROL_ACCESS_TOKEN" autocomplete="current-password"
                    spellcheck="false" prop:value=move || token.get() on:input=move |e| token.set(event_target_value(&e)) />
                <Show when=move || !f.error.get().is_empty()>
                    <p class="inline-error" role="alert">{move || f.error.get()}</p>
                </Show>
                <button class="button primary block" type="submit"
                    disabled=move || checking.get() || token.get().trim().is_empty()>
                    {move || if checking.get() { "正在验证…" } else { "进入" }}
                </button>
                <p class="hint">"令牌会存入此浏览器，与设备工作台共用。"</p>
            </form>
        </main>
    }
}

#[component]
fn FleetConsole(f: Fleet) -> impl IntoView {
    let instruction = RwSignal::new(String::new());
    let auto_confirm = RwSignal::new(false);
    let count = Memo::new(move |_| f.devices.with(Vec::len));
    let ready_ids = Memo::new(move |_| {
        f.devices.with(|list| {
            list.iter()
                .filter(|d| d["ready"] == true)
                .filter_map(|d| d["id"].as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        })
    });
    let running = Memo::new(move |_| f.devices.with(|list| list.iter().filter(|d| task_running(&d["task"])).count()));
    let all_selected = move || {
        let ready = ready_ids.get();
        !ready.is_empty() && f.selected.with(|s| ready.iter().all(|id| s.contains(id)))
    };
    let send = move || {
        let text = instruction.get_untracked();
        f.send(text, auto_confirm.get_untracked());
        instruction.set(String::new());
    };
    let stop_all = move || {
        let targets: Vec<(String, String)> = f.devices.with_untracked(|list| {
            list.iter()
                .filter(|d| task_running(&d["task"]))
                .filter_map(|d| Some((d["id"].as_str()?.to_owned(), d["task"]["id"].as_str()?.to_owned())))
                .collect()
        });
        for (session, task) in targets {
            f.task_action(session, format!("tasks/{task}/stop"), serde_json::json!({}));
        }
    };
    view! {
        <div class="app fleet">
            <header class="topbar">
                <div class="brand">
                    <span class="brand-mark"><Icon name="grid" /></span>
                    <h1>"总控台"</h1>
                    <span class="build-tag">{crate::BUILD}</span>
                </div>
                <span class="status-pill ok" role="status">
                    <span class="dot" aria-hidden="true" />
                    <span class="status-text">{move || format!("{} 台在线 · {} 个任务进行中", count.get(), running.get())}</span>
                </span>
                <div class="topbar-actions">
                    <a class="button ghost" href="/"><Icon name="phone" /><span class="hide-narrow">"设备工作台"</span></a>
                    <button class="button ghost" on:click=move |_| {
                        let _ = call(&storage(), "removeItem", &[TOKEN_KEY.into()]);
                        f.token.set(String::new());
                    }>"退出"</button>
                </div>
            </header>
            <Show when=move || !f.error.get().is_empty()>
                <div class="stale-banner" role="alert"><span>{move || f.error.get()}</span></div>
            </Show>
            <section class="fleet-command" aria-label="批量下达任务">
                <form on:submit=move |e| {
                    e.prevent_default();
                    send();
                }>
                    <label class="sr-only" for="fleet-instruction">"任务"</label>
                    <textarea id="fleet-instruction" rows="2"
                        placeholder="一句话描述任务，下达给选中的手机，例如：打开设置，查看系统版本"
                        prop:value=move || instruction.get()
                        on:input=move |e| instruction.set(event_target_value(&e))
                        on:keydown=move |e: web_sys::KeyboardEvent| {
                            if e.key() == "Enter" && (e.meta_key() || e.ctrl_key()) {
                                e.prevent_default();
                                send();
                            }
                        }
                    />
                    <div class="fleet-command-row">
                        <label class="check">
                            <input type="checkbox" prop:checked=all_selected on:change=move |e| {
                                let on = event_target_checked(&e);
                                f.selected.update(|s| {
                                    if on { s.extend(ready_ids.get_untracked()); } else { s.clear(); }
                                });
                            } />
                            {move || format!("全选可用设备（已选 {}）", f.selected.with(HashSet::len))}
                        </label>
                        <label class="check" title="敏感操作（付款、删除、发送）不再逐个等待确认">
                            <input type="checkbox" prop:checked=move || auto_confirm.get()
                                on:change=move |e| auto_confirm.set(event_target_checked(&e)) />
                            "自动确认敏感操作"
                        </label>
                        <span class="spacer" />
                        <button type="button" class="button danger small" disabled=move || running.get() == 0
                            on:click=move |_| stop_all()>
                            <Icon name="stop" />"全部停止"
                        </button>
                        <button type="submit" class="button primary"
                            disabled=move || f.sending.get() || instruction.get().trim().is_empty()
                                || f.selected.with(HashSet::is_empty)>
                            <Icon name="send" />
                            {move || if f.sending.get() { "正在下达…".to_string() }
                                else { format!("下达给 {} 台", f.selected.with(HashSet::len)) }}
                        </button>
                    </div>
                </form>
                {move || f.notice.get().map(|(error, text)| view! {
                    <p class=if error { "inline-error" } else { "fleet-ok" } role="status">{text}</p>
                })}
            </section>
            <main class="fleet-body" id="workspace">
                <section class="fleet-wall" aria-label="设备">
                    <Show when=move || { count.get() == 0 }>
                        <div class="fleet-empty">
                            <Icon name="phone" />
                            <p>"还没有手机连接。在设备工作台用 USB 连上手机后，它会出现在这里。"</p>
                        </div>
                    </Show>
                    <For each=move || f.devices.get() key=|d| d["id"].as_str().unwrap_or("").to_owned() let:device>
                        <DeviceCard f id=device["id"].as_str().unwrap_or("").to_owned() />
                    </For>
                </section>
                <ActivityFeed f />
            </main>
        </div>
    }
}

#[component]
fn DeviceCard(f: Fleet, id: String) -> impl IntoView {
    let id = StoredValue::new(id);
    let device = Memo::new(move |_| {
        f.devices.with(|list| list.iter().find(|d| d["id"] == id.get_value()).cloned().unwrap_or(Value::Null))
    });
    let frame = move || f.frames.with(|m| m.get(&id.get_value()).map(|(url, _)| url.clone()));
    let selected = move || f.selected.with(|s| s.contains(&id.get_value()));
    let ready = move || device.with(|d| d["ready"] == true);
    let task = move || device.with(|d| d["task"].clone());
    view! {
        <article class="fleet-card" class:selected=selected class:offline=move || !ready()>
            <div class="fleet-frame">
                <Show when=move || !f.error.with(String::is_empty) || !ready() || device.with(|d| {
                    d["frameAgeMs"].as_f64().is_none_or(|age| age + f.clock.get() - f.updated_at.get() > 5000.0)
                })>
                    <span class="frame-stale" role="status">"过期 · 缓存画面"</span>
                </Show>
                {move || match frame() {
                    Some(url) => view! { <img src=url alt="手机画面" /> }.into_any(),
                    None => view! { <div class="fleet-noframe"><Icon name="image" /><span>"暂无画面"</span></div> }.into_any(),
                }}
                {move || device.with(|d| d["mcpActivity"]["takeover"].is_object()).then(|| view! {
                    <span class="fleet-flag warn">"请求人工接管"</span>
                })}
            </div>
            <div class="fleet-info">
                <label class="check fleet-name">
                    <input type="checkbox" disabled=move || !ready() prop:checked=selected on:change=move |e| {
                        let on = event_target_checked(&e);
                        f.selected.update(|s| {
                            if on { s.insert(id.get_value()); } else { s.remove(&id.get_value()); }
                        });
                    } />
                    <strong>{move || f.device_name(&id.get_value())}</strong>
                </label>
                <p class="muted fleet-meta">
                    {move || device.with(|d| format!(
                        "{} · {}{}",
                        platform_label(d["platform"].as_str().unwrap_or("")),
                        if d["ready"] == true { "就绪" } else { "未就绪" },
                        d["state"].as_str().filter(|s| !s.is_empty() && *s != "connected" && *s != "ready")
                            .map(|s| format!("（{s}）")).unwrap_or_default()
                    ))}
                </p>
                {move || {
                    let t = task();
                    if !t.is_object() {
                        return view! { <p class="muted fleet-task-empty">"空闲"</p> }.into_any();
                    }
                    let state = t["state"].as_str().unwrap_or("").to_owned();
                    let running = task_running(&t);
                    let task_id = t["id"].as_str().unwrap_or("").to_owned();
                    let steps: Vec<Value> = t["steps"].as_array().cloned().unwrap_or_default();
                    let confirmation = t["confirmation"].clone();
                    let outcome = t["message"].as_str().or(t["error"].as_str()).or(t["question"].as_str())
                        .map(str::to_owned);
                    let stop_id = task_id.clone();
                    view! {
                        <div class="fleet-task">
                            <p class="fleet-instruction" title=t["instruction"].as_str().unwrap_or("").to_owned()>
                                <span class=format!("fleet-state {}", if running { "busy" } else if state == "failed" { "error" } else { "done" })>
                                    {task_label(&state)}
                                </span>
                                {t["instruction"].as_str().unwrap_or("").to_owned()}
                            </p>
                            <ol class="fleet-steps">
                                {steps.into_iter().rev().take(3).map(|s| view! {
                                    <li>
                                        <span class="mono">{format!("#{} {}", s["number"], tool_name(&s["tool"]))}</span>
                                        " "
                                        <span class="muted">{s["reason"].as_str().unwrap_or("").to_owned()}</span>
                                    </li>
                                }).collect_view()}
                            </ol>
                            {outcome.map(|text| view! { <p class="fleet-outcome">{text}</p> })}
                            {confirmation.is_object().then(|| {
                                let action = confirmation["actionId"].as_str().unwrap_or("").to_owned();
                                let (a1, a2, t1, t2) = (action.clone(), action, task_id.clone(), task_id.clone());
                                view! {
                                    <div class="fleet-confirm">
                                        <p>{format!("确认执行 {}？{}", tool_name(&confirmation["tool"]),
                                            confirmation["reason"].as_str().unwrap_or(""))}</p>
                                        <div class="button-row">
                                            <button class="button primary small" on:click=move |_| f.task_action(id.get_value(),
                                                format!("tasks/{t1}/confirm"), serde_json::json!({"actionId": a1, "approved": true}))>"允许"</button>
                                            <button class="button secondary small" on:click=move |_| f.task_action(id.get_value(),
                                                format!("tasks/{t2}/confirm"), serde_json::json!({"actionId": a2, "approved": false}))>"拒绝"</button>
                                        </div>
                                    </div>
                                }
                            })}
                            {running.then(|| view! {
                                <button class="button danger small" on:click=move |_| f.task_action(id.get_value(),
                                    format!("tasks/{stop_id}/stop"), serde_json::json!({}))>
                                    <Icon name="stop" />"停止"
                                </button>
                            })}
                        </div>
                    }.into_any()
                }}
                {move || {
                    let events: Vec<Value> = device.with(|d| d["mcpActivity"]["events"].as_array().cloned().unwrap_or_default());
                    (!events.is_empty()).then(|| view! {
                        <details class="fleet-mcp">
                            <summary>{format!("外部 MCP 调用 {} 条", events.len())}</summary>
                            <ul>
                                {events.into_iter().rev().map(|e| view! {
                                    <li class:error=e["status"] == "error">
                                        <span class="mono">{clock(e["startedAt"].as_str().unwrap_or(""))}</span>
                                        " "{e["tool"].as_str().unwrap_or("").to_owned()}
                                        " "<span class="muted">{e["summary"].as_str().unwrap_or("").to_owned()}</span>
                                    </li>
                                }).collect_view()}
                            </ul>
                        </details>
                    })
                }}
            </div>
        </article>
    }
}

/// Every phone's task steps and external MCP calls, newest first.
#[component]
fn ActivityFeed(f: Fleet) -> impl IntoView {
    let items = Memo::new(move |_| {
        let mut items: Vec<(String, String, String, String, bool)> = Vec::new();
        f.devices.with(|list| {
            for d in list {
                let name = d["productName"].as_str().map(str::to_owned).unwrap_or_else(|| {
                    format!("{} {}", platform_label(d["platform"].as_str().unwrap_or("")), short(&d["deviceId"]))
                });
                for s in d["task"]["steps"].as_array().into_iter().flatten() {
                    items.push((
                        s["startedAt"].as_str().unwrap_or("").to_owned(),
                        name.clone(),
                        format!("任务 {}", tool_name(&s["tool"])),
                        s["reason"].as_str().unwrap_or("").to_owned(),
                        matches!(s["state"].as_str(), Some("failed" | "rejected" | "uncertain")),
                    ));
                }
                for e in d["mcpActivity"]["events"].as_array().into_iter().flatten() {
                    items.push((
                        e["startedAt"].as_str().unwrap_or("").to_owned(),
                        name.clone(),
                        format!("MCP {}", e["tool"].as_str().unwrap_or("")),
                        e["error"].as_str().or(e["summary"].as_str()).unwrap_or("").to_owned(),
                        e["status"] == "error",
                    ));
                }
            }
        });
        items.sort_by(|a, b| b.0.cmp(&a.0));
        items.truncate(FEED);
        items
    });
    view! {
        <aside class="fleet-feed panel" aria-label="活动">
            <h2>"活动"</h2>
            <Show when=move || items.with(Vec::is_empty)>
                <p class="muted">"任务步骤和外部 MCP 调用会显示在这里。"</p>
            </Show>
            <ul>
                {move || items.get().into_iter().map(|(at, name, what, detail, error)| view! {
                    <li class:error=error>
                        <span class="mono muted">{clock(&at)}</span>
                        <strong>{name}</strong>
                        <span>{what}</span>
                        <span class="muted">{detail}</span>
                    </li>
                }).collect_view()}
            </ul>
        </aside>
    }
}
