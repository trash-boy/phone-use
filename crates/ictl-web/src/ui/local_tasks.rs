//! Host agent task UI, separate from the gateway model loop and its task/approval capabilities.
use super::*;
use crate::local_tasks::{History, active};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[wasm_bindgen(module = "/src/ui/local-events.mjs")]
extern "C" {
    #[wasm_bindgen(js_name = consumeTaskEvents)]
    fn consume_task_events(response: &JsValue, emit: &JsValue) -> Promise;
}

#[derive(Clone, Copy)]
struct Tasks {
    c: Console,
    target: StoredValue<(String, String)>,
    history: RwSignal<History>,
    backends: RwSignal<Vec<Value>>,
    backend: RwSignal<String>,
    prompt: RwSignal<String>,
    scope: RwSignal<Vec<String>>,
    apps: RwSignal<Vec<Value>>,
    app_query: RwSignal<String>,
    pending: RwSignal<bool>,
    error: RwSignal<UiText>,
    daemon: RwSignal<Value>,
    delete: RwSignal<String>,
    clear: RwSignal<bool>,
}
impl Tasks {
    fn current(self, expected: &str) -> bool {
        self.pending.try_get_untracked().is_some()
            && self.target.with_value(|target| {
                expected == target.0
                    && self.c.device.is_current(&target.0)
                    && self.c.device.info.with_untracked(|i| i.device_id == target.1)
                    && untrack(|| self.c.device.viewer_attached())
            })
    }
    fn allowed(self) -> bool {
        self.current(&self.c.device.session_id()) && self.c.device.session.with(|s| s["canOperate"] == true)
    }
    fn busy(self) -> bool {
        self.history.with(|h| h.records.iter().any(active))
    }
    fn save(self, key: &str) {
        if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten())
            && let Ok(raw) = self.history.with(serde_json::to_string)
        {
            let _ = storage.set_item(key, &raw);
        }
    }
    fn guard(self) {
        self.c
            .device
            .local_task_guard
            .set(self.history.with(|h| h.records.iter().any(|t| active(t) && t["state"] != "takeover")));
    }
    async fn request(self, route: &str, body: Option<Value>) -> Result<Value, UiText> {
        resolved(self.c.device.client().viewer_task(route, body.map(json)).into())
            .await
            .map(value_from_js)
            .map_err(UiText::from)
    }
    fn act(self, route: String, body: Value) {
        if !untrack(|| self.allowed()) || self.pending.get_untracked() {
            return;
        }
        self.pending.set(true);
        let expected = self.c.device.session_id();
        spawn_local(async move {
            if !self.current(&expected) {
                return;
            }
            let result = self.request(&route, Some(body)).await;
            if self.current(&expected) {
                self.pending.set(false);
                if let Err(e) = result {
                    self.error.set(e);
                } else {
                    self.error.set(UiText::Empty);
                }
            }
        });
    }
    fn control(self, id: String, action: &'static str, body: Value) {
        self.act(format!("agent/tasks/{id}/{action}"), body);
    }
    fn reconcile(self) {
        if !untrack(|| self.allowed()) || self.pending.get_untracked() {
            return;
        }
        self.pending.set(true);
        let expected = self.c.device.session_id();
        spawn_local(async move {
            if !self.current(&expected) {
                return;
            }
            let result = async {
                let snapshot = self.request("daemon", None).await?;
                if !self.current(&expected) {
                    return Ok(Value::Null);
                }
                self.daemon.set(snapshot.clone());
                if snapshot["control"]["phase"] != "NeedsReconciliation" {
                    return Err("控制状态已变化，请重新核对。".into());
                }
                let generation = snapshot["control"]["generation"]
                    .as_u64()
                    .filter(|g| *g <= 9_007_199_254_740_991)
                    .ok_or(UiText::Key("缺少有效的控制 generation，请刷新状态。"))?;
                self.request("reconcile", Some(value!({"generation":generation}))).await
            }
            .await;
            if self.current(&expected) {
                self.pending.set(false);
                self.error.set(result.err().unwrap_or_default());
            }
        });
    }
    fn send(self) {
        let backend = self.backend.get_untracked();
        if !untrack(|| self.allowed())
            || self.pending.get_untracked()
            || untrack(|| self.busy())
            || self.prompt.with_untracked(|p| p.trim().is_empty())
            || !self.backends.with_untracked(|b| b.iter().any(|b| b["id"] == backend && b["available"] == true))
        {
            return;
        }
        self.pending.set(true);
        let expected = self.c.device.session_id();
        let prompt = self.prompt.get_untracked();
        let body = value!({"prompt":prompt,"agent":backend,"apps":self.scope.get_untracked()});
        spawn_local(async move {
            if !self.current(&expected) {
                return;
            }
            let result = self.request("agent/tasks", Some(body)).await;
            if !self.current(&expected) {
                return;
            }
            // The creation response has only an ID. Keep creation locked until the list admits it.
            match result {
                Ok(_) => {
                    self.prompt.set(String::new());
                    self.error.set(UiText::Empty);
                }
                Err(e) => self.error.set(e),
            }
            if let Ok(list) = self.request("agent/tasks", None).await
                && self.current(&expected)
            {
                let device = self.c.device.info.with_untracked(|i| i.device_id.clone());
                self.history.update(|h| h.merge(&list["tasks"], &device));
                self.guard();
            }
            if self.current(&expected) {
                self.pending.set(false);
            }
        });
    }
}

