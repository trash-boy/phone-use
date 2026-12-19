//! Task-local observations. Android video additionally holds one short-lived
//! reference for full-resolution comparison along the final contact path.
//! The decoder remains the only video producer. Never queue work behind it.
mod video;
use crate::js::*;
use js_sys::Uint8ClampedArray;
use phone_use_android::execution_core::control::{InputScope, with_input_preflight};
use phone_use_protocol::{Delivery, ErrorCode, ExecutionError, FailureStage, Response};
use serde_json::{Value, json as value};
use std::hash::{DefaultHasher, Hasher};
use std::{cell::RefCell, rc::Rc};
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;

/// Only the initial task read can publish pixels. Verification reads and
/// ordinary screenshots must never inherit this scope.
pub(crate) async fn stream_image<T>(signal: &JsValue, work: impl std::future::Future<Output = T>) -> T {
    let label = text(signal, "navigationLabel");
    if get(signal, "calculatorPanel").as_bool() == Some(true)
        && label.is_empty()
        && truth(&get(signal, "inputBlocked"))
        && truth(&get(signal, "probeForeground"))
    {
        let (result, panel) =
            phone_use_android::execution_core::calculator::with_panel(publish_image(signal, work)).await;
        if let Some(panel) = panel {
            set(signal, "panelEvidence", &to_value(&panel));
        }
        return result;
    }
    if label.is_empty() {
        return publish_image(signal, work).await;
    }
    let (result, target) =
        phone_use_android::execution_core::context::with_navigation_target(label, publish_image(signal, work)).await;
    if let Some(target) = target {
        set(signal, "navigationTarget", &to_value(&target));
    }
    result
}

async fn publish_image<T>(signal: &JsValue, work: impl std::future::Future<Output = T>) -> T {
    let send = get(signal, "onObservationImage");
    if !send.is_function() {
        return work.await;
    }
    let signal = signal.clone();
    phone_use_android::execution_core::context::with_observation_image(
        move |image| {
            if abort_check(&signal).is_ok() {
                let _ = apply(&send, &JsValue::UNDEFINED, &[image.to_string().into()]);
            }
        },
        work,
    )
    .await
}

const SIDE: u32 = crate::video_noise::THUMB as u32;
const SAMPLE_MS: f64 = 100.;
const MAX_AGE_MS: f64 = 30_000.;

// Require a two-level brightness jump so crossing one bucket boundary
// doesn't interrupt inference. This never grants input permission.
const GRID: usize = 8;
const TILE: usize = SIDE as usize / GRID;
const MAJOR_TILES: usize = 12;
struct Scene {
    exact: u64,
    tiles: [u8; GRID * GRID],
}
impl Scene {
    fn digest(pixels: &[u8]) -> u64 {
        let mut hash = DefaultHasher::new();
        hash.write(pixels);
        hash.finish()
    }
    fn brightness(pixels: &[u8], x: usize, y: usize, side: usize) -> u8 {
        let mut total = 0u32;
        for row in y..y + side {
            let at = (row * SIDE as usize + x) * 4;
            for p in pixels[at..at + side * 4].as_chunks::<4>().0 {
                total += u32::from(p[0]) + 2 * u32::from(p[1]) + u32::from(p[2]);
            }
        }
        (total / (4 * side * side) as u32) as u8
    }
    fn levels(pixels: &[u8]) -> [u8; GRID * GRID] {
        std::array::from_fn(|i| Self::brightness(pixels, (i % GRID) * TILE, (i / GRID) * TILE, TILE) / 8)
    }
    fn major_change(&self, pixels: &[u8]) -> bool {
        self.tiles.iter().zip(Self::levels(pixels)).filter(|(a, b)| a.abs_diff(*b) >= 2).count() >= MAJOR_TILES
    }
}

// A small pressed state can straddle four tiles while the display has
// already updated. Keep one extra mean centered on the previous contact.
const CONTACT_SIDE: usize = TILE / 2;

