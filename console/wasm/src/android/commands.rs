//! The browser's Android device: [`phone_use_android::AndroidExecutor`] (the same executor a native node runs over the adb
//! server) on this page's host — the WebUSB ADB shell, scrcpy's video for screenshots and its control socket for
//! text and keys, `OffscreenCanvas` for pixels.
//!
//! ```js
//! const commands = new AndroidCommands({ deviceId, adb, video, controller });
//! const response = await commands.execute(request, abortSignal); // phone_use_protocol::Response JSON
//! ```
//!
//! `shell` (`(command, signal, timeoutMs, binary) => string | Uint8Array`) stands in for `adb` in tests.

use crate::android_text;
use crate::js::*;
use anyhow::anyhow;
use futures_util::lock::Mutex;
use js_sys::{Array, Promise, Uint8Array};
use phone_use_android::{AndroidExecutor, Display, Frame, Images, MAX_JPEG_BYTES, Rect, Shell};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::future_to_promise;

#[wasm_bindgen(js_name=quote)]
pub fn quote(value: JsValue) -> String {
    let value = match global_call("String", &[value]) {
        Ok(value) => value.as_string().unwrap_or_default(),
        Err(error) => wasm_bindgen::throw_val(error),
    };
    android_text::quote(&value)
}
#[wasm_bindgen(js_name=androidUID)]
pub fn android_uid(value: JsValue) -> Result<String, JsValue> {
    crate::identity::android_uid(&value.as_string().ok_or_else(|| error("Invalid Android device serial"))?)
        .map_err(error)
}
#[wasm_bindgen(js_name=inputViewport)]
pub fn input_viewport(input: String) -> JsValue {
    if let Some((width, height, orientation)) = android_text::input_viewport(&input) {
        return json(serde_json::json!({"width":width,"height":height,"orientation":orientation}));
    }
    JsValue::NULL
}

fn js_error(e: JsValue) -> anyhow::Error {
    anyhow!("{}", message(&e))
}

/// What the executor's shell and pixels reach: the page's ADB connection and scrcpy session, and the signal of
/// the request being answered (a cancel aborts its shell commands and input)
struct HostState {
    options: JsValue,
    signal: RefCell<JsValue>,
    clipboard_sequence: Cell<u64>,
}

#[derive(Clone)]
pub struct BrowserHost(Rc<HostState>);

// Synchronous transport abort on timeout/drop; contact release remains explicitly awaited by the actor.
struct IsolatedShellSignal(JsValue);
impl Drop for IsolatedShellSignal {
    fn drop(&mut self) {
        let _ = call(&self.0, "abort", &[]);
    }
}

impl BrowserHost {
    fn signal(&self) -> JsValue {
        self.0.signal.borrow().clone()
    }
    fn option(&self, key: &str) -> JsValue {
        get(&self.0.options, key)
    }
    fn check_cancelled(&self) -> anyhow::Result<()> {
        abort_check(&self.signal()).map_err(js_error)
    }
    fn check_input(&self) -> anyhow::Result<()> {
        self.check_cancelled()?;
        phone_use_android::execution_core::control::input_boundary().map_err(Into::into)
    }
    async fn isolated_shell(&self, command: &str, timeout: Duration) -> anyhow::Result<Vec<u8>> {
        let abort = IsolatedShellSignal(ctor("AbortController", &[]).map_err(js_error)?);
        let signal = get(&abort.0, "signal");
        let read = async {
            let adb = self.option("adb");
            if truth(&adb) {
                return super::sdk::shell_output(adb, command.to_owned(), signal.clone(), timeout.as_millis() as f64)
                    .await
                    .map_err(js_error);
            }
            if phone_use_android::execution_core::control::shell_changes_device(command) {
                phone_use_android::execution_core::control::shell_input_boundary(command)?;
            }
            let out = invoke(
                &self.0.options,
                "shell",
                &[command.into(), signal, (timeout.as_millis() as f64).into(), true.into()],
            )
            .await
            .map_err(js_error)?;
            Ok(match out.as_string() {
                Some(s) => s.into_bytes(),
                None => Uint8Array::new(&out).to_vec(),
            })
        };
        let result = phone_use_runtime::time::timeout(timeout, read).await;
        result.map_err(|_| anyhow!("Android gesture receipt unknown"))?
    }
    async fn paste_impl(&self, text: &str, check_after: bool) -> anyhow::Result<bool> {
        let controller = self.option("controller");
        if !get(&controller, "setClipboard").is_function() {
            return Ok(false);
        }
        self.check_input()?;
        let sequence = self.0.clipboard_sequence.get();
        self.0.clipboard_sequence.set(sequence + 1);
        let message = obj(&[
            ("sequence", js_sys::BigInt::from(sequence).into()),
            ("content", text.into()),
            ("paste", true.into()),
        ]);
        invoke(&controller, "setClipboard", &[message]).await.map_err(js_error)?;
        if check_after {
            self.check_input()?;
        }
        Ok(true)
    }
}

