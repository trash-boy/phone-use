//! The page's iOS control session: the WebUSB usbmux provider ([`super::pairing::MuxProvider`]) handed to
//! `phone_use_ios_device::Device`, driven by `phone_use_ios::IosExecutor`. The gateway's kind-14 requests come here as JSON and
//! leave as `phone_use_protocol::Response` JSON; nothing but those (and small JPEGs) crosses the WAN.
//!
//! Before iOS 27 the phone has no services to do that natively: the session is then driven through a
//! WebDriverAgent the phone already runs (`phone_use_ios::WdaExecutor`, HTTP over the same usbmux), opened with
//! [`IosSession::open_wda`]. Requests, status and close are the same for both; the live view uses HEVC or WDA MJPEG.
use super::pairing::MuxProvider;
use crate::{
    frame_guard::{self, ScreenWatch},
    js,
};
use js_sys::{Promise, Uint8Array, Uint8ClampedArray};
use phone_use_ios::{
    Bitmap, CaptureFrame, CaptureSurface, Crop, ImageCodec, IosExecutor, LocalFuture, WdaExecutor, WdaOptions,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    time::Duration,
};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::future_to_promise;

/// [`ImageCodec`] on the browser's own image pipeline: `createImageBitmap` decodes off the main thread,
/// `OffscreenCanvas` scales with high-quality smoothing and encodes JPEG natively
struct BrowserCodec;

fn canvas(w: u32, h: u32) -> Result<(JsValue, JsValue), String> {
    let canvas = js::ctor("OffscreenCanvas", &[w.into(), h.into()]).map_err(|e| js::message(&e))?;
    let ctx = js::call(&canvas, "getContext", &["2d".into()]).map_err(|e| js::message(&e))?;
    if !js::truth(&ctx) {
        return Err("no 2D canvas in this browser".into());
    }
    Ok((canvas, ctx))
}

// One private, immutable capture. Keep the source in the browser instead of
// downloading a full RGBA frame to WASM and immediately uploading it again.
struct Surface {
    source: JsValue,
    context: JsValue,
    size: (u32, u32),
}
impl Drop for Surface {
    fn drop(&mut self) {
        js::set(&self.source, "width", &0.into());
    }
}
impl Surface {
    fn new(w: u32, h: u32) -> Result<Self, String> {
        if w == 0 || h == 0 {
            return Err("Empty iOS image".into());
        }
        let (source, context) = canvas(w, h)?;
        Ok(Self { source, context, size: (w, h) })
    }
    fn freeze(input: &JsValue, w: u32, h: u32) -> Result<CaptureFrame, String> {
        let surface = Self::new(w, h)?;
        js::call(&surface.context, "drawImage", &[input.clone(), 0.into(), 0.into(), w.into(), h.into()])
            .map_err(|e| js::message(&e))?;
        Ok(CaptureFrame::Surface(Box::new(surface)))
    }
}
impl CaptureSurface for Surface {
    fn size(&self) -> (u32, u32) {
        self.size
    }
    fn pixels(&self) -> Result<Bitmap, String> {
        let (width, height) = self.size;
        let data = js::call(&self.context, "getImageData", &[0.into(), 0.into(), width.into(), height.into()])
            .map_err(|e| js::message(&e))?;
        let rgba = js::get(&data, "data").dyn_into::<Uint8ClampedArray>().map_err(|_| "Invalid iOS pixels")?.to_vec();
        if rgba.len() as u64 != u64::from(width) * u64::from(height) * 4 {
            return Err("Unexpected iOS pixel count".into());
        }
        Ok(Bitmap { width, height, rgba })
    }
    fn jpeg(&self, crop: Crop, out: (u32, u32), quality: u8) -> LocalFuture<'_, Result<Vec<u8>, String>> {
        Box::pin(async move {
            let err = |e: JsValue| js::message(&e);
            let src = self.source.clone();
            let (w, h) = (out.0.max(1), out.1.max(1));
            let (dst, ctx) = canvas(w, h)?;
            js::set(&ctx, "imageSmoothingQuality", &"high".into());
            let args = [src, crop.x.into(), crop.y.into(), crop.width.into(), crop.height.into()]
                .into_iter()
                .chain([0u32, 0, w, h].map(JsValue::from))
                .collect::<Vec<_>>();
            js::call(&ctx, "drawImage", &args).map_err(err)?;
            let options = js::obj(&[("type", "image/jpeg".into()), ("quality", (f64::from(quality) / 100.0).into())]);
            let blob = js::invoke(&dst, "convertToBlob", &[options]).await.map_err(err)?;
            Ok(Uint8Array::new(&js::invoke(&blob, "arrayBuffer", &[]).await.map_err(err)?).to_vec())
        })
    }
}

