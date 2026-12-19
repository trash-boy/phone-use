use crate::js::*;
use js_sys::Promise;
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::future_to_promise;
/// How long a snapshot of a still screen waits for a frame already on its way
const STILL_WAIT_MS: u32 = 250;
// Prefer a frame already in flight. A guarded static view then needs a decoder refresh.
const GUARDED_WAIT_MS: u32 = 60;
// Budget by frame count as well as wall time: the same sequence of startup
// refinements can take much longer on a 10 fps USB stream than at 30 fps.
const RESET_SAMPLE_LIMIT: usize = 16;
const RESET_SETTLE_MS: f64 = 1600.;
const RESET_IDLE_MS: f64 = 150.;
// A press ripple can be unchanged for several frames before fading out.
// Charge time already spent delivering the input and probing the viewport.
const TAP_RIPPLE_MS: f64 = 135.;
const TAP_SETTLE_MS: f64 = 350.;
struct Contact {
    at: f64,
    hint: Option<crate::frame_guard::TapHint>,
}
struct Mailbox {
    sequence: u32,
    epoch: u32,
    epoch_frames: u32,
    latest: JsValue,
    guard: Option<crate::frame_guard::Guard>,
    // Timing hint only. Never authorizes input or reuses an observation.
    contact: Option<Contact>,
    error: JsValue,
    waiters: HashMap<u64, JsValue>,
    next_id: u64,
}
#[wasm_bindgen]
#[derive(Clone)]
pub struct FrameMailbox {
    inner: Rc<RefCell<Mailbox>>,
}
#[wasm_bindgen]
impl FrameMailbox {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Self {
        Self {
            inner: Rc::new(RefCell::new(Mailbox {
                sequence: 0,
                epoch: 0,
                epoch_frames: 0,
                latest: JsValue::NULL,
                guard: None,
                contact: None,
                error: JsValue::NULL,
                waiters: HashMap::new(),
                next_id: 0,
            })),
        }
    }
    #[wasm_bindgen(getter)]
    pub fn sequence(&self) -> u32 {
        self.inner.borrow().sequence
    }
    #[wasm_bindgen(getter)]
    pub fn epoch(&self) -> u32 {
        self.inner.borrow().epoch
    }
    #[wasm_bindgen(getter,js_name=epochFrames)]
    pub fn epoch_frames(&self) -> u32 {
        self.inner.borrow().epoch_frames
    }
    #[wasm_bindgen(getter)]
    pub fn latest(&self) -> JsValue {
        self.inner.borrow().latest.clone()
    }
    #[wasm_bindgen(getter)]
    pub fn error(&self) -> JsValue {
        self.inner.borrow().error.clone()
    }
    #[wasm_bindgen(getter)]
    pub fn waiters(&self) -> JsValue {
        obj(&[("size", (self.inner.borrow().waiters.len() as u32).into())])
    }
    pub fn configure(&self) {
        let mut i = self.inner.borrow_mut();
        if let Some(guard) = i.guard.take() {
            guard.invalidate();
        }
        i.epoch += 1;
        i.epoch_frames = 0;
        i.contact = None;
    }
    /// Bind exactly the immutable bitmap encoded for the planner. The live
    /// canvas can already have changed while viewport checks were in flight.
    #[wasm_bindgen(js_name=armGuard)]
    pub fn arm_guard(&self, signal: JsValue, window: String, bitmap: JsValue, epoch: f64) -> bool {
        let mut i = self.inner.borrow_mut();
        i.guard = None;
        i.contact = None;
        if truth(&i.error) || epoch != i.epoch as f64 || !truth(&i.latest) || number(&i.latest, "epoch") != epoch {
            return false;
        }
        let Some(mut guard) = crate::frame_guard::Guard::arm(signal, window, &bitmap, true) else { return false };
        // Always compare with the frozen capture, not a newer live bitmap.
        if guard.bind_capture(&get(&i.latest, "canvas")) {
            i.guard = Some(guard);
        }
        true
    }
    /// Read-only comparison after encoding. Never renew the guard or consume
    /// it: a scene transition before task completion must still invalidate it.
    #[wasm_bindgen(js_name=probeGuard)]
    pub fn probe_guard(&self, signal: JsValue, window: String) -> bool {
        let mut i = self.inner.borrow_mut();
        let canvas = get(&i.latest, "canvas");
        i.guard.as_mut().is_some_and(|g| g.matches(&signal, &window) && g.current(&canvas))
    }
    #[wasm_bindgen(js_name=consumeGuard)]
    pub fn consume_guard(&self, signal: JsValue, window: String, path: JsValue) -> bool {
        let mut i = self.inner.borrow_mut();
        let Some(mut guard) = i.guard.take() else { return false };
        if !guard.matches(&signal, &window)
            || abort_check(&signal).is_err()
            || !guard.current_for_gesture(&get(&i.latest, "canvas"), &path)
        {
            return false;
        }
        i.contact = Some(Contact { at: now(), hint: guard.tap_hint(&path) });
        true
    }
    // The control writer may queue behind other traffic. Count the ripple
    // from its receipt, never from before the device could receive Down.
    #[wasm_bindgen(js_name = noteTapSent)]
    pub fn note_tap_sent(&self) {
        if let Some(contact) = &mut self.inner.borrow_mut().contact {
            contact.at = now();
        }
    }
    pub fn publish(&self, canvas: JsValue) {
        let waiters = {
            let mut i = self.inner.borrow_mut();
            if truth(&i.error) {
                return;
            }
            // Discard the signature once stale. Keep the timestamp slot in
            // case a delayed control writer still has to acknowledge Up.
            if let Some(c) = &mut i.contact
                && c.hint.is_some()
                && now() - c.at >= TAP_SETTLE_MS
            {
                c.hint = None;
            }
            if i.guard.as_mut().is_some_and(|g| !g.observe(&canvas)) {
                i.guard = None;
            }
            i.sequence += 1;
            i.epoch_frames += 1;
            i.latest = obj(&[
                ("canvas", canvas.clone()),
                ("width", get(&canvas, "width")),
                ("height", get(&canvas, "height")),
                ("sequence", i.sequence.into()),
                ("capturedAt", crate::js::now().into()),
                ("epoch", i.epoch.into()),
                ("epochFrames", i.epoch_frames.into()),
            ]);
            i.waiters.values().cloned().collect::<Vec<_>>()
        };
        for callback in waiters {
            let _ = apply(&callback, &JsValue::UNDEFINED, &[]);
        }
    }
    pub fn fail(&self, value: JsValue) {
        let waiters = {
            let mut i = self.inner.borrow_mut();
            if truth(&i.error) {
                return;
            }
            i.error =
                if get(&value, "message").is_string() { value } else { error("Android video stream unavailable") };
            if let Some(guard) = i.guard.take() {
                guard.invalidate();
            }
            i.latest = JsValue::NULL;
            i.contact = None;
            i.waiters.values().cloned().collect::<Vec<_>>()
        };
        for callback in waiters {
            let _ = apply(&callback, &JsValue::UNDEFINED, &[]);
        }
    }
    pub fn wait(&self, options: JsValue) -> Promise {
        let after = get(&options, "after").as_f64().unwrap_or(self.sequence() as f64);
        let epoch = get(&options, "epoch").as_f64().unwrap_or(self.epoch() as f64);
        let min_frames = get(&options, "minFrames").as_f64().unwrap_or(1.0);
        let signal = get(&options, "signal");
        let ms = get(&options, "timeoutMs").as_f64().unwrap_or(1200.0);
        let weak = Rc::downgrade(&self.inner);
        let id = {
            let mut i = self.inner.borrow_mut();
            i.next_id += 1;
            i.next_id
        };
        let timer = Rc::new(RefCell::new(JsValue::UNDEFINED));
        let check_slot = Rc::new(RefCell::new(JsValue::UNDEFINED));
        let done = Rc::new(RefCell::new(false));
        Promise::new(&mut |resolve, reject| {
            let resolve: JsValue = resolve.into();
            let reject: JsValue = reject.into();
            let weak = weak.clone();
            let timer = timer.clone();
            let check_slot = check_slot.clone();
            let signal = signal.clone();
            let done = done.clone();
            let reject_timeout = reject.clone();
            let check = {
                let timer = timer.clone();
                let check_slot = check_slot.clone();
                let signal = signal.clone();
                let done = done.clone();
                callback(move |_| {
                    if *done.borrow() {
                        return JsValue::UNDEFINED;
                    }
                    if let Some(inner) = weak.upgrade() {
                        let i = inner.borrow();
                        let outcome = if truth(&get(&signal, "aborted")) {
                            Some(Err(get(&signal, "reason")))
                        } else if truth(&i.error) {
                            Some(Err(i.error.clone()))
                        } else if truth(&i.latest)
                            && number(&i.latest, "sequence") > after
                            && number(&i.latest, "epoch") >= epoch
                            && number(&i.latest, "epochFrames") >= min_frames
                        {
                            Some(Ok(i.latest.clone()))
                        } else {
                            None
                        };
                        drop(i);
                        if let Some(outcome) = outcome {
                            *done.borrow_mut() = true;
                            clear_timer(&timer.borrow());
                            inner.borrow_mut().waiters.remove(&id);
                            let _ = call(
                                &signal,
                                "removeEventListener",
                                &["abort".into(), check_slot.replace(JsValue::UNDEFINED)],
                            );
                            let _ = match outcome {
                                Ok(value) => apply(&resolve, &JsValue::UNDEFINED, &[value]),
                                Err(e) => apply(&reject, &JsValue::UNDEFINED, &[e]),
                            };
                        }
                    }
                    JsValue::UNDEFINED
                })
            };
            *check_slot.borrow_mut() = check.clone();
            self.inner.borrow_mut().waiters.insert(id, check.clone());
            let _ = call(
                &signal,
                "addEventListener",
                &["abort".into(), check.clone(), json(serde_json::json!({"once":true}))],
            );
            let timeout_inner = Rc::downgrade(&self.inner);
            let signal_timeout = signal.clone();
            let check_timeout = check.clone();
            let timeout_slot = check_slot.clone();
            let done_timeout = done.clone();
            let on_timeout = callback(move |_| {
                if *done_timeout.borrow() {
                    return JsValue::UNDEFINED;
                }
                *done_timeout.borrow_mut() = true;
                timeout_slot.replace(JsValue::UNDEFINED);
                if let Some(inner) = timeout_inner.upgrade() {
                    inner.borrow_mut().waiters.remove(&id);
                }
                let _ = call(&signal_timeout, "removeEventListener", &["abort".into(), check_timeout.clone()]);
                let _ = apply(
                    &reject_timeout,
                    &JsValue::UNDEFINED,
                    &[error("No fresh Android video frame; using screenshot fallback")],
                );
                JsValue::UNDEFINED
            });
            *timer.borrow_mut() = global_call("setTimeout", &[on_timeout, ms.into()]).unwrap_or_default();
            let _ = apply(&check, &JsValue::UNDEFINED, &[]);
        })
    }
}
impl Default for FrameMailbox {
    fn default() -> Self {
        Self::new()
    }
}
#[wasm_bindgen(js_name=sameViewport)]
pub fn same_viewport(a: JsValue, b: JsValue) -> bool {
    truth(&a) && truth(&b) && ["width", "height", "orientation"].iter().all(|key| get(&a, key) == get(&b, key))
}
struct Video {
    options: JsValue,
    mailbox: FrameMailbox,
    decoder: JsValue,
    abort: JsValue,
    on_abort: JsValue,
    viewport: JsValue,
    bytes: u64,
    previous_bytes: u64,
    closed: bool,
    pump: JsValue,
    /// The page's live view: every decoded frame is also drawn there (see [`AndroidVideoCapture::start_live`])
    live: Option<Live>,
}
struct Live {
    canvas: JsValue,
    context: JsValue,
    on_size: JsValue,
    /// Called once if the video stops on its own (the page then shows screenshots again)
    on_end: JsValue,
    size: (f64, f64),
}
/// The live view of a video that failed or ended: tells the page once
fn end_live(inner: &Rc<RefCell<Video>>) {
    let live = inner.borrow_mut().live.take();
    if let Some(live) = live
        && live.on_end.is_function()
    {
        let _ = apply(&live.on_end, &JsValue::NULL, &[]);
    }
}
impl Live {
    /// Copies `source` (the capture canvas) onto the shown canvas, resizing it first. Returns the call that tells
    /// `on_size` of a new size, made once nothing is borrowed
    fn show(&mut self, source: &JsValue) -> Option<impl FnOnce() + use<>> {
        let size = (number(source, "width"), number(source, "height"));
        if size.0 <= 1.0 || size.1 <= 1.0 {
            return None;
        }
        let resized = self.size != size;
        if resized {
            self.size = size;
            set(&self.canvas, "width", &size.0.into());
            set(&self.canvas, "height", &size.1.into());
            set(&self.canvas, "__ictlFrameAt", &(-1.0e12).into());
        }
        if call(&self.context, "drawImage", &[source.clone(), 0.into(), 0.into()]).is_err() {
            return None;
        }
        set(&self.canvas, "__ictlFrameAt", &now().into());
        let on_size = self.on_size.clone();
        let canvas = self.canvas.clone();
        let stamp = now();
        Some(move || {
            if resized && on_size.is_function() {
                let _ = apply(&on_size, &JsValue::NULL, &[size.0.into(), size.1.into()]);
            }
            // The size callback invalidates the previous geometry; the frame just drawn is valid in the new one.
            set(&canvas, "__ictlFrameAt", &stamp.into());
        })
    }
}
#[wasm_bindgen]
#[derive(Clone)]
pub struct AndroidVideoCapture {
    inner: Rc<RefCell<Video>>,
}
#[wasm_bindgen]
impl AndroidVideoCapture {
    #[wasm_bindgen(constructor)]
    pub fn new(options: JsValue) -> Result<Self, JsValue> {
        let canvas = ctor("OffscreenCanvas", &[1.into(), 1.into()])?;
        let context = call(&canvas, "getContext", &["2d".into(), json(serde_json::json!({"alpha":false}))])?;
        if !truth(&context) {
            return Err(error("Android video canvas unavailable"));
        }
        let capture = Self {
            inner: Rc::new(RefCell::new(Video {
                options: options.clone(),
                mailbox: FrameMailbox::new(),
                decoder: JsValue::UNDEFINED,
                abort: ctor("AbortController", &[])?,
                on_abort: JsValue::UNDEFINED,
                viewport: JsValue::NULL,
                bytes: 0,
                previous_bytes: 0,
                closed: false,
                pump: JsValue::UNDEFINED,
                live: None,
            })),
        };
        let weak = Rc::downgrade(&capture.inner);
        let on_abort = callback(move |_| {
            if let Some(inner) = weak.upgrade() {
                AndroidVideoCapture { inner }.close();
            }
            JsValue::UNDEFINED
        });
        let _ = call(
            &get(&options, "signal"),
            "addEventListener",
            &["abort".into(), on_abort.clone(), json(serde_json::json!({"once":true}))],
        );
        capture.inner.borrow_mut().on_abort = on_abort;
        let size_canvas = canvas.clone();
        let set_size = callback2(move |width, height| {
            let w = width.as_f64().unwrap_or(0.0);
            let h = height.as_f64().unwrap_or(0.0);
            if w <= 0.0 || h <= 0.0 || w > 4096.0 || h > 4096.0 {
                wasm_bindgen::throw_val(error("Invalid Android video size"));
            }
            if number(&size_canvas, "width") != w {
                set(&size_canvas, "width", &width);
            }
            if number(&size_canvas, "height") != h {
                set(&size_canvas, "height", &height);
            }
            JsValue::UNDEFINED
        });
        let weak = Rc::downgrade(&capture.inner);
        let draw_canvas = canvas.clone();
        let draw = callback(move |frame| {
            let result = call(&context, "drawImage", &[frame, 0.into(), 0.into()]);
            if let Some(inner) = weak.upgrade() {
                let mailbox = inner.borrow().mailbox.clone();
                match result {
                    Ok(_) => {
                        let resized = inner.borrow_mut().live.as_mut().and_then(|live| live.show(&draw_canvas));
                        if let Some(tell) = resized {
                            tell();
                        }
                        mailbox.publish(draw_canvas.clone())
                    }
                    Err(error) => {
                        mailbox.fail(error);
                        end_live(&inner);
                    }
                }
            }
            JsValue::UNDEFINED
        });
        let video = get(&options, "video");
        let decoder = call(
            &options,
            "decoderFactory",
            &[obj(&[
                ("codec", get(&get(&video, "metadata"), "codec")),
                ("hardwareAcceleration", "prefer-hardware".into()),
                ("renderer", obj(&[("setSize", set_size), ("draw", draw)])),
            ])],
        )?;
        capture.inner.borrow_mut().decoder = decoder.clone();
        let writer = call(&get(&decoder, "writable"), "getWriter", &[])?;
        let weak = Rc::downgrade(&capture.inner);
        let pump_writer = writer.clone();
        let write = callback(move |packet| {
            if let Some(inner) = weak.upgrade() {
                let mailbox = {
                    let mut i = inner.borrow_mut();
                    i.bytes += number(&get(&packet, "data"), "byteLength") as u64;
                    i.mailbox.clone()
                };
                if text(&packet, "type") == "configuration" {
                    mailbox.configure();
                }
            }
            call(&pump_writer, "write", &[packet]).unwrap_or_else(|e| Promise::reject(&e).into())
        });
        let writable = call(&options, "streamFactory", &[obj(&[("write", write)])])?;
        let abort = capture.inner.borrow().abort.clone();
        let stream = get(&video, "stream");
        let pump = call(
            &stream,
            "pipeTo",
            &[writable, obj(&[("signal", get(&abort, "signal")), ("preventCancel", true.into())])],
        )?;
        let weak = Rc::downgrade(&capture.inner);
        let end = callback(move |_| {
            if let Some(inner) = weak.upgrade() {
                let mailbox = inner.borrow().mailbox.clone();
                mailbox.fail(error("Android video stream ended"));
                end_live(&inner);
            }
            JsValue::UNDEFINED
        });
        let weak = Rc::downgrade(&capture.inner);
        let failure = callback(move |e| {
            if let Some(inner) = weak.upgrade() {
                let i = inner.borrow();
                let mailbox = i.mailbox.clone();
                let closed = i.closed;
                let options = i.options.clone();
                let abort = i.abort.clone();
                drop(i);
                mailbox.fail(e);
                end_live(&inner);
                if !closed {
                    let sink = call(&options, "streamFactory", &[obj(&[("write", callback(|_| JsValue::UNDEFINED))])])
                        .unwrap_or_default();
                    if let Ok(draining) = call(&stream, "pipeTo", &[sink, obj(&[("signal", get(&abort, "signal"))])]) {
                        let _ = call(&draining, "catch", &[callback(|_| JsValue::UNDEFINED)]);
                    }
                }
            }
            JsValue::UNDEFINED
        });
        let pump = call(&pump, "then", &[end, failure])?;
        let release = callback(move |_| {
            let _ = call(&writer, "releaseLock", &[]);
            JsValue::UNDEFINED
        });
        capture.inner.borrow_mut().pump = call(&pump, "finally", &[release])?;
        Ok(capture)
    }
    #[wasm_bindgen(getter)]
    pub fn mailbox(&self) -> FrameMailbox {
        self.inner.borrow().mailbox.clone()
    }
    #[wasm_bindgen(getter)]
    pub fn closed(&self) -> bool {
        self.inner.borrow().closed
    }
    pub fn ready(&self, signal: JsValue) -> Promise {
        self.mailbox().wait(obj(&[
            ("after", 0.into()),
            ("epoch", 1.into()),
            ("signal", signal),
            ("timeoutMs", 2500.into()),
        ]))
    }
    pub fn snapshot(&self, signal: JsValue) -> Promise {
        let this = self.clone();
        future_to_promise(async move { this.snapshot_inner(signal).await })
    }
    /// Shows the phone's screen on `canvas` (a page `<canvas>`) as scrcpy's video decodes it, in this page:
    /// nothing crosses the gateway. `on_size(width, height)` is called when the picture size changes, `on_end()`
    /// if the video fails or ends. The latest frame is drawn at once, so a still screen shows too.
    #[wasm_bindgen(js_name=startLive)]
    pub fn start_live(&self, canvas: JsValue, on_size: JsValue, on_end: JsValue) -> Result<(), JsValue> {
        if self.closed() || truth(&self.mailbox().error()) {
            return Err(error("Android video closed"));
        }
        let context = call(&canvas, "getContext", &["2d".into(), json(serde_json::json!({"alpha":false}))])?;
        if !truth(&context) {
            return Err(error("Android live canvas unavailable"));
        }
        let mut live = Live { canvas, context, on_size, on_end, size: (0.0, 0.0) };
        let latest = self.mailbox().latest();
        let resized = truth(&latest).then(|| live.show(&get(&latest, "canvas"))).flatten();
        self.inner.borrow_mut().live = Some(live);
        if let Some(tell) = resized {
            tell();
        }
        Ok(())
    }
    #[wasm_bindgen(js_name=stopLive)]
    pub fn stop_live(&self) {
        self.inner.borrow_mut().live = None;
    }
    pub fn close(&self) {
        let (abort, options, on_abort, mailbox, decoder) = {
            let mut i = self.inner.borrow_mut();
            if i.closed {
                return;
            }
            i.closed = true;
            i.live = None;
            (i.abort.clone(), i.options.clone(), i.on_abort.clone(), i.mailbox.clone(), i.decoder.clone())
        };
        let _ = call(&abort, "abort", &[]);
        let _ = call(&get(&options, "signal"), "removeEventListener", &["abort".into(), on_abort]);
        mailbox.fail(error("Android video closed"));
        let _ = call(&decoder, "dispose", &[]);
    }
}
impl AndroidVideoCapture {
    // The first inter-frames after reset may still refine a static picture.
    // Spend a bounded budget BEFORE freezing the evidence, never rebase an
    // existing decision. A quiet stream already supplied two fresh frames.
    async fn settle_frame(
        mailbox: &FrameMailbox,
        mut frame: JsValue,
        signal: &JsValue,
        contact: Option<&Contact>,
        deadline: f64,
    ) -> Result<JsValue, JsValue> {
        use crate::frame_guard::Feedback;
        let hint = contact.and_then(|c| c.hint.as_ref()).filter(|h| h.matches(signal));
        let epoch = number(&frame, "epoch");
        let mut sampler = crate::frame_guard::Warmup::new().ok_or_else(|| error("Video sample unavailable"))?;
        for _ in 0..RESET_SAMPLE_LIMIT {
            abort_check(signal)?;
            if mailbox.epoch() as f64 != epoch || truth(&mailbox.error()) {
                return Err(error("Android video stream changed during warmup"));
            }
            let (settled, feedback) =
                sampler.settled(&get(&frame, "canvas"), hint).ok_or_else(|| error("Video sample unavailable"))?;
            let at = now();
            let left = deadline - at;
            // A pressed key can look static until the release animation.
            // Once it looks normal and another region has updated, the same
            // stability test can finish early. Both paths still arm anew.
            let ready = match feedback {
                Feedback::LocalHighlight => false,
                Feedback::ChangedElsewhere => true,
                Feedback::Uncertain => contact.is_none_or(|c| at - c.at >= TAP_RIPPLE_MS),
            };
            if left <= 0. || (settled && ready) {
                break;
            }
            let next = mailbox.wait(obj(&[
                ("after", get(&frame, "sequence")),
                ("epoch", epoch.into()),
                ("signal", signal.clone()),
                ("timeoutMs", if feedback == Feedback::LocalHighlight { left } else { left.min(RESET_IDLE_MS) }.into()),
            ]));
            match resolved(next.into()).await {
                Ok(newer) => frame = newer,
                Err(e) => {
                    abort_check(signal)?;
                    if truth(&mailbox.error()) || mailbox.epoch() as f64 != epoch {
                        return Err(e);
                    }
                    break;
                }
            }
        }
        if mailbox.epoch() as f64 != epoch || truth(&mailbox.error()) {
            return Err(error("Video warmup interrupted"));
        }
        Ok(frame)
    }
    async fn snapshot_inner(&self, signal: JsValue) -> Result<JsValue, JsValue> {
        abort_check(&signal)?;
        let options = self.inner.borrow().options.clone();
        // A guarded request can use a frame decoded during the viewport probe.
        let guarded = truth(&get(&signal, "frameGuard"));
        let mailbox = self.mailbox();
        let initial = mailbox.sequence();
        let initial_epoch = mailbox.epoch();
        let contact = mailbox.inner.borrow_mut().contact.take();
        let before = invoke(&options, "readViewport", std::slice::from_ref(&signal)).await?;
        abort_check(&signal)?;
        if !truth(&before) {
            return Err(error("Android video display geometry unavailable"));
        }
        let sequence = if guarded { initial } else { mailbox.sequence() };
        let mut epoch = mailbox.epoch();
        let prior = self.inner.borrow().viewport.clone();
        // A running preview can already have a healthy decoder at first read.
        // Require two more frames in that epoch after the request. On silence
        // take the ordinary reset path. A known rotation always forces reset.
        let warm = guarded
            && prior.is_null()
            && epoch == initial_epoch
            && mailbox.epoch_frames() >= 2
            && get(&before, "orientation").as_f64().is_some()
            && (number(&mailbox.latest(), "width") / number(&mailbox.latest(), "height")
                - number(&before, "width") / number(&before, "height"))
            .abs()
                <= 0.03;
        let changed = !warm && !same_viewport(before.clone(), prior);
        if changed {
            epoch += 1;
            invoke(&get(&options, "controller"), "resetVideo", &[]).await?;
        }
        // scrcpy sends frames only while the picture changes: a still screen's latest frame is current, so it
        // waits briefly for one in flight rather than for a change that won't come
        let latest = mailbox.latest();
        let still = !changed && truth(&latest) && number(&latest, "epoch") >= epoch as f64;
        let waited = resolved(
            mailbox
                .wait(obj(&[
                    ("after", sequence.saturating_add(u32::from(warm)).into()),
                    ("epoch", epoch.into()),
                    ("minFrames", if changed || warm { 2 } else { 1 }.into()),
                    ("signal", signal.clone()),
                    (
                        "timeoutMs",
                        if !still {
                            1800
                        } else if warm {
                            2 * GUARDED_WAIT_MS
                        } else if guarded {
                            GUARDED_WAIT_MS
                        } else {
                            STILL_WAIT_MS
                        }
                        .into(),
                    ),
                ]))
                .into(),
        )
        .await;
        let frame = match waited {
            Ok(frame) => frame,
            Err(e) => {
                abort_check(&signal)?;
                if !still || truth(&mailbox.error()) {
                    return Err(e);
                }
                if guarded {
                    // Static scrcpy streams may stop publishing. Force fresh decoder
                    // evidence rather than authorizing a pre-input retained canvas.
                    let next_epoch = mailbox.epoch() + 1;
                    invoke(&get(&options, "controller"), "resetVideo", &[]).await?;
                    resolved(
                        mailbox
                            .wait(obj(&[
                                ("after", sequence.into()),
                                ("epoch", next_epoch.into()),
                                ("minFrames", 2.into()),
                                ("signal", signal.clone()),
                                ("timeoutMs", 1800.into()),
                            ]))
                            .into(),
                    )
                    .await?
                } else {
                    latest
                }
            }
        };
        let frame = if guarded && (changed || warm || initial_epoch != epoch || number(&frame, "epoch") != epoch as f64)
        {
            Self::settle_frame(&mailbox, frame, &signal, None, now() + RESET_SETTLE_MS).await?
        } else if guarded
            && let Some(contact) = contact.as_ref().filter(|c| (0. ..TAP_SETTLE_MS).contains(&(now() - c.at)))
        {
            Self::settle_frame(&mailbox, frame, &signal, Some(contact), contact.at + TAP_SETTLE_MS).await?
        } else if guarded
            && contact.is_none()
            && truth(&get(&signal, "calculatorPanel"))
            && truth(&get(&signal, "inputBlocked"))
            && truth(&get(&signal, "probeForeground"))
            && !truth(&get(&signal, "calculatorPreview"))
        {
            // A launch has no preceding guarded touch. A warm decoder may
            // still be drawing its transition while the native tree arrives.
            Self::settle_frame(&mailbox, frame, &signal, None, now() + TAP_SETTLE_MS).await?
        } else {
            frame
        };
        if (number(&frame, "width") / number(&frame, "height") - number(&before, "width") / number(&before, "height"))
            .abs()
            > 0.03
        {
            return Err(error("Android video orientation is still changing"));
        }
        let bitmap = resolved(global_call("createImageBitmap", &[get(&frame, "canvas")])?).await?;
        let result = async {
            let after = invoke(&options, "readViewport", std::slice::from_ref(&signal)).await?;
            abort_check(&signal)?;
            if !same_viewport(before, after.clone())
                || get(&bitmap, "width") != get(&frame, "width")
                || get(&bitmap, "height") != get(&frame, "height")
            {
                return Err(error("Android rotated during capture; refresh before acting"));
            }
            let source_bytes = {
                let mut i = self.inner.borrow_mut();
                i.viewport = after.clone();
                if let Some(live) = &i.live {
                    // A successful explicit capture verifies a healthy retained scrcpy frame, even without a new packet.
                    set(&live.canvas, "__ictlFrameAt", &now().into());
                }
                let bytes = i.bytes - i.previous_bytes;
                i.previous_bytes = i.bytes;
                bytes
            };
            Ok(obj(&[
                ("bitmap", bitmap.clone()),
                ("epoch", get(&frame, "epoch")),
                ("viewport", after),
                ("sourceBytes", (source_bytes as f64).into()),
                ("sourceFormat", "h264-stream".into()),
            ]))
        }
        .await;
        if result.is_err() {
            let _ = call(&bitmap, "close", &[]);
        }
        result
    }
}
