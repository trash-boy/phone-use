//! The page's iOS control session: the WebUSB usbmux provider ([`super::pairing::MuxProvider`]) handed to
//! `ictl_device::Device`, driven by `ictl_ios::IosExecutor`. The gateway's kind-14 requests come here as JSON and
//! leave as `ictl_protocol::Response` JSON; nothing but those (and small JPEGs) crosses the WAN.
use super::pairing::MuxProvider;
use crate::js;
use ictl_ios::{Bitmap, Crop, ImageCodec, IosExecutor, LocalFuture};
use js_sys::{Promise, Uint8Array, Uint8ClampedArray};
use std::{cell::Cell, rc::Rc, sync::Arc, time::Duration};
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

impl ImageCodec for BrowserCodec {
    fn decode_png<'a>(&'a self, png: &'a [u8]) -> LocalFuture<'a, Result<Bitmap, String>> {
        Box::pin(async move {
            let bitmap = crate::image::Bitmap::decode(png, "image/png").await.map_err(|e| js::message(&e))?;
            let (w, h) = (bitmap.width() as u32, bitmap.height() as u32);
            let (_canvas, ctx) = canvas(w, h)?;
            js::call(&ctx, "drawImage", &[bitmap.js().clone(), 0.into(), 0.into()]).map_err(|e| js::message(&e))?;
            let data = js::call(&ctx, "getImageData", &[0.into(), 0.into(), w.into(), h.into()])
                .map_err(|e| js::message(&e))?;
            let rgba = Uint8ClampedArray::from(js::get(&data, "data")).to_vec();
            Ok(Bitmap { width: w, height: h, rgba })
        })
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
            let (src, src_ctx) = canvas(image.width, image.height)?;
            js::call(&src_ctx, "putImageData", &[data, 0.into(), 0.into()]).map_err(err)?;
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

type Shared = Rc<tokio::sync::Mutex<Option<IosExecutor>>>;

/// One phone under control in this page: answers the gateway's requests
#[wasm_bindgen]
pub struct IosSession {
    executor: Shared,
    alive: Rc<Cell<bool>>,
}

impl IosSession {
    pub(crate) async fn open(provider: MuxProvider, udid: String) -> Result<IosSession, String> {
        let device = ictl_device::Device::with_provider(udid, Arc::new(provider));
        let executor = IosExecutor::open(device, Box::new(BrowserCodec)).await?;
        let session =
            IosSession { executor: Rc::new(tokio::sync::Mutex::new(Some(executor))), alive: Rc::new(Cell::new(true)) };
        session.maintain_loop();
        Ok(session)
    }

    /// Closes the idle HID session (and the video it carries) when it's due; re-prepares a phone in error
    fn maintain_loop(&self) {
        let (executor, alive) = (self.executor.clone(), self.alive.clone());
        wasm_bindgen_futures::spawn_local(async move {
            while alive.get() {
                let wait = {
                    let guard = executor.lock().await;
                    let Some(e) = guard.as_ref() else { break };
                    e.next_maintenance().map_or(Duration::from_secs(1), |at| {
                        at.saturating_duration_since(ictl_rt::Instant::now()).max(Duration::from_millis(50))
                    })
                };
                ictl_rt::time::sleep(wait.min(Duration::from_secs(1))).await;
                if let Some(e) = executor.lock().await.as_mut() {
                    e.maintain().await;
                }
            }
        });
    }
}

#[wasm_bindgen]
impl IosSession {
    /// Runs one gateway request (`{op, …}` as JSON, optionally with `lang`/`watched`) and resolves to the
    /// `ictl_protocol::Response` JSON. Requests run one at a time, in order. An aborted `signal` before the start
    /// skips it; a running one finishes (actions on a phone can't be half-undone)
    pub fn execute(&self, request: JsValue, signal: JsValue) -> Promise {
        let executor = self.executor.clone();
        future_to_promise(async move {
            js::abort_check(&signal)?;
            let value: serde_json::Value =
                serde_wasm_bindgen::from_value(request).map_err(|e| js::error(format!("bad request: {e}")))?;
            let mut guard = executor.lock().await;
            js::abort_check(&signal)?;
            let e = guard.as_mut().ok_or_else(|| js::error("iOS session closed"))?;
            let response = e.handle_json(value).await;
            Ok(js::to_value(&response))
        })
    }

    /// `{platform, native, state: ready|preparing|error, error, info, screen, hid, viewers}`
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

    pub fn close(&self) -> Promise {
        let (executor, alive) = (self.executor.clone(), self.alive.clone());
        future_to_promise(async move {
            alive.set(false);
            if let Some(e) = executor.lock().await.take() {
                e.close().await;
            }
            Ok(JsValue::UNDEFINED)
        })
    }
}