impl Shell for BrowserHost {
    fn text_paste_available(&self) -> Option<bool> {
        Some(get(&self.option("controller"), "setClipboard").is_function())
    }
    async fn exec(&self, command: &str, timeout: Duration) -> anyhow::Result<Vec<u8>> {
        let ms = timeout.as_millis() as f64;
        let adb = self.option("adb");
        if truth(&adb) {
            return super::sdk::shell_output(adb, command.to_owned(), self.signal(), ms).await.map_err(js_error);
        }
        let out = invoke(&self.0.options, "shell", &[command.into(), self.signal(), ms.into(), true.into()])
            .await
            .map_err(js_error)?;
        Ok(match out.as_string() {
            Some(s) => s.into_bytes(),
            None => Uint8Array::new(&out).to_vec(),
        })
    }

    fn requires_live_geometry(&self) -> bool {
        !get(&self.signal(), "frameGuard").is_undefined()
    }
    fn gesture_current(&self, window: Option<&str>) -> bool {
        if !self.requires_live_geometry() {
            return true;
        }
        let video = self.option("video");
        !truth(&get(&video, "closed"))
            && window.is_some_and(|window| {
                call(&get(&video, "mailbox"), "consumeGuard", &[self.signal(), window.into()])
                    .ok()
                    .and_then(|v| v.as_bool())
                    == Some(true)
            })
    }
    async fn gesture(&self, command: &str, timeout: Duration) -> anyhow::Result<Vec<u8>> {
        self.check_input()?;
        self.isolated_shell(command, timeout).await
    }
    async fn release_contact(
        &self,
        permit: phone_use_android::execution_core::gesture::CleanupPermit,
        point: (f64, f64),
        timeout: Duration,
    ) -> anyhow::Result<Vec<u8>> {
        if permit.point() != point {
            return Err(phone_use_android::execution_core::context::ExecutionError::ContextChanged.into());
        }
        phone_use_android::execution_core::control::cleanup_scope(
            permit,
            self.isolated_shell(&format!("input motionevent UP {:.0} {:.0} 2>&1", point.0, point.1), timeout),
        )
        .await?
    }

    /// scrcpy's clipboard paste: any text, acknowledged by the phone
    async fn paste(&self, text: &str) -> anyhow::Result<bool> {
        self.paste_impl(text, true).await
    }

    async fn paste_for_text(&self, text: &str, timeout: Duration) -> anyhow::Result<bool> {
        phone_use_runtime::time::timeout(timeout, self.paste_impl(text, false))
            .await
            .map_err(|_| anyhow!("Android text paste receipt timed out"))?
    }

    async fn key_for_text(&self, code: u32, timeout: Duration) -> anyhow::Result<bool> {
        let controller = self.option("controller");
        if !get(&controller, "injectKeyCode").is_function() {
            return Ok(false);
        }
        self.check_input()?;
        let down = json(serde_json::json!({"keyCode":code,"repeat":0,"metaState":0,"action":0}));
        let pressed = phone_use_runtime::time::timeout(
            timeout,
            invoke(&controller, "injectKeyCode", std::slice::from_ref(&down)),
        )
        .await;
        let up = copy(&down);
        set(&up, "action", &1.into());
        // Always attempt and await Up, including failed/lost Down receipts and aborts.
        // The independent cleanup deadline cannot be blocked by the request's AbortSignal.
        phone_use_runtime::time::timeout(Duration::from_millis(500), invoke(&controller, "injectKeyCode", &[up]))
            .await
            .map_err(|_| anyhow!("Android key release unknown"))?
            .map_err(js_error)?;
        pressed.map_err(|_| anyhow!("Android key Down receipt unknown"))?.map_err(js_error)?;
        Ok(true)
    }