#[component]
pub(super) fn LocalTasks(c: Console) -> impl IntoView {
    let identity = c.device.info.get_untracked();
    let expected = identity.session_id;
    let device = identity.device_id;
    let storage_key = format!("phone-use.local-tasks:{device}");
    let history = web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(&storage_key).ok().flatten())
        .and_then(|s| serde_json::from_str::<History>(&s).ok())
        .unwrap_or_default();
    let tasks = Tasks {
        c,
        target: StoredValue::new((expected.clone(), device.clone())),
        history: RwSignal::new(history),
        backends: RwSignal::new(vec![]),
        backend: RwSignal::new(String::new()),
        prompt: RwSignal::new(String::new()),
        scope: RwSignal::new(vec![]),
        apps: RwSignal::new(vec![]),
        app_query: RwSignal::new(String::new()),
        pending: RwSignal::new(false),
        error: RwSignal::new(UiText::Empty),
        daemon: RwSignal::new(Value::Null),
        delete: RwSignal::new(String::new()),
        clear: RwSignal::new(false),
    };
    let live = Arc::new(AtomicBool::new(true));
    let cleanup = live.clone();
    let streams = Rc::new(RefCell::new(HashMap::<String, web_sys::AbortController>::new()));
    let close = StoredValue::new_local(streams.clone());
    on_cleanup(move || {
        cleanup.store(false, Ordering::Relaxed);
        for controller in close.get_value().borrow().values() {
            controller.abort();
        }
        c.device.local_task_guard.set(false);
    });
    let saved_key = storage_key.clone();
    Effect::new(move |_| {
        tasks.history.track();
        tasks.save(&saved_key);
    });
    spawn_local(async move {
        let current = || {
            live.load(Ordering::Relaxed)
                && c.device.is_current(&expected)
                && untrack(|| c.device.viewer_attached())
                && c.device.info.with_untracked(|i| i.device_id == device)
        };
        let loaded = Rc::new(RefCell::new(HashSet::<String>::new()));
        while current() {
            if let Ok(backends) = tasks.request("agent/backends", None).await {
                if !current() {
                    break;
                }
                let rows = backends["backends"].as_array().cloned().unwrap_or_default();
                if !rows.iter().any(|b| b["id"] == tasks.backend.get_untracked() && b["available"] == true) {
                    tasks
                        .backend
                        .set(rows.iter().find(|b| b["available"] == true).map(|b| string(b, "id")).unwrap_or_default());
                }
                tasks.backends.set(rows);
            }
            if !current() {
                break;
            }
            match tasks.request("agent/tasks", None).await {
                Ok(list) if current() => {
                    tasks.history.update(|h| h.merge(&list["tasks"], &device));
                    tasks.guard();
                    for task in tasks.history.get_untracked().records {
                        let id = string(&task, "id");
                        if !list["tasks"].as_array().into_iter().flatten().any(|t| t["id"] == id) {
                            continue;
                        }
                        if streams.borrow().contains_key(&id) || (loaded.borrow().contains(&id) && !active(&task)) {
                            continue;
                        }
                        let Ok(controller) = web_sys::AbortController::new() else { continue };
                        let signal = controller.signal();
                        streams.borrow_mut().insert(id.clone(), controller);
                        let pending = c.device.client().viewer_task_fetch(
                            &format!("agent/tasks/{id}/events"),
                            None,
                            signal.clone().into(),
                        );
                        let stream_live = live.clone();
                        let session_id = expected.clone();
                        let stream_id = id.clone();
                        let event_live = live.clone();
                        let event_session = expected.clone();
                        let event_id = id.clone();
                        let emit = callback2(move |event, data| {
                            if event_live.load(Ordering::Relaxed) && tasks.current(&event_session) {
                                tasks.history.update(|h| {
                                    h.event(&event_id, &event.as_string().unwrap_or_default(), value_from_js(data))
                                });
                                tasks.guard();
                            }
                            JsValue::UNDEFINED
                        });
                        let finished = loaded.clone();
                        let running = streams.clone();
                        spawn_local(async move {
                            let result = async {
                                let response = resolved(pending?).await?;
                                if !truth(&get(&response, "ok")) {
                                    return Err(error("任务事件流不可用，正在重试"));
                                }
                                resolved(consume_task_events(&response, &emit).into()).await
                            }
                            .await;
                            if stream_live.load(Ordering::Relaxed) && tasks.current(&session_id) {
                                if result.is_ok() {
                                    finished.borrow_mut().insert(stream_id.clone());
                                } else if !signal.aborted() {
                                    tasks.error.set("任务事件流断开，正在重试。".into());
                                }
                                running.borrow_mut().remove(&stream_id);
                            }
                        });
                    }
                }
                Err(e) if current() => tasks.error.set(e),
                _ => {}
            }
            if !current() {
                break;
            }
            if let Ok(daemon) = tasks.request("daemon", None).await {
                if !current() {
                    break;
                }
                tasks.daemon.set(daemon);
            }
            wasmtimer::tokio::sleep(Duration::from_secs(2)).await;
        }
    });
    let composing = RwSignal::new(false);
    let disabled = move || !tasks.allowed() || tasks.pending.get();
    let load_apps = move |_| {
        if disabled() || tasks.busy() {
            return;
        }
        let session_id = c.device.session_id();
        spawn_local(async move {
            if !tasks.current(&session_id) {
                return;
            }
            match resolved(c.device.client().viewer_panel("apps?system=1", false).into()).await {
                Ok(v) if tasks.current(&session_id) => {
                    tasks.apps.set(value_from_js(v)["apps"].as_array().cloned().unwrap_or_default())
                }
                Err(e) if tasks.current(&session_id) => tasks.error.set(e.into()),
                _ => {}
            }
        });
    };
    view! {
        <section class="chat-panel local-tasks" aria-label=move || tr("本机 Agent 任务")>
            <header class="panel-header"><h2>{move || tr("本机 Agent 任务")}</h2><span class="ai-notice">{move || tr("本机后端 · 守护进程任务")}</span></header>
            <Show when=move || !tasks.allowed()><p class="ai-notice">{move || tr("只读登录：可以查看任务和进度。")}</p></Show>
            <Show when=move || !tasks.error.with(UiText::is_empty)><p role="alert" class="ai-notice">{move || tasks.error.with(UiText::render)}</p></Show>
            <Show when=move || tasks.daemon.with(|v| v["control"]["phase"] == "NeedsReconciliation")>
                <div class="notice"><p>{move || tr("控制状态需要人工核对，请确认设备后恢复控制。")}</p><button class="button secondary" disabled=disabled on:click=move |_| tasks.reconcile()>{move || tr("核对并恢复本机控制")}</button></div>
            </Show>
            <div class="chat-messages" data-scroll-key="local-agent-tasks">
                <For each=move || tasks.history.with(|h| h.records.iter().map(|t| string(t,"id")).collect::<Vec<_>>()) key=|id| id.clone() children=move |id| view!{ <LocalTask tasks id /> } />
                <Show when=move || tasks.history.with(|h| h.records.is_empty())><p class="ai-notice">{move || tr("给本机 Agent 一条指令，或在这里查看从其他程序启动的任务。")}</p></Show>
            </div>
            <div class="composer-bar">
                <button class="button ghost small" disabled=move || disabled() || tasks.busy() || tasks.history.with(|h| h.records.is_empty()) on:click=move |_| tasks.clear.set(true)>{move || tr("清空本机记录")}</button>
                <Show when=move || tasks.clear.get()><button class="button danger small" disabled=move || disabled() || tasks.busy() on:click=move |_| {
                    if disabled() || tasks.busy() { return; }
                    let ids = tasks.history.with_untracked(|h| h.records.iter().map(|t| string(t,"id")).collect::<Vec<_>>());
                    tasks.history.update(|h| { for id in ids { h.hide(&id); } }); tasks.clear.set(false);
                }>{move || tr("确认清空")}</button><button class="button ghost small" on:click=move |_| tasks.clear.set(false)>{move || tr("取消")}</button></Show>
            </div>
            <form class="composer" on:submit=move |e| { e.prevent_default(); tasks.send(); }>
                <label for="local-task-backend">{move || tr("本机后端")}</label>
                <select id="local-task-backend" disabled=move || disabled() || tasks.busy() on:change=move |e| tasks.backend.set(event_target_value(&e))>
                    <For each=move || tasks.backends.get() key=|b| string(b,"id") children=move |b| {
                        let id=string(&b,"id"); let available=b["available"] == true;
                        view!{ <option value=id.clone() selected=move || tasks.backend.get()==id disabled=!available>{move || format!("{}{}",string(&b,"name"),if available {""} else {tr("（未安装）")})}</option> }
                    } />
                </select>
                <details class="operation-card"><summary>{move || tr("允许操作的 App：")}{move || if tasks.scope.with(Vec::is_empty) { tr("所有 App").into() } else { tasks.scope.get().join(tr("、")) }}</summary>
                    <button type="button" class="button secondary small" disabled=move || disabled() || tasks.busy() on:click=load_apps>{move || tr("读取范围 App")}</button>
                    <input id="local-scope-query" aria-label=move || tr("搜索范围 App") placeholder=move || tr("名称或 bundle ID") on:keydown=move |e| { if e.key() == "Enter" { e.prevent_default(); } } prop:value=move || tasks.app_query.get() on:input=move |e| tasks.app_query.set(event_target_value(&e)) />
                    <button type="button" class="button ghost small" disabled=move || disabled() || tasks.busy() on:click=move |_| tasks.scope.set(vec![])>{move || tr("不限 App")}</button>
                    <For each=move || {
                        let mut apps=tasks.apps.get();
                        for id in tasks.scope.get() { if !apps.iter().any(|a| a["bundle_id"]==id) { apps.push(value!({"bundle_id":id,"name":id})); } }
                        let query=tasks.app_query.get().to_lowercase();
                        apps.retain(|a| format!("{} {}",string(a,"name"),string(a,"bundle_id")).to_lowercase().contains(&query)); apps
                    } key=|a| string(a,"bundle_id") children=move |a| {
                        let id=string(&a,"bundle_id"); let checked=id.clone(); let toggle=id.clone();
                        view!{ <label class="checkbox-row"><input type="checkbox" disabled=move || disabled() || tasks.busy() prop:checked=move || tasks.scope.with(|s| s.contains(&checked)) on:change=move |e| {
                            let on=event_target_checked(&e); tasks.scope.update(|s| { s.retain(|id| id!=&toggle); if on { s.push(toggle.clone()); } });
                        } />{format!("{} · {}",string(&a,"name"),id)}</label> }
                    } />
                </details>
                <textarea id="local-task-instruction" aria-label=move || tr("本机任务指令") placeholder=move || tr("想让设备做什么？") prop:value=move || tasks.prompt.get() disabled=move || disabled() || tasks.busy()
                    on:compositionstart=move |_| composing.set(true) on:compositionend=move |_| composing.set(false)
                    on:keydown=move |e| {
                        if e.key() == "Enter" && !e.shift_key() && !e.is_composing() && e.key_code() != 229 && !composing.get_untracked() {
                            e.prevent_default(); tasks.send();
                        }
                    }
                    on:input=move |e| {
                        tasks.prompt.set(event_target_value(&e));
                        if let Some(target) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlTextAreaElement>().ok()) {
                            let _ = target.set_attribute("style", "height:auto");
                            let _ = target.set_attribute("style", &format!("height:{}px", target.scroll_height().min(180)));
                        }
                    } />
                <div class="composer-bar"><span class="ai-notice">{move || tr("App 范围由守护进程执行。记录仅在此浏览器清除。")}</span><button type="submit" class="send-button" aria-label=move || tr("发送本机任务") disabled=move || disabled() || tasks.busy() || tasks.backend.with(String::is_empty) || tasks.prompt.with(|p| p.trim().is_empty())><Icon name="send" /></button></div>
            </form>
        </section>
    }
}