/// Only coarse, pre-contact brightness levels survive consuming the guard.
/// These hints affect when to freeze a *new* frame, never input eligibility.
pub(crate) struct TapHint {
    tile: usize,
    center: (usize, usize),
    brightness: u8,
    levels: [u8; GRID * GRID],
    generation: f64,
}
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Feedback {
    Uncertain,
    LocalHighlight,
    ChangedElsewhere,
}
impl TapHint {
    pub fn matches(&self, signal: &JsValue) -> bool {
        get(signal, "controlGeneration").as_f64() == Some(self.generation)
    }
    fn feedback(&self, pixels: &[u8]) -> Feedback {
        let levels = Scene::levels(pixels);
        let changes = self.levels.iter().zip(levels).filter(|(a, b)| a.abs_diff(*b) >= 2).count();
        let contact = self.levels[self.tile].abs_diff(levels[self.tile]);
        if changes >= MAJOR_TILES {
            // A transition to another screen need not restore the old key.
            Feedback::Uncertain
        } else if contact >= 2
            || self.brightness.abs_diff(Scene::brightness(pixels, self.center.0, self.center.1, CONTACT_SIDE)) >= 16
        {
            Feedback::LocalHighlight
        } else if changes > 0 && contact == 0 {
            Feedback::ChangedElsewhere
        } else {
            Feedback::Uncertain
        }
    }
}

/// Before binding a new observation, prefer a settled decoder frame. This
/// digest is only a timing hint; it cannot validate any existing action.
pub(super) struct Warmup {
    sampler: Sampler,
    anchor: Vec<u8>,
    previous: Option<u64>,
    quiet: u8,
}
impl Warmup {
    pub fn new() -> Option<Self> {
        Some(Self { sampler: Sampler::new(true)?, anchor: Vec::new(), previous: None, quiet: 0 })
    }
    pub fn settled(&mut self, canvas: &JsValue, tap: Option<&TapHint>) -> Option<(bool, Feedback)> {
        use crate::video_noise::{Area, compatible};
        self.sampler.sample(canvas, |pixels| {
            let feedback = tap.map_or(Feedback::Uncertain, |t| t.feedback(pixels));
            let exact = Scene::digest(pixels);
            if self.previous.replace(exact) == Some(exact) {
                return (true, feedback);
            }
            // Require two low-noise samples against the *same* anchor. A
            // rolling comparison would mistake gradual movement for rest.
            if compatible(&self.anchor, pixels, Area::Screen) {
                self.quiet += 1;
            } else {
                self.anchor.clear();
                self.anchor.extend_from_slice(pixels);
                self.quiet = 0;
            }
            (self.quiet >= 2, feedback)
        })
    }
}
impl Drop for Warmup {
    fn drop(&mut self) {
        self.anchor.fill(0);
    }
}

struct Sampler {
    ctx: JsValue,
    scratch: Vec<u8>,
}
impl Sampler {
    fn new(video: bool) -> Option<Self> {
        let canvas = ctor("OffscreenCanvas", &[SIDE.into(), SIDE.into()]).ok()?;
        let settings = json(serde_json::json!({"willReadFrequently":true}));
        let ctx = call(&canvas, "getContext", &["2d".into(), settings]).ok()?;
        if video {
            // Strong minification with the default bilinear filter samples
            // only a few source pixels per tile, amplifying codec ringing.
            // This applies only to the thumbnail, never the contact patches.
            set(&ctx, "imageSmoothingQuality", &"medium".into());
        }
        Some(Self { ctx, scratch: vec![0; (SIDE * SIDE * 4) as usize] })
    }
    fn sample<T>(&mut self, source: &JsValue, inspect: impl FnOnce(&[u8]) -> T) -> Option<T> {
        let rect = [0.into(), 0.into(), SIDE.into(), SIDE.into()];
        call(&self.ctx, "drawImage", &[source.clone(), 0.into(), 0.into(), SIDE.into(), SIDE.into()]).ok()?;
        let data = call(&self.ctx, "getImageData", &rect);
        call(&self.ctx, "clearRect", &rect).ok()?;
        // ImageData already owns a clamped byte array. Avoid copying it into
        // a second JS array and allocating a new Wasm buffer for every sample.
        let pixels = get(&data.ok()?, "data").dyn_into::<Uint8ClampedArray>().ok()?;
        if pixels.length() as usize != self.scratch.len() {
            return None;
        }
        pixels.copy_to(&mut self.scratch);
        let result = inspect(&self.scratch);
        self.scratch.fill(0);
        Some(result)
    }
}