impl ImageCodec for BrowserCodec {
    fn decode_capture<'a>(&'a self, png: &'a [u8]) -> LocalFuture<'a, Result<CaptureFrame, String>> {
        Box::pin(async move {
            let mime = if png.starts_with(&[0xff, 0xd8]) { "image/jpeg" } else { "image/png" };
            let image = crate::image::Bitmap::decode(png, mime).await.map_err(|e| js::message(&e))?;
            Surface::freeze(image.js(), image.width() as u32, image.height() as u32)
        })
    }
    fn decode_png<'a>(&'a self, png: &'a [u8]) -> LocalFuture<'a, Result<Bitmap, String>> {
        Box::pin(async move { self.decode_capture(png).await?.into_pixels() })
    }
    fn encode_jpeg<'a>(
        &'a self,
        image: &'a Bitmap,
        crop: Crop,
        out: (u32, u32),
        quality: u8,
    ) -> LocalFuture<'a, Result<Vec<u8>, String>> {
        Box::pin(async move {
            let err = |e: JsValue| js::message(&e);
            let pixels = Uint8ClampedArray::from(image.rgba.as_slice());
            let data = js::ctor("ImageData", &[pixels.into(), image.width.into(), image.height.into()]).map_err(err)?;
            let surface = Surface::new(image.width, image.height)?;
            js::call(&surface.context, "putImageData", &[data, 0.into(), 0.into()]).map_err(err)?;
            surface.jpeg(crop, out, quality).await
        })
    }
    fn decodes_video(&self) -> bool {
        js::truth(&js::get(&js::global(), "VideoDecoder"))
    }
    fn video_frame<'a>(
        &'a self,
        feed: &'a phone_use_ios_device::ScreenFeed,
    ) -> LocalFuture<'a, Result<Option<Bitmap>, String>> {
        Box::pin(async move { self.capture_video(feed).await?.map(CaptureFrame::into_pixels).transpose() })
    }
    fn capture_video<'a>(
        &'a self,
        feed: &'a phone_use_ios_device::ScreenFeed,
    ) -> LocalFuture<'a, Result<Option<CaptureFrame>, String>> {
        Box::pin(async move {
            let Some(mut frames) = feed.subscribe() else { return Err("screen video stopped".into()) };
            feed.request_keyframe();
            // the phone answers a keyframe request within a few hundred ms (it spaces them 300 ms apart)
            let deadline = phone_use_runtime::Instant::now() + KEYFRAME_WAIT;
            let (data, codec) = loop {
                let left = deadline.saturating_duration_since(phone_use_runtime::Instant::now());
                match phone_use_runtime::time::timeout(left, frames.recv()).await {
                    Err(_) => return Ok(None),
                    Ok(Ok(f)) if f.key => {
                        if let Some(codec) = phone_use_ios_device::hevc_codec(&f.data) {
                            break (f.data, codec);
                        }
                    }
                    Ok(Ok(_)) => {}
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => feed.request_keyframe(),
                    Ok(Err(_)) => return Err("screen video stopped".into()),
                }
            };
            decode_keyframe(&data, &codec).await.map(Some)
        })
    }
}

/// How long a screenshot waits for the video's keyframe before taking the PNG
const KEYFRAME_WAIT: Duration = Duration::from_millis(1500);

/// Freeze one decoded HEVC keyframe before closing the WebCodecs frame.
async fn decode_keyframe(data: &[u8], codec: &str) -> Result<CaptureFrame, String> {
    let err = |e: JsValue| js::message(&e);
    let (tx, rx) = tokio::sync::oneshot::channel::<Result<CaptureFrame, String>>();
    let tx = Rc::new(std::cell::RefCell::new(Some(tx)));
    let output = {
        let tx = tx.clone();
        js::callback(move |frame: JsValue| {
            let result = Surface::freeze(
                &frame,
                js::number(&frame, "displayWidth") as u32,
                js::number(&frame, "displayHeight") as u32,
            );
            let _ = js::call(&frame, "close", &[]);
            if let Some(tx) = tx.borrow_mut().take() {
                let _ = tx.send(result);
            }
            JsValue::UNDEFINED
        })
    };
    let error = {
        let tx = tx.clone();
        js::callback(move |e: JsValue| {
            if let Some(tx) = tx.borrow_mut().take() {
                let _ = tx.send(Err(format!("video decoder: {}", js::message(&e))));
            }
            JsValue::UNDEFINED
        })
    };
    let decoder = js::ctor("VideoDecoder", &[js::obj(&[("output", output), ("error", error)])]).map_err(err)?;
    let run = async {
        js::call(&decoder, "configure", &[js::obj(&[("codec", codec.into()), ("optimizeForLatency", true.into())])])
            .map_err(err)?;
        let chunk = js::ctor(
            "EncodedVideoChunk",
            &[js::obj(&[("type", "key".into()), ("timestamp", 0.into()), ("data", Uint8Array::from(data).into())])],
        )
        .map_err(err)?;
        js::call(&decoder, "decode", &[chunk]).map_err(err)?;
        // flush makes the decoder give the frame out now instead of waiting for the next
        let _ = js::invoke(&decoder, "flush", &[]).await;
        match phone_use_runtime::time::timeout(Duration::from_secs(2), rx).await {
            Ok(Ok(r)) => r,
            _ => Err("the video decoder gave no frame".into()),
        }
    }
    .await;
    if js::get(&decoder, "state").as_string().as_deref() != Some("closed") {
        let _ = js::call(&decoder, "close", &[]);
    }
    run
}

