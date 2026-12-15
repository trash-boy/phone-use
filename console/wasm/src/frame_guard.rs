//! Task-local observations. Only a digest of the frozen bitmap survives the read.
//! The decoder remains the only video producer. Never queue work behind it.
use crate::js::*;
use js_sys::Uint8Array;
use phone_use_android::execution_core::control::{InputScope, with_input_preflight};
use phone_use_protocol::{Delivery, ErrorCode, ExecutionError, FailureStage, Response};
use serde_json::{Value, json as value};
use std::hash::{DefaultHasher, Hasher};
use std::{cell::RefCell, rc::Rc};
use wasm_bindgen::JsValue;

const SIDE: u32 = 96;
const SAMPLE_MS: f64 = 100.;
const MAX_AGE_MS: f64 = 30_000.;

struct Sampler(JsValue);
impl Sampler {
    fn new() -> Option<Self> {
        let canvas = ctor("OffscreenCanvas", &[SIDE.into(), SIDE.into()]).ok()?;
        let settings = json(serde_json::json!({"willReadFrequently":true}));
        Some(Self(call(&canvas, "getContext", &["2d".into(), settings]).ok()?))
    }
    fn digest(&self, source: &JsValue) -> Option<u64> {
        let rect = [0.into(), 0.into(), SIDE.into(), SIDE.into()];
        call(&self.0, "drawImage", &[source.clone(), 0.into(), 0.into(), SIDE.into(), SIDE.into()]).ok()?;
        let data = call(&self.0, "getImageData", &rect);
        call(&self.0, "clearRect", &rect).ok()?;
        let pixels = Uint8Array::new(&get(&data.ok()?, "data"));
        if pixels.length() != SIDE * SIDE * 4 {
            return None;
        }
        let mut hash = DefaultHasher::new();
        hash.write(&pixels.to_vec());
        Some(hash.finish())
    }
}

pub(super) struct Guard {
    signal: JsValue,
    window: u64,
    width: f64,
    height: f64,
    started: f64,
    sampled: f64,
    digest: u64,
    sampler: Sampler,
}
fn window_digest(window: &str) -> u64 {
    let mut h = DefaultHasher::new();
    h.write(window.as_bytes());
    h.finish()
}
impl Guard {
    pub fn arm(signal: JsValue, window: String, bitmap: &JsValue) -> Option<Self> {
        let sampler = Sampler::new()?;
        let started = now();
        let width = number(bitmap, "width");
        let height = number(bitmap, "height");
        if window.is_empty()
            || text(&signal, "frameGuard").is_empty()
            || width <= 0.
            || height <= 0.
            || get(&signal, "controlGeneration").as_f64().is_none()
            || abort_check(&signal).is_err()
        {
            return None;
        }
        Some(Self {
            signal,
            window: window_digest(&window),
            width,
            height,
            started,
            sampled: started - SAMPLE_MS,
            digest: sampler.digest(bitmap)?,
            sampler,
        })
    }
    pub fn matches(&self, signal: &JsValue, window: &str) -> bool {
        self.window == window_digest(window)
            && get(signal, "controlGeneration").as_f64().is_some()
            && get(signal, "controlGeneration") == get(&self.signal, "controlGeneration")
            && get(signal, "frameGuard") == get(&self.signal, "frameGuard")
    }
    pub fn current(&mut self, canvas: &JsValue, force: bool) -> bool {
        let at = now();
        if !(0. ..MAX_AGE_MS).contains(&(at - self.started))
            || abort_check(&self.signal).is_err()
            || number(canvas, "width") != self.width
            || number(canvas, "height") != self.height
        {
            return false;
        }
        if !force && (truth(&get(&self.signal, "watchPaused")) || at - self.sampled < SAMPLE_MS) {
            return true;
        }
        self.sampled = at;
        self.sampler.digest(canvas) == Some(self.digest)
    }
}

/// Unlike Android's scrcpy-backed snapshot, a WDA, HEVC or HDC preview can
/// differ from the task JPEG even on an unchanged screen. Compare like with
/// like. Live pixels can veto a gesture but never replace an executor read.
#[derive(Clone, Default)]
pub(crate) struct ScreenWatch(Rc<RefCell<State>>);

#[derive(Default)]
struct State {
    canvas: Option<JsValue>,
    live: Option<Guard>,
    revision: u64,
    pending: Option<Observation>,
}

struct Observation {
    signal: JsValue,
    started: f64,
    revision: u64,
    context: u64,
    picture: u64,
    read: Value,
}

pub(crate) trait Device {
    async fn context(&mut self) -> Option<String>;
    async fn request(&mut self, request: Value) -> JsValue;
}

fn stale() -> JsValue {
    let mut e =
        ExecutionError::new(ErrorCode::ContextChanged, Delivery::NotSent, FailureStage::Preflight, Default::default());
    e.message = "Screen or foreground changed before input. Observe again.".into();
    json(serde_json::to_value(Response::execution_error(e)).unwrap())
}