#[component]
fn LocalTask(tasks: Tasks, id: String) -> impl IntoView {
    let lookup = id.clone();
    let task = Memo::new(move |_| {
        tasks.history.with(|h| h.records.iter().find(|t| t["id"] == lookup).cloned().unwrap_or(Value::Null))
    });
    let id = StoredValue::new(id);
    let ctl_id = id;
    let control = move |action: &'static str, label: &'static str| {
        let id = ctl_id;
        view! { <button class="button secondary small" disabled=move || !tasks.allowed() || tasks.pending.get() on:click=move |_| tasks.control(id.get_value(), action, value!({}))>{move || tr(label)}</button> }
    };
    let rerun = move |_| {
        if !untrack(|| tasks.allowed()) || untrack(|| tasks.busy()) || tasks.pending.get_untracked() {
            return;
        }
        task.with_untracked(|t| {
            tasks.prompt.set(string(t, "title"));
            tasks.backend.set(string(t, "owner"));
            tasks.scope.set(
                t["apps"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect(),
            );
        });
        tasks.send();
    };
    let delete_id = id;
    let ask_id = id;
    let match_id = id;
    view! {
        <article class="chat-message assistant" data-local-task=id.get_value()>
            <h3>{move || task.with(|t| string(t,"title"))}</h3>
            <p class="ai-notice">{move || task.with(|t| {
                let owner=string(t,"owner"); let label=tasks.backends.with(|b| b.iter().find(|b| b["id"]==owner).map(|b|string(b,"name")));
                format!("{} · {} · {}",label.unwrap_or_else(||trf("{} · 外部任务", &[owner])),local_state(&string(t,"state")),started_label(t))
            })}</p>
            <p class="ai-notice">{move || task.with(|t| t["apps"].as_array().filter(|a|!a.is_empty()).map(|a|trf("仅限 App：{}", &[(a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(tr("、"))).to_string()])).unwrap_or_default())}</p>
            <Show when=move || task.with(|t| !t["summary"].as_str().unwrap_or_default().is_empty())><p class="local-task-summary">{move || task.with(|t| string(t,"summary"))}</p></Show>
            <details class="operation-card" open=move || task.with(active)><summary>{move || task.with(|t| {
                let count = t["steps"].as_array().map_or(0,Vec::len);
                UiText::count(count as u64, "执行步骤（1）", "执行步骤（{}）").render()
            })}</summary>
                <ol class="step-list"><For each=move || task.with(|t|t["steps"].as_array().cloned().unwrap_or_default()) key=|s|s["id"].to_string() children=move |step| {
                    let step_id=step["id"].clone(); let task_id=id;
                    let detail=Memo::new(move |_| task.with(|t|t["steps"].as_array().into_iter().flatten().find(|s| s["id"]==step_id).cloned().unwrap_or(Value::Null)));
                    let approve_id=task_id;
                    view!{ <li><div><strong>{move || detail.with(|s| {let thought=string(s,"thought"); if thought.is_empty(){ progress::tool_label(&string(s,"tool")) } else { thought }})}</strong><p>{move || detail.with(|s|local_state(&string(s,"status")))}</p>
                        <Show when=move || detail.with(|s| s["status"]=="waiting" && s["confirm"].is_object())><div class="confirmation"><strong>{move || detail.with(|s|string(&s["confirm"],"action"))}</strong><p>{move || detail.with(|s|string(&s["confirm"],"detail"))}</p>
                        <button class="button primary small" disabled=move || !tasks.allowed() || tasks.pending.get() on:click=move |_| tasks.control(approve_id.get_value(),"confirm",value!({"step":detail.get_untracked()["id"],"approve":true}))>{move || tr("批准并执行")}</button>
                        <button class="button secondary small" disabled=move || !tasks.allowed() || tasks.pending.get() on:click=move |_| tasks.control(task_id.get_value(),"confirm",value!({"step":detail.get_untracked()["id"],"approve":false}))>{move || tr("拒绝")}</button></div></Show>
                    </div></li> }
                } /></ol>
            </details>
            <div class="composer-bar">
                <Show when=move || task.with(|t| t["state"]=="running")>{control("pause","暂停")}</Show>
                <Show when=move || task.with(|t| t["state"]=="paused")>{control("resume","继续")}</Show>
                <Show when=move || task.with(|t| active(t) && t["state"]!="takeover")>{control("takeover","接管")}</Show>
                <Show when=move || task.with(|t| t["state"]=="takeover")>{control("handback","交还 AI")}</Show>
                <Show when=move || task.with(active)>{control("stop","停止本机任务")}</Show>
                <Show when=move || !task.with(active)>
                    <Show when=move || task.with(|t| tasks.backends.with(|b|b.iter().any(|b|b["id"]==t["owner"])))><button class="button secondary small" disabled=move || !tasks.allowed() || tasks.pending.get() || tasks.busy() || task.with(|t| !tasks.backends.with(|b| b.iter().any(|b| b["id"] == t["owner"] && b["available"] == true))) on:click=rerun>{move || tr("重新执行")}</button></Show>
                    <button class="button ghost small" disabled=move || !tasks.allowed() on:click=move |_| tasks.delete.set(ask_id.get_value())>{move || tr("删除记录")}</button>
                    <Show when=move || tasks.delete.get()==match_id.get_value()><button class="button danger small" disabled=move || !tasks.allowed() on:click=move |_| { if tasks.allowed() { tasks.history.update(|h|h.hide(&delete_id.get_value())); tasks.delete.set(String::new()); } }>{move || tr("确认删除")}</button><button class="button ghost small" on:click=move |_| tasks.delete.set(String::new())>{move || tr("取消")}</button></Show>
                </Show>
            </div>
        </article>
    }
}

fn local_state(state: &str) -> String {
    match state {
        "running" => tr("执行中"),
        "paused" => tr("已暂停"),
        "waiting" => tr("等待确认"),
        "takeover" => tr("你在接管"),
        "ok" | "completed" => tr("已完成"),
        "error" | "failed" => tr("没有完成"),
        "cancelled" | "stopped" => tr("已停止"),
        "rejected" => tr("已拒绝"),
        "abandoned" | "interrupted" => tr("已中断"),
        other => other,
    }
    .to_owned()
}
fn started_label(task: &Value) -> String {
    let Some(ms) = task["started"].as_f64() else { return String::new() };
    ctor("Date", &[ms.into()])
        .and_then(|date| call(&date, "toLocaleString", &[]))
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default()
}
