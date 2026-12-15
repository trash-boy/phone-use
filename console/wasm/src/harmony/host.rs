//! Browser side of [`phone_use_harmony::Host`]: timers, clock, JPEG downscaling (createImageBitmap + OffscreenCanvas) and the
//! HDC host key (WebCrypto-generated, kept in localStorage like `~/.harmony/hdckey`).
use super::usb::js_err;
use crate::js::*;
use anyhow::{Result, anyhow, bail};
use js_sys::{Array, Promise, Uint8Array};
use phone_use_harmony::{HdcKeypair, Host, Rect};
use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::JsFuture;

/// Largest JPEG handed to the gateway (same budget as the Android executor; the relay frame limit is 1 MiB of JSON).
const MAX_JPEG_BYTES: f64 = 480.0 * 1024.0;
const KEY_STORAGE: &str = "ictl.harmony.hdcKey.v1";

/// `setTimeout` as a future that clears its timer when dropped, so a finished command leaves no pending timeout
/// behind (each shell command races one).
pub(super) struct Sleep {
    fut: JsFuture,
    timer: JsValue,
}

impl Sleep {
    pub(super) fn new(ms: f64) -> Self {
        let mut timer = JsValue::UNDEFINED;
        let promise = Promise::new(&mut |resolve, _| {
            timer = global_call("setTimeout", &[resolve.into(), ms.into()]).unwrap_or_default();
        });
        Self { fut: JsFuture::from(promise), timer }
    }
}

impl Future for Sleep {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        Pin::new(&mut self.fut).poll(cx).map(|_| ())
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        clear_timer(&self.timer);
    }
}

#[derive(Clone)]
pub struct BrowserHost {
    pub log: JsValue,
}

impl BrowserHost {
    pub fn log(&self, message: &str) {
        if self.log.is_function() {
            let _ = apply(&self.log, &JsValue::UNDEFINED, &[message.into()]);
        }
    }
}

impl Host for BrowserHost {
    fn sleep(&self, ms: u64) -> impl Future<Output = ()> {
        Sleep::new(ms as f64)
    }
    fn now_ms(&self) -> f64 {
        now()
    }
    async fn render_jpeg(&self, jpeg: Vec<u8>, source: Rect, width: u32, height: u32) -> Result<Vec<u8>> {
        render(jpeg, source, width, height).await.map_err(js_err)
    }
    fn trace(&self, message: &str) {
        self.log(message);
    }
    fn status(&self, message: &str) {
        // `BrowserClient` turns these stable keys into progress text.
        if message.contains("允许 USB 调试") {
            self.log("Android authorization");
        }
        self.log(message);
    }
}

async fn render(jpeg: Vec<u8>, s: Rect, width: u32, height: u32) -> Result<Vec<u8>, JsValue> {
    let bytes = Uint8Array::from(jpeg.as_slice());
    let blob = ctor("Blob", &[Array::of1(&bytes).into(), json(serde_json::json!({"type":"image/jpeg"}))])?;
    let bitmap = resolved(global_call("createImageBitmap", &[blob])?).await?;
    let result = async {
        let canvas = ctor("OffscreenCanvas", &[width.into(), height.into()])?;
        let context = call(&canvas, "getContext", &["2d".into()])?;
        if !truth(&context) {
            return Err(error("Screenshot canvas unavailable"));
        }
        set(&context, "imageSmoothingQuality", &"high".into());
        let mut args = vec![bitmap.clone()];
        args.extend([s.x, s.y, s.width, s.height].map(JsValue::from_f64));
        args.extend([0.into(), 0.into(), width.into(), height.into()]);
        call(&context, "drawImage", &args)?;
        let mut blob = JsValue::UNDEFINED;
        for quality in [0.78, 0.65, 0.5, 0.35] {
            blob =
                invoke(&canvas, "convertToBlob", &[obj(&[("type", "image/jpeg".into()), ("quality", quality.into())])])
                    .await?;
            if number(&blob, "size") <= MAX_JPEG_BYTES {
                break;
            }
        }
        if number(&blob, "size") > MAX_JPEG_BYTES {
            return Err(error("HarmonyOS screenshot exceeds relay limit"));
        }
        Ok(Uint8Array::new(&invoke(&blob, "arrayBuffer", &[]).await?).to_vec())
    }
    .await;
    let _ = call(&bitmap, "close", &[]);
    result
}

fn storage() -> JsValue {
    // Throws in some sandboxed contexts; treat as no storage (a new key per session, the phone asks again).
    js_sys::Reflect::get(&global(), &"localStorage".into()).unwrap_or(JsValue::NULL)
}

/// The persisted HDC host key, or a new RSA-3072 key (WebCrypto keygen, which is native-speed) saved for next time so
/// the phone does not ask "Allow USB debugging" again.
pub async fn load_or_create_key() -> Result<HdcKeypair> {
    let store = storage();
    if truth(&store)
        && let Some(pem) = call(&store, "getItem", &[KEY_STORAGE.into()]).ok().and_then(|v| v.as_string())
        && let Ok(key) = HdcKeypair::from_pkcs8_pem(&pem)
    {
        return Ok(key);
    }
    let key = generate().await?;
    if truth(&store) {
        let _ = call(&store, "setItem", &[KEY_STORAGE.into(), key.to_pkcs8_pem()?.into()]);
    }
    Ok(key)
}

async fn generate() -> Result<HdcKeypair> {
    let subtle = get(&get(&global(), "crypto"), "subtle");
    if !truth(&subtle) {
        // Only reachable outside a secure context, where WebUSB is unavailable anyway.
        return HdcKeypair::generate(phone_use_harmony::proto::RSA_KEY_BITS);
    }
    let algorithm = obj(&[
        ("name", "RSA-PSS".into()),
        ("modulusLength", (phone_use_harmony::proto::RSA_KEY_BITS as u32).into()),
        ("publicExponent", Uint8Array::from(&[1u8, 0, 1][..]).into()),
        ("hash", "SHA-512".into()),
    ]);
    let usages = Array::of2(&"sign".into(), &"verify".into());
    let pair = invoke(&subtle, "generateKey", &[algorithm, true.into(), usages.into()]).await.map_err(js_err)?;
    let der = invoke(&subtle, "exportKey", &["pkcs8".into(), get(&pair, "privateKey")]).await.map_err(js_err)?;
    let der = Uint8Array::new(&der).to_vec();
    if der.is_empty() {
        bail!("WebCrypto returned an empty HDC key");
    }
    HdcKeypair::from_pkcs8_der(&der).map_err(|e| anyhow!("import WebCrypto HDC key: {e:#}"))
}