/// What drives the phone: its own services (iOS 27+) or a WebDriverAgent it runs (before). One per session, never
/// moved: the size difference doesn't matter
#[allow(clippy::large_enum_variant)]
enum Executor {
    Native(IosExecutor),
    Wda(WdaExecutor),
}

struct GuardedIos<'a>(&'a mut Executor, phone_use_ios::Abort);
impl frame_guard::Device for GuardedIos<'_> {
    async fn observation_context(&mut self) -> Option<String> {
        match self.0 {
            Executor::Native(e) => e.frame_guard_context().await,
            Executor::Wda(e) => e.observation_context().await,
        }
    }
    async fn context(&mut self) -> Option<String> {
        match self.0 {
            Executor::Native(e) => e.frame_guard_context().await,
            Executor::Wda(e) => e.frame_guard_context().await,
        }
    }
    async fn observed_app(&mut self, before: &str) -> Option<String> {
        match self.0 {
            Executor::Native(e) => e.observed_app(before).await,
            Executor::Wda(e) => e.observed_app(before).await,
        }
    }
    async fn request(&mut self, request: serde_json::Value) -> JsValue {
        self.0.handle_json(request, self.1.clone()).await
    }
}

impl Executor {
    /// The request's `Response`, as a JS value
    async fn handle_json(&mut self, value: serde_json::Value, abort: phone_use_ios::Abort) -> JsValue {
        match self {
            Self::Native(e) => {
                let response = js::to_value(&e.handle_json_with_abort(value, abort).await);
                // where the time went, for the gateway's log (stage names and milliseconds only)
                let timing = e.take_timing();
                if !timing.is_empty() {
                    js::set(&response, "timing", &timing.into());
                }
                response
            }
            Self::Wda(e) => {
                let response = js::to_value(&e.handle_json_with_abort(value, abort).await);
                let timing = e.take_timing();
                if !timing.is_empty() {
                    js::set(&response, "timing", &timing.into());
                }
                response
            }
        }
    }

    fn status(&self) -> serde_json::Value {
        match self {
            Self::Native(e) => e.status(),
            Self::Wda(e) => e.status(),
        }
    }

    fn set_live_viewers(&mut self, n: usize) {
        match self {
            Self::Native(e) => e.set_live_viewers(n),
            Self::Wda(e) => e.set_live_viewers(n),
        }
    }

    fn next_maintenance(&self) -> Option<phone_use_runtime::Instant> {
        match self {
            Self::Native(e) => e.next_maintenance(),
            Self::Wda(e) => e.next_maintenance(),
        }
    }

    async fn maintain(&mut self) {
        match self {
            Self::Native(e) => e.maintain().await,
            Self::Wda(e) => e.maintain().await,
        }
    }

    /// Asks the phone again whether control works (WDA: `/status` within `wait`); whether it is ready
    async fn prepare(&mut self, wait: Duration) -> bool {
        match self {
            Self::Native(e) => e.prepare().await,
            Self::Wda(e) => e.wait_ready(wait).await,
        }
    }

    async fn close(self) {
        match self {
            Self::Native(e) => e.close().await,
            Self::Wda(e) => e.close().await,
        }
    }

    fn native(&mut self) -> Result<&mut IosExecutor, JsValue> {
        match self {
            Self::Native(e) => Ok(e),
            Self::Wda(_) => Err(js::error(
                "this session runs through WebDriverAgent (before iOS 27): no developer disk image or live video here",
            )),
        }
    }
}

type Shared = Rc<tokio::sync::Mutex<Option<Executor>>>;

/// How long the live view waits for WDA's next MJPEG frame before opening the stream again (WDA sends frames while
/// a client is connected, a still screen included)
const MJPEG_STALL: Duration = Duration::from_secs(5);

/// The live view of a WDA phone: WDA's MJPEG stream on a usbmux connection of its own, each JPEG drawn on the canvas
/// as it comes. A frame arriving while the last is still being decoded is skipped, so the picture never falls
/// behind the phone. iPhone frames stay portrait when the interface turns (`fast_stream`): then the live view ends
/// and the page goes back to screenshots, which are turned upright
struct WdaLive {
    watch: ScreenWatch,
    canvas: JsValue,
    on_size: JsValue,
    on_end: JsValue,
    executor: Shared,
    alive: Rc<Cell<bool>>,
    live: Rc<Cell<u32>>,
    generation: u32,
    points: Rc<Cell<Option<(f64, f64)>>>,
}

