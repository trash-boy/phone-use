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

const POLL_MS: f64 = 2_000.0;
/// Activity feed length.
const FEED: usize = 60;

use crate::fleet::{can_start_task, task_running};
use crate::mount::{api_url, embedded as embedded_console};

mod network;
use futures_util::future::{AbortHandle, Abortable};
use network::{api, frame_url, request};

// An open connection is not evidence that the last snapshot is still usable.
const SNAPSHOT_AGE_MS: f64 = 8_000.0;

#[derive(Clone, PartialEq, Eq)]
struct FrameKey {
    session: String,
    revision: u64,
    tag: Option<String>,
}

impl FrameKey {
    fn matches(&self, d: &Value) -> bool {
        d["id"] == self.session
            && d["frameRevision"].as_u64() == Some(self.revision)
            && d["frameETag"].as_str() == self.tag.as_deref()
    }

    fn from_device(d: &Value) -> Option<Self> {
        Some(Self {
            session: d["id"].as_str()?.to_owned(),
            revision: d["frameRevision"].as_u64()?,
            tag: d["frameETag"].as_str().map(str::to_owned),
        })
    }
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
        "observing" => tr("观察屏幕"),
        "thinking" => tr("思考中"),
        "executing" => tr("执行中"),
        "awaiting_confirmation" => tr("等待确认"),
        "awaiting_reply" => tr("等待回复"),
        "recovering" => tr("恢复中"),
        "completed" => tr("已完成"),
        "failed" => tr("失败"),
        "stopped" => tr("已停止"),
        _ => tr("进行中"),
    }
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
    error: RwSignal<UiText>,
    selected: RwSignal<HashSet<String>>,
    frames: RwSignal<HashMap<String, (String, FrameKey)>>,
    downloads: StoredValue<HashMap<String, (FrameKey, AbortHandle)>>,
    uncertain: RwSignal<bool>,
    notice: RwSignal<Option<(bool, UiText)>>,
    stop_warning: RwSignal<UiText>,
    sending: RwSignal<bool>,
    stopping: RwSignal<bool>,
    registered: RwSignal<usize>,
    epoch: StoredValue<Option<String>>,
    refresh_seq: StoredValue<u64>,
    send_seq: StoredValue<u64>,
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

    fn current(self) -> bool {
        self.error.with(UiText::is_empty) && self.clock.get() - self.updated_at.get() <= SNAPSHOT_AGE_MS
    }

    // A suspended tab can receive a click before its next clock tick.
    fn current_at_click(self) -> bool {
        self.error.with_untracked(UiText::is_empty) && now() - self.updated_at.get_untracked() <= SNAPSHOT_AGE_MS
    }

    fn refresh_frames(self, token: &str, devices: &[Value]) {
        let needed: HashMap<_, _> = self.frames.with_untracked(|frames| {
            devices
                .iter()
                .filter_map(|d| {
                    if d["stale"] == true {
                        return None;
                    }
                    let key = crate::fleet::device_key(d);
                    let frame = FrameKey::from_device(d)?;
                    let cached = frames.get(&key).map(|(_, frame)| frame);
                    let missing =
                        crate::fleet::needs_device_frame(d, cached.map(|old| (old.session.as_str(), old.revision)));
                    (missing || cached.is_some_and(|old| old.tag != frame.tag)).then_some((key, frame))
                })
                .collect()
        });
        self.downloads.update_value(|pending| {
            pending.retain(|key, (frame, handle)| {
                let keep = needed.get(key) == Some(frame);
                if !keep {
                    handle.abort();
                }
                keep
            });
            for (key, frame) in needed {
                if pending.contains_key(&key) {
                    continue;
                }
                let (handle, registration) = AbortHandle::new_pair();
                pending.insert(key.clone(), (frame.clone(), handle.clone()));
                let token = token.to_owned();
                spawn_local(async move {
                    let fetch = frame_url(&token, &frame.session, frame.tag.as_deref());
                    let Ok(url) = Abortable::new(fetch, registration).await else { return };
                    // A superseded completion must not remove its replacement.
                    if handle.is_aborted() || self.token.get_untracked() != token {
                        if let Some(url) = url {
                            revoke(&url);
                        }
                        return;
                    }
                    self.downloads.update_value(|map| {
                        map.remove(&key);
                    });
                    if let Some(url) = url {
                        self.frames.update(|map| {
                            if let Some((old, _)) = map.insert(key, (url, frame)) {
                                revoke(&old);
                            }
                        });
                    }
                });
            }
        });
    }

    async fn refresh(self) {
        self.clock.set(now());
        let token = self.token.get_untracked();
        if token.is_empty() && !embedded_console() {
            return;
        }
        let requested_at = now();
        self.refresh_seq.update_value(|seq| *seq += 1);
        let seq = self.refresh_seq.get_value();
        let response = api(&token, "GET", "/api/fleet", None).await;
        if self.token.get_untracked() != token || self.refresh_seq.get_value() != seq {
            return;
        }
        match response {
            Ok(fleet) => {
                self.epoch.set_value(fleet["taskEpoch"].as_str().map(str::to_owned));
                self.registered.set(fleet["registeredTasks"].as_u64().unwrap_or(0) as usize);
                let devices = self.devices.with_untracked(|old| {
                    crate::fleet::ordered_devices(old, fleet["devices"].as_array().cloned().unwrap_or_default())
                });
                let ids: HashSet<String> = devices.iter().map(crate::fleet::device_key).collect();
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
                self.refresh_frames(&token, &devices);
                self.updated_at.set(requested_at);
                self.devices.set(devices);
                self.error.set(UiText::Empty);
            }
            Err(e) => {
                if e == UiText::Key("访问令牌无效") {
                    clear_access_token();
                    self.token.set(String::new());
                }
                self.error.set(e);
            }
        }
    }

    fn send(
        self,
        sessions: Vec<String>,
        instruction: String,
        auto_confirm: bool,
        rejected: impl FnOnce(String) + 'static,
    ) -> bool {
        if instruction.trim().is_empty()
            || sessions.is_empty()
            || self.sending.get_untracked()
            || self.stopping.get_untracked()
            || !self.current_at_click()
        {
            return false;
        }
        self.sending.set(true);
        self.notice.set(None);
        let token = self.token.get_untracked();
        let epoch = self.epoch.get_value();
        let seq = self.send_seq.get_value();
        spawn_local(async move {
            let mut body =
                serde_json::json!({"sessions": sessions, "instruction": instruction, "autoConfirm": auto_confirm});
            if let Some(epoch) = epoch {
                body["taskEpoch"] = epoch.into();
            }
            let result = request(&token, "POST", "/api/fleet/tasks", Some(body)).await;
            if self.token.get_untracked() != token || seq != self.send_seq.get_value() {
                return;
            }
            // Restoring a partially executed or ambiguous batch would offer to repeat it.
            // Only restore when the gateway explicitly refused the entire submission.
            match result.as_ref().map(|out| out["results"].as_array()) {
                Ok(Some(results))
                    if results.len() == sessions.len()
                        && results.iter().zip(&sessions).all(|(r, id)| r["session"] == *id && r["ok"].is_boolean()) =>
                {
                    let started = results.iter().filter(|r| r["ok"] == true).count();
                    if started == 0 {
                        rejected(instruction);
                    }
                    let failed: Vec<_> = results
                        .iter()
                        .filter(|r| r["ok"] != true)
                        .map(|r| {
                            UiText::Format(
                                "{}：{}",
                                vec![
                                    self.device_name(r["session"].as_str().unwrap_or("")).into(),
                                    r["error"]
                                        .as_str()
                                        .map(|s| UiText::Raw(s.to_owned()))
                                        .unwrap_or_else(|| "失败".into()),
                                ],
                            )
                        })
                        .collect();
                    let has_failures = !failed.is_empty();
                    let text = if failed.is_empty() {
                        UiText::Format("已下达给 {} 台设备", vec![started.to_string().into()])
                    } else {
                        UiText::Format(
                            "已下达给 {} 台；{} 台未开始 —— {}",
                            vec![
                                started.to_string().into(),
                                failed.len().to_string().into(),
                                UiText::Join("；", failed),
                            ],
                        )
                    };
                    self.notice.set(Some((has_failures, text)));
                }
                Err((400 | 401 | 403 | 404 | 409 | 413 | 422 | 429, error)) => {
                    rejected(instruction);
                    self.notice.set(Some((true, error.clone())));
                }
                _ => {
                    self.uncertain.set(true);
                    self.notice.set(Some((true, UiText::Key("群控结果未知，请先核对设备状态。不会自动重试。"))));
                }
            }
            self.sending.set(false);
            self.refresh().await;
        });
        true
    }

    /// Older gateways can only stop the tasks identified in this snapshot.
    async fn stop_known_tasks(self, token: &str) -> UiText {
        let targets = self.devices.with_untracked(|devices| {
            devices
                .iter()
                .filter(|d| task_running(&d["task"]))
                .filter_map(|d| {
                    let session = d["id"].as_str().filter(|id| !id.is_empty())?;
                    let task = d["task"]["id"].as_str().filter(|id| !id.is_empty())?;
                    Some((session.to_owned(), task.to_owned()))
                })
                .collect::<Vec<_>>()
        });
        let results = futures_util::future::join_all(targets.into_iter().map(|(session, task)| async move {
            let path = format!(
                "/api/sessions/{}/tasks/{}/stop",
                js_sys::encode_uri_component(&session),
                js_sys::encode_uri_component(&task)
            );
            api(token, "POST", &path, Some(value!({})))
                .await
                .is_ok_and(|out| out["id"] == task && out["state"] == "stopped")
        }))
        .await;
        let stopped = results.iter().filter(|ok| **ok).count();
        UiText::Format(
            "旧版网关只能停止已知任务。已确认停止 {} 个，{} 个未确认。请核对未列出或仍在下达的任务。",
            vec![stopped.to_string().into(), (results.len() - stopped).to_string().into()],
        )
    }

    fn stop_all(self) {
        if self.stopping.get_untracked() {
            return;
        }
        self.stopping.set(true);
        let generation = self.send_seq.get_value();
        self.notice.set(None);
        self.stop_warning.set(UiText::Empty);
        let token = self.token.get_untracked();
        let epoch = self.epoch.get_value();
        spawn_local(async move {
            let Some(epoch) = epoch else {
                let warning = self.stop_known_tasks(&token).await;
                if self.token.get_untracked() == token && self.send_seq.get_value() == generation {
                    self.stop_warning.set(warning);
                    self.stopping.set(false);
                    self.refresh().await;
                }
                return;
            };
            let result = api(&token, "POST", "/api/fleet/stop-all", Some(serde_json::json!({}))).await;
            if self.token.get_untracked() != token || self.send_seq.get_value() != generation {
                return;
            }
            // A proxy or an older gateway may return a 2xx page with no cancellation receipt.
            match result.and_then(|out| {
                crate::fleet::stop_receipt(&out, &epoch).ok_or(UiText::Key("未收到有效的停止回执，请核对设备状态。"))
            }) {
                Ok((next_epoch, requested)) => {
                    // A late batch response must not replace the stop notice or
                    // clear the sending flag of a subsequent submission.
                    self.send_seq.update_value(|seq| *seq += 1);
                    self.sending.set(false);
                    self.uncertain.set(false);
                    self.epoch.set_value(Some(next_epoch));
                    self.notice.set(Some((
                        false,
                        UiText::Format(
                            "已请求停止 {} 个任务，已发送的操作无法撤回",
                            vec![requested.to_string().into()],
                        ),
                    )));
                }
                Err(error) => {
                    self.uncertain.set(true);
                    self.stop_warning.set(error);
                }
            }
            self.stopping.set(false);
            self.refresh().await;
        });
    }

    fn task_action(self, session: String, path: String, body: Value) {
        let token = self.token.get_untracked();
        let generation = self.send_seq.get_value();
        spawn_local(async move {
            let route = format!("/api/sessions/{session}/{path}");
            let result = api(&token, "POST", &route, Some(body)).await;
            if self.token.get_untracked() != token || self.send_seq.get_value() != generation {
                return;
            }
            if let Err(e) = result {
                self.notice.set(Some((true, UiText::Format("{}：{}", vec![self.device_name(&session).into(), e]))));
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
    let remembered = if embedded_console() { String::new() } else { read_access_token() };
    let f = Fleet {
        token: RwSignal::new(remembered),
        devices: RwSignal::new(Vec::new()),
        error: RwSignal::new(UiText::Empty),
        selected: RwSignal::new(HashSet::new()),
        frames: RwSignal::new(HashMap::new()),
        downloads: StoredValue::new(HashMap::new()),
        uncertain: RwSignal::new(false),
        notice: RwSignal::new(None),
        stop_warning: RwSignal::new(UiText::Empty),
        sending: RwSignal::new(false),
        stopping: RwSignal::new(false),
        registered: RwSignal::new(0),
        epoch: StoredValue::new(None),
        refresh_seq: StoredValue::new(0),
        send_seq: StoredValue::new(0),
        updated_at: RwSignal::new(0.0),
        clock: RwSignal::new(now()),
    };
    watch_principal(f.token, None);
    Effect::new(move |_| {
        f.token.track();
        f.devices.set(Vec::new());
        f.selected.set(HashSet::new());
        f.downloads.update_value(|pending| {
            for (_, (_, handle)) in pending.drain() {
                handle.abort();
            }
        });
        f.uncertain.set(false);
        f.updated_at.set(0.0);
        f.frames.update(|frames| {
            for (url, _) in frames.values() {
                revoke(url);
            }
            frames.clear();
        });
        f.notice.set(None);
        f.stop_warning.set(UiText::Empty);
        f.error.set(UiText::Empty);
        f.sending.set(false);
        f.stopping.set(false);
        f.registered.set(0);
        f.epoch.set_value(None);
        f.send_seq.update_value(|seq| *seq += 1);
    });
    // Independent browser timers keep the frame-age ticks from repeatedly cancelling
    // the fleet poll's shared wasmtimer callback while JS garbage collection is delayed.
    spawn_local(async move {
        loop {
            f.refresh().await;
            let _ = resolved(timeout(POLL_MS).into()).await;
        }
    });
    spawn_local(async move {
        loop {
            f.clock.set(now());
            let _ = resolved(timeout(250.0).into()).await;
        }
    });
    view! {
        <Show when=move || embedded_console() || !f.token.with(String::is_empty) fallback=move || view! { <FleetLogin f /> }>
            <FleetConsole f />
        </Show>
    }
}

#[component]
fn FleetLogin(f: Fleet) -> impl IntoView {
    let token = RwSignal::new(String::new());
    let checking = RwSignal::new(false);
    let remember = RwSignal::new(false);
    let submit = move || {
        let value = token.get_untracked().trim().to_string();
        if value.is_empty() || checking.get_untracked() {
            return;
        }
        checking.set(true);
        spawn_local(async move {
            match api(&value, "GET", "/api/fleet", None).await {
                Ok(_) => {
                    save_access_token(&value, remember.get_untracked());
                    f.error.set(UiText::Empty);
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
                <h1 id="fleet-login-title">{move || tr("总控台")}</h1>
                <p class="muted">{move || tr("同时查看所有已连接的手机，一句话下达给多台。")}</p>
                <label class="field-label" for="fleet-token">{move || tr("访问令牌")}</label>
                <input id="fleet-token" type="password" placeholder="CONTROL_ACCESS_TOKEN" autocomplete="current-password"
                    spellcheck="false" prop:value=move || token.get() on:input=move |e| token.set(event_target_value(&e)) />
                <label class="check"><input type="checkbox" prop:checked=move || remember.get() on:change=move |e| remember.set(event_target_checked(&e)) />{move || tr("记住令牌")}</label>
                <Show when=move || !f.error.with(UiText::is_empty)>
                    <p class="inline-error" role="alert">{move || f.error.with(UiText::render)}</p>
                </Show>
                <button class="button primary block" type="submit"
                    disabled=move || checking.get() || token.get().trim().is_empty()>
                    {move || if checking.get() { tr("正在验证…") } else { tr("进入") }}
                </button>
                <p class="hint">{move || tr("令牌默认只保存在本页内存中；勾选「记住令牌」后最多保留 30 天。")}</p>
            </form>
        </main>
    }
}

#[component]
fn FleetConsole(f: Fleet) -> impl IntoView {
    let instruction = RwSignal::new(String::new());
    let edits = StoredValue::new(0_u64);
    let auto_confirm = RwSignal::new(false);
    let count = Memo::new(move |_| f.devices.with(Vec::len));
    let eligible_ids = Memo::new(move |_| {
        f.devices
            .with(|list| list.iter().filter(|d| can_start_task(d)).map(crate::fleet::device_key).collect::<Vec<_>>())
    });
    // Share the same recipients between label, keyboard shortcut and actual POST.
    let recipients = Memo::new(move |_| {
        f.devices.with(|devices| f.selected.with(|selected| crate::fleet::selected_sessions(devices, selected)))
    });
    let running = Memo::new(move |_| f.devices.with(|list| list.iter().filter(|d| task_running(&d["task"])).count()));
    let all_selected = move || {
        let ready = eligible_ids.get();
        !ready.is_empty() && f.selected.with(|s| ready.iter().all(|id| s.contains(id)))
    };
    let send = move || {
        let text = instruction.get_untracked();
        let revision = edits.get_value();
        let restore = move |rejected| {
            // A newer draft, even one deliberately edited back to empty, wins.
            if edits.get_value() == revision {
                instruction.set(rejected);
            }
        };
        if f.send(recipients.get_untracked(), text, auto_confirm.get_untracked(), restore) {
            instruction.set(String::new());
        }
    };
    view! {
        <div class="app fleet">
            <header class="topbar">
                <div class="brand">
                    <span class="brand-mark"><Icon name="grid" /></span>
                    <h1>{move || tr("总控台")}</h1>
                    <span class="build-tag">{crate::BUILD}</span>
                </div>
                <span class="status-pill" class:ok=move || f.current() class:error=move || !f.current() role="status">
                    <span class="dot" aria-hidden="true" />
                    <span class="status-text">{move || if f.current() {
                        trf("{} 台在线 · {} 个任务进行中", &[(count.get()).to_string(), (running.get()).to_string()])
                    } else { tr("状态暂不可用").to_owned() }}</span>
                </span>
                <div class="topbar-actions"><preferences::Preferences />
                    <a class="button ghost" href=move || crate::mount::page_url(if embedded_console() { "/connect" } else { "/" })><Icon name="phone" /><span class="hide-narrow">{move || tr("设备工作台")}</span></a>
                    <Show when=move || !embedded_console()>
                    <button class="button ghost" on:click=move |_| {
                        clear_access_token();
                        f.token.set(String::new());
                    }>{move || tr("退出")}</button>
                    </Show>
                </div>
            </header>
            <Show when=move || !f.current()>
                <div class="stale-banner" role="alert"><span>{move || f.error.with(|error| {
                    if error.is_empty() { tr("设备状态已过期，正在重新获取。").to_owned() } else { error.render() }
                })}</span></div>
            </Show>
            <section class="fleet-command" aria-label=move || tr("批量下达任务")>
                <form on:submit=move |e| {
                    e.prevent_default();
                    send();
                }>
                    <label class="sr-only" for="fleet-instruction">{move || tr("任务")}</label>
                    <textarea id="fleet-instruction" rows="2"
                        placeholder=move || tr("一句话描述任务，下达给选中的手机，例如：打开设置，查看系统版本")
                        prop:value=move || instruction.get()
                        on:input=move |e| {
                            edits.update_value(|revision| *revision += 1);
                            instruction.set(event_target_value(&e));
                        }
                        on:keydown=move |e: web_sys::KeyboardEvent| {
                            if e.key() == "Enter" && !e.is_composing() && (e.meta_key() || e.ctrl_key()) {
                                e.prevent_default();
                                send();
                            }
                        }
                    />
                    <div class="fleet-command-row">
                        <label class="check">
                            <input type="checkbox" disabled=move || !f.current() prop:checked=all_selected on:change=move |e| {
                                let on = event_target_checked(&e);
                                f.selected.update(|s| {
                                    if on { s.extend(eligible_ids.get_untracked()); } else { s.clear(); }
                                });
                            } />
                            {move || trf("全选可用设备（已选 {}）", &[(f.selected.with(HashSet::len)).to_string()])}
                            {move || { let unavailable = f.selected.with(HashSet::len).saturating_sub(recipients.with(Vec::len));
                                (unavailable > 0).then(|| trf(" · {} 台暂不可用", &[unavailable.to_string()])) }}
                        </label>
                        <label class="check" title=move || tr("敏感操作（付款、删除、发送）不再逐个等待确认")>
                            <input type="checkbox" prop:checked=move || auto_confirm.get()
                                on:change=move |e| auto_confirm.set(event_target_checked(&e)) />
                            {move || tr("自动确认敏感操作")}
                        </label>
                        <span class="spacer" />
                        <button type="button" class="button danger small" disabled=move || f.stopping.get() || (running.get() == 0 && f.registered.get() == 0 && !f.sending.get() && !f.uncertain.get())
                            on:click=move |_| f.stop_all()>
                            <Icon name="stop" />{move || if f.stopping.get() { tr("正在停止…") } else { tr("全部停止") }}
                        </button>
                        <button type="submit" class="button primary"
                            disabled=move || f.sending.get() || f.stopping.get() || !f.current() || instruction.get().trim().is_empty()
                                || recipients.with(Vec::is_empty)>
                            <Icon name="send" />
                            {move || if f.sending.get() { tr("正在下达…").to_string() }
                                else { trf("下达给 {} 台", &[recipients.with(Vec::len).to_string()]) }}
                        </button>
                    </div>
                </form>
                <Show when=move || !f.stop_warning.with(UiText::is_empty)>
                    <p class="inline-error" role="alert">{move || f.stop_warning.with(UiText::render)}</p>
                </Show>
                {move || f.notice.get().map(|(error, text)| view! {
                    <p class=if error { "inline-error" } else { "fleet-ok" } role=if error { "alert" } else { "status" }>{move || text.render()}</p>
                })}
            </section>
            <main class="fleet-body" id="workspace">
                <section class="fleet-wall" aria-label=move || tr("设备")>
                    <Show when=move || { count.get() == 0 }>
                        <div class="fleet-empty">
                            <Icon name="phone" />
                            <p>{move || tr("还没有手机连接。在设备工作台用 USB 连上手机后，它会出现在这里。")}</p>
                        </div>
                    </Show>
                    <For each=move || f.devices.get() key=crate::fleet::device_key let:device>
                        <DeviceCard f key=crate::fleet::device_key(&device) />
                    </For>
                </section>
                <ActivityFeed f />
            </main>
        </div>
    }
}

#[component]
fn DeviceCard(f: Fleet, key: String) -> impl IntoView {
    let key = StoredValue::new(key);
    let device = Memo::new(move |_| {
        f.devices.with(|ds| {
            ds.iter().find(|d| crate::fleet::device_key(d) == key.get_value()).cloned().unwrap_or(Value::Null)
        })
    });
    let id = move || device.with(|d| string(d, "id"));
    let ready = move || f.current() && device.with(crate::fleet::available);
    let task = Memo::new(move |_| device.with(|d| d["task"].clone()));
    let steps = Memo::new(move |_| {
        device.with(|d| {
            keyed_rows(
                "fleet:step",
                &[
                    d["platform"].as_str().unwrap_or_default(),
                    d["deviceId"].as_str().unwrap_or_default(),
                    d["task"]["id"].as_str().unwrap_or_default(),
                ],
                d["task"]["steps"].as_array().cloned().unwrap_or_default(),
            )
        })
    });
    let events = Memo::new(move |_| {
        device.with(|d| {
            keyed_rows(
                "fleet:log",
                &[
                    d["platform"].as_str().unwrap_or_default(),
                    d["deviceId"].as_str().unwrap_or_default(),
                    d["id"].as_str().unwrap_or_default(),
                ],
                d["mcpActivity"]["events"].as_array().cloned().unwrap_or_default(),
            )
        })
    });
    let selected = move || f.selected.with(|s| s.contains(&key.get_value()));
    let confirm = move |approved| {
        if !f.current_at_click() || !ready() {
            return;
        }
        let t = task.get_untracked();
        if t["confirmation"].is_object() {
            f.task_action(
                id(),
                format!("tasks/{}/confirm", string(&t, "id")),
                value!({"actionId":t["confirmation"]["actionId"],"approved":approved}),
            );
        }
    };
    view! {
        <article class="fleet-card" data-device-key=move || key.get_value() data-session-id=id class:selected=selected class:offline=move || !ready()>
            <div class="fleet-frame">
                <Show when=move || !ready() || device.with(|d| {
                    d["frameFresh"] == false || d["frameAgeMs"].as_f64().is_none_or(|age| age+f.clock.get()-f.updated_at.get()>5000.0)
                        || d["frameETag"].is_null()
                        || !f.frames.with(|frames| frames.get(&key.get_value()).is_some_and(|(_, frame)| frame.matches(d)))
                })>
                    <span class="frame-stale" role="status">{move || tr("过期 · 缓存画面")}</span>
                </Show>
                <img alt=move || tr("手机画面") hidden=move || !f.frames.with(|m| m.contains_key(&key.get_value())) src=move || f.frames.with(|m| m.get(&key.get_value()).map(|(url,_)|url.clone())) />
                <Show when=move || !f.frames.with(|m| m.contains_key(&key.get_value()))><div class="fleet-noframe"><Icon name="image" /><span>{move || tr("暂无画面")}</span></div></Show>
                <Show when=move || device.with(|d| d["mcpActivity"]["takeover"].is_object())><span class="fleet-flag warn" role="status" aria-live="polite">{move || tr("请求人工接管")}</span></Show>
            </div>
            <div class="fleet-info">
                <label class="check fleet-name"><input type="checkbox" disabled=move || !ready() || (!selected() && !device.with(can_start_task)) prop:checked=selected on:change=move |e| {
                    f.selected.update(|s| { if event_target_checked(&e) {s.insert(key.get_value());} else {s.remove(&key.get_value());} });
                } /><strong>{move || f.device_name(&id())}</strong></label><Show when=move || device.with(|d| d["localAttached"] == true)>
                    <a class="button ghost small" href=move || crate::mount::page_url(&format!("/session/{}", id()))>{move || tr("打开设备")}</a>
                </Show>
                <p class="muted fleet-meta">{move || device.with(|d| format!("{} · {}", platform_label(d["platform"].as_str().unwrap_or("")),if d["stale"]==true{tr("状态暂不可用")}else if ready(){tr("就绪")}else{tr("未就绪")}))}</p>
                <div class="fleet-task" hidden=move || !task.with(Value::is_object)>
                    <p class="fleet-instruction"><span class=move || task.with(|t| format!("fleet-state {}", if task_running(t) { "busy" } else if t["state"]=="failed" { "error" } else { "done" }))>{move || task.with(|t| task_label(t["state"].as_str().unwrap_or("")))}</span>{move || task.with(|t| string(t,"instruction"))}</p>
                    <ol class="fleet-steps" data-reading-key=move || format!("{}/steps/{}",key.get_value(),task.with(|t|string(t,"id"))) data-reading-direction="newest">
                        <For each={move || steps.get().into_iter().rev().take(3).map(|s| string(&s,"_key")).collect::<Vec<_>>()} key=|id| id.clone() children=move |step_id| {
                            let row_id=step_id.clone();
                            let step=Memo::new(move |_| steps.with(|ss|ss.iter().find(|s|s["_key"]==row_id).cloned().unwrap_or(Value::Null)));
                            view! { <li data-item-key=step_id><span class="mono">{move || step.with(|s|format!("#{} {}",s["number"],tool_name(&s["tool"])))}</span>" "<span class="muted">{move || step.with(|s|string(s,"reason"))}</span></li> }
                        } />
                    </ol>
                    <p class="fleet-outcome">{move || task.with(|t|t["message"].as_str().or(t["error"].as_str()).or(t["question"].as_str()).unwrap_or("").to_owned())}</p>
                    <Show when=move || task.with(|t| t["persisted"] == false)>
                        <p class="inline-error" role="alert">{move || tr("任务已结束，但回执尚未保存。请检查网关存储。")}</p>
                    </Show>
                    <div class="fleet-confirm" role="status" aria-live="polite" hidden=move || !task.with(|t|t["confirmation"].is_object())>
                        <p>{move || task.with(|t|trf("确认执行 {}？{}", &[(tool_name(&t["confirmation"]["tool"])).to_string(), (string(&t["confirmation"],"reason")).to_string()]))}</p>
                        <div class="button-row"><button class="button primary small" disabled=move || !ready() on:click=move |_|confirm(true)>{move || tr("允许")}</button><button class="button secondary small" disabled=move || !ready() on:click=move |_|confirm(false)>{move || tr("拒绝")}</button></div>
                    </div>
                    <Show when=move || task.with(task_running)><button class="button danger small" on:click=move |_|f.task_action(id(),format!("tasks/{}/stop",task.with_untracked(|t|string(t,"id"))),value!({}))><Icon name="stop" />{move || tr("停止")}</button></Show>
                </div>
                <details class="fleet-mcp" hidden=move || events.with(Vec::is_empty)>
                    <summary>{move ||trf("外部 MCP 调用 {} 条", &[(events.with(Vec::len)).to_string()])}</summary>
                    <ul data-reading-key=move ||format!("{}/mcp",key.get_value()) data-reading-direction="newest">
                        <For each={move || events.get().into_iter().rev().map(|e|string(&e,"_key")).collect::<Vec<_>>()} key=|id|id.clone() children=move |event_id| {
                            let row_id=event_id.clone(); let event=Memo::new(move |_|events.with(|es|es.iter().find(|e|e["_key"]==row_id).cloned().unwrap_or(Value::Null)));
                            view! { <li data-item-key=event_id class:error=move ||event.with(|e|e["status"]=="error")><span class="mono">{move ||event.with(|e|clock(&string(e,"startedAt")))}</span>" "{move ||event.with(|e|string(e,"tool"))}" "<span class="muted">{move ||event.with(|e|string(e,"summary"))}</span></li> }
                        } />
                    </ul>
                </details>
            </div>
        </article>
    }
}

/// Every phone's task steps and external MCP calls, newest first.
#[component]
fn ActivityFeed(f: Fleet) -> impl IntoView {
    let items = Memo::new(move |_| {
        let mut items = Vec::new();
        f.devices.with(|devices| for d in devices {
            for (kind, entries) in [("step",&d["task"]["steps"]),("log",&d["mcpActivity"]["events"])] {
                let namespace = format!("feed:{kind}");
                let scope = [d["platform"].as_str().unwrap_or_default(), d["deviceId"].as_str().unwrap_or_default(),
                    if kind == "step" { d["task"]["id"].as_str().unwrap_or_default() } else { d["id"].as_str().unwrap_or_default() }];
                for row in keyed_rows(&namespace, &scope, entries.as_array().cloned().unwrap_or_default()) {
                    items.push(value!({"_key":row["_key"],"at":row["startedAt"],"name":d["productName"],"tool":tool_name(&row["tool"]),"detail":row["reason"].as_str().or(row["error"].as_str()).or(row["summary"].as_str()).unwrap_or(""),"error":row["status"]=="error" || matches!(row["state"].as_str(),Some("failed"|"rejected"|"uncertain"))}));
                }
            }
        });
        items.sort_by_key(|a| std::cmp::Reverse(string(a, "at")));
        items.truncate(FEED);
        items
    });
    view! { <aside class="fleet-feed panel" aria-label=move || tr("活动")><h2>{move || tr("活动")}</h2>
        <Show when=move ||items.with(Vec::is_empty)><p class="muted">{move || tr("任务步骤和外部 MCP 调用会显示在这里。")}</p></Show>
        <ul class="fleet-feed-list" role="log" aria-live="polite" data-reading-key="fleet/feed" data-reading-direction="newest">
            <For each={move ||items.get().into_iter().map(|e|string(&e,"_key")).collect::<Vec<_>>()} key=|id|id.clone() children=move |id| {
                let row_id=id.clone(); let item=Memo::new(move |_|items.with(|es|es.iter().find(|e|e["_key"]==row_id).cloned().unwrap_or(Value::Null)));
                view! { <li data-item-key=id class:error=move ||item.with(|e|e["error"]==true)><span class="mono muted">{move ||item.with(|e|clock(&string(e,"at")))}</span><strong>{move ||item.with(|e|string(e,"name"))}</strong><span>{move ||item.with(|e|string(e,"tool"))}</span><span class="muted">{move ||item.with(|e|string(e,"detail"))}</span></li> }
            } />
        </ul>
    </aside> }
}