    /// scrcpy's key injection: down, then up even when cancelled in between
    async fn key(&self, code: u32) -> anyhow::Result<bool> {
        let controller = self.option("controller");
        if !get(&controller, "injectKeyCode").is_function() {
            return Ok(false);
        }
        self.check_input()?;
        let down = json(serde_json::json!({"keyCode":code,"repeat":0,"metaState":0,"action":0}));
        let pressed = invoke(&controller, "injectKeyCode", std::slice::from_ref(&down)).await;
        let up = copy(&down);
        set(&up, "action", &1.into());
        invoke(&controller, "injectKeyCode", &[up]).await.map_err(js_error)?;
        pressed.map_err(js_error)?;
        self.check_input()?;
        Ok(true)
    }
}

/// An `ImageBitmap`, closed when dropped
pub struct Bitmap(JsValue);

impl Drop for Bitmap {
    fn drop(&mut self) {
        let _ = call(&self.0, "close", &[]);
    }
}

impl Images for BrowserHost {
    type Bitmap = Bitmap;

    async fn decode(&self, image: Vec<u8>) -> anyhow::Result<Bitmap> {
        let bytes = Uint8Array::from(image.as_slice());
        let blob = ctor("Blob", &[Array::of1(&bytes).into(), json(serde_json::json!({"type":"image/png"}))])
            .map_err(js_error)?;
        let bitmap = resolved(global_call("createImageBitmap", &[blob]).map_err(js_error)?).await.map_err(js_error)?;
        Ok(Bitmap(bitmap))
    }

    fn rgba(&self, bitmap: &Bitmap) -> Option<Vec<u8>> {
        let (width, height) = self.size(bitmap);
        let canvas = ctor("OffscreenCanvas", &[width.into(), height.into()]).ok()?;
        let context = call(&canvas, "getContext", &["2d".into()]).ok()?;
        call(&context, "drawImage", &[bitmap.0.clone(), 0.into(), 0.into()]).ok()?;
        let pixels = call(&context, "getImageData", &[0.into(), 0.into(), width.into(), height.into()]).ok()?;
        Some(Uint8Array::new(&get(&pixels, "data")).to_vec())
    }

    fn size(&self, bitmap: &Bitmap) -> (u32, u32) {
        (number(&bitmap.0, "width") as u32, number(&bitmap.0, "height") as u32)
    }

    /// `OffscreenCanvas`, at lower JPEG qualities until it fits the relay
    async fn render_jpeg(&self, bitmap: &Bitmap, crop: Rect, width: u32, height: u32) -> anyhow::Result<Vec<u8>> {
        self.check_cancelled()?;
        let canvas = ctor("OffscreenCanvas", &[width.into(), height.into()]).map_err(js_error)?;
        let context = call(&canvas, "getContext", &["2d".into()]).map_err(js_error)?;
        if !truth(&context) {
            anyhow::bail!("Screenshot canvas unavailable");
        }
        let mut args = vec![bitmap.0.clone()];
        args.extend([crop.x, crop.y, crop.width, crop.height].map(JsValue::from_f64));
        args.extend([0.into(), 0.into(), width.into(), height.into()]);
        call(&context, "drawImage", &args).map_err(js_error)?;
        for quality in [0.78, 0.65, 0.5, 0.35] {
            let options = obj(&[("type", "image/jpeg".into()), ("quality", quality.into())]);
            let jpeg = invoke(&canvas, "convertToBlob", &[options]).await.map_err(js_error)?;
            if number(&jpeg, "size") <= MAX_JPEG_BYTES as f64 {
                let buffer = invoke(&jpeg, "arrayBuffer", &[]).await.map_err(js_error)?;
                return Ok(Uint8Array::new(&buffer).to_vec());
            }
        }
        anyhow::bail!("Android screenshot exceeds relay limit")
    }