type MjpegFrames = phone_use_ios::MjpegStream<Box<dyn idevice::ReadWrite>>;

impl WdaLive {
    fn current(&self) -> bool {
        self.alive.get() && self.live.get() == self.generation
    }

    async fn run(self, transport: phone_use_ios::DeviceTransport, mut stream: MjpegFrames) {
        let ctx = js::call(&self.canvas, "getContext", &["2d".into()]).unwrap_or(JsValue::NULL);
        let size = Rc::new(Cell::new((0u32, 0u32)));
        let drawing = Rc::new(Cell::new(false));
        let turned = Rc::new(Cell::new(false));
        let mut reopened = false;
        while self.current() && !turned.get() && js::truth(&ctx) {
            let jpeg = match phone_use_runtime::time::timeout(MJPEG_STALL, stream.next_frame()).await {
                Ok(Ok(jpeg)) => {
                    reopened = false;
                    jpeg
                }
                // stalled or broken: one new stream, then give up (back to screenshots)
                _ if !reopened && self.current() => {
                    self.watch.reset();
                    reopened = true;
                    match transport.mjpeg_stream().await {
                        Ok(s) => {
                            stream = s;
                            continue;
                        }
                        Err(_) => break,
                    }
                }
                _ => break,
            };
            if turned.get() {
                break;
            }
            if drawing.get() {
                continue;
            }
            drawing.set(true);
            let (canvas, ctx, size, drawing, turned) =
                (self.canvas.clone(), ctx.clone(), size.clone(), drawing.clone(), turned.clone());
            let watch = self.watch.clone();
            let (on_size, points, live, generation) =
                (self.on_size.clone(), self.points.clone(), self.live.clone(), self.generation);
            wasm_bindgen_futures::spawn_local(async move {
                let drawn = async {
                    let bytes = Uint8Array::from(jpeg.as_slice());
                    let blob = js::ctor(
                        "Blob",
                        &[js_sys::Array::of1(&bytes).into(), js::obj(&[("type", "image/jpeg".into())])],
                    )?;
                    let bitmap = js::resolved(js::global_call("createImageBitmap", &[blob])?).await?;
                    let (w, h) = (js::number(&bitmap, "width") as u32, js::number(&bitmap, "height") as u32);
                    // fast_stream on a real iPhone may keep portrait pixels after the device turns.
                    // Device points are authoritative: fall back to an upright screenshot, never rewrite
                    // them from the MJPEG dimensions (the phone picture can be sideways inside the frame).
                    if super::live::wda_frame_turned(points.get(), (w, h)) {
                        if live.get() == generation {
                            watch.reset();
                        }
                        turned.set(true);
                    } else if live.get() == generation {
                        if size.get() != (w, h) {
                            size.set((w, h));
                            js::set(&canvas, "width", &w.into());
                            js::set(&canvas, "height", &h.into());
                            if on_size.is_function() {
                                let _ = js::apply(&on_size, &JsValue::NULL, &[w.into(), h.into()]);
                            }
                        }
                        if js::call(&ctx, "drawImage", &[bitmap.clone(), 0.into(), 0.into(), w.into(), h.into()])
                            .is_ok()
                        {
                            js::set(&canvas, "__ictlFrameAt", &js::now().into());
                            watch.publish(&canvas);
                        }
                    }
                    let _ = js::call(&bitmap, "close", &[]);
                    Ok::<(), JsValue>(())
                }
                .await;
                if let Err(e) = drawn {
                    web_sys::console::warn_2(&"iOS live frame not drawn".into(), &e);
                }
                drawing.set(false);
            });
        }
        if self.live.get() == self.generation {
            self.watch.reset();
            if let Some(e) = self.executor.lock().await.as_mut() {
                e.set_live_viewers(0);
            }
            if self.alive.get() && self.on_end.is_function() {
                let _ = js::apply(&self.on_end, &JsValue::NULL, &[]);
            }
        }
    }
}

/// One phone under control in this page: answers the gateway's requests
#[wasm_bindgen]
pub struct IosSession {
    watch: ScreenWatch,
    executor: Shared,
    health: Rc<RefCell<JsValue>>,
    alive: Rc<Cell<bool>>,
    /// bumped by every start/stop of the live view: a running viewer loop exits when it changes
    live: Rc<Cell<u32>>,
    /// The screen in points at the latest request: the live view maps gestures through it
    points: Rc<Cell<Option<(f64, f64)>>>,
}

struct AbortRestart(JsValue);
impl Drop for AbortRestart {
    fn drop(&mut self) {
        let _ = js::call(&self.0, "abort", &[]);
    }
}

