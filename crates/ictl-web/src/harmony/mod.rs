//! HarmonyOS NEXT in the page: WebUSB → HDC (ictl-hdc) → executor answering gateway requests.
//!
//! JS entry point (see `browser-control/web/harmony/bridge.mjs`):
//! ```js
//! const harmony = await HarmonyDevice.open(usbDevice, {deviceId, log, signal, onClose});
//! const response = await harmony.execute(request, abortSignal); // ictl_protocol::Response JSON
//! await harmony.close();
//! ```
//! The shape of `execute` matches `AndroidCommands.execute`, so `AndroidRelay` serves kind-14 frames for it.
mod host;
mod usb;

use crate::js::*;
use host::{BrowserHost, load_or_create_key};
use ictl_hdc::{Abort, HdcDevice};
use js_sys::Promise;
use usb::{WebUsb, claim};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{future_to_promise, spawn_local};

/// How long the user has to tap "Allow USB debugging" on the phone.
const HANDSHAKE_TIMEOUT_MS: u64 = 90_000;

type Device = HdcDevice<WebUsb, BrowserHost>;

#[wasm_bindgen]
#[derive(Clone)]
pub struct HarmonyDevice {
    device: Device,
    usb: WebUsb,
}

/// An `Abort` that follows a JS `AbortSignal`; returns the listener to remove afterwards.
fn follow(signal: &JsValue, abort: &Abort) -> JsValue {
    if !truth(signal) {
        return JsValue::UNDEFINED;
    }
    if truth(&get(signal, "aborted")) {
        abort.abort();
        return JsValue::UNDEFINED;
    }
    let a = abort.clone();
    let listener = callback(move |_| {
        a.abort();
        JsValue::UNDEFINED
    });
    let _ =
        call(signal, "addEventListener", &["abort".into(), listener.clone(), json(serde_json::json!({"once":true}))]);
    listener
}

fn unfollow(signal: &JsValue, listener: JsValue) {
    if truth(&listener) {
        let _ = call(signal, "removeEventListener", &["abort".into(), listener]);
    }
}

#[wasm_bindgen]
impl HarmonyDevice {
    /// Claim the HDC interface of a `USBDevice` the user picked, authenticate (the phone may show "Allow USB
    /// debugging"), and resolve to a ready device. `options`: `{deviceId: "harmony:<serial>", log?, signal?,
    /// onClose?}`; `onClose` runs once the USB link is gone.
    pub fn open(usb_device: JsValue, options: JsValue) -> Promise {
        future_to_promise(async move {
            let device_id = text(&options, "deviceId");
            if !device_id.starts_with("harmony:") {
                return Err(error("Invalid HarmonyOS device id"));
            }
            let log = get(&options, "log");
            let host = BrowserHost { log: log.clone() };
            host.log("Claiming usbmux interface");
            let iface = claim(&usb_device).await?;
            host.log("Claimed usbmux interface");
            let usb = WebUsb { device: usb_device, iface };
            let key = match load_or_create_key().await {
                Ok(k) => k,
                Err(e) => {
                    usb.release().await;
                    return Err(error(format!("无法生成 HDC 密钥：{e:#}")));
                }
            };
            let max_packet = usb.iface.max_packet_size;
            let device = HdcDevice::new(device_id, max_packet, key, usb.clone(), host);
            let this = HarmonyDevice { device, usb };
            this.spawn_reader(get(&options, "onClose"));
            let signal = get(&options, "signal");
            let abort = Abort::new();
            let listener = follow(&signal, &abort);
            let connected = this.device.connect(HANDSHAKE_TIMEOUT_MS, &abort).await;
            unfollow(&signal, listener);
            if let Err(e) = connected {
                this.shutdown(&format!("{e:#}")).await;
                return Err(error(format!("{e:#}")));
            }
            Ok(this.into())
        })
    }

    /// Answer one `ictl_protocol::Request` (JSON object); resolves to the `ictl_protocol::Response` JSON object.
    /// Errors are returned as `{"kind":"error"}`, except cancellation through `signal`, which rejects.
    pub fn execute(&self, request: JsValue, signal: JsValue) -> Promise {
        let this = self.clone();
        future_to_promise(async move {
            abort_check(&signal)?;
            let text = js_sys::JSON::stringify(&request)?.as_string().unwrap_or_default();
            let request: serde_json::Value =
                serde_json::from_str(&text).map_err(|e| error(format!("Invalid HarmonyOS request: {e}")))?;
            let abort = Abort::new();
            let listener = follow(&signal, &abort);
            let response = this.device.execute(request, &abort).await;
            unfollow(&signal, listener);
            abort_check(&signal)?;
            Ok(json(response))
        })
    }

    #[wasm_bindgen(getter, js_name = deviceId)]
    pub fn device_id(&self) -> String {
        self.device.device_id().to_owned()
    }

    #[wasm_bindgen(getter, js_name = deviceName)]
    pub fn device_name(&self) -> String {
        self.device.device_name()
    }

    #[wasm_bindgen(getter)]
    pub fn closed(&self) -> bool {
        self.device.is_closed()
    }

    /// Fail pending commands, release the interface and close the `USBDevice`.
    pub fn close(&self) -> Promise {
        let this = self.clone();
        future_to_promise(async move {
            this.shutdown("HarmonyOS session closed").await;
            Ok(JsValue::UNDEFINED)
        })
    }
}

impl HarmonyDevice {
    async fn shutdown(&self, reason: &str) {
        self.device.fail(reason);
        self.usb.release().await;
    }

    /// Bulk-IN pump: every chunk goes to the HDC session until the device or the session closes.
    fn spawn_reader(&self, on_close: JsValue) {
        let this = self.clone();
        spawn_local(async move {
            let reason = loop {
                if this.device.is_closed() {
                    break None;
                }
                match this.usb.read().await {
                    Ok(Some(chunk)) if !chunk.is_empty() => {
                        if let Err(e) = this.device.feed(&chunk).await {
                            break Some(format!("HarmonyOS HDC protocol error: {e:#}"));
                        }
                    }
                    Ok(_) => {}
                    Err(e) => break Some(format!("鸿蒙 USB 连接已断开：{e:#}")),
                }
            };
            if let Some(reason) = reason
                && !this.device.is_closed()
            {
                this.device.host().log(&reason);
                this.shutdown(&reason).await;
            }
            if on_close.is_function() {
                let _ = apply(&on_close, &JsValue::UNDEFINED, &[]);
            }
        });
    }
}