    fn stability_sources(&self) -> Vec<phone_use_android::execution_core::settle::EvidenceSource> {
        let video = self.option("video");
        if truth(&video)
            && !truth(&get(&video, "closed"))
            && !truth(&get(&get(&video, "mailbox"), "error"))
            && truth(&get(&get(&video, "mailbox"), "latest"))
        {
            vec![phone_use_android::execution_core::settle::EvidenceSource::Frame]
        } else {
            vec![]
        }
    }
    async fn stability_pixels(&self) -> anyhow::Result<Option<phone_use_android::PixelEvidence>> {
        self.check_cancelled()?;
        let video = self.option("video");
        let frame = get(&get(&video, "mailbox"), "latest");
        if truth(&get(&video, "closed")) || truth(&get(&get(&video, "mailbox"), "error")) || !truth(&frame) {
            return Ok(None);
        }
        let at = get(&frame, "capturedAt").as_f64();
        let Some(at) = at.filter(|at| at.is_finite() && *at >= 0. && *at <= now()) else { return Ok(None) };
        let canvas = ctor("OffscreenCanvas", &[64.into(), 64.into()]).map_err(js_error)?;
        let context = call(&canvas, "getContext", &["2d".into()]).map_err(js_error)?;
        call(&context, "drawImage", &[get(&frame, "canvas"), 0.into(), 0.into(), 64.into(), 64.into()])
            .map_err(js_error)?;
        let pixels = call(&context, "getImageData", &[0.into(), 0.into(), 64.into(), 64.into()]).map_err(js_error)?;
        let source_sequence = get(&frame, "sequence").as_f64().filter(|s| *s >= 1. && s.is_finite());
        let Some(sequence) = source_sequence else { return Ok(None) };
        // The mailbox epoch invalidates an old source after decoder reconfiguration.
        if number(&frame, "epoch") != number(&get(&video, "mailbox"), "epoch") {
            return Ok(None);
        }
        let width = number(&frame, "width");
        let height = number(&frame, "height");
        if !width.is_finite() || !height.is_finite() || width <= 0. || height <= 0. {
            return Ok(None);
        }
        Ok(Some(phone_use_android::PixelEvidence {
            rgba: Uint8Array::new(&get(&pixels, "data")).to_vec(),
            width: 64,
            height: 64,
            sequence: sequence as u64,
            source_epoch: number(&frame, "epoch") as u64,
            age: Duration::from_secs_f64((now() - at).max(0.) / 1000.),
            geometry: Some(Display { width, height, orientation: None }),
            source: phone_use_android::execution_core::settle::EvidenceSource::Frame,
        }))
    }

    /// The latest frame of scrcpy's video, when it plays
    async fn frame(&self) -> anyhow::Result<Option<Frame<Bitmap>>> {
        let video = self.option("video");
        let guarded = self.requires_live_geometry();
        let snapshot = async {
            if !truth(&video) || truth(&get(&video, "closed")) || truth(&get(&get(&video, "mailbox"), "error")) {
                return None;
            }
            invoke(&video, "snapshot", &[self.signal()]).await.ok()
        };
        let (frame, window) = if guarded {
            futures_util::future::join(snapshot, self.focused_window()).await
        } else {
            (snapshot.await, None)
        };
        let Some(frame) = frame else {
            self.check_cancelled()?;
            // Ordinary reads can fall back to screencap. It cannot attest to live video.
            anyhow::ensure!(!guarded, "Android live observation unavailable");
            return Ok(None);
        };
        let bitmap = Bitmap(get(&frame, "bitmap"));
        self.check_cancelled()?;
        let viewport = get(&frame, "viewport");
        if guarded {
            let window = window.ok_or_else(|| anyhow!("Android live focus unavailable"))?;
            let armed = call(
                &get(&video, "mailbox"),
                "armGuard",
                &[self.signal(), window.into(), bitmap.0.clone(), get(&frame, "epoch")],
            );
            if armed.ok().and_then(|v| v.as_bool()) != Some(true)
                || !truth(&viewport)
                || get(&viewport, "orientation").as_f64().is_none()
            {
                anyhow::bail!("Android live observation unavailable");
            }
        }
        let display = truth(&viewport).then(|| Display {
            width: number(&viewport, "width"),
            height: number(&viewport, "height"),
            orientation: get(&viewport, "orientation").as_f64().map(|o| o as u32),
        });
        Ok(Some(Frame {
            bitmap,
            display,
            source_bytes: number(&frame, "sourceBytes").max(0.0) as usize,
            source_format: text(&frame, "sourceFormat"),
        }))
    }
}

