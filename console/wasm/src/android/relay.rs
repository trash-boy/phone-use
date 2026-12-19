use crate::js::*;
use js_sys::{Promise, Uint8Array};
use phone_use_protocol::relay::{self, Frame};
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::future_to_promise;
#[wasm_bindgen(js_name=encodeFrame)]
pub fn encode_frame(kind: f64, id: Option<f64>, value: JsValue) -> Result<Uint8Array, JsValue> {
    let id = id.unwrap_or(0.0);
    if kind.fract() != 0.0
        || !(0.0..=255.0).contains(&kind)
        || id.fract() != 0.0
        || !(0.0..=u32::MAX as f64).contains(&id)
    {
        return Err(error("Invalid relay header"));
    }
    let value = if value.is_undefined() { JsValue::NULL } else { value };
    // The device hello says which page build drives the device (the gateway logs it: a tab left open keeps its
    // old device code after a deploy)
    let value = if kind == f64::from(relay::HELLO) && value.is_object() {
        let copy = crate::js::copy(&value);
        crate::js::set(&copy, "build", &crate::BUILD.into());
        copy
    } else {
        value
    };
    let payload = js_sys::JSON::stringify(&value)?.as_string().unwrap_or_default().into_bytes();
    let bytes =
        Frame { kind: kind as u8, request_id: id as u32, payload }.encode().map_err(|e| error(e.to_string()))?;
    Ok(Uint8Array::from(bytes.as_slice()))
}
#[wasm_bindgen(js_name=decodeFrame)]
pub fn decode_frame(data: JsValue) -> Result<JsValue, JsValue> {
    let frame = Frame::decode(&Uint8Array::new(&data).to_vec()).map_err(|e| error(e.to_string()))?;
    let payload = std::str::from_utf8(&frame.payload).map_err(|_| error("Invalid relay UTF-8"))?;
    Ok(obj(&[
        ("type", (frame.kind as u32).into()),
        ("requestId", frame.request_id.into()),
        ("value", js_sys::JSON::parse(payload)?),
    ]))
}
/// Omit only the exact image that was already accepted for frame 20. Slice
/// the canonical string in JS so e.g. a `1.0` coordinate stays `1.0` on the
/// wire. Parsing and re-stringifying all numbers in JS could change the
/// gateway's metadata comparison. Keep the general path for other encoders.
fn completion_text(raw: JsValue, image: JsValue) -> Option<JsValue> {
    let body = parse_json_string(&raw)?;
    if !image.is_string() || get(&body, "imageBase64") != image {
        return None;
    }
    let string = raw.dyn_ref::<js_sys::JsString>()?;
    const KEY: &str = "\"imageBase64\":\"";
    let pos = string.index_of(KEY, 0);
    if pos >= 0 {
        let start = pos as u32 + KEY.len() as u32;
        let end = start.checked_add(image.dyn_ref::<js_sys::JsString>()?.length())?;
        if end < string.length() && string.char_code_at(end) == 34. && JsValue::from(string.slice(start, end)) == image
        {
            let small =
                string.slice(0, start - 1).concat(&"null".into()).concat(&string.slice(end + 1, string.length()));
            if get(&parse_json_string(&small)?, "imageBase64").is_null() {
                return Some(small.into());
            }
        }
    }
    let mut parsed: serde_json::Value = serde_json::from_str(&raw.as_string()?).ok()?;
    if !parsed["imageBase64"].as_str().is_some_and(|s| image == s) {
        return None;
    }
    parsed["imageBase64"] = serde_json::Value::Null;
    Some(parsed.to_string().into())
}

