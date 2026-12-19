use crate::mount::{absolute_base, api_base, api_url, embedded};
use crate::{
    identity::{android_uid, canonical_uid, harmony_uid},
    js::*,
};
use js_sys::{Array, Promise};
use std::{cell::RefCell, collections::HashSet, rc::Rc};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::future_to_promise;
/// The synchronous result of calling `fetch`: the response promise or a thrown error.
type PendingFetch = Result<JsValue, JsValue>;
#[derive(Default)]
struct Attempt {
    id: u64,
    base: String,
    access_token: String,
    platform: String,
    sdk: JsValue,
    cancelled: bool,
    target: JsValue,
    physical_device: JsValue,
    session: JsValue,
    relay: JsValue,
    log: JsValue,
    detach: JsValue,
    diagnostics: JsValue,
    claim_failures: Vec<String>,
    /// HarmonyOS: the connection log, sent to the gateway (`client-log`) as it happens, so a failed pairing that never
    /// reaches the relay can still be diagnosed there. `(ms since epoch, text)`; `trace_sent` lines are uploaded.
    trace: Vec<(f64, String)>,
    trace_sent: usize,
}

/// Lines kept for one HarmonyOS connection attempt.
const MAX_TRACE: usize = 400;
struct Inner {
    sdk: JsValue,
    android_sdk: JsValue,
    harmony_sdk: JsValue,
    fetch: JsValue,
    uuid: JsValue,
    usb_events: JsValue,
    cleanup_timeout: f64,
    view: JsValue,
    listeners: Vec<JsValue>,
    attempt: Option<Rc<RefCell<Attempt>>>,
    custody: HashSet<u64>,
    next_id: u64,
    refresh_sequence: u64,
    preview_sequence: u64,
}
#[wasm_bindgen]
#[derive(Clone)]
pub struct BrowserClient {
    inner: Rc<RefCell<Inner>>,
}
#[wasm_bindgen]
impl BrowserClient {
    #[wasm_bindgen(constructor)]
    pub fn new(options: JsValue) -> Self {
        let fetch = get(&options, "fetchImpl");
        let uuid = get(&options, "uuid");
        let events = get(&options, "usbEvents");
        Self {
            inner: Rc::new(RefCell::new(Inner {
                sdk: get(&options, "sdk"),
                android_sdk: get(&options, "androidSdk"),
                harmony_sdk: get(&options, "harmonySdk"),
                fetch: if fetch.is_undefined() { get(&global(), "fetch") } else { fetch },
                uuid,
                usb_events: if events.is_undefined() { get(&get(&global(), "navigator"), "usb") } else { events },
                cleanup_timeout: get(&options, "cleanupTimeoutMs").as_f64().unwrap_or(5000.0),
                view: json(
                    serde_json::json!({"phase":"offline","device":null,"session":null,"error":null,"warning":null,"transportStatus":"","cleanupPending":false}),
                ),
                listeners: vec![],
                attempt: None,
                custody: HashSet::new(),
                next_id: 0,
                refresh_sequence: 0,
                preview_sequence: 0,
            })),
        }
    }
    pub fn snapshot(&self) -> JsValue {
        self.inner.borrow().view.clone()
    }
    pub fn subscribe(&self, listener: JsValue) -> JsValue {
        self.inner.borrow_mut().listeners.push(listener.clone());
        let weak = Rc::downgrade(&self.inner);
        callback(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.borrow_mut().listeners.retain(|v| v != &listener);
            }
            JsValue::UNDEFINED
        })
    }
    pub fn update(&self, patch: JsValue) {
        let listeners = {
            let mut inner = self.inner.borrow_mut();
            let view = copy(&inner.view);
            let keys = js_sys::Object::keys(&js_sys::Object::from(patch.clone()));
            for key in keys.iter() {
                if let Some(key) = key.as_string() {
                    set(&view, &key, &get(&patch, &key));
                }
            }
            inner.view = view;
            inner.listeners.clone()
        };
        for listener in listeners {
            let _ = apply(&listener, &JsValue::UNDEFINED, &[]);
        }
    }
    #[wasm_bindgen(getter,js_name=fetchImpl)]
    pub fn fetch_impl(&self) -> JsValue {
        self.inner.borrow().fetch.clone()
    }
    #[wasm_bindgen(setter,js_name=fetchImpl)]
    pub fn set_fetch_impl(&self, value: JsValue) {
        self.inner.borrow_mut().fetch = value;
    }
    pub fn config(&self, api_base: Option<String>) -> Promise {
        let this = self.clone();
        future_to_promise(async move { this.load_config(&api_base.unwrap_or_default()).await })
    }
    /// The embedded viewer authenticates this legacy endpoint with its same-origin cookie.
    pub(crate) async fn viewer_login_role(&self) -> Option<String> {
        let options = obj(&[
            ("method", "GET".into()),
            ("cache", "no-store".into()),
            ("redirect", "error".into()),
            ("credentials", "same-origin".into()),
        ]);
        let response =
            resolved(apply(&self.fetch_impl(), &global(), &["/api/info".into(), options]).ok()?).await.ok()?;
        if !truth(&get(&response, "ok")) {
            return None;
        }
        let info = invoke(&response, "json", &[]).await.ok()?;
        get(&get(&info, "login"), "role").as_string()
    }
    /// The gateway's Apple ID (signs WDA for iOS 26 and earlier) with the access token: `action` is
    /// `status` (GET `/api/apple`), `login` (`{email,password}`), `code` (`{code}`) or `logout`.
    pub fn apple(&self, api_base: Option<String>, token: String, action: String, data: JsValue) -> Promise {
        let this = self.clone();
        future_to_promise(async move {
            let (route, method) = match action.as_str() {
                "status" => ("/api/apple", "GET"),
                "login" => ("/api/apple/login", "POST"),
                "code" => ("/api/apple/code", "POST"),
                "logout" => ("/api/apple/logout", "POST"),
                _ => return Err(error("未知的 Apple ID 操作")),
            };
            let data = match method {
                "GET" => JsValue::UNDEFINED,
                _ if data.is_undefined() || data.is_null() => object(),
                _ => data,
            };
            let base = api_base.unwrap_or_default();
            this.request(base.trim_end_matches('/'), route, &token, method, data, JsValue::UNDEFINED).await
        })
    }
    pub fn connect(&self, options: JsValue) -> Promise {
        let result = (|| -> Result<(Rc<RefCell<Attempt>>, JsValue), JsValue> {
            let platform = get(&options, "platform").as_string().unwrap_or("ios".into());
            if platform != "ios" && platform != "android" && platform != "harmony" {
                return Err(error("不支持的设备系统"));
            }
            {
                let inner = self.inner.borrow();
                if inner.attempt.is_some() {
                    return Err(error("连接仍在处理中，请先断开"));
                }
                if !inner.custody.is_empty() {
                    return Err(error("上次 USB 配对或释放仍在处理中，请等待结束后再连接"));
                }
            }
            let mut base = text(&options, "apiBase").trim().trim_end_matches('/').to_string();
            if !base.is_empty() {
                let url = ctor("URL", &[base.clone().into()]).map_err(|_| error("请输入有效的服务器地址"))?;
                if !["http:", "https:"].contains(&text(&url, "protocol").as_str())
                    || !["username", "password", "search", "hash"].iter().all(|key| text(&url, key).is_empty())
                {
                    return Err(error("服务器地址必须为 HTTP(S) URL，不含账号、查询或片段"));
                }
                base = format!("{}{}", text(&url, "origin"), text(&url, "pathname")).trim_end_matches('/').to_owned();
            }
            base = api_base(&base);
            let access_token = text(&options, "accessToken");
            if access_token.trim().is_empty() && !embedded() {
                return Err(error("请输入服务器访问令牌"));
            }
            let attempt = {
                let mut inner = self.inner.borrow_mut();
                inner.next_id += 1;
                let sdk = match platform.as_str() {
                    "android" => inner.android_sdk.clone(),
                    "harmony" => inner.harmony_sdk.clone(),
                    _ => inner.sdk.clone(),
                };
                Rc::new(RefCell::new(Attempt {
                    id: inner.next_id,
                    base,
                    access_token,
                    platform,
                    sdk,
                    ..Default::default()
                }))
            };
            self.inner.borrow_mut().attempt = Some(attempt.clone());
            let weak = Rc::downgrade(&self.inner);
            let attempt_weak = Rc::downgrade(&attempt);
            let log = callback2(move |value, detail| {
                let _ = call(&get(&global(), "console"), "info", &["[usb]".into(), value.clone(), detail.clone()]);
                if let (Some(inner), Some(attempt)) = (weak.upgrade(), attempt_weak.upgrade()) {
                    let this = BrowserClient { inner };
                    if attempt.borrow().platform == "harmony" {
                        let line = match (value.as_string(), detail.is_undefined()) {
                            (Some(v), true) => v,
                            (Some(v), false) => {
                                format!("{v} {}", detail.as_string().unwrap_or_else(|| message(&detail)))
                            }
                            (None, _) => message(&value),
                        };
                        this.trace(&attempt, line);
                    }
                    if attempt.borrow().cancelled {
                        return JsValue::UNDEFINED;
                    }
                    let value = value.as_string().unwrap_or_default();
                    if value == "USB interface claim failed" {
                        let detail = detail.as_string().unwrap_or_else(|| message(&detail));
                        let mut a = attempt.borrow_mut();
                        if !a.claim_failures.contains(&detail) {
                            a.claim_failures.push(detail);
                        }
                    } else if value == "Claimed usbmux interface" {
                        attempt.borrow_mut().claim_failures.clear();
                    }
                    if let Some(label) = progress_label(&value) {
                        this.update(obj(&[("transportStatus", label.into())]));
                    }
                    if value == "Relay socket closed" {
                        this.connection_lost(
                            attempt,
                            "error",
                            "设备连接已断开。请重新连接；已经发出的操作可能已执行。",
                        );
                    }
                }
                JsValue::UNDEFINED
            });
            attempt.borrow_mut().log = log.clone();
            // The chooser is invoked before scheduling the asynchronous connection future.
            let sdk = attempt.borrow().sdk.clone();
            let chooser =
                call(&sdk, "requestUSBAccess", &[obj(&[("log", log)])]).unwrap_or_else(|e| Promise::reject(&e).into());
            self.update(json(
                serde_json::json!({"phase":"selecting","error":null,"warning":null,"device":null,"session":null,"recoveryTimings":{"reconnect":crate::js::now()}}),
            ));
            Ok((attempt, chooser))
        })();
        match result {
            Ok((attempt, chooser)) => {
                let this = self.clone();
                future_to_promise(async move { this.complete_connection(attempt, chooser).await })
            }
            Err(e) => Promise::reject(&e),
        }
    }
    /// Open a daemon attachment using the host's cookie, without taking ownership
    /// of its relay or learning a session capability. Remote/browser sessions are refused.
    #[wasm_bindgen(js_name=openSession)]
    pub fn open_session(&self, id: String, base: Option<String>) -> Promise {
        let this = self.clone();
        future_to_promise(async move {
            if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
                return Err(error("无效的会话 ID"));
            }
            let base = api_base(&base.unwrap_or_default());
            let session = this
                .request(&base, &format!("/api/sessions/{id}"), "", "GET", JsValue::UNDEFINED, JsValue::UNDEFINED)
                .await?;
            if !truth(&get(&session, "localAttached")) {
                return Err(error("此会话需要专属访问令牌"));
            }
            {
                let mut inner = this.inner.borrow_mut();
                if inner.attempt.is_some() {
                    return Err(error("请先断开当前会话"));
                }
                inner.next_id += 1;
                inner.attempt = Some(Rc::new(RefCell::new(Attempt {
                    id: inner.next_id,
                    base,
                    platform: text(&session, "platform"),
                    session: session.clone(),
                    ..Default::default()
                })));
            }
            this.update(obj(&[
                ("phase", "connected".into()),
                ("session", session.clone()),
                (
                    "device",
                    obj(&[("productName", get(&session, "productName")), ("serialNumber", get(&session, "deviceId"))]),
                ),
            ]));
            Ok(session)
        })
    }
    pub fn disconnect(&self) -> Promise {
        let attempt = self.inner.borrow_mut().attempt.take();
        if let Some(a) = &attempt {
            a.borrow_mut().cancelled = true;
        }
        self.inner.borrow_mut().refresh_sequence += 1;
        self.update(json(serde_json::json!({"phase":"offline","session":null,"device":null,"error":null,"warning":null,"transportStatus":"","recoveryTimings":null})));
        self.publish_custody();
        if let Some(attempt) = attempt { self.cleanup(attempt) } else { Promise::resolve(&JsValue::UNDEFINED) }
    }
    /// A foreground/network wake starts the warm clock; offline waiting is not
    /// charged to the technical recovery budget. This method sends no input.
    #[wasm_bindgen(js_name=beginRecovery)]
    pub fn begin_recovery(&self) {
        if !truth(&get(&get(&self.snapshot(), "session"), "ready")) {
            self.update(obj(&[("recoveryTimings", obj(&[("reconnect", now().into())]))]));
        }
    }
    pub fn refresh(&self) -> Promise {
        let attempt = self.inner.borrow().attempt.clone();
        let sequence = {
            let mut inner = self.inner.borrow_mut();
            inner.refresh_sequence += 1;
            inner.refresh_sequence
        };
        // Keep the existing synchronous request start for standalone/browser sessions.
        let viewer = attempt.as_ref().is_some_and(|a| embedded() && truth(&get(&a.borrow().session, "localAttached")));
        let request = (!viewer).then(|| self.session_promise("", "GET", JsValue::UNDEFINED));
        let this = self.clone();
        future_to_promise(async move {
            if viewer
                && let Some(a) = &attempt
                && let Some(session) = this.follow_viewer_attachment(a, sequence).await?
            {
                return Ok(session);
            }
            if viewer
                && attempt.as_ref().is_none_or(|a| !this.current(a) || sequence != this.inner.borrow().refresh_sequence)
            {
                return Ok(get(&this.snapshot(), "session"));
            }
            let result =
                resolved(request.unwrap_or_else(|| this.session_promise("", "GET", JsValue::UNDEFINED)).into()).await;
            if let Some(a) = attempt {
                let current = this.current(&a) && sequence == this.inner.borrow().refresh_sequence;
                if current {
                    match &result {
                        Ok(value) => {
                            let old_session = get(&this.snapshot(), "session");
                            if truth(&get(&old_session, "ready")) && !truth(&get(value, "ready")) {
                                this.update(obj(&[("recoveryTimings", obj(&[("reconnect", now().into())]))]));
                            }
                            // The relay's connected snapshot proves its hello identity;
                            // the USB chooser descriptor alone does not.
                            let expected = text(&get(&this.snapshot(), "session"), "deviceId");
                            if text(value, "state") == "connected" && text(value, "deviceId") == expected {
                                this.recovery_mark("hello");
                                if truth(&get(value, "ready")) {
                                    this.recovery_mark("capabilities");
                                }
                            }
                            this.update(obj(&[("session", value.clone())]));
                        }
                        Err(e) => {
                            let status = number(e, "status");
                            if status == 401.0
                                || (status == 404.0 && !truth(&get(&a.borrow().session, "localAttached")))
                            {
                                this.connection_lost(
                                    a,
                                    "error",
                                    "设备连接已断开。请重新连接；已经发出的操作可能已执行。",
                                );
                            } else {
                                let session = get(&this.snapshot(), "session");
                                if truth(&session) {
                                    if truth(&get(&session, "ready")) {
                                        this.update(obj(&[("recoveryTimings", obj(&[("reconnect", now().into())]))]));
                                    }
                                    let session = copy(&session);
                                    set(&session, "ready", &false.into());
                                    set(&session, "state", &"unavailable".into());
                                    this.update(obj(&[("session", session)]));
                                }
                            }
                        }
                    }
                }
            }
            result
        })
    }
    /// Capture a preview. With `lean`, ask the gateway to leave out `imageBase64`
    /// (the picture is then loaded from `screen.jpg`); older gateways ignore it.
    pub fn screen(&self, lean: bool) -> Promise {
        // Manual refreshes and background captures can finish in either order,
        // even when their page-clock timestamps are equal.
        let sequence = {
            let mut inner = self.inner.borrow_mut();
            inner.preview_sequence += 1;
            inner.preview_sequence
        };
        let requested_at = now();
        let pending =
            self.session_promise(if lean { "/preview?image=0" } else { "/preview" }, "GET", JsValue::UNDEFINED);
        future_to_promise(async move {
            let image = resolved(pending.into()).await?;
            if image.is_object() {
                set(&image, "localRequestedAt", &requested_at.into());
                set(&image, "localPreviewSequence", &(sequence as f64).into());
            }
            Ok(image)
        })
    }
    /// With a preview ETag, never accept pixels from a different revision. A bare
    /// call is kept for clients fetching a standalone image without metadata.
    #[wasm_bindgen(js_name=screenImage)]
    pub fn screen_image(&self, expected: Option<String>) -> Promise {
        let (_, response) = match self.session_fetch("/screen.jpg", "GET", JsValue::UNDEFINED, expected.as_deref()) {
            Ok(started) => started,
            Err(e) => return Promise::reject(&e),
        };
        future_to_promise(async move {
            let response = resolved(response?).await?;
            let status = get(&response, "status");
            let kind = call(&get(&response, "headers"), "get", &["Content-Type".into()])
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_default();
            if !truth(&get(&response, "ok")) || !kind.to_ascii_lowercase().starts_with("image/") {
                let e = error(format!("屏幕图片不可用（{}）", status.as_f64().unwrap_or(0.0)));
                set(&e, "status", &status);
                set(&e, "unsupported", &(truth(&get(&response, "ok")) || number(&response, "status") == 404.0).into());
                return Err(e);
            }
            if let Some(expected) = expected {
                let received =
                    call(&get(&response, "headers"), "get", &["ETag".into()]).ok().and_then(|v| v.as_string());
                if received.as_deref() != Some(expected.as_str()) {
                    let e = error("屏幕图片版本已变化");
                    set(&e, "status", &412.into());
                    set(&e, "unsupported", &received.is_none().into());
                    return Err(e);
                }
            }
            let blob = invoke(&response, "blob", &[]).await?;
            call(&get(&global(), "URL"), "createObjectURL", &[blob])
        })
    }
    #[wasm_bindgen(js_name=stopPreview)]
    pub fn stop_preview(&self) -> Promise {
        let attempt = self.inner.borrow().attempt.clone();
        let pending = self.session_promise("/preview/stream", "DELETE", JsValue::UNDEFINED);
        let this = self.clone();
        future_to_promise(async move {
            let result = resolved(pending.into()).await?;
            if let Some(attempt) = attempt.filter(|a| this.current(a)) {
                let relay = attempt.borrow().relay.clone();
                set(&relay, "continuousPreviewEnabled", &false.into());
                set(&relay, "previewSuspendedUntil", &0.into());
            }
            Ok(result)
        })
    }
    #[wasm_bindgen(js_name=previewStream)]
    pub fn preview_stream(&self) -> Promise {
        let Some(attempt) = self.inner.borrow().attempt.clone() else {
            return Promise::reject(&error("请先连接手机"));
        };
        let base = attempt.borrow().base.clone();
        let id = text(&attempt.borrow().session, "id");
        let pending = self.session_promise("/preview/stream", "GET", JsValue::UNDEFINED);
        let this = self.clone();
        future_to_promise(async move {
            let descriptor = resolved(pending.into()).await?;
            if !this.current(&attempt) {
                return Err(error("会话已切换"));
            }
            let route = text(&descriptor, "url");
            let url = api_url(&base, &route);
            if !url.starts_with(&api_url(&base, &format!("/api/sessions/{id}/preview/mjpeg/"))) {
                return Err(error("无效的预览地址"));
            }
            set(&attempt.borrow().relay, "continuousPreviewEnabled", &true.into());
            Ok(url.into())
        })
    }
    pub fn command(&self, tool: String, args: JsValue) -> Promise {
        let request_id = {
            let function = self.inner.borrow().uuid.clone();
            if function.is_function() {
                apply(&function, &JsValue::UNDEFINED, &[]).unwrap_or_default()
            } else {
                uuid().into()
            }
        };
        let device_id =
            self.inner.borrow().attempt.as_ref().map(|a| get(&a.borrow().session, "deviceId")).unwrap_or_default();
        self.session_promise(
            "/command",
            "POST",
            obj(&[("requestId", request_id), ("deviceId", device_id), ("tool", tool.into()), ("args", args)]),
        )
    }

    /// Existing host viewer endpoints only; never resolve these through a remote API base.
    pub(crate) fn viewer_panel(&self, route: &str, check: bool) -> Promise {
        if !embedded() || !["apps?system=0", "apps?system=1", "elements?filter=", "alert", "updates"].contains(&route) {
            return Promise::reject(&error("Viewer panel unavailable"));
        }
        let snapshot = self.snapshot();
        let session = get(&snapshot, "session");
        if !truth(&get(&session, "localAttached")) {
            return Promise::reject(&error("Local attachment required"));
        }
        let headers = obj(&[("X-Ictl-Device", get(&session, "deviceId"))]);
        let options = obj(&[
            ("method", if check { "POST" } else { "GET" }.into()),
            ("credentials", "same-origin".into()),
            ("cache", "no-store".into()),
            ("redirect", "error".into()),
            ("headers", headers.clone()),
        ]);
        if check {
            if route != "updates" {
                return Promise::reject(&error("Invalid viewer action"));
            }
            set(&headers, "Content-Type", &"application/json".into());
            set(&options, "body", &"{}".into());
        }
        if let Ok(signal) = call(&get(&global(), "AbortSignal"), "timeout", &[9000.into()]) {
            set(&options, "signal", &signal);
        }
        let url = format!("/api/{route}{}", if check { "/check" } else { "" });
        let pending = apply(&self.fetch_impl(), &global(), &[url.into(), options]);
        future_to_promise(async move {
            let response = resolved(pending?).await?;
            let value = invoke(&response, "json", &[]).await?;
            if !truth(&get(&response, "ok")) {
                return Err(error(format!("{} ({})", text(&value, "message"), number(&response, "status"))));
            }
            Ok(value)
        })
    }
    /// Host agent API: same-origin cookie only, with the attachment's device fence.
    pub(crate) fn viewer_task(&self, route: &str, body: Option<JsValue>) -> Promise {
        let pending = self.viewer_task_fetch(route, body, JsValue::UNDEFINED);
        future_to_promise(async move {
            let response = resolved(pending?).await?;
            let value = invoke(&response, "json", &[]).await?;
            if !truth(&get(&response, "ok")) || get(&value, "ok") == JsValue::FALSE {
                return Err(error(text(&value, "message")));
            }
            Ok(value)
        })
    }
    pub(crate) fn viewer_task_fetch(&self, route: &str, body: Option<JsValue>, signal: JsValue) -> PendingFetch {
        if !crate::local_tasks::route_allowed(route, body.is_some()) {
            return Err(error("Local task API unavailable"));
        }
        self.viewer_fetch(route, body, signal, 9000)
    }
    /// Local device/setup API; the allowlist cannot route arbitrary host actions.
    pub(crate) fn viewer_setup(&self, route: &str, body: Option<JsValue>, signal: JsValue) -> Promise {
        let allowed = if body.is_some() {
            matches!(route, "select" | "sign" | "wda-retry")
        } else {
            matches!(route, "daemon" | "status" | "info" | "devices")
        };
        let pending = if allowed {
            self.viewer_fetch(route, body, signal, if route == "sign" { 16 * 60 * 1000 } else { 65000 })
        } else {
            Err(error("Local setup API unavailable"))
        };
        future_to_promise(async move {
            let response = resolved(pending?).await?;
            let value = invoke(&response, "json", &[]).await?;
            if !truth(&get(&response, "ok")) || get(&value, "ok") == JsValue::FALSE {
                return Err(error(text(&value, "message")));
            }
            Ok(value)
        })
    }
    fn viewer_fetch(&self, route: &str, body: Option<JsValue>, signal: JsValue, timeout_ms: u32) -> PendingFetch {
        let session = get(&self.snapshot(), "session");
        if !embedded() || !truth(&get(&session, "localAttached")) || text(&session, "deviceId").is_empty() {
            return Err(error("Local attachment required"));
        }
        if body.is_some() && get(&session, "canOperate") == JsValue::FALSE {
            return Err(error("只读登录：只能查看本机状态与任务"));
        }
        let headers = obj(&[("X-Ictl-Device", get(&session, "deviceId"))]);
        let options = obj(&[
            ("method", if body.is_some() { "POST" } else { "GET" }.into()),
            ("credentials", "same-origin".into()),
            ("cache", "no-store".into()),
            ("redirect", "error".into()),
            ("headers", headers.clone()),
        ]);
        if let Some(body) = body {
            set(&headers, "Content-Type", &"application/json".into());
            set(&options, "body", &js_sys::JSON::stringify(&body)?.into());
        }
        if !signal.is_undefined() {
            set(&options, "signal", &signal);
        } else if let Ok(timeout) = call(&get(&global(), "AbortSignal"), "timeout", &[timeout_ms.into()]) {
            set(&options, "signal", &timeout);
        }
        apply(&self.fetch_impl(), &global(), &[format!("/api/{route}").into(), options])
    }
    /// The page's own control session for the connected phone (iOS: `IosSession`, which can show the live
    /// screen locally), or `null`
    #[wasm_bindgen(js_name=localSession)]
    pub fn local_session(&self) -> JsValue {
        self.inner
            .borrow()
            .attempt
            .as_ref()
            .map(|a| get(&a.borrow().target, "session"))
            .filter(truth)
            .unwrap_or(JsValue::NULL)
    }
    #[wasm_bindgen(js_name=startTask)]
    pub fn start_task(
        &self,
        instruction: String,
        model: Option<String>,
        attachments: JsValue,
        auto_confirm: Option<bool>,
    ) -> Promise {
        let data = obj(&[("instruction", instruction.into())]);
        if auto_confirm == Some(true) {
            set(&data, "autoConfirm", &JsValue::TRUE);
        }
        if let Some(model) = model.filter(|m| !m.is_empty()) {
            set(&data, "model", &model.into());
        }
        if !attachments.is_null() && !attachments.is_undefined() {
            set(&data, "attachments", &attachments);
        }
        self.session_promise("/tasks", "POST", data)
    }
    #[wasm_bindgen(js_name=sendMessage)]
    pub fn send_message(
        &self,
        instruction: String,
        model: Option<String>,
        attachments: JsValue,
        auto_confirm: Option<bool>,
    ) -> Promise {
        self.send_message_bound(instruction, model, attachments, auto_confirm, false, self.message_context())
    }
    /// Capture the intended task at the user's click, before the UI queue can yield.
    pub(crate) fn message_context(&self) -> JsValue {
        let session = get(&self.snapshot(), "session");
        obj(&[("id", get(&session, "id")), ("target", get(&session, "messageContext"))])
    }
    pub(crate) fn send_message_bound(
        &self,
        instruction: String,
        model: Option<String>,
        attachments: JsValue,
        auto_confirm: Option<bool>,
        frame_guard: bool,
        context: JsValue,
    ) -> Promise {
        let session = get(&self.snapshot(), "session");
        if text(&context, "id") != text(&session, "id") {
            return Promise::reject(&error("设备会话已更换，请重新核对消息"));
        }
        let data = obj(&[("instruction", instruction.into())]);
        let target = get(&context, "target");
        if target.is_object() && !target.is_null() {
            set(&data, "messageContext", &target);
        } else if truth(&get(&session, "messageContext")) {
            // The click preceded the initial task snapshot. Never reinterpret it.
            return Promise::reject(&error("任务或问题已变化，请刷新后核对消息"));
        }
        if let Some(model) = model.filter(|m| !m.is_empty()) {
            set(&data, "model", &model.into());
        }
        if !attachments.is_null() && !attachments.is_undefined() {
            set(&data, "attachments", &attachments);
        }
        if let Some(auto) = auto_confirm {
            set(&data, "autoConfirm", &auto.into());
        }
        if frame_guard {
            set(&data, "frameGuard", &JsValue::TRUE);
        }
        self.session_promise("/messages", "POST", data)
    }
    #[wasm_bindgen(js_name=uploadAttachment)]
    pub fn upload_attachment(&self, name: String, mime_type: String, data_base64: String) -> Promise {
        self.session_promise(
            "/attachments",
            "POST",
            obj(&[("name", name.into()), ("mimeType", mime_type.into()), ("dataBase64", data_base64.into())]),
        )
    }
    #[wasm_bindgen(js_name=deleteAttachment)]
    pub fn delete_attachment(&self, id: String) -> Promise {
        self.session_promise(
            &format!("/attachments/{}", js_sys::encode_uri_component(&id)),
            "DELETE",
            JsValue::UNDEFINED,
        )
    }
    #[wasm_bindgen(js_name=confirmTask)]
    pub fn confirm_task(&self, id: String, action_id: String, approved: bool) -> Promise {
        self.session_promise(
            &format!("/tasks/{}/confirm", js_sys::encode_uri_component(&id)),
            "POST",
            obj(&[("actionId", action_id.into()), ("approved", approved.into())]),
        )
    }
    #[wasm_bindgen(js_name=resumeTakeover)]
    pub fn resume_takeover(&self, takeover_id: String, approved: bool, note: String) -> Promise {
        self.session_promise(
            &format!("/takeover/{}/resume", js_sys::encode_uri_component(&takeover_id)),
            "POST",
            obj(&[("approved", approved.into()), ("note", note.into())]),
        )
    }
    #[wasm_bindgen(js_name=steerTask)]
    pub fn steer_task(&self, id: String, instruction: String) -> Promise {
        self.session_promise(
            &format!("/tasks/{}/instruction", js_sys::encode_uri_component(&id)),
            "POST",
            obj(&[("instruction", instruction.into())]),
        )
    }
    #[wasm_bindgen(js_name=stopTask)]
    pub fn stop_task(&self, id: String) -> Promise {
        let attempt = self.inner.borrow().attempt.clone();
        self.inner.borrow_mut().refresh_sequence += 1;
        let request =
            self.session_promise(&format!("/tasks/{}/stop", js_sys::encode_uri_component(&id)), "POST", object());
        let this = self.clone();
        future_to_promise(async move {
            let value = resolved(request.into()).await?;
            if let Some(a) = attempt {
                let session = get(&this.snapshot(), "session");
                if this.current(&a) && text(&get(&session, "task"), "id") == id && text(&value, "id") == id {
                    this.inner.borrow_mut().refresh_sequence += 1;
                    let next = copy(&session);
                    set(&next, "task", &value);
                    // Publish the terminal task and its next-message target together.
                    // Keep the observed epoch; only the gateway can change it.
                    let target = get(&session, "messageContext");
                    if matches!(text(&value, "state").as_str(), "stopped" | "completed" | "failed")
                        && text(&target, "taskId") == id
                    {
                        let target = copy(&target);
                        set(&target, "intent", &"start".into());
                        let messages = get(&value, "userMessages");
                        if Array::is_array(&messages) {
                            set(&target, "revision", &get(&messages, "length"));
                        }
                        set(&next, "messageContext", &target);
                    }
                    this.update(obj(&[("session", next)]));
                }
            }
            Ok(value)
        })
    }
    /// Streamable-HTTP MCP URL for the active browser session (no secret token).
    #[wasm_bindgen(js_name=mcpEndpoint)]
    pub fn mcp_endpoint(&self) -> Option<String> {
        let attempt = self.inner.borrow().attempt.clone()?;
        let a = attempt.borrow();
        if a.cancelled {
            return None;
        }
        let sid = text(&a.session, "id");
        if sid.is_empty() {
            return None;
        }
        let base = absolute_base(&a.base);
        if base.is_empty() { None } else { Some(api_url(&base, &format!("/api/sessions/{sid}/mcp"))) }
    }
    /// Copyable `claude mcp add` command scoped to the active browser session.
    /// Kept out of the DOM and view snapshots so the session token is not exposed on screen.
    #[wasm_bindgen(js_name=mcpClaudeCommand)]
    pub fn mcp_claude_command(&self) -> Option<String> {
        let url = self.mcp_endpoint()?;
        let attempt = self.inner.borrow().attempt.clone()?;
        let a = attempt.borrow();
        let token = text(&a.session, "token");
        if a.cancelled || token.is_empty() {
            return None;
        }
        let esc = |s: &str| s.replace('\'', "'\\''");
        Some(format!(
            "claude mcp add --transport http phone '{}' --header 'Authorization: Bearer {}'",
            esc(&url),
            esc(&token)
        ))
    }
}
enum SnapshotRoute {
    Guide,
    Text,
    Review,
}