fn picture(response: &JsValue) -> Option<u64> {
    let (image, geometry) = match text(response, "kind").as_str() {
        "image" => {
            (text(response, "jpeg_base64"), js_sys::JSON::stringify(&get(response, "geometry")).ok()?.as_string()?)
        }
        "text" => {
            let data: Value = serde_json::from_str(&text(response, "text")).ok()?;
            (
                data["imageBase64"].as_str()?.to_owned(),
                value!([data["deviceId"], data["geometry"], data["coordinateMapping"], data["caption"]]).to_string(),
            )
        }
        _ => return None,
    };
    if image.is_empty() || geometry.is_empty() {
        return None;
    }
    let mut hash = DefaultHasher::new();
    hash.write(image.as_bytes());
    hash.write_u64(image.len() as u64);
    hash.write(geometry.as_bytes());
    Some(hash.finish())
}

impl ScreenWatch {
    /// Invalidate on stop, restart, decoder loss, rotation or session close.
    pub fn reset(&self) {
        let mut state = self.0.borrow_mut();
        state.revision = state.revision.wrapping_add(1);
        state.canvas = None;
        state.live = None;
        state.pending = None;
    }
    pub fn publish(&self, canvas: &JsValue) {
        let mut state = self.0.borrow_mut();
        if state.canvas.as_ref() != Some(canvas) {
            state.revision = state.revision.wrapping_add(1);
            state.canvas = Some(canvas.clone());
            state.live = None;
        }
        if state.live.as_mut().is_some_and(|g| !g.current(canvas, false)) {
            state.live = None;
            state.revision = state.revision.wrapping_add(1);
        }
    }
    fn current(&self, obs: &Observation, signal: &JsValue) -> bool {
        let mut state = self.0.borrow_mut();
        if state.revision != obs.revision
            || !(0.0..MAX_AGE_MS).contains(&(now() - obs.started))
            || abort_check(&obs.signal).is_err()
            || abort_check(signal).is_err()
            || get(signal, "controlGeneration") != get(&obs.signal, "controlGeneration")
            || get(signal, "frameGuard") != get(&obs.signal, "frameGuard")
        {
            return false;
        }
        let Some(canvas) = state.canvas.clone() else { return true };
        state.live.as_mut().is_some_and(|g| g.current(&canvas, true))
    }
    pub async fn run(&self, device: &mut impl Device, request: Value, signal: &JsValue) -> JsValue {
        let previous = self.0.borrow_mut().pending.take();
        if get(signal, "frameGuard").is_undefined() {
            self.0.borrow_mut().live = None;
            return device.request(request).await;
        }
        let op = request["op"].as_str().unwrap_or_default();
        if text(signal, "frameGuard").is_empty() || get(signal, "controlGeneration").as_f64().is_none() {
            return stale();
        }
        if matches!(op, "observe" | "screenshot") {
            let read = if op == "observe" {
                value!({"op":"observe","limit":0,"snapshot_timeout_ms":0})
            } else {
                value!({"op":"screenshot", "region":request["region"]})
            };
            let started = now();
            let revision = {
                let mut state = self.0.borrow_mut();
                state.live = match &state.canvas {
                    Some(canvas) => {
                        let Some(guard) = Guard::arm(signal.clone(), "live".into(), canvas) else { return stale() };
                        Some(guard)
                    }
                    None => None,
                };
                state.revision
            };
            let Some(context) = device.context().await else { return stale() };
            if abort_check(signal).is_err() {
                return stale();
            }
            let result = device.request(request).await;
            if text(&result, "kind") == "error" {
                return result;
            }
            let Some(picture) = picture(&result) else { return stale() };
            self.0.borrow_mut().pending = Some(Observation {
                signal: signal.clone(),
                started,
                revision,
                context: window_digest(&context),
                picture,
                read,
            });
            set(&result, "frameGuard", &get(signal, "frameGuard"));
            return result;
        }
        if !matches!(op, "tap" | "swipe" | "long_press") || truth(&get(signal, "inputBlocked")) {
            return stale();
        }
        let Some(obs) = previous else { return stale() };
        if !self.current(&obs, signal) {
            return stale();
        }
        // Never send verification images back through the relay. Do not allow
        // implicit input during these reads, even on a writable action grant.
        let verified = InputScope::read_only()
            .run(async {
                let Some(context) = device.context().await else { return false };
                if window_digest(&context) != obs.context || !self.current(&obs, signal) {
                    return false;
                }
                let fresh = device.request(obs.read.clone()).await;
                if picture(&fresh) != Some(obs.picture) || !self.current(&obs, signal) {
                    return false;
                }
                // A WDA reconnect or HDC rotation during the read can leave the
                // pixels unchanged. Never authorize it with the prior context.
                device.context().await.is_some_and(|after| after == context) && self.current(&obs, signal)
            })
            .await;
        if !verified {
            return stale();
        }
        let watch = self.clone();
        let signal = signal.clone();
        let rejected = Rc::new(std::cell::Cell::new(false));
        let denied = rejected.clone();
        let result = with_input_preflight(
            move || {
                let current = watch.current(&obs, &signal);
                denied.set(!current);
                current
            },
            device.request(request),
        )
        .await;
        self.0.borrow_mut().live = None;
        // Normalize only positively unsent input. Keep unknown or partial
        // delivery intact even if another layer reports a preflight error.
        if rejected.get()
            && text(&result, "kind") == "error"
            && let Ok(value) = serde_wasm_bindgen::from_value::<Value>(result.clone())
            && phone_use_protocol::DeliveryFacts::reported(&value)
                == (phone_use_protocol::DeliveryFacts { primary: Some(Delivery::NotSent), side_effect: None })
        {
            return stale();
        }
        result
    }
}
