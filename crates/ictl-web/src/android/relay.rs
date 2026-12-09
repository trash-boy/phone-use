use crate::js::*;
use ictl_protocol::relay::{self, Frame};
use js_sys::{Array, Promise, Uint8Array};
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
struct RelayState {
    socket: JsValue,
    device_id: String,
    execute: JsValue,
    options: JsValue,
    pending: HashMap<u32, JsValue>,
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
            let abort = self.inner.borrow().pending.get(&id).cloned();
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
        let handler = callback(move |_| {
            let this = this.clone();
            let abort = abort.clone();
            let request = request.clone();
            let lang = lang.clone();
            let trace = trace.clone();
            future_to_promise(async move {
                this.execute_one(id, request, abort, lang, arrived, timeout_ms, trace).await;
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
    async fn execute_one(
        &self,
        id: u32,
        request: JsValue,
        abort: JsValue,
        lang: JsValue,
        arrived: f64,
        timeout_ms: f64,
        trace: JsValue,
    ) {
        let signal = get(&abort, "signal");
        let timed_out = Rc::new(RefCell::new(false));
        let timer_slot = Rc::new(RefCell::new(JsValue::UNDEFINED));
        let stop_slot = Rc::new(RefCell::new(JsValue::UNDEFINED));
        let started = js_sys::Date::now();
        let raw = serde_wasm_bindgen::from_value::<serde_json::Value>(request.clone()).unwrap_or_default();
        let redactor = crate::diagnostics::ErrorRedactor::for_request(&raw);
        let mut result = abort_check(&signal).and_then(|_| prepare_request(request, &trace));
        if let Ok(request) = &result {
            let request = request.clone();
            let timer_ref = timer_slot.clone();
            let stop_ref = stop_slot.clone();
            let abort_clone = abort.clone();
            let signal_clone = signal.clone();
            let timeout_flag = timed_out.clone();
            let cancelled = Promise::new(&mut |_, reject| {
                let reject: JsValue = reject.into();
                let timer_ref = timer_ref.clone();
                let stop = callback(move |_| {
                    clear_timer(&timer_ref.borrow());
                    let _ = apply(
                        &reject,
                        &JsValue::UNDEFINED,
                        &[error("Android operation cancelled; sent actions are not retried")],
                    );
                    JsValue::UNDEFINED
                });
                let _ = call(
                    &signal_clone,
                    "addEventListener",
                    &["abort".into(), stop.clone(), json(serde_json::json!({"once":true}))],
                );
                *stop_ref.borrow_mut() = stop;
                let abort = abort_clone.clone();
                let timeout_flag = timeout_flag.clone();
                let timeout_callback = callback(move |_| {
                    *timeout_flag.borrow_mut() = true;
                    let _ = call(&abort, "abort", &[]);
                    JsValue::UNDEFINED
                });
                *timer_slot.borrow_mut() =
                    global_call("setTimeout", &[timeout_callback, timeout_ms.into()]).unwrap_or_default();
            });
            let execute = self.inner.borrow().execute.clone();
            let operation = apply(&execute, &JsValue::UNDEFINED, &[request, signal.clone(), lang])
                .unwrap_or_else(|e| Promise::reject(&e).into());
            result = resolved(Promise::race(&Array::of2(&operation, &cancelled)).into()).await;
            clear_timer(&timer_slot.borrow());
            let _ = call(&signal, "removeEventListener", &["abort".into(), stop_slot.borrow().clone()]);
            if result.is_ok() {
                result = abort_check(&signal).map(|_| result.unwrap());
            }
        }
        self.inner.borrow_mut().pending.remove(&id);
        if self.closed() || (truth(&get(&signal, "aborted")) && !*timed_out.borrow()) {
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
        if text(&result, "kind") == "error" {
            set(&result, "message", &redactor.message(&text(&result, "message")).into());
            let envelope = get(&result, "error");
            if envelope.is_object() {
                set(&envelope, "message", &redactor.message(&text(&envelope, "message")).into());
            }
        }
        if result.is_object()
            && let Ok(context) = serde_wasm_bindgen::from_value::<ictl_protocol::TraceContext>(trace)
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
                        ictl_rt::time::sleep(std::time::Duration::from_millis(10)).await;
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

fn preflight_error(message: &str, trace: ictl_protocol::TraceContext) -> JsValue {
    let mut error = ictl_protocol::ExecutionError::new(
        ictl_protocol::ErrorCode::InvalidArgument,
        ictl_protocol::Delivery::NotSent,
        ictl_protocol::FailureStage::Preflight,
        trace,
    );
    error.message = message.into();
    json(serde_json::to_value(ictl_protocol::Response::execution_error(error)).unwrap())
}
fn prepare_request(request: JsValue, trace: &JsValue) -> Result<JsValue, JsValue> {
    let context = if trace.is_undefined() || trace.is_null() {
        None
    } else {
        let parsed: ictl_protocol::TraceContext = serde_wasm_bindgen::from_value(trace.clone())
            .map_err(|_| preflight_error("Invalid trace context", Default::default()))?;
        if !parsed.is_valid() {
            return Err(preflight_error("Invalid trace context", Default::default()));
        }
        Some(parsed)
    };
    let mut value: serde_json::Value = serde_wasm_bindgen::from_value(request)
        .map_err(|_| preflight_error("Invalid relay request", context.clone().unwrap_or_default()))?;
    if !ictl_mcp::contract::legacy_parser_enabled() {
        let parsed = ictl_mcp::contract::read_payload(
            value.clone(),
            &ictl_mcp::contract::ParseContext::new(
                ictl_protocol::ArgPolicy::Compatible,
                ictl_mcp::contract::TrustPolicy::Remote,
            ),
        )
        .map_err(|error| {
            json(
                serde_json::to_value(ictl_protocol::Response::execution_error(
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
    }
    if let Some(context) = context {
        value["trace"] = serde_json::to_value(context).unwrap();
    }
    Ok(json(value))
}