impl BrowserClient {
    /// Snapshot advice never falls back to /messages, even on an older gateway.
    pub(crate) async fn guide(&self, id: &str, input: JsValue, signal: JsValue) -> Result<JsValue, JsValue> {
        self.snapshot_post(id, input, signal, SnapshotRoute::Guide).await
    }
    pub(crate) async fn snapshot_text(&self, id: &str, image: String, signal: JsValue) -> Result<JsValue, JsValue> {
        self.snapshot_post(id, obj(&[("imageBase64", image.into())]), signal, SnapshotRoute::Text).await
    }
    pub(crate) async fn confirmation_preview(
        &self,
        id: &str,
        task: &str,
        action: &str,
        signal: JsValue,
    ) -> Result<JsValue, JsValue> {
        let input = obj(&[("taskId", task.into()), ("actionId", action.into())]);
        self.snapshot_post(id, input, signal, SnapshotRoute::Review).await
    }
    async fn snapshot_post(
        &self,
        id: &str,
        input: JsValue,
        signal: JsValue,
        request: SnapshotRoute,
    ) -> Result<JsValue, JsValue> {
        let (route, credential) = match request {
            SnapshotRoute::Guide => ("guide", "token"),
            SnapshotRoute::Text => ("guide-text", "token"),
            SnapshotRoute::Review => ("confirmation-preview", "approvalToken"),
        };
        let a = self.inner.borrow().attempt.clone().ok_or_else(|| error("请先连接手机"))?;
        let (base, token) = {
            let attempt = a.borrow();
            if attempt.cancelled || text(&attempt.session, "id") != id || truth(&get(&attempt.session, "localAttached"))
            {
                return Err(error("设备已切换"));
            }
            (attempt.base.clone(), text(&attempt.session, credential))
        };
        if token.is_empty() {
            return Err(error("设备已切换"));
        }
        abort_check(&signal)?;
        let result =
            self.request(&base, &format!("/api/sessions/{id}/{route}"), &token, "POST", input, signal.clone()).await?;
        abort_check(&signal)?;
        if !self.current(&a) {
            return Err(error("设备已切换"));
        }
        Ok(result)
    }
    pub(crate) async fn load_config(&self, base: &str) -> Result<JsValue, JsValue> {
        // Allow for the gateway's five-second model catalog probe plus transit.
        bounded_fetch(8_000.0, async |signal| {
            self.request(base.trim_end_matches('/'), "/api/config", "", "GET", JsValue::UNDEFINED, signal).await
        })
        .await
        .ok_or_else(|| error("请求超时，请检查网络连接。"))?
    }
    fn current(&self, a: &Rc<RefCell<Attempt>>) -> bool {
        !a.borrow().cancelled && self.inner.borrow().attempt.as_ref().is_some_and(|b| Rc::ptr_eq(a, b))
    }
    fn publish_custody(&self) {
        let pending = {
            let i = self.inner.borrow();
            !i.custody.is_empty() && i.attempt.is_none()
        };
        self.update(obj(&[
            ("cleanupPending", pending.into()),
            (
                "warning",
                if pending {
                    "上次 USB 配对或释放仍在处理中。请等待；长时间未结束时，可刷新页面后重试。".into()
                } else {
                    JsValue::NULL
                },
            ),
        ]));
    }
    fn hold(&self, id: u64) {
        self.inner.borrow_mut().custody.insert(id);
        self.publish_custody();
    }
    fn release(&self, id: u64) {
        if self.inner.borrow_mut().custody.remove(&id) {
            self.publish_custody();
        }
    }
    fn safe_error(&self, value: &JsValue, attempt: &Rc<RefCell<Attempt>>) -> String {
        let a = attempt.borrow();
        let mut safe_message = message(value);
        if safe_message == "Native signing state has an active owner" {
            safe_message =
                "设备已被另一个会话占用。请回到原工作台点击“断开连接”，或关闭重复页面，等待释放后重连。".into();
        }
        for secret in [&a.access_token, &text(&a.session, "token"), &text(&a.session, "approvalToken")] {
            if !secret.is_empty() {
                safe_message = safe_message.replace(secret, "[已隐藏]");
            }
        }
        safe_message.chars().take(1600).collect()
    }
    /// Record one line of the HarmonyOS connection log and upload what the gateway hasn't got yet (once the session
    /// exists). Best effort: a failed upload is retried with the next line.
    fn trace(&self, a: &Rc<RefCell<Attempt>>, line: String) {
        {
            let mut a = a.borrow_mut();
            if a.trace.len() >= MAX_TRACE {
                return;
            }
            a.trace.push((now_epoch_ms(), line));
        }
        let this = self.clone();
        let a = a.clone();
        wasm_bindgen_futures::spawn_local(async move { this.flush_trace(&a).await });
    }