fn publish_health(health: &RefCell<JsValue>, executor: &Executor) {
    let callback = health.borrow().clone();
    if callback.is_function() {
        let _ = js::apply(&callback, &JsValue::NULL, &[js::json(executor.status())]);
    }
}

/// `status()["screen"]` as `(width, height)` points
fn screen_points(e: &Executor) -> Option<(f64, f64)> {
    let status = e.status();
    Some((status["screen"]["width"].as_f64()?, status["screen"]["height"].as_f64()?))
}

impl IosSession {
    pub(crate) async fn open(provider: MuxProvider, udid: String) -> Result<IosSession, String> {
        let device = phone_use_ios_device::Device::with_provider(udid, Arc::new(provider));
        let executor = IosExecutor::open(device, Box::new(BrowserCodec)).await?;
        Ok(Self::start(Executor::Native(executor)))
    }

    /// The session through the WebDriverAgent the phone runs (before iOS 27), reached over usbmux on
    /// `options.port`. Waits up to `options.ready_wait` for it; a WDA that doesn't answer yet leaves the session
    /// in `error` (see `status()`), looked for again every couple of seconds and by the next request
    pub(crate) async fn open_wda(
        provider: MuxProvider,
        udid: String,
        options: WdaOptions,
        restart: JsValue,
    ) -> Result<IosSession, String> {
        let device = phone_use_ios_device::Device::with_provider(udid, Arc::new(provider));
        let mut executor = WdaExecutor::open(device, Box::new(BrowserCodec), options).await?;
        if restart.is_function() {
            executor.set_restart(Box::new(move || {
                let restart = restart.clone();
                Box::pin(async move {
                    let controller = AbortRestart(js::ctor("AbortController", &[]).map_err(|e| js::message(&e))?);
                    let signal = js::get(&controller.0, "signal");
                    let value = js::apply(&restart, &JsValue::NULL, &[signal]).map_err(|e| js::message(&e))?;
                    wasm_bindgen_futures::JsFuture::from(Promise::resolve(&value))
                        .await
                        .map_err(|e| js::message(&e))?;
                    Ok(())
                })
            }));
        }
        Ok(Self::start(Executor::Wda(executor)))
    }

    fn start(executor: Executor) -> IosSession {
        let points = screen_points(&executor);
        let session = IosSession {
            watch: ScreenWatch::default(),
            executor: Rc::new(tokio::sync::Mutex::new(Some(executor))),
            health: Rc::new(RefCell::new(JsValue::UNDEFINED)),
            alive: Rc::new(Cell::new(true)),
            live: Rc::new(Cell::new(0)),
            points: Rc::new(Cell::new(points)),
        };
        session.maintain_loop();
        session
    }

    /// Closes the idle HID session (and the video it carries) when it's due; re-prepares a phone in error
    fn maintain_loop(&self) {
        let (executor, alive, health, points) =
            (self.executor.clone(), self.alive.clone(), self.health.clone(), self.points.clone());
        wasm_bindgen_futures::spawn_local(async move {
            while alive.get() {
                let wait = {
                    let guard = executor.lock().await;
                    let Some(e) = guard.as_ref() else { break };
                    e.next_maintenance().map_or(Duration::from_secs(1), |at| {
                        at.saturating_duration_since(phone_use_runtime::Instant::now()).max(Duration::from_millis(50))
                    })
                };
                phone_use_runtime::time::sleep(wait.min(Duration::from_secs(1))).await;
                if let Some(e) = executor.lock().await.as_mut() {
                    e.maintain().await;
                    points.set(screen_points(e).or(points.get()));
                    publish_health(&health, e);
                }
            }
        });
    }
}

#[wasm_bindgen]
impl IosSession {
    /// Publishes the current health and every subsequent request/maintenance health snapshot.
    #[wasm_bindgen(js_name = onHealth)]
    pub fn on_health(&self, callback: JsValue) -> Promise {
        *self.health.borrow_mut() = callback;
        let (executor, health) = (self.executor.clone(), self.health.clone());
        future_to_promise(async move {
            if let Some(e) = executor.lock().await.as_ref() {
                publish_health(&health, e);
            }
            Ok(JsValue::UNDEFINED)
        })
    }