struct RelayState {
    socket: JsValue,
    device_id: String,
    execute: JsValue,
    options: JsValue,
    pending: HashMap<u32, JsValue>,
    watched_read: Option<(u32, JsValue)>,
    /// Service calls (frame 19) waiting for their reply (frame 18): resolve, reject
    services: HashMap<u32, (JsValue, JsValue)>,
    last_service: u32,
    last_id: u32,
    closed: bool,
    chain: Promise,
    /// How long the last result took to leave this page (the socket's buffer drained), for the next result's
    /// `prevUploadMs`: the gateway's log tells this page's network apart from the phone
    last_upload_ms: Option<f64>,
    ready: Promise,
    resolve: JsValue,
    reject: JsValue,
    timer: JsValue,
}
#[wasm_bindgen]
#[derive(Clone)]
pub struct AndroidRelay {
    inner: Rc<RefCell<RelayState>>,
}
#[wasm_bindgen]
impl AndroidRelay {
    #[wasm_bindgen(constructor)]
    pub fn new(socket: JsValue, device_id: String, execute: JsValue, options: JsValue) -> Self {
        let mut resolve_value = JsValue::UNDEFINED;
        let mut reject_value = JsValue::UNDEFINED;
        let ready = Promise::new(&mut |resolve, reject| {
            resolve_value = resolve.into();
            reject_value = reject.into();
        });
        let relay = Self {
            inner: Rc::new(RefCell::new(RelayState {
                socket: socket.clone(),
                device_id,
                execute,
                options,
                pending: HashMap::new(),
                watched_read: None,
                services: HashMap::new(),
                last_service: 0,
                last_id: 0,
                closed: false,
                chain: Promise::resolve(&JsValue::UNDEFINED),
                last_upload_ms: None,
                ready,
                resolve: resolve_value,
                reject: reject_value,
                timer: JsValue::UNDEFINED,
            })),
        };
        let weak = Rc::downgrade(&relay.inner);
        let timer = callback(move |_| {
            if let Some(inner) = weak.upgrade() {
                AndroidRelay { inner }.fail(error("Android relay handshake timed out"));
            }
            JsValue::UNDEFINED
        });
        relay.inner.borrow_mut().timer = global_call("setTimeout", &[timer, 10000.into()]).unwrap_or_default();
        set(&socket, "binaryType", &"arraybuffer".into());
        let weak = Rc::downgrade(&relay.inner);
        let on_message = callback(move |event| {
            if let Some(inner) = weak.upgrade() {
                let relay = AndroidRelay { inner };
                let result = decode_frame(get(&event, "data")).and_then(|frame| relay.receive(frame));
                if let Err(e) = result {
                    relay.fail(e);
                }
            }
            JsValue::UNDEFINED
        });
        let _ = call(&socket, "addEventListener", &["message".into(), on_message]);
        let weak = Rc::downgrade(&relay.inner);
        let on_error = callback(move |_| {
            if let Some(inner) = weak.upgrade() {
                AndroidRelay { inner }.fail(error("Android relay unavailable"));
            }
            JsValue::UNDEFINED
        });
        let _ = call(&socket, "addEventListener", &["error".into(), on_error]);
        let weak = Rc::downgrade(&relay.inner);
        let on_close = callback(move |_| {
            if let Some(inner) = weak.upgrade() {
                let relay = AndroidRelay { inner };
                relay.close();
                let options = relay.inner.borrow().options.clone();
                let _ = apply(&get(&options, "log"), &JsValue::UNDEFINED, &["Relay socket closed".into()]);
                let _ = apply(&get(&options, "onClose"), &JsValue::UNDEFINED, &[]);
            }
            JsValue::UNDEFINED
        });
        let _ = call(&socket, "addEventListener", &["close".into(), on_close]);
        relay
    }
    #[wasm_bindgen(getter)]
    pub fn ready(&self) -> Promise {
        self.inner.borrow().ready.clone()
    }
    #[wasm_bindgen(getter)]
    pub fn chain(&self) -> Promise {
        self.inner.borrow().chain.clone()
    }
    #[wasm_bindgen(getter)]
    pub fn closed(&self) -> bool {
        self.inner.borrow().closed
    }
    pub fn fail(&self, value: JsValue) {
        let reject = self.inner.borrow().reject.clone();
        let _ = apply(&reject, &JsValue::UNDEFINED, &[value]);
        self.close();
    }
    pub fn receive(&self, frame: JsValue) -> Result<(), JsValue> {
        if self.closed() {
            return Ok(());
        }
        let kind = number(&frame, "type") as u32;
        let id = number(&frame, "requestId") as u32;
        let value = get(&frame, "value");
        let device_id = self.inner.borrow().device_id.clone();
        if kind == relay::EVENT as u32
            && id == 0
            && get(&value, "ready").as_bool() == Some(true)
            && text(&value, "deviceId") == device_id
        {
            let (timer, resolve) = {
                let i = self.inner.borrow();
                (i.timer.clone(), i.resolve.clone())
            };
            clear_timer(&timer);
            let _ = apply(&resolve, &JsValue::UNDEFINED, &[]);
            return Ok(());
        }
        if kind == relay::EVENT as u32
            && id == 0
            && text(&value, "deviceId") == device_id
            && let Some(read_id) = get(&value, "pauseFrameGuard").as_f64()
        {
            let i = self.inner.borrow();
            if let Some((read, controller)) = &i.watched_read
                && *read as f64 == read_id
            {
                set(&get(controller, "signal"), "watchPaused", &JsValue::TRUE);
            }
            return Ok(());
        }
        if kind == relay::ERROR as u32 {
            return Err(error("Android relay rejected the connection"));
        }
        if kind == relay::SERVICE_REPLY as u32 {
            let waiting = self.inner.borrow_mut().services.remove(&id);
            if let Some((resolve, reject)) = waiting {
                if get(&value, "ok").as_bool() == Some(true) {
                    let _ = apply(&resolve, &JsValue::UNDEFINED, &[get(&value, "result")]);
                } else {
                    let reason = text(&value, "error");
                    let _ = apply(
                        &reject,
                        &JsValue::UNDEFINED,
                        &[error(if reason.is_empty() { "Service call failed".into() } else { reason })],
                    );
                }
            }
            return Ok(());
        }
        if kind == relay::CANCEL as u32 {
            let abort = {
                let mut i = self.inner.borrow_mut();
                if i.watched_read.as_ref().is_some_and(|(read, _)| *read == id) {
                    i.watched_read.take().map(|(_, abort)| abort)
                } else {
                    i.pending.get(&id).cloned()
                }
            };
            if let Some(abort) = abort {
                let _ = call(&abort, "abort", &[]);
            }
            return Ok(());
        }
        {
            let i = self.inner.borrow();
            if kind != relay::REQUEST as u32
                || id <= i.last_id
                || text(&value, "deviceId") != device_id
                || i.pending.len() >= 64
            {
                return Err(error("Invalid Android command"));
            }
        }
        let abort = ctor("AbortController", &[])?;
        let control = get(&value, "control");
        set(&get(&abort, "signal"), "inputBlocked", &get(&control, "inputBlocked"));
        if get(&control, "warmWindowReader").as_bool() == Some(true)
            && get(&control, "inputBlocked").as_bool() == Some(false)
            && text(&get(&value, "request"), "op") == "launch_app"
        {
            set(&get(&abort, "signal"), "warmWindowReader", &JsValue::TRUE);
        }
        if !get(&control, "frameGuard").is_undefined() {
            let signal = get(&abort, "signal");
            js_sys::Reflect::set(&signal, &"frameGuard".into(), &get(&control, "frameGuard"))?;
            js_sys::Reflect::set(&signal, &"controlGeneration".into(), &get(&control, "frameGeneration"))?;
            if get(&control, "probeForeground").as_bool() == Some(true) {
                set(&signal, "probeForeground", &JsValue::TRUE);
                let label = text(&control, "navigationLabel");
                if !label.is_empty()
                    && label.len() <= 96
                    && truth(&get(&signal, "inputBlocked"))
                    && text(&get(&value, "request"), "op") == "observe"
                {
                    set(&signal, "navigationLabel", &label.into());
                } else if label.is_empty()
                    && get(&control, "calculatorPanel").as_bool() == Some(true)
                    && get(&signal, "inputBlocked").as_bool() == Some(true)
                    && text(&get(&value, "request"), "op") == "observe"
                    && number(&get(&value, "request"), "limit") > 0.
                {
                    set(&signal, "calculatorPanel", &JsValue::TRUE);
                    if get(&control, "calculatorPreview").as_bool() == Some(true) {
                        set(&signal, "calculatorPreview", &JsValue::TRUE);
                    }
                }
            }
            if get(&control, "earlyImage").as_bool() == Some(true) {
                set(&signal, "earlyImage", &JsValue::TRUE);
            }
            if get(&signal, "frameGuard") != get(&control, "frameGuard") {
                return Err(error("Cannot bind device observation"));
            }
        }
        {
            let mut i = self.inner.borrow_mut();
            i.last_id = id;
            i.pending.insert(id, abort.clone());
        }
        let this = self.clone();
        let request = get(&value, "request");
        // Capture opaque input and trace before the Promise queue. Parsing belongs to execute_one:
        // a bad request must answer its own ID, not tear down the relay and strand later work.
        let trace = get(&value, "trace");
        // the language the gateway's caller reads (its texts come from the executor)
        let lang = get(&value, "lang");
        let timeout_ms =
            get(&value, "timeoutMs").as_f64().filter(|ms| ms.is_finite() && *ms >= 0.0).unwrap_or(40_000.0);
        let arrived = js_sys::Date::now();
        // This is a dispatch budget, not a timer that may interrupt an input already in progress.
        let remaining = get(&value, "remainingMs");
        let budget = if remaining.is_undefined() {
            None
        } else {
            let ms = remaining.as_f64().unwrap_or(0.0);
            let expires = get(&value, "expiresAtMs");
            Some(if expires.is_undefined() { ms } else { ms.min(expires.as_f64().unwrap_or(0.0) - arrived) })
        };
        let handler = callback(move |_| {
            let this = this.clone();
            let abort = abort.clone();
            let request = request.clone();
            let lang = lang.clone();
            let trace = trace.clone();
            future_to_promise(async move {
                this.execute_one(id, request, abort, lang, (arrived, timeout_ms, budget), trace).await;
                Ok(JsValue::UNDEFINED)
            })
            .into()
        });
        let previous = self.chain();
        let next = call(&previous, "then", &[handler])?;
        self.inner.borrow_mut().chain = next.unchecked_into();
        Ok(())
    }
    /// A call to one of the gateway's services (frame 19, `{"service": …}`, see docs/v2-browser-stack.md):
    /// resolves to its `result`, rejects with its `error`
    pub fn service(&self, request: JsValue) -> Promise {
        let (id, socket) = {
            let mut i = self.inner.borrow_mut();
            if i.closed {
                return Promise::reject(&error("Relay closed"));
            }
            i.last_service = i.last_service.wrapping_add(1).max(1);
            (i.last_service, i.socket.clone())
        };
        let inner = self.inner.clone();
        Promise::new(&mut |resolve, reject| {
            let sent = encode_frame(relay::SERVICE_CALL.into(), Some(id as f64), request.clone())
                .and_then(|frame| call(&socket, "send", &[frame.into()]));
            match sent {
                Ok(_) => {
                    inner.borrow_mut().services.insert(id, (resolve.into(), reject.into()));
                }
                Err(e) => {
                    let _ = reject.call1(&JsValue::UNDEFINED, &e);
                }
            }
        })
    }
    pub fn close(&self) {
        let (timer, reject, pending, socket, services) = {
            let mut i = self.inner.borrow_mut();
            if i.closed {
                return;
            }
            i.closed = true;
            if let Some((id, abort)) = i.watched_read.take() {
                i.pending.insert(id, abort);
            }
            (
                i.timer.clone(),
                i.reject.clone(),
                std::mem::take(&mut i.pending),
                i.socket.clone(),
                std::mem::take(&mut i.services),
            )
        };
        for (_, reject) in services.values() {
            let _ = apply(reject, &JsValue::UNDEFINED, &[error("Relay closed")]);
        }
        clear_timer(&timer);
        let _ = apply(&reject, &JsValue::UNDEFINED, &[error("Android relay closed")]);
        for abort in pending.values() {
            let _ = call(abort, "abort", &[]);
        }
        let _ = call(&socket, "close", &[]);
    }
}
impl AndroidRelay {
    /// One content-free notification per read, including changes observed
    /// before the screenshot RPC finishes. A lost event cannot authorize input.
    fn watch_scene(&self, id: u32, signal: &JsValue) {
        let weak = Rc::downgrade(&self.inner);
        let mut notified = false;
        let notify = callback(move |_| {
            if notified {
                return JsValue::UNDEFINED;
            }
            notified = true;
            let Some(inner) = weak.upgrade() else { return JsValue::UNDEFINED };
            let (device, socket) = {
                let i = inner.borrow();
                if i.closed
                    || !(i.pending.contains_key(&id) || i.watched_read.as_ref().is_some_and(|(read, _)| *read == id))
                {
                    return JsValue::UNDEFINED;
                }
                (i.device_id.clone(), i.socket.clone())
            };
            let event = json(serde_json::json!({"deviceId":device,"event":{"type":"scene_changed","readId":id}}));
            if let Ok(frame) = encode_frame(relay::EVENT.into(), None, event) {
                let _ = call(&socket, "send", &[frame.into()]);
            }
            JsValue::UNDEFINED
        });
        set(signal, "onSceneChanged", &notify);
    }
    /// Send the same image early, not a second screenshot. Retain its string
    /// only until the final receipt so we can verify and omit that exact field.
    fn stream_image(&self, id: u32, signal: &JsValue) -> Rc<RefCell<Option<JsValue>>> {
        let sent = Rc::new(RefCell::new(None));
        let slot = Rc::downgrade(&sent);
        let inner = Rc::downgrade(&self.inner);
        let guard = get(signal, "frameGuard");
        let publish = callback(move |body| {
            let (Some(slot), Some(inner)) = (slot.upgrade(), inner.upgrade()) else { return JsValue::UNDEFINED };
            if slot.borrow().is_some() {
                return JsValue::UNDEFINED;
            }
            let (device, socket) = {
                let i = inner.borrow();
                if i.closed || !i.pending.contains_key(&id) {
                    return JsValue::UNDEFINED;
                }
                (i.device_id.clone(), i.socket.clone())
            };
            if let Some(image) = parse_json_string(&body)
                && text(&image, "deviceId") == device
                && get(&image, "imageBase64").is_string()
                && let Ok(frame) = encode_frame(
                    relay::OBSERVATION_IMAGE.into(),
                    Some(id as f64),
                    obj(&[("deviceId", device.into()), ("frameGuard", guard.clone()), ("text", body)]),
                )
                && call(&socket, "send", &[frame.into()]).is_ok()
            {
                *slot.borrow_mut() = Some(get(&image, "imageBase64"));
            }
            JsValue::UNDEFINED
        });
        set(signal, "onObservationImage", &publish);
        sent
    }
    fn end_watch(&self) {
        let previous = self.inner.borrow_mut().watched_read.take();
        if let Some((_, controller)) = previous {
            let _ = call(&controller, "abort", &[]);
        }
    }
    async fn execute_one(
        &self,
        id: u32,
        request: JsValue,
        abort: JsValue,
        lang: JsValue,
        timing: (f64, f64, Option<f64>),
        trace: JsValue,
    ) {
        let (arrived, timeout_ms, budget) = timing;
        let signal = get(&abort, "signal");
        let started = js_sys::Date::now();
        let raw = serde_wasm_bindgen::from_value::<serde_json::Value>(request.clone()).unwrap_or_default();
        let redactor = crate::diagnostics::ErrorRedactor::for_request(&raw);
        let guarded = !get(&signal, "frameGuard").is_undefined();
        let capture = guarded && matches!(raw["op"].as_str(), Some("observe" | "screenshot"));
        // A late CANCEL for a completed read must never affect the next gesture.
        if !guarded || capture {
            self.end_watch();
        }
        if capture {
            self.watch_scene(id, &signal);
        }
        let streamed = (capture && raw["op"] == "observe" && truth(&get(&signal, "earlyImage")))
            .then(|| self.stream_image(id, &signal));
        let expired = budget.is_some_and(|ms| !ms.is_finite() || started < arrived || started - arrived >= ms);
        let mut result =
            if expired || abort_check(&signal).is_err() {
                let message = if expired {
                    "Expired before dispatch; input not sent"
                } else {
                    "Cancelled before dispatch; input not sent"
                };
                Err(json(
                    serde_json::to_value(phone_use_protocol::Response::error(message).with_failure(
                        phone_use_protocol::Delivery::NotSent,
                        phone_use_protocol::FailureStage::Preflight,
                    ))
                    .unwrap(),
                ))
            } else {
                prepare_request(request, &trace)
            };
        if let Ok(request) = &result {
            let request = request.clone();
            // A cancel revokes future inputs. It does not detach this executor or prove it stopped.
            let abort_clone = abort.clone();
            let timeout_callback = callback(move |_| {
                let _ = call(&abort_clone, "abort", &[]);
                JsValue::UNDEFINED
            });
            let timer = global_call("setTimeout", &[timeout_callback, timeout_ms.into()]).unwrap_or_default();
            let execute = self.inner.borrow().execute.clone();
            let operation = apply(&execute, &JsValue::UNDEFINED, &[request, signal.clone(), lang])
                .unwrap_or_else(|e| Promise::reject(&e).into());
            // Await the real executor through cleanup; the next ordinary request must not overtake it.
            result = resolved(operation).await;
            clear_timer(&timer);
        }
        self.inner.borrow_mut().pending.remove(&id);
        if self.closed() {
            return;
        }
        let result = result.unwrap_or_else(|e| {
            if text(&e, "kind") == "error" {
                e
            } else {
                obj(&[
                    ("kind", "error".into()),
                    ("message", redactor.message(&e.as_string().unwrap_or_else(|| message(&e))).into()),
                ])
            }
        });
        if let Some(image) = streamed.and_then(|s| s.take())
            && text(&result, "kind") == "text"
            && let Some(body) = completion_text(get(&result, "text"), image)
        {
            set(&result, "text", &body);
        }
        if capture && text(&result, "kind") != "error" && !truth(&get(&signal, "aborted")) {
            if get(&signal, "navigationLabel").is_string()
                && get(&result, "observedApp").is_string()
                && get(&signal, "navigationTarget").is_object()
            {
                set(&result, "observedTarget", &get(&signal, "navigationTarget"));
            }
            if get(&signal, "calculatorPanel").as_bool() == Some(true)
                && get(&result, "observedApp").is_string()
                && get(&signal, "panelEvidence").is_object()
                && get(&signal, "panelContext").is_string()
            {
                let panel = get(&signal, "panelEvidence");
                set(&panel, "context", &get(&signal, "panelContext"));
                set(&result, "observedCalculator", &panel);
            }
            self.inner.borrow_mut().watched_read = Some((id, abort));
        } else if guarded {
            self.end_watch();
            if capture {
                let _ = call(&abort, "abort", &[]);
            }
        }
        // The abort controller can outlive the response while watching video.
        // Do not retain the display value or keypad on that signal.
        if get(&signal, "calculatorPanel").as_bool() == Some(true) {
            set(&signal, "panelEvidence", &JsValue::UNDEFINED);
        }
        if text(&result, "kind") == "error" {
            set(&result, "message", &redactor.message(&text(&result, "message")).into());
            let envelope = get(&result, "error");
            if envelope.is_object() {
                set(&envelope, "message", &redactor.message(&text(&envelope, "message")).into());
            }
        }
        if result.is_object()
            && let Ok(context) = serde_wasm_bindgen::from_value::<phone_use_protocol::TraceContext>(trace)
            && context.is_valid()
        {
            set(&result, "trace", &json(serde_json::to_value(context).unwrap()));
        }
        // how long this page worked on it: the gateway takes it from its round trip to tell the network apart
        if result.is_object() {
            crate::js::set(&result, "browserMs", &(js_sys::Date::now() - started).round().into());
            // waited behind earlier requests on this page before it started
            crate::js::set(&result, "queueMs", &(started - arrived).round().max(0.0).into());
            if let Some(ms) = self.inner.borrow_mut().last_upload_ms.take() {
                crate::js::set(&result, "prevUploadMs", &ms.round().into());
            }
        }
        let (device_id, socket) = {
            let i = self.inner.borrow();
            (i.device_id.clone(), i.socket.clone())
        };
        let frame = encode_frame(
            relay::RESULT.into(),
            Some(id as f64),
            obj(&[("deviceId", device_id.into()), ("result", result)]),
        );
        match frame {
            Ok(frame) => {
                let sent = js_sys::Date::now();
                if let Err(e) = call(&socket, "send", &[frame.into()]) {
                    self.fail(e);
                    return;
                }
                // until the socket's buffer has drained: the result has left this page
                let inner = Rc::downgrade(&self.inner);
                wasm_bindgen_futures::spawn_local(async move {
                    while crate::js::number(&socket, "bufferedAmount") > 0.0 && js_sys::Date::now() - sent < 60_000.0 {
                        phone_use_runtime::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    if let Some(inner) = inner.upgrade() {
                        inner.borrow_mut().last_upload_ms = Some(js_sys::Date::now() - sent);
                    }
                });
            }
            Err(e) => self.fail(e),
        }
    }
}

fn preflight_error(message: &str, trace: phone_use_protocol::TraceContext) -> JsValue {
    let mut error = phone_use_protocol::ExecutionError::new(
        phone_use_protocol::ErrorCode::InvalidArgument,
        phone_use_protocol::Delivery::NotSent,
        phone_use_protocol::FailureStage::Preflight,
        trace,
    );
    error.message = message.into();
    json(serde_json::to_value(phone_use_protocol::Response::execution_error(error)).unwrap())
}
fn prepare_request(request: JsValue, trace: &JsValue) -> Result<JsValue, JsValue> {
    let context = if trace.is_undefined() || trace.is_null() {
        None
    } else {
        let parsed: phone_use_protocol::TraceContext = serde_wasm_bindgen::from_value(trace.clone())
            .map_err(|_| preflight_error("Invalid trace context", Default::default()))?;
        if !parsed.is_valid() {
            return Err(preflight_error("Invalid trace context", Default::default()));
        }
        Some(parsed)
    };
    let mut value: serde_json::Value = serde_wasm_bindgen::from_value(request)
        .map_err(|_| preflight_error("Invalid relay request", context.clone().unwrap_or_default()))?;

    let parsed = phone_use_mcp::contract::read_payload(
        value.clone(),
        &phone_use_mcp::contract::ParseContext::new(
            phone_use_protocol::ArgPolicy::Compatible,
            phone_use_mcp::contract::TrustPolicy::Remote,
        ),
    )
    .map_err(|error| {
        json(
            serde_json::to_value(phone_use_protocol::Response::execution_error(
                error.envelope(context.clone().unwrap_or_default()),
            ))
            .unwrap(),
        )
    })?;
    let watched = value.get("watched").cloned();
    value = serde_json::to_value(parsed).unwrap();
    if let Some(watched) = watched {
        value["watched"] = watched;
    }

    if let Some(context) = context {
        value["trace"] = serde_json::to_value(context).unwrap();
    }
    Ok(json(value))
}