    async fn flush_trace(&self, a: &Rc<RefCell<Attempt>>) {
        let (base, route, token, lines, upto) = {
            let a = a.borrow();
            let id = text(&a.session, "id");
            let token = text(&a.session, "token");
            if id.is_empty() || token.is_empty() || a.trace_sent >= a.trace.len() {
                return;
            }
            let lines: Vec<_> =
                a.trace[a.trace_sent..].iter().map(|(at, text)| serde_json::json!({"at": at, "text": text})).collect();
            (a.base.clone(), format!("/api/sessions/{id}/client-log"), token, lines, a.trace.len())
        };
        // claimed before the upload so concurrent flushes don't send the same lines twice
        let from = std::mem::replace(&mut a.borrow_mut().trace_sent, upto);
        let data = json(serde_json::json!({ "lines": lines }));
        if self.request(&base, &route, &token, "POST", data, JsValue::UNDEFINED).await.is_err() {
            let mut a = a.borrow_mut();
            if a.trace_sent == upto {
                a.trace_sent = from;
            }
        }
    }

    /// Only the embedded daemon attachment follows physical selection. Session capabilities stay private.
    async fn follow_viewer_attachment(
        &self,
        old: &Rc<RefCell<Attempt>>,
        sequence: u64,
    ) -> Result<Option<JsValue>, JsValue> {
        let options = obj(&[
            ("credentials", "same-origin".into()),
            ("redirect", "error".into()),
            ("cache", "no-store".into()),
            ("headers", obj(&[("X-Ictl-Device", get(&old.borrow().session, "deviceId"))])),
        ]);
        if let Ok(signal) = call(&get(&global(), "AbortSignal"), "timeout", &[9000.into()]) {
            set(&options, "signal", &signal);
        }
        let response = resolved(apply(&self.fetch_impl(), &global(), &["/console/api/fleet".into(), options])?).await?;
        if !truth(&get(&response, "ok")) {
            return Ok(None);
        }
        let fleet = invoke(&response, "json", &[]).await?;
        if !self.current(old) || sequence != self.inner.borrow().refresh_sequence {
            return Ok(None);
        }
        let devices = get(&fleet, "devices");
        if !Array::is_array(&devices) {
            return Ok(None);
        }
        let next = Array::from(&devices)
            .iter()
            .find(|s| truth(&get(s, "localAttached")) && text(s, "state") != "disconnected");
        let Some(next) = next else { return Ok(None) };
        let id = text(&next, "id");
        if id.is_empty() || id == text(&old.borrow().session, "id") {
            return Ok(None);
        }
        let session = self
            .request(
                "",
                &format!("/api/sessions/{}", js_sys::encode_uri_component(&id)),
                "",
                "GET",
                JsValue::UNDEFINED,
                JsValue::UNDEFINED,
            )
            .await?;
        if !truth(&get(&session, "localAttached"))
            || !self.current(old)
            || sequence != self.inner.borrow().refresh_sequence
        {
            return Ok(None);
        }
        let base = old.borrow().base.clone();
        old.borrow_mut().cancelled = true;
        {
            let mut inner = self.inner.borrow_mut();
            inner.next_id += 1;
            inner.attempt = Some(Rc::new(RefCell::new(Attempt {
                id: inner.next_id,
                base,
                platform: text(&session, "platform"),
                session: session.clone(),
                ..Default::default()
            })));
        }
        self.update(obj(&[
            ("phase", "connected".into()),
            ("session", session.clone()),
            (
                "device",
                obj(&[("productName", get(&session, "productName")), ("serialNumber", get(&session, "deviceId"))]),
            ),
        ]));
        let _ = call(
            &get(&global(), "history"),
            "replaceState",
            &[JsValue::NULL, "".into(), format!("/console/session/{id}").into()],
        );
        Ok(Some(session))
    }
    async fn request(
        &self,
        base: &str,
        route: &str,
        token: &str,
        method: &str,
        data: JsValue,
        signal: JsValue,
    ) -> Result<JsValue, JsValue> {
        let headers = object();
        if !token.is_empty() {
            set(&headers, "Authorization", &format!("Bearer {token}").into());
        }
        let options = obj(&[
            ("method", method.into()),
            ("headers", headers.clone()),
            ("cache", "no-store".into()),
            ("redirect", "error".into()),
            ("credentials", "same-origin".into()),
        ]);
        if !data.is_undefined() {
            set(&headers, "Content-Type", &"application/json".into());
            set(&options, "body", &js_sys::JSON::stringify(&data)?.into());
        }
        if truth(&signal) {
            set(&options, "signal", &signal);
        }
        let fetch = self.inner.borrow().fetch.clone();
        let response = resolved(apply(&fetch, &global(), &[api_url(base, route).into(), options])?).await?;
        let ok = truth(&get(&response, "ok"));
        // an error page (a proxy's HTML) isn't JSON: its status still tells what happened
        let value = match invoke(&response, "json", &[]).await {
            Ok(value) => value,
            Err(e) if ok => return Err(e),
            Err(_) => JsValue::NULL,
        };
        if !ok {
            let status = get(&response, "status");
            let m = text(&value, "error");
            let e =
                error(if m.is_empty() { format!("请求失败（{}）", status.as_f64().unwrap_or(0.0)) } else { m });
            set(&e, "status", &status);
            return Err(e);
        }
        Ok(value)
    }
    /// Start an authenticated request for a route of the current session.
    fn session_fetch(
        &self,
        route: &str,
        method: &str,
        data: JsValue,
        if_match: Option<&str>,
    ) -> Result<(Rc<RefCell<Attempt>>, PendingFetch), JsValue> {
        let Some(a) = self.inner.borrow().attempt.clone() else {
            return Err(error("请先连接手机"));
        };
        let (base, session, cancelled) = {
            let a = a.borrow();
            (a.base.clone(), a.session.clone(), a.cancelled)
        };
        if cancelled || !truth(&session) {
            return Err(error("请先连接手机"));
        }
        let approval = method == "POST" && (route.ends_with("/confirm") || route.ends_with("/resume"));
        // Manual input uses the human credential; it does not grant control outside the active fence.
        let manual = method == "POST" && route == "/command" && !text(&session, "approvalToken").is_empty();
        let token = text(&session, if approval || manual { "approvalToken" } else { "token" });
        let headers = object();
        if let Some(tag) = if_match {
            set(&headers, "If-Match", &tag.into());
        }
        if !truth(&get(&session, "localAttached")) && !token.is_empty() {
            set(&headers, "Authorization", &format!("Bearer {token}").into());
        }
        let options = obj(&[
            ("method", method.into()),
            ("headers", headers.clone()),
            ("cache", "no-store".into()),
            ("redirect", "error".into()),
        ]);
        if !data.is_undefined() {
            set(&headers, "Content-Type", &"application/json".into());
            set(&options, "body", &js_sys::JSON::stringify(&data).unwrap().into());
        }
        let url = api_url(&base, &format!("/api/sessions/{}{route}", text(&session, "id")));
        let fetch = self.inner.borrow().fetch.clone();
        Ok((a, apply(&fetch, &global(), &[url.into(), options])))
    }
    fn session_promise(&self, route: &str, method: &str, data: JsValue) -> Promise {
        let (a, response) = match self.session_fetch(route, method, data, None) {
            Ok(started) => started,
            Err(e) => return Promise::reject(&e),
        };
        let this = self.clone();
        future_to_promise(async move {
            let result = async {
                let response = resolved(response?).await?;
                let ok = truth(&get(&response, "ok"));
                let value = match invoke(&response, "json", &[]).await {
                    Ok(value) => value,
                    Err(e) if ok => return Err(e),
                    Err(_) => JsValue::NULL,
                };
                if !ok {
                    let e = error(if text(&value, "error").is_empty() {
                        format!("请求失败（{}）", number(&response, "status"))
                    } else {
                        text(&value, "error")
                    });
                    set(&e, "status", &get(&response, "status"));
                    let execution_error = get(&value, "executionError");
                    for key in ["delivery", "sideEffectDelivery"] {
                        let delivery = text(&execution_error, key);
                        if matches!(delivery.as_str(), "not_sent" | "sent" | "unknown") {
                            set(&e, key, &delivery.into());
                        }
                    }
                    return Err(e);
                }
                Ok(value)
            }
            .await;
            result.map_err(|e| {
                let safe = error(this.safe_error(&e, &a));
                set(&safe, "status", &get(&e, "status"));
                set(&safe, "delivery", &get(&e, "delivery"));
                set(&safe, "sideEffectDelivery", &get(&e, "sideEffectDelivery"));
                safe
            })
        })
    }
    fn watch_usb(&self, a: &Rc<RefCell<Attempt>>, uid: String) {
        let events = self.inner.borrow().usb_events.clone();
        if !get(&events, "addEventListener").is_function() || !get(&events, "removeEventListener").is_function() {
            return;
        }
        let device = get(&a.borrow().target, "device");
        let weak = Rc::downgrade(&self.inner);
        let attempt = Rc::downgrade(a);
        let handler = callback(move |event| {
            if let (Some(inner), Some(a)) = (weak.upgrade(), attempt.upgrade()) {
                let this = BrowserClient { inner };
                if !this.current(&a) {
                    return JsValue::UNDEFINED;
                }
                let unplugged = get(&event, "device");
                if !truth(&unplugged) {
                    return JsValue::UNDEFINED;
                }
                let serial = text(&unplugged, "serialNumber");
                let canonical = match a.borrow().platform.as_str() {
                    "android" => android_uid(&serial),
                    "harmony" => harmony_uid(&serial),
                    _ => canonical_uid(&serial),
                };
                if unplugged == device || canonical.is_ok_and(|s| s == uid) {
                    this.connection_lost(
                        a,
                        "offline",
                        "手机已断开 USB 连接。请重新连接设备；已经发出的操作可能已执行。",
                    );
                }
            }
            JsValue::UNDEFINED
        });
        let _ = call(&events, "addEventListener", &["disconnect".into(), handler.clone()]);
        a.borrow_mut().detach = callback(move |_| {
            let _ = call(&events, "removeEventListener", &["disconnect".into(), handler.clone()]);
            JsValue::UNDEFINED
        });
    }
    fn recovery_mark(&self, name: &str) {
        let timing = copy(&get(&self.snapshot(), "recoveryTimings"));
        if get(&timing, name).is_undefined() || get(&timing, name).is_null() {
            set(&timing, name, &crate::js::now().into());
            self.update(obj(&[("recoveryTimings", timing)]));
        }
    }
    async fn complete_connection(&self, a: Rc<RefCell<Attempt>>, chooser: JsValue) -> Result<JsValue, JsValue> {
        let result = self.prepare_connection(a.clone(), chooser).await;
        let outcome = if let Err(e) = result {
            if !a.borrow().cancelled {
                let mut m = self.safe_error(&e, &a);
                let failures = a.borrow().claim_failures.clone();
                if !failures.is_empty() {
                    let summary = failures
                        .iter()
                        .map(|reason| self.safe_error(&error(reason), &a).chars().take(240).collect::<String>())
                        .collect::<Vec<_>>()
                        .join("; ");
                    m.push_str(&format!("\nUSB 接口候选失败原因：{summary}"));
                }
                a.borrow_mut().cancelled = true;
                self.update(obj(&[("phase", "error".into()), ("error", m.clone().into()), ("session", JsValue::NULL)]));
                Err(error(m))
            } else {
                Ok(JsValue::UNDEFINED)
            }
        } else {
            Ok(JsValue::UNDEFINED)
        };
        if a.borrow().cancelled {
            let _ = resolved(self.cleanup(a.clone()).into()).await;
            let mut i = self.inner.borrow_mut();
            if i.attempt.as_ref().is_some_and(|b| Rc::ptr_eq(&a, b)) {
                i.attempt = None;
            }
        }
        let id = a.borrow().id;
        self.release(id);
        outcome
    }
    async fn prepare_connection(&self, a: Rc<RefCell<Attempt>>, chooser: JsValue) -> Result<(), JsValue> {
        let target = resolved(chooser).await?;
        a.borrow_mut().target = target.clone();
        if a.borrow().cancelled {
            return Ok(());
        }
        let hello = get(&target, "hello");
        self.recovery_mark("usbHello");
        let serial = text(&hello, "serialNumber");
        let platform = a.borrow().platform.clone();
        let uid = match platform.as_str() {
            "android" => android_uid(&serial),
            "harmony" => harmony_uid(&serial),
            _ => canonical_uid(&serial),
        }
        .map_err(error)?;
        self.watch_usb(&a, uid.clone());
        a.borrow_mut().physical_device = get(&target, "device");
        let device = copy(&hello);
        set(&device, "serialNumber", &uid.clone().into());
        self.update(obj(&[("phase", "pairing".into()), ("device", device)]));
        let sdk = a.borrow().sdk.clone();
        if a.borrow().cancelled {
            return Ok(());
        }
        let device = obj(&[
            ("serialNumber", uid.into()),
            ("vendorId", get(&hello, "vendorId")),
            ("productId", get(&hello, "productId")),
        ]);
        if platform != "ios" {
            set(&device, "platform", &platform.clone().into());
        }
        if truth(&get(&hello, "productName")) {
            set(&device, "productName", &get(&hello, "productName"));
        }
        let data = obj(&[("device", device)]);
        let (base, token) = {
            let a = a.borrow();
            (a.base.clone(), a.access_token.clone())
        };
        let session = self.request(&base, "/api/sessions", &token, "POST", data, JsValue::UNDEFINED).await?;
        a.borrow_mut().session = session.clone();
        a.borrow_mut().access_token.clear();
        if a.borrow().cancelled {
            return Ok(());
        }
        self.update(obj(&[(
            "session",
            obj(&[
                ("platform", platform.into()),
                ("id", get(&session, "id")),
                ("deviceId", get(&session, "deviceId")),
                ("state", "waiting_for_relay".into()),
                ("ready", false.into()),
                ("daemon", JsValue::NULL),
                ("setup", json(serde_json::json!({"state":"idle","transcript":"","exitCode":null}))),
                ("task", JsValue::NULL),
            ]),
        )]));
        let id = a.borrow().id;
        self.hold(id);
        let base = absolute_base(&base);
        let options = obj(&[
            ("registryApiUrl", base.into()),
            ("token", get(&session, "token")),
            ("target", target.clone()),
            ("log", a.borrow().log.clone()),
        ]);
        let result = invoke(&sdk, "pairDevice", &[options]).await;
        if a.borrow().platform == "harmony" {
            let outcome = match &result {
                Ok(_) => "pairDevice ok".to_owned(),
                Err(e) => format!("pairDevice failed: {}", message(e)),
            };
            a.borrow_mut().trace.push((now_epoch_ms(), outcome));
            self.flush_trace(&a).await;
        }
        if !truth(&a.borrow().target) {
            a.borrow_mut().target = target;
        }
        let result = result?;
        // pairing may have learnt a better name (a HarmonyOS phone's USB descriptor only says "localhost")
        let named = text(&get(&a.borrow().target, "hello"), "productName");
        let shown = get(&self.inner.borrow().view, "device");
        if !named.is_empty() && truth(&shown) && text(&shown, "productName") != named {
            let device = copy(&shown);
            set(&device, "productName", &named.into());
            self.update(obj(&[("device", device)]));
        }
        a.borrow_mut().relay = get(&result, "relay");
        if truth(&a.borrow().relay) {
            set(&a.borrow().relay, "continuousPreviewEnabled", &false.into());
        }
        if a.borrow().cancelled {
            return Ok(());
        }
        if get(&sdk, "attachTransportDiagnostics").is_function() {
            let this = self.clone();
            let base = a.borrow().base.clone();
            let route = format!("/api/sessions/{}/diagnostics", text(&session, "id"));
            let token = text(&session, "token");
            let report = callback2(move |metrics, signal| {
                let this = this.clone();
                let base = base.clone();
                let route = route.clone();
                let token = token.clone();
                future_to_promise(async move { this.request(&base, &route, &token, "POST", metrics, signal).await })
                    .into()
            });
            let target = a.borrow().target.clone();
            let diagnostic_target =
                obj(&[("device", a.borrow().physical_device.clone()), ("session", get(&target, "session"))]);
            let diagnostics =
                call(&sdk, "attachTransportDiagnostics", &[diagnostic_target, get(&result, "relay"), report])
                    .unwrap_or_default();
            a.borrow_mut().diagnostics = diagnostics;
        }
        let record = get(&result, "pairRecord");
        if truth(&record) {
            let udid = canonical_uid(&text(&record, "udid")).map_err(error)?;
            invoke(
                &sdk,
                "putPairRecord",
                &[
                    obj(&[("udid", udid.into()), ("pairRecordBase64", get(&record, "pairRecordBase64"))]),
                    obj(&[("productName", get(&hello, "productName"))]),
                ],
            )
            .await?;
        }
        if !a.borrow().cancelled {
            self.update(obj(&[("phase", "connected".into())]));
        }
        Ok(())
    }
    fn connection_lost(&self, a: Rc<RefCell<Attempt>>, phase: &str, message: &str) {
        if !self.current(&a) {
            return;
        }
        a.borrow_mut().cancelled = true;
        {
            let mut inner = self.inner.borrow_mut();
            inner.attempt = None;
            inner.refresh_sequence += 1;
        }
        self.update(obj(&[
            ("phase", phase.into()),
            ("session", JsValue::NULL),
            ("device", JsValue::NULL),
            ("error", message.into()),
        ]));
        self.publish_custody();
        let _ = self.cleanup(a);
    }
    fn cleanup(&self, a: Rc<RefCell<Attempt>>) -> Promise {
        let diagnostics = std::mem::take(&mut a.borrow_mut().diagnostics);
        if diagnostics.is_function() {
            let _ = apply(&diagnostics, &JsValue::UNDEFINED, &[]);
        }
        let (relay, session, target, detach, sdk, base) = {
            let mut a = a.borrow_mut();
            (
                std::mem::take(&mut a.relay),
                std::mem::take(&mut a.session),
                std::mem::take(&mut a.target),
                std::mem::take(&mut a.detach),
                a.sdk.clone(),
                a.base.clone(),
            )
        };
        if detach.is_function() {
            let _ = apply(&detach, &JsValue::UNDEFINED, &[]);
        }
        if truth(&relay) {
            let _ = call(&relay, "close", &[]);
        }
        let abort = ctor("AbortController", &[]).unwrap_or_default();
        let timeout_ms = self.inner.borrow().cleanup_timeout;
        let abort_clone = abort.clone();
        let timer_slot = Rc::new(RefCell::new(JsValue::UNDEFINED));
        let timer_copy = timer_slot.clone();
        let timeout = Promise::new(&mut |resolve, _| {
            let resolve: JsValue = resolve.into();
            let abort_clone = abort_clone.clone();
            let callback = callback(move |_| {
                let _ = call(&abort_clone, "abort", &[]);
                let _ = apply(&resolve, &JsValue::UNDEFINED, &[]);
                JsValue::UNDEFINED
            });
            *timer_copy.borrow_mut() = global_call("setTimeout", &[callback, timeout_ms.into()]).unwrap_or_default();
        });
        let usb = if truth(&target) {
            let owner = {
                let mut i = self.inner.borrow_mut();
                i.next_id += 1;
                i.next_id
            };
            self.hold(owner);
            let request =
                call(&sdk, "closeDeviceRelayTarget", &[target]).unwrap_or_else(|e| Promise::reject(&e).into());
            let this = self.clone();
            future_to_promise(async move {
                let _ = resolved(request).await;
                this.release(owner);
                Ok(JsValue::UNDEFINED)
            })
        } else {
            Promise::resolve(&JsValue::UNDEFINED)
        };
        let deletion = if truth(&session) && !truth(&get(&session, "localAttached")) {
            let this = self.clone();
            let signal = get(&abort, "signal");
            future_to_promise(async move {
                this.request(
                    &base,
                    &format!("/api/sessions/{}", text(&session, "id")),
                    &text(&session, "token"),
                    "DELETE",
                    JsValue::UNDEFINED,
                    signal,
                )
                .await
            })
        } else {
            Promise::resolve(&JsValue::UNDEFINED)
        };
        let settled = Promise::all_settled(&Array::of2(&usb, &deletion));
        let race = Promise::race(&Array::of2(&settled, &timeout));
        future_to_promise(async move {
            let _ = resolved(race.into()).await;
            clear_timer(&timer_slot.borrow());
            Ok(JsValue::UNDEFINED)
        })
    }
}
fn progress_label(value: &str) -> Option<&'static str> {
    Some(match value {
        "Android authorization" => "请在手机上允许 USB 调试（RSA 指纹授权）",
        "Android control startup" => "正在准备 Android 控制通道",
        "Android ready" => "Android 已就绪",
        "Selecting USB device" => "等待 USB 授权",
        "Selected USB device" => "已选择设备",
        "Claiming usbmux interface" => "正在申请 USB 接口访问",
        "USB interface claim failed" => "此接口暂不可用，SDK 正在尝试其他接口",
        "Claimed usbmux interface" => "USB 接口已授权",
        "Created usbmux session" => "USB 数据通道已建立",
        "Connected WebSocket relay" => "已连接服务器",
        "Pairing requested" => "等待设备信任与配对",
        "Pair record received" => "设备配对记录已保存",
        _ => return None,
    })
}

fn now_epoch_ms() -> f64 {
    js_sys::Date::now()
}