#[wasm_bindgen]
#[derive(Clone)]
pub struct AndroidCommands {
    host: BrowserHost,
    executor: Rc<Mutex<AndroidExecutor<BrowserHost, BrowserHost>>>,
    /// The executor's view after its latest request: readable while the next one runs
    view: Rc<Cell<Option<phone_use_android::View>>>,
}

#[wasm_bindgen]
impl AndroidCommands {
    #[wasm_bindgen(constructor)]
    pub fn new(options: JsValue) -> Self {
        let host = BrowserHost(Rc::new(HostState {
            options: options.clone(),
            signal: RefCell::new(JsValue::UNDEFINED),
            clipboard_sequence: Cell::new(1),
        }));
        let executor = AndroidExecutor::new(text(&options, "deviceId"), host.clone(), host.clone());
        Self { host, executor: Rc::new(Mutex::new(executor)), view: Rc::new(Cell::new(None)) }
    }

    /// The latest screenshot's coordinate space (`{width, height, nativeWidth, nativeHeight, orientation}`), or null
    #[wasm_bindgen(getter)]
    pub fn view(&self) -> JsValue {
        match self.view.get() {
            Some(v) => json(serde_json::json!({"width":v.width,"height":v.height,"nativeWidth":v.native_width,
                "nativeHeight":v.native_height,"orientation":v.orientation})),
            None => JsValue::NULL,
        }
    }

    /// Answers one `phone_use_protocol::Request` (JSON) in `lang` (`zh`/`en`, the gateway's); failures are `{"kind":"error"}` answers, a cancel through
    /// `signal` rejects before dispatch; after dispatch the executor's structured receipt is preserved.
    /// Requests run one after another: one still finishing after a cancel holds the next back
    pub fn execute(&self, request: JsValue, signal: JsValue, lang: Option<String>) -> Promise {
        let this = self.clone();
        let lang = lang.as_deref().and_then(phone_use_l10n::parse).unwrap_or_else(phone_use_l10n::own_lang);
        future_to_promise(phone_use_l10n::scope(lang, async move {
            abort_check(&signal)?;
            let request: serde_json::Value = serde_wasm(&request)?;
            let mut executor = this.executor.lock().await;
            abort_check(&signal)?;
            *this.host.0.signal.borrow_mut() = signal.clone();
            let cancel = phone_use_android::execution_core::context::CancelHandle::default();
            let following = cancel.clone();
            let listener = wasm_bindgen::closure::Closure::<dyn FnMut()>::new(move || following.cancel());
            if let Some(signal) = signal.dyn_ref::<web_sys::AbortSignal>() {
                signal.add_event_listener_with_callback("abort", listener.as_ref().unchecked_ref())?;
                if signal.aborted() {
                    cancel.cancel();
                }
            }
            executor.set_wait_cancel(cancel.clone());
            let scope = phone_use_android::execution_core::control::InputScope::remote(
                cancel,
                !truth(&get(&signal, "inputBlocked")),
            );
            let guarded_read =
                this.host.requires_live_geometry() && matches!(request["op"].as_str(), Some("observe" | "screenshot"));
            let response = scope.run(executor.handle_json(request)).await;
            if let Some(signal) = signal.dyn_ref::<web_sys::AbortSignal>() {
                let _ = signal.remove_event_listener_with_callback("abort", listener.as_ref().unchecked_ref());
            }
            let timing = executor.take_timing();
            this.view.set(executor.view());
            drop(executor);
            let response = json(serde_json::to_value(&response).map_err(|e| error(e.to_string()))?);
            if guarded_read && text(&response, "kind") != "error" {
                set(&response, "frameGuard", &get(&signal, "frameGuard"));
            }
            // where the time went, for the gateway's log (stage names and milliseconds only)
            if !timing.is_empty() {
                set(&response, "timing", &timing.into());
            }
            Ok(response)
        }))
    }
}

fn serde_wasm(value: &JsValue) -> Result<serde_json::Value, JsValue> {
    let text = js_sys::JSON::stringify(value)?.as_string().unwrap_or_default();
    serde_json::from_str(&text).map_err(|e| error(e.to_string()))
}