    /// Runs one gateway request (`{op, …}` as JSON, optionally with `lang`/`watched`) and resolves to the
    /// `phone_use_protocol::Response` JSON. Requests run one at a time, in order. An aborted `signal` before the start
    /// skips it; a running one stops before the next input (sent actions cannot be undone)
    pub fn execute(&self, request: JsValue, signal: JsValue) -> Promise {
        let watch = self.watch.clone();
        let (executor, points, health) = (self.executor.clone(), self.points.clone(), self.health.clone());
        future_to_promise(async move {
            js::abort_check(&signal)?;
            let value: serde_json::Value =
                serde_wasm_bindgen::from_value(request).map_err(|e| js::error(format!("bad request: {e}")))?;
            let mut guard = executor.lock().await;
            js::abort_check(&signal)?;
            let e = guard.as_mut().ok_or_else(|| js::error("iOS session closed"))?;
            let abort = phone_use_ios::Abort::new();
            let following = abort.clone();
            let listener = wasm_bindgen::closure::Closure::<dyn FnMut()>::new(move || following.cancel());
            if js::truth(&signal) {
                js::call(&signal, "addEventListener", &["abort".into(), listener.as_ref().clone()])?;
            }
            let scope = phone_use_android::execution_core::control::InputScope::remote(
                abort.core_cancel(),
                !js::truth(&js::get(&signal, "inputBlocked")),
            );
            let response = scope.run(watch.run(&mut GuardedIos(e, abort), value, &signal)).await;
            if js::truth(&signal) {
                let _ = js::call(&signal, "removeEventListener", &["abort".into(), listener.as_ref().clone()]);
            }
            publish_health(&health, e);
            points.set(screen_points(e).or(points.get()));
            Ok(response)
        })
    }

    /// Mounts the developer disk image if the phone has none (iOS 27 offers its accessibility, screenshot and HID
    /// services only with it; it is gone after every restart). The page can't reach Apple or GitHub itself:
    /// `fetch_file(path)` resolves to the bytes of a file of the cryptex DDI's Restore directory
    /// (`BuildManifest.plist` and the payloads it names) and `sign_tss(body)` to the text the TSS controller
    /// answers that XML body with, both through the gateway. `on_mount()` (optional) is called when a mount starts.
    /// Resolves to the mounted version, or `null` when one was mounted already
    #[wasm_bindgen(js_name = ensureDdi)]
    pub fn ensure_ddi(&self, fetch_file: JsValue, sign_tss: JsValue, on_mount: JsValue) -> Promise {
        let executor = self.executor.clone();
        future_to_promise(async move {
            let fetch = move |path: String| {
                let fetch_file = fetch_file.clone();
                async move {
                    let bytes =
                        js::resolved(js::apply(&fetch_file, &JsValue::UNDEFINED, &[path.clone().into()])?).await?;
                    Ok::<_, JsValue>(Uint8Array::new(&bytes).to_vec())
                }
            };
            let assets = async {
                let _ = js::apply(&on_mount, &JsValue::UNDEFINED, &[]);
                let manifest = fetch("BuildManifest.plist".into()).await.map_err(|e| js::message(&e))?;
                phone_use_ios_device::Cryptex1Assets::load_with(&manifest, |path| {
                    let fetch = fetch.clone();
                    async move {
                        fetch(path).await.map_err(|e| idevice::IdeviceError::UnexpectedResponse(js::message(&e)))
                    }
                })
                .await
                .map_err(|e| format!("developer disk image files: {e}"))
            };
            let sign = |request: phone_use_ios_device::TSSRequest| async move {
                let body = Uint8Array::from(request.body().as_slice());
                let reply = js::resolved(
                    js::apply(&sign_tss, &JsValue::UNDEFINED, &[body.into()]).map_err(|e| js::message(&e))?,
                )
                .await
                .map_err(|e| js::message(&e))?;
                phone_use_ios_device::TSSRequest::parse_response(&reply.as_string().unwrap_or_default())
                    .map_err(|e| e.to_string())
            };
            let mut guard = executor.lock().await;
            let e = guard.as_mut().ok_or_else(|| js::error("iOS session closed"))?.native()?;
            match e.ensure_ddi(assets, sign).await {
                Ok(version) => Ok(version.map_or(JsValue::NULL, JsValue::from)),
                Err(message) => Err(js::error(message)),
            }
        })
    }

    /// Tries again to get control working (after the user enabled UI Automation, trusted the developer, …), for up
    /// to `wait_ms` on a WDA session; resolves to whether it is ready
    pub fn prepare(&self, wait_ms: u32) -> Promise {
        let executor = self.executor.clone();
        future_to_promise(async move {
            let mut guard = executor.lock().await;
            let e = guard.as_mut().ok_or_else(|| js::error("iOS session closed"))?;
            Ok(JsValue::from_bool(e.prepare(Duration::from_millis(wait_ms.into())).await))
        })
    }

    /// Local human action. Gateway task recovery only calls status/observe, never this method.
    #[wasm_bindgen(js_name = retryWda)]
    pub fn retry_wda(&self) -> Promise {
        let executor = self.executor.clone();
        let health = self.health.clone();
        future_to_promise(async move {
            let mut guard = executor.lock().await;
            let Some(e) = guard.as_mut() else {
                return Err(js::error("iOS session closed"));
            };
            let retried = match e {
                Executor::Wda(e) => e.retry_wda(),
                Executor::Native(_) => false,
            };
            publish_health(&health, e);
            Ok(JsValue::from_bool(retried))
        })
    }

