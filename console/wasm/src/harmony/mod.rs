//! HarmonyOS NEXT in the page: WebUSB → HDC (phone-use-harmony) → executor answering gateway requests.
//!
//! JS entry point (see `console/web/harmony/bridge.mjs`):
//! ```js
//! const harmony = await HarmonyDevice.open(usbDevice, {deviceId, log, signal, onClose});
//! const response = await harmony.execute(request, abortSignal); // phone_use_protocol::Response JSON
//! await harmony.close();
//! ```
//! The shape of `execute` matches `AndroidCommands.execute`, so `AndroidRelay` serves kind-14 frames for it.
mod host;
mod live;
mod usb;

use crate::frame_guard::{self, ScreenWatch};
use crate::js::*;
use host::{BrowserHost, load_or_create_key};
use js_sys::Promise;
use phone_use_harmony::{Abort, HdcDevice, Host, UNAUTHORIZED_STATUS};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use usb::{WebUsb, claim, clear_halts, find_hdc_interface};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{future_to_promise, spawn_local};

/// How long the user has to tap "Allow USB debugging" on the phone.
const HANDSHAKE_TIMEOUT_MS: u64 = 120_000;
/// Pause between handshakes while the phone shows "Allow USB debugging?" (each one resends our key, which the phone
/// may answer with its dialog again: not too often, so the user has time to tap).
const UNAUTHORIZED_RETRY_MS: u64 = 5_000;
/// A USB transfer that failed before the phone answered (a pipe left broken by an earlier session): reopen the device
/// and try again this many times, within this long, before reporting the error.
const USB_RECOVERIES: u32 = 2;
const USB_RECOVERY_WINDOW_MS: f64 = 10_000.0;
/// Clear the endpoint halts only after this many handshakes in a row failed on a USB transfer error: a phone's hdcd
/// drops its pending transfers on a CLEAR_FEATURE(HALT) and resets its USB function, so clearing a healthy pipe
/// breaks the very first write (seen on a real phone: 5 of 5 handshakes failed with clearHalt on every claim).
const CLEAR_HALT_AFTER_TRANSFER_ERRORS: u32 = 2;

/// The user never allowed it; the last attempt's error tells when it was something else (USB, driver).
fn unauthorized_timeout(last: &str) -> String {
    format!(
        "鸿蒙手机一直没有允许 USB 调试：请在手机弹窗点击「允许」（没看到弹窗就拔插数据线）后重新连接。最后一次：{last}"
    )
}

/// After a pause, the phone's HDC `USBDevice` again: the same object if it is still listed, else the one with the
/// same serial number (a phone that reset its USB function comes back as a new device). Polls until `deadline`.
async fn wait_for_device(
    host: &BrowserHost,
    serial: &str,
    previous: &JsValue,
    pause_ms: u64,
    deadline: f64,
    abort: &Abort,
) -> Option<JsValue> {
    let mut pause = pause_ms;
    loop {
        let mut waited = 0;
        while waited < pause {
            if abort.is_aborted() || now() >= deadline {
                return None;
            }
            host.sleep(250).await;
            waited += 250;
        }
        if let Some(found) = find_device(serial, previous).await {
            return Some(found);
        }
        pause = 1_000;
    }
}

async fn find_device(serial: &str, previous: &JsValue) -> Option<JsValue> {
    let usb = get(&get(&global(), "navigator"), "usb");
    let list = js_sys::Array::from(&invoke(&usb, "getDevices", &[]).await.ok()?);
    let same_serial = |d: &JsValue| text(d, "serialNumber").trim_end_matches('\0') == serial;
    if let Some(same) = list.iter().find(|d| d == previous) {
        return Some(same);
    }
    list.iter().find(|d| same_serial(d) && find_hdc_interface(d).is_some())
}

type Device = HdcDevice<WebUsb, BrowserHost>;

#[wasm_bindgen]
#[derive(Clone)]
pub struct HarmonyDevice {
    watch: ScreenWatch,
    requests: Rc<futures_util::lock::Mutex<()>>,
    // Serialize channel creation and retirement so a stop followed by USB
    // close cannot strand a capture loop that was waiting for its next frame.
    live_channel: Rc<futures_util::lock::Mutex<Option<u32>>>,
    device: Device,
    usb: WebUsb,
    /// The page's `onClose`, armed once the handshake succeeded: a pipe that breaks during the handshake is
    /// handled by `open` (reopen, retry), not reported as an unplugged phone.
    on_close: Rc<RefCell<JsValue>>,
    /// The live screen's generation: a loop draws while it is the current one
    live: Rc<Cell<u32>>,
}