pub(super) struct Guard {
    signal: JsValue,
    window: u64,
    width: f64,
    height: f64,
    started: f64,
    sampled: f64,
    digest: Scene,
    // Sticky: a return to the original pixels never revives a stale action.
    last_minor: Option<u64>,
    video: Option<video::Reference>,
    noisy: bool,
    sampler: Sampler,
}
/// Veto a sequence if the context changes between two individually valid
/// reads. Keep session, focus and rotation details on the device side.
pub(crate) fn panel_context(signal: &JsValue, context: &str) {
    if get(signal, "calculatorPanel").as_bool() == Some(true) {
        let generation = number(signal, "controlGeneration");
        let stamp = window_digest(&format!("{generation}:{context}"));
        set(signal, "panelContext", &format!("{stamp:016x}").into());
    }
}

fn window_digest(window: &str) -> u64 {
    let mut h = DefaultHasher::new();
    h.write(window.as_bytes());
    h.finish()
}
impl Guard {
    pub fn arm(signal: JsValue, window: String, bitmap: &JsValue, video: bool) -> Option<Self> {
        let mut sampler = Sampler::new(video)?;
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
        let (digest, video) = sampler.sample(bitmap, |pixels| {
            let digest = Scene { exact: Scene::digest(pixels), tiles: Scene::levels(pixels) };
            let reference = if video {
                Some(video::Reference::new(&signal, bitmap, pixels, MAX_AGE_MS - (now() - started))?)
            } else {
                None
            };
            Some((digest, reference))
        })??;
        Some(Self {
            signal,
            window: window_digest(&window),
            width,
            height,
            started,
            sampled: started - SAMPLE_MS,
            digest,
            last_minor: None,
            video,
            noisy: false,
            sampler,
        })
    }
    pub fn matches(&self, signal: &JsValue, window: &str) -> bool {
        self.window == window_digest(window)
            && get(signal, "controlGeneration").as_f64().is_some()
            && get(signal, "controlGeneration") == get(&self.signal, "controlGeneration")
            && get(signal, "frameGuard") == get(&self.signal, "frameGuard")
    }
    pub fn invalidate(&self) {
        if abort_check(&self.signal).is_ok() && !truth(&get(&self.signal, "watchPaused")) {
            let _ = call(&self.signal, "onSceneChanged", &[]);
        }
    }
    /// Keep sampling after minor changes to detect a subsequent transition.
    /// This return value controls sampling only, never the input decision.
    pub fn observe(&mut self, canvas: &JsValue) -> bool {
        self.sample(canvas, false)
    }
    pub fn current(&mut self, canvas: &JsValue) -> bool {
        self.viable(canvas) && !self.noisy
    }
    /// During capture the eventual contact point isn't known yet. This is
    /// only enough to retain the guard, never to authorize the gesture.
    fn viable(&mut self, canvas: &JsValue) -> bool {
        self.sample(canvas, true) && self.last_minor.is_none()
    }
    /// A capture that already drifted before it was bound cannot authorize
    /// even the first action. Retire it before the gateway starts planning.
    pub fn bind_capture(&mut self, canvas: &JsValue) -> bool {
        if !self.sample(canvas, true) {
            return false; // A major transition already sent its notification.
        }
        if self.last_minor.is_some() {
            self.invalidate();
            return false;
        }
        true
    }
    pub fn tap_hint(&self, path: &JsValue) -> Option<TapHint> {
        let x = get(path, "x").as_f64()?;
        let y = get(path, "y").as_f64()?;
        if !(0.0..1.0).contains(&x)
            || !(0.0..1.0).contains(&y)
            || x != get(path, "endX").as_f64()?
            || y != get(path, "endY").as_f64()?
        {
            return None;
        }
        let origin = |v: f64| {
            ((v * f64::from(SIDE)) as usize).saturating_sub(CONTACT_SIDE / 2).min(SIDE as usize - CONTACT_SIDE)
        };
        let center = (origin(x), origin(y));
        Some(TapHint {
            tile: (y * GRID as f64) as usize * GRID + (x * GRID as f64) as usize,
            center,
            brightness: self.video.as_ref()?.contact_brightness(center)?,
            levels: self.digest.tiles,
            generation: get(&self.signal, "controlGeneration").as_f64()?,
        })
    }
    pub fn current_for_gesture(&mut self, canvas: &JsValue, path: &JsValue) -> bool {
        if !self.viable(canvas) {
            return false;
        }
        // No reference or no valid contact path means no Android input.
        let Some(reference) = &self.video else { return false };
        if !path.is_object() {
            return false;
        }
        reference.check(canvas, path)
            && abort_check(&self.signal).is_ok()
            && (0. ..MAX_AGE_MS).contains(&(now() - self.started))
    }
    fn sample(&mut self, canvas: &JsValue, force: bool) -> bool {
        let at = now();
        if !(0. ..MAX_AGE_MS).contains(&(at - self.started)) || abort_check(&self.signal).is_err() {
            return false;
        }
        if number(canvas, "width") != self.width || number(canvas, "height") != self.height {
            self.invalidate();
            return false;
        }
        if !force && (truth(&get(&self.signal, "watchPaused")) || at - self.sampled < SAMPLE_MS) {
            return true;
        }
        self.sampled = at;
        let major = self.sampler.sample(canvas, |pixels| {
            let exact = Scene::digest(pixels);
            if exact == self.digest.exact || self.last_minor == Some(exact) {
                return false;
            }
            if self.last_minor.is_none() && self.video.as_ref().is_some_and(|r| r.noise(pixels)) {
                self.noisy = true;
                return false;
            }
            // Classify each distinct changed image against the original, never
            // against its predecessor: gradual changes cannot drift unnoticed.
            self.last_minor = Some(exact);
            self.digest.major_change(pixels)
        });
        if self.last_minor.is_some() {
            // The touch can never be authorized again. Keep only coarse
            // digests to notify the planner of a later transition.
            self.video = None;
        }
        if major == Some(true) {
            self.invalidate();
        }
        major == Some(false)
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
    async fn observation_context(&mut self) -> Option<String> {
        self.context().await
    }
    async fn context(&mut self) -> Option<String>;
    async fn observed_app(&mut self, before: &str) -> Option<String>;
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
            let data = parse_json_string(&get(response, "text"))?;
            let mapping = js_sys::Array::of4(
                &get(&data, "deviceId"),
                &get(&data, "geometry"),
                &get(&data, "coordinateMapping"),
                &get(&data, "caption"),
            );
            (text(&data, "imageBase64"), js_sys::JSON::stringify(&mapping).ok()?.as_string()?)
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
        if let Some(guard) = state.live.take() {
            guard.invalidate();
        }
        state.pending = None;
    }
    pub fn publish(&self, canvas: &JsValue) {
        let mut state = self.0.borrow_mut();
        if state.canvas.as_ref() != Some(canvas) {
            state.revision = state.revision.wrapping_add(1);
            state.canvas = Some(canvas.clone());
            if let Some(guard) = state.live.take() {
                guard.invalidate();
            }
        }
        if state.live.as_mut().is_some_and(|g| !g.observe(canvas)) {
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
        state.live.as_mut().is_some_and(|g| g.current(&canvas))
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
            let probe = op == "observe" && truth(&get(signal, "probeForeground"));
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
                        let Some(guard) = Guard::arm(signal.clone(), "live".into(), canvas, false) else {
                            return stale();
                        };
                        Some(guard)
                    }
                    None => None,
                };
                state.revision
            };
            let Some(context) = device.observation_context().await else { return stale() };
            if abort_check(signal).is_err() {
                return stale();
            }
            let result = stream_image(signal, Box::pin(device.request(request))).await;
            if text(&result, "kind") == "error" {
                return result;
            }
            // The live preview may change while HDC or WDA is still
            // collecting the tree. Don't plan a gesture known to be stale.
            {
                let mut state = self.0.borrow_mut();
                if state.revision == revision
                    && let Some(canvas) = state.canvas.clone()
                    && state.live.as_mut().is_some_and(|g| !g.bind_capture(&canvas))
                {
                    state.live = None;
                    state.revision = state.revision.wrapping_add(1);
                }
            }
            let Some(picture) = picture(&result) else { return stale() };
            let obs = Observation {
                signal: signal.clone(),
                started,
                revision,
                context: window_digest(&context),
                picture,
                read,
            };
            if probe
                && self.current(&obs, signal)
                && let Some(app) = InputScope::read_only().run(device.observed_app(&context)).await
                && self.current(&obs, signal)
            {
                panel_context(signal, &context);
                set(&result, "observedApp", &app.into());
            }
            self.0.borrow_mut().pending = Some(obs);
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