    /// `{platform, native, state: ready|preparing|error, error, info, screen, hid, viewers}`; a WDA session adds
    /// `wda: true`, `problem` (`unreachable`, `automation_passcode`, `not_ready`, `stuck`, or null) and `port`
    pub fn status(&self) -> Promise {
        let executor = self.executor.clone();
        future_to_promise(async move {
            let guard = executor.lock().await;
            Ok(guard.as_ref().map_or(JsValue::NULL, |e| js::json(e.status())))
        })
    }

    /// How many people watch the live screen: while someone does, the HID session and its video stay open
    #[wasm_bindgen(js_name = setLiveViewers)]
    pub fn set_live_viewers(&self, n: u32) -> Promise {
        let executor = self.executor.clone();
        future_to_promise(async move {
            if let Some(e) = executor.lock().await.as_mut() {
                e.set_live_viewers(n as usize);
            }
            Ok(JsValue::UNDEFINED)
        })
    }

    /// Shows the phone's own screen video (hardware HEVC from the HID session's media stream) on `canvas`,
    /// decoded by WebCodecs in this page: ~60 fps, nothing crosses the WAN. Resolves once the decoder is
    /// configured; rejects if the browser can't decode HEVC (then fall back to screenshots).
    /// `on_size(width, height)` (optional) is called when the picture size changes, `on_end()` (optional) if the
    /// video stops by itself (not by `stopLive`). Rejects on a WDA session.
    /// The screen in points (`{width, height}`, as turned at the latest request), or null before the first:
    /// the live view's gestures map through it
    #[wasm_bindgen(getter)]
    pub fn view(&self) -> JsValue {
        match self.points.get() {
            Some((width, height)) => js::json(serde_json::json!({"width": width, "height": height})),
            None => JsValue::NULL,
        }
    }