struct GuardedHdc<'a>(&'a Device, &'a Abort);
impl frame_guard::Device for GuardedHdc<'_> {
    async fn context(&mut self) -> Option<String> {
        self.0.frame_guard_context(self.1).await
    }
    async fn observed_app(&mut self, before: &str) -> Option<String> {
        self.0.observed_app(before, self.1).await
    }
    async fn request(&mut self, request: serde_json::Value) -> JsValue {
        json(self.0.execute(request, self.1).await)
    }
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
    ///
    /// A phone that doesn't trust the page's key yet answers "unauthorized" and asks the user; the session keeps
    /// waiting, and the phone finishes the authentication on it once the user allows it (it ignores any other
    /// handshake meanwhile). Should the USB link break while it asks, the device is found again (it can come back
    /// as a new `USBDevice`) and a fresh session opened, until the user allows it or the time is up.
    pub fn open(usb_device: JsValue, options: JsValue) -> Promise {
        future_to_promise(async move {
            let device_id = text(&options, "deviceId");
            let Some(serial) = device_id.strip_prefix("harmony:").map(str::to_owned) else {
                return Err(error("Invalid HarmonyOS device id"));
            };
            let log = get(&options, "log");
            let host = BrowserHost { log: log.clone() };
            let key = load_or_create_key().await.map_err(|e| error(format!("无法生成 HDC 密钥：{e:#}")))?;
            let signal = get(&options, "signal");
            let abort = Abort::new();
            let listener = follow(&signal, &abort);
            let deadline = now() + HANDSHAKE_TIMEOUT_MS as f64;
            let mut usb_device = usb_device;
            // the phone said "unauthorized" at least once: it is showing (or showed) its dialog
            let mut asked = false;
            let mut recoveries = 0;
            // handshakes in a row that failed on a USB transfer error (not on the phone's answer)
            let mut transfer_errors = 0;
            let result = loop {
                host.log("Claiming usbmux interface");
                let mut from_connect = false;
                let reason: String = match claim(&usb_device).await {
                    Ok(iface) => {
                        host.log("Claimed usbmux interface");
                        // a halt left by an earlier session (on Windows it may survive closing the device) is only
                        // cleared when reopening alone didn't help: clearing a healthy pipe resets the phone's USB
                        let halts = if transfer_errors >= CLEAR_HALT_AFTER_TRANSFER_ERRORS {
                            clear_halts(&usb_device, &iface).await
                        } else {
                            "no clearHalt".to_owned()
                        };
                        host.log(&format!(
                            "HDC interface {} alt {} ep in={} out={} packet={} (device {:04x}:{:04x} serial={}); {halts}",
                            iface.interface_number,
                            iface.alternate_setting,
                            iface.ep_in,
                            iface.ep_out,
                            iface.max_packet_size,
                            number(&usb_device, "vendorId") as u32,
                            number(&usb_device, "productId") as u32,
                            text(&usb_device, "serialNumber"),
                        ));
                        let usb = WebUsb { device: usb_device.clone(), iface };
                        let device = HdcDevice::new(
                            device_id.clone(),
                            usb.iface.max_packet_size,
                            key.clone(),
                            usb.clone(),
                            host.clone(),
                        );
                        let this = HarmonyDevice {
                            watch: ScreenWatch::default(),
                            requests: Default::default(),
                            live_channel: Default::default(),
                            device,
                            usb,
                            on_close: Rc::new(RefCell::new(JsValue::UNDEFINED)),
                            live: Rc::new(Cell::new(0)),
                        };
                        this.spawn_reader();
                        let remaining = (deadline - now()).max(1.0) as u64;
                        match this.device.connect(remaining, &abort).await {
                            Ok(()) => {
                                *this.on_close.borrow_mut() = get(&options, "onClose");
                                // the handshake may only name it "localhost": ask for its marketing name
                                this.device.load_product_name(&abort).await;
                                break Ok(this);
                            }
                            Err(e) => {
                                from_connect = true;
                                if this.device.was_refused() {
                                    this.shutdown(&format!("{e:#}")).await;
                                    break Err(format!("{e:#}"));
                                }
                                let unauthorized = this.device.was_unauthorized();
                                asked |= unauthorized;
                                transfer_errors = if unauthorized { 0 } else { transfer_errors + 1 };
                                this.shutdown(&format!("{e:#}")).await;
                                format!("{e:#}")
                            }
                        }
                    }
                    // the phone is re-plugging its USB function: claiming the stale device fails
                    Err(e) => {
                        let _ = invoke(&usb_device, "close", &[]).await;
                        message(&e)
                    }
                };
                if abort.is_aborted() {
                    break Err("连接已取消".to_owned());
                }
                if asked {
                    // the USB link broke while the phone asked "Allow USB debugging": reconnect until allowed
                    if now() >= deadline {
                        break Err(unauthorized_timeout(&reason));
                    }
                    host.status(UNAUTHORIZED_STATUS);
                    host.log(&format!("HarmonyOS not authorized yet, reconnecting: {reason}"));
                    match wait_for_device(&host, &serial, &usb_device, UNAUTHORIZED_RETRY_MS, deadline, &abort).await {
                        Some(found) => usb_device = found,
                        None if abort.is_aborted() => break Err("连接已取消".to_owned()),
                        None => break Err(unauthorized_timeout(&reason)),
                    }
                } else if from_connect && recoveries < USB_RECOVERIES {
                    // the handshake itself failed (a broken pipe): reopen the device and try again, briefly
                    recoveries += 1;
                    host.log(&format!("HarmonyOS USB transfer failed, reopening the device: {reason}"));
                    let window = deadline.min(now() + USB_RECOVERY_WINDOW_MS);
                    match wait_for_device(&host, &serial, &usb_device, 1_000, window, &abort).await {
                        Some(found) => usb_device = found,
                        None if abort.is_aborted() => break Err("连接已取消".to_owned()),
                        None => break Err(reason),
                    }
                } else {
                    // anything else (no HDC interface, interface taken by hdc…) is reported as is
                    break Err(reason);
                }
            };
            unfollow(&signal, listener);
            match result {
                Ok(this) => Ok(this.into()),
                Err(e) => Err(error(e)),
            }
        })
    }

    /// Answer one `phone_use_protocol::Request` (JSON object); resolves to the `phone_use_protocol::Response` JSON object.
    /// Pre-dispatch cancellation rejects; once the executor returns, preserve its structured response.
    pub fn execute(&self, request: JsValue, signal: JsValue) -> Promise {
        let this = self.clone();
        future_to_promise(async move {
            abort_check(&signal)?;
            // Keep the local recheck and the following action under the same permit.
            let _permit = this.requests.lock().await;
            abort_check(&signal)?;
            let text = js_sys::JSON::stringify(&request)?.as_string().unwrap_or_default();
            let request: serde_json::Value =
                serde_json::from_str(&text).map_err(|e| error(format!("Invalid HarmonyOS request: {e}")))?;
            let abort = Abort::new();
            let listener = follow(&signal, &abort);
            let cancel = phone_use_android::execution_core::context::CancelHandle::default();
            let following = cancel.clone();
            let control_listener = wasm_bindgen::closure::Closure::<dyn FnMut()>::new(move || following.cancel());
            if truth(&signal) {
                call(&signal, "addEventListener", &["abort".into(), control_listener.as_ref().clone()])?;
            }
            let scope = phone_use_android::execution_core::control::InputScope::remote(
                cancel,
                !truth(&get(&signal, "inputBlocked")),
            );
            let response = scope.run(this.watch.run(&mut GuardedHdc(&this.device, &abort), request, &signal)).await;
            if truth(&signal) {
                let _ = call(&signal, "removeEventListener", &["abort".into(), control_listener.as_ref().clone()]);
            }
            unfollow(&signal, listener);
            Ok(response)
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

    /// Draw the phone's screen on `canvas` continuously, as Android's video: one stream of frames the phone
    /// captures back to back (see [`phone_use_harmony::live`]), else, where that can't run, one screenshot after another.
    /// Frames are scaled on the phone to the screenshot size, so the canvas is in the coordinates requests use.
    /// Resolves once the first frame is drawn. `on_size(width, height)` runs when the canvas size changes,
    /// `on_end()` when the frames stop by themselves (not by `stopLive`), `on_stats(fps, mode)` (optional) every
    /// few seconds.
    #[wasm_bindgen(js_name = startLive)]
    pub fn start_live(&self, canvas: JsValue, on_size: JsValue, on_end: JsValue, on_stats: JsValue) -> Promise {
        let this = self.clone();
        let generation = this.live.get().wrapping_add(1);
        this.watch.reset();
        this.live.set(generation);
        future_to_promise(async move {
            live::start(this, generation, canvas, on_size, on_end, on_stats).await.map_err(error)?;
            Ok(JsValue::UNDEFINED)
        })
    }

    #[wasm_bindgen(js_name = stopLive)]
    pub fn stop_live(&self) -> Promise {
        self.watch.reset();
        let generation = self.live.get().wrapping_add(1);
        self.live.set(generation);
        let this = self.clone();
        future_to_promise(async move {
            this.retire_live(generation).await?;
            Ok(JsValue::UNDEFINED)
        })
    }

    /// Fail pending commands, release the interface and close the `USBDevice`.
    pub fn close(&self) -> Promise {
        self.watch.reset();
        let this = self.clone();
        let generation = this.live.get().wrapping_add(1);
        this.live.set(generation);
        future_to_promise(async move {
            let _ = this.retire_live(generation).await;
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
    fn spawn_reader(&self) {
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
            let on_close = this.on_close.borrow().clone();
            if on_close.is_function() {
                let _ = apply(&on_close, &JsValue::UNDEFINED, &[]);
            }
        });
    }
}