    #[wasm_bindgen(js_name = startLive)]
    pub fn start_live(&self, canvas: JsValue, on_size: JsValue, on_end: JsValue) -> Promise {
        let (executor, alive, live) = (self.executor.clone(), self.alive.clone(), self.live.clone());
        let points = self.points.clone();
        let watch = self.watch.clone();
        watch.reset();
        let generation = live.get().wrapping_add(1);
        live.set(generation);
        future_to_promise(async move {
            let wda = match executor.lock().await.as_mut() {
                Some(Executor::Wda(e)) => {
                    let status = e.status();
                    if let (Some(w), Some(h)) =
                        (status["screen"]["width"].as_f64(), status["screen"]["height"].as_f64())
                    {
                        points.set(Some((w, h)));
                    }
                    e.set_live_viewers(1);
                    Some(e.live_transport())
                }
                _ => None,
            };
            if let Some(transport) = wda {
                let stream = match transport.mjpeg_stream().await {
                    Ok(stream) => stream,
                    Err(e) => {
                        if let Some(e) = executor.lock().await.as_mut() {
                            e.set_live_viewers(0);
                        }
                        return Err(js::error(format!("WDA 视频流打不开：{e}")));
                    }
                };
                let live = WdaLive { watch, canvas, on_size, on_end, executor, alive, live, generation, points };
                wasm_bindgen_futures::spawn_local(live.run(transport, stream));
                return Ok(JsValue::UNDEFINED);
            }
            if !js::truth(&js::get(&js::global(), "VideoDecoder")) {
                return Err(js::error("这个浏览器不支持 WebCodecs 视频解码"));
            }
            let feed = {
                let mut guard = executor.lock().await;
                let session = guard.as_mut().ok_or_else(|| js::error("iOS session closed"))?;
                points.set(screen_points(session).or(points.get()));
                let e = session.native()?;
                e.set_live_viewers(1);
                e.screen_feed().await.map_err(js::error)?
            };
            let mut frames = feed.subscribe().ok_or_else(|| js::error("screen video stopped"))?;
            feed.request_keyframe();
            let ctx = js::call(&canvas, "getContext", &["2d".into()])?;
            let size = Rc::new(Cell::new((0u32, 0u32)));
            let output = {
                let (watch, live) = (watch.clone(), live.clone());
                let (canvas, ctx, size, on_size) = (canvas.clone(), ctx.clone(), size.clone(), on_size.clone());
                js::callback(move |frame: JsValue| {
                    if live.get() != generation {
                        let _ = js::call(&frame, "close", &[]);
                        return JsValue::UNDEFINED;
                    }
                    let (w, h) =
                        (js::number(&frame, "displayWidth") as u32, js::number(&frame, "displayHeight") as u32);
                    if size.get() != (w, h) {
                        size.set((w, h));
                        js::set(&canvas, "width", &w.into());
                        js::set(&canvas, "height", &h.into());
                        if on_size.is_function() {
                            let _ = js::apply(&on_size, &JsValue::NULL, &[w.into(), h.into()]);
                        }
                    }
                    if js::call(&ctx, "drawImage", &[frame.clone(), 0.into(), 0.into(), w.into(), h.into()]).is_ok() {
                        js::set(&canvas, "__ictlFrameAt", &js::now().into());
                        watch.publish(&canvas);
                    } else {
                        watch.reset();
                    }
                    let _ = js::call(&frame, "close", &[]);
                    JsValue::UNDEFINED
                })
            };
            let failed = Rc::new(Cell::new(false));
            let error = {
                let failed = failed.clone();
                let (watch, live) = (watch.clone(), live.clone());
                js::callback(move |e| {
                    if live.get() == generation {
                        watch.reset();
                    }
                    web_sys::console::warn_2(&"iOS live video decoder error".into(), &e);
                    failed.set(true);
                    JsValue::UNDEFINED
                })
            };
            // a decoder that failed is closed for good: the loop makes a new one
            let make =
                move || js::ctor("VideoDecoder", &[js::obj(&[("output", output.clone()), ("error", error.clone())])]);
            let mut decoder = make()?;
            let (live_loop, executor_loop) = (live.clone(), executor.clone());
            wasm_bindgen_futures::spawn_local(async move {
                let mut configured = false;
                // frames were dropped: the deltas until the next keyframe refer to pictures the decoder lacks
                let mut need_key = false;
                let mut timestamp = 0f64;
                while alive.get() && live_loop.get() == generation {
                    let frame = match phone_use_runtime::time::timeout(Duration::from_secs(2), frames.recv()).await {
                        Err(_) => {
                            feed.request_keyframe();
                            continue;
                        }
                        Ok(Ok(f)) => f,
                        Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                            // fell behind: drop to the next keyframe
                            need_key = true;
                            feed.request_keyframe();
                            continue;
                        }
                        Ok(Err(_)) => break, // the media stream stopped (HID session closed)
                    };
                    if failed.get() {
                        let _ = js::call(&decoder, "close", &[]);
                        decoder = match make() {
                            Ok(d) => d,
                            Err(_) => break,
                        };
                        failed.set(false);
                        configured = false;
                    }
                    if need_key {
                        if !frame.key {
                            continue;
                        }
                        need_key = false;
                    }
                    if !configured {
                        if !frame.key {
                            continue;
                        }
                        let Some(codec) = phone_use_ios_device::hevc_codec(&frame.data) else { continue };
                        let config = js::obj(&[("codec", codec.into()), ("optimizeForLatency", true.into())]);
                        if js::call(&decoder, "configure", &[config]).is_err() {
                            break;
                        }
                        configured = true;
                    }
                    // a decoder that queues up is behind the phone: skip to the next keyframe
                    if js::number(&decoder, "decodeQueueSize") > 4.0 && !frame.key {
                        need_key = true;
                        feed.request_keyframe();
                        continue;
                    }
                    timestamp += 16_666.0;
                    let chunk = js::ctor(
                        "EncodedVideoChunk",
                        &[js::obj(&[
                            ("type", if frame.key { "key" } else { "delta" }.into()),
                            ("timestamp", timestamp.into()),
                            ("data", Uint8Array::from(frame.data.as_slice()).into()),
                        ])],
                    );
                    if let Ok(chunk) = chunk {
                        let _ = js::call(&decoder, "decode", &[chunk]);
                    }
                }
                let _ = js::call(&decoder, "close", &[]);
                if live_loop.get() == generation {
                    watch.reset();
                    if let Some(e) = executor_loop.lock().await.as_mut() {
                        e.set_live_viewers(0);
                    }
                    // stopped by itself (the media stream or the decoder): the page goes back to screenshots
                    if on_end.is_function() {
                        let _ = js::apply(&on_end, &JsValue::NULL, &[]);
                    }
                }
            });
            Ok(JsValue::UNDEFINED)
        })
    }

    /// Stops the live view; the HID session (and its video) then closes after its idle time
    #[wasm_bindgen(js_name = stopLive)]
    pub fn stop_live(&self) -> Promise {
        self.watch.reset();
        let (executor, live) = (self.executor.clone(), self.live.clone());
        live.set(live.get().wrapping_add(1));
        future_to_promise(async move {
            if let Some(e) = executor.lock().await.as_mut() {
                e.set_live_viewers(0);
            }
            Ok(JsValue::UNDEFINED)
        })
    }

    pub fn close(&self) -> Promise {
        self.watch.reset();
        let (executor, alive) = (self.executor.clone(), self.alive.clone());
        self.live.set(self.live.get().wrapping_add(1));
        future_to_promise(async move {
            alive.set(false);
            if let Some(e) = executor.lock().await.take() {
                e.close().await;
            }
            Ok(JsValue::UNDEFINED)
        })
    }
}
