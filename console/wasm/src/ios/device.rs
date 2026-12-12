//! `IosDevice`: the JS/Leptos entry point to the browser iOS stack.
//!
//! ```js
//! const phone = await IosDevice.requestDevice();          // WebUSB chooser (needs a click)
//! phone.onStatus(text => console.log(text));             // "pairing: tap Trust…" etc.
//! const info = await phone.connect();                    // paired + tunnel up (iOS 17+)
//! const png = await phone.screenshotPng();               // Uint8Array
//! ```

use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use js_sys::{Array, Function, Promise, Uint8Array};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::future_to_promise;

use super::pairing::{self, LockdownInfo, MuxProvider};
use super::tunnel::Tunnel;
use super::usb::{self, UsbDevice, UsbPipe};
use super::usbmux::Mux;
use crate::js;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const LOCKDOWN_TIMEOUT: Duration = Duration::from_secs(15);
const TUNNEL_TIMEOUT: Duration = Duration::from_secs(30);
const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_HOST_NAME: &str = "phone-use (browser)";

struct Session {
    pipe: Rc<UsbPipe>,
    provider: MuxProvider,
    info: LockdownInfo,
    tunnel: Option<Tunnel>,
    tunnel_error: Option<String>,
}

impl Session {
    fn alive(&self) -> bool {
        self.provider.mux().closed().is_none()
    }

    async fn shutdown(self) {
        if let Some(t) = self.tunnel {
            t.close().await;
        }
        self.provider.mux().close("disconnected");
        self.pipe.release().await;
    }
}

struct State {
    usb: RefCell<UsbDevice>,
    session: tokio::sync::Mutex<Option<Session>>,
    status: RefCell<Option<Function>>,
}

impl State {
    fn status(&self, text: &str) {
        if let Some(f) = self.status.borrow().as_ref() {
            let _ = f.call1(&JsValue::NULL, &JsValue::from_str(text));
        }
    }
}

/// An iPhone/iPad reached over WebUSB, with usbmux, lockdown and the CoreDevice tunnel running in the page.
#[wasm_bindgen]
pub struct IosDevice {
    state: Rc<State>,
}

async fn within<T, E: std::fmt::Display>(
    limit: Duration,
    what: &str,
    f: impl Future<Output = Result<T, E>>,
) -> Result<T, String> {
    match wasmtimer::tokio::timeout(limit, f).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(format!("{what}: {e}")),
        Err(_) => Err(format!("{what}: timed out after {}s", limit.as_secs())),
    }
}

fn promise<T: Into<JsValue>>(f: impl Future<Output = Result<T, String>> + 'static) -> Promise {
    future_to_promise(async move { f.await.map(Into::into).map_err(js::error) })
}

/// `openSession`'s `wda` option: absent/false/null for the native session
fn wda_options(value: &JsValue) -> Option<phone_use_ios::WdaOptions> {
    if !js::truth(value) {
        return None;
    }
    let mut options = phone_use_ios::WdaOptions::default();
    let port = |key: &str| u16::try_from(js::number(value, key) as i64).ok().filter(|p| *p > 0);
    if let Some(p) = port("port") {
        options.port = p;
    }
    if let Some(p) = port("mjpegPort") {
        options.mjpeg_port = p;
    }
    let wait = js::number(value, "readyWaitMs");
    if wait.is_finite() && wait >= 0.0 && !js::get(value, "readyWaitMs").is_undefined() {
        options.ready_wait = std::time::Duration::from_millis(wait as u64);
    }
    Some(options)
}

fn major(version: &str) -> u32 {
    version.split('.').next().and_then(|m| m.parse().ok()).unwrap_or(0)
}

#[wasm_bindgen]
impl IosDevice {
    fn wrap(usb: UsbDevice) -> Self {
        Self {
            state: Rc::new(State {
                usb: RefCell::new(usb),
                session: tokio::sync::Mutex::new(None),
                status: RefCell::new(None),
            }),
        }
    }

    /// Ask the user to pick an Apple device (WebUSB chooser filtered to vendor 0x05ac). Call from a click.
    #[wasm_bindgen(js_name = requestDevice)]
    pub async fn request_device() -> Result<IosDevice, JsValue> {
        Ok(Self::wrap(usb::request_device().await.map_err(js::error)?))
    }

    /// Apple devices this site may already use, without the chooser (an array of `IosDevice`).
    #[wasm_bindgen(js_name = permittedDevices)]
    pub async fn permitted_devices() -> Result<Array, JsValue> {
        let list = usb::permitted_devices().await.map_err(js::error)?;
        Ok(list.into_iter().map(|d| JsValue::from(Self::wrap(d))).collect())
    }

    /// USB descriptor fields (`vendorId`, `productId`, `serialNumber`, `productName`), available before connecting.
    #[wasm_bindgen(getter)]
    pub fn usb(&self) -> JsValue {
        usb::describe(&self.state.usb.borrow())
    }

    /// `f(text)` is called with progress, e.g. when the user has to tap "Trust" or unlock the phone.
    #[wasm_bindgen(js_name = onStatus)]
    pub fn on_status(&self, f: Option<Function>) {
        *self.state.status.borrow_mut() = f;
    }

    /// Claim the USB interface, start usbmux, pair if needed (the phone shows "Trust This Computer") and, on
    /// iOS 17+, open the CoreDevice tunnel. Resolves to `info()`. Safe to call again after a disconnect or
    /// replug. Options: `{ hostName?: string, tunnel?: boolean }`.
    pub fn connect(&self, options: JsValue) -> Promise {
        let state = self.state.clone();
        let host_name = Some(js::text(&options, "hostName")).filter(|s| !s.is_empty());
        let want_tunnel = js::get(&options, "tunnel").as_bool().unwrap_or(true);
        promise(async move {
            let mut guard = state.session.lock().await;
            if let Some(s) = guard.take() {
                if s.alive() && (s.tunnel.is_some() || !want_tunnel || major(&s.info.product_version) < 17) {
                    let info = info_value(&s);
                    *guard = Some(s);
                    return Ok(info);
                }
                s.shutdown().await;
            }
            let session = open_session(&state, host_name.as_deref().unwrap_or(DEFAULT_HOST_NAME), want_tunnel).await?;
            let info = info_value(&session);
            *guard = Some(session);
            Ok(info)
        })
    }

    /// Connects (pairing if needed) and starts the control session the gateway's requests go to
    /// ([`super::session::IosSession`]). The session opens its own CoreDevice tunnel, so the probe tunnel of
    /// `connect()` is closed first: the phone serves one CoreDeviceProxy at a time.
    ///
    /// `options.wda` (`{port?, mjpegPort?, readyWaitMs?}`, or `true`) drives the phone through the WebDriverAgent
    /// it runs instead, over usbmux (default port 8100): for iOS before 27, which has no native control services.
    #[wasm_bindgen(js_name = openSession)]
    pub fn open_control_session(&self, options: JsValue) -> Promise {
        let state = self.state.clone();
        let host_name = Some(js::text(&options, "hostName")).filter(|s| !s.is_empty());
        let wda = wda_options(&js::get(&options, "wda"));
        let restart = js::get(&js::get(&options, "wda"), "restart");
        future_to_promise(async move {
            let mut guard = state.session.lock().await;
            let reuse = guard.as_ref().is_some_and(Session::alive);
            if !reuse {
                if let Some(s) = guard.take() {
                    s.shutdown().await;
                }
                let s = open_session(&state, host_name.as_deref().unwrap_or(DEFAULT_HOST_NAME), false)
                    .await
                    .map_err(js::error)?;
                *guard = Some(s);
            }
            let s = guard.as_mut().ok_or_else(|| js::error("not connected"))?;
            if let Some(t) = s.tunnel.take() {
                t.close().await;
            }
            let (provider, udid) = (s.provider.clone(), s.info.udid.clone());
            drop(guard);
            state.status("starting the control session");
            let session = match wda {
                Some(options) => super::session::IosSession::open_wda(provider, udid, options, restart).await,
                None => super::session::IosSession::open(provider, udid).await,
            }
            .map_err(js::error)?;
            state.status("ready");
            Ok(session.into())
        })
    }

    /// Connects (pairing if needed) and resolves to an [`super::wda_setup::IosSetup`]: the developer disk image,
    /// app install and background launch WebDriverAgent needs on iOS 17–26, without the control session (which
    /// opens on iOS 27+ only). Like `openSession()`, the probe tunnel of `connect()` is closed first; the setup
    /// opens its own when a call needs it. Options: `{ hostName?: string }`.
    #[wasm_bindgen(js_name = openSetup)]
    pub fn open_setup(&self, options: JsValue) -> Promise {
        let state = self.state.clone();
        let host_name = Some(js::text(&options, "hostName")).filter(|s| !s.is_empty());
        future_to_promise(async move {
            let mut guard = state.session.lock().await;
            if !guard.as_ref().is_some_and(Session::alive) {
                if let Some(s) = guard.take() {
                    s.shutdown().await;
                }
                let s = open_session(&state, host_name.as_deref().unwrap_or(DEFAULT_HOST_NAME), false)
                    .await
                    .map_err(js::error)?;
                *guard = Some(s);
            }
            let s = guard.as_mut().ok_or_else(|| js::error("not connected"))?;
            if let Some(t) = s.tunnel.take() {
                t.close().await;
            }
            let setup = super::wda_setup::IosSetup::new(
                s.provider.clone(),
                s.info.udid.clone(),
                s.info.product_version.clone(),
            );
            Ok(setup.into())
        })
    }

    /// `{ udid, name, productType, productVersion, usb, tunnel: { mtu, services } | null, tunnelError }`.
    pub fn info(&self) -> Promise {
        let state = self.state.clone();
        promise(async move {
            let guard = state.session.lock().await;
            let s = guard.as_ref().filter(|s| s.alive()).ok_or("not connected: call connect() first")?;
            Ok(info_value(s))
        })
    }

    /// RSD services by name: `{ [name]: { port, usesRemoteXpc, serviceVersion } }`.
    pub fn services(&self) -> Promise {
        let state = self.state.clone();
        promise(async move {
            let guard = state.session.lock().await;
            let tunnel = guard.as_ref().and_then(|s| s.tunnel.as_ref()).ok_or("the tunnel is not open")?;
            Ok(js::to_value(&tunnel.services()))
        })
    }

    /// A PNG screenshot (`Uint8Array`) via `com.apple.coredevice.screencaptureservice` (iOS 17+).
    #[wasm_bindgen(js_name = screenshotPng)]
    pub fn screenshot_png(&self) -> Promise {
        let state = self.state.clone();
        promise(async move {
            let mut guard = state.session.lock().await;
            let session = guard.as_mut().filter(|s| s.alive()).ok_or("not connected: call connect() first")?;
            let tunnel = session.tunnel.as_mut().ok_or_else(|| {
                session.tunnel_error.clone().unwrap_or_else(|| "the CoreDevice tunnel is not open".into())
            })?;
            let png = within(SCREENSHOT_TIMEOUT, "screenshot", tunnel.screenshot_png()).await;
            if png.is_err() && !session.alive() {
                *guard = None;
            }
            Ok(Uint8Array::from(png?.as_slice()))
        })
    }

    /// Close the tunnel, usbmux and release the USB interface.
    pub fn disconnect(&self) -> Promise {
        let state = self.state.clone();
        promise(async move {
            if let Some(s) = state.session.lock().await.take() {
                s.shutdown().await;
            }
            Ok(JsValue::UNDEFINED)
        })
    }

    /// Whether the USB session is up (it drops when the cable is pulled).
    #[wasm_bindgen(getter)]
    pub fn connected(&self) -> bool {
        self.state.session.try_lock().map(|g| g.as_ref().is_some_and(Session::alive)).unwrap_or(true)
    }
}

/// The phone the user picked may come back as a new `USBDevice` after a replug: find it by serial number.
async fn claim(state: &State) -> Result<UsbPipe, String> {
    let device = state.usb.borrow().clone();
    match UsbPipe::claim(device.clone()).await {
        Ok(pipe) => Ok(pipe),
        Err(first) => {
            let serial = device.serial_number();
            let again = usb::permitted_devices()
                .await
                .unwrap_or_default()
                .into_iter()
                .find(|d| serial.is_some() && d.serial_number() == serial && *d != device);
            let Some(again) = again else { return Err(first) };
            let pipe = UsbPipe::claim(again.clone()).await?;
            *state.usb.borrow_mut() = again;
            Ok(pipe)
        }
    }
}

async fn open_session(state: &State, host_name: &str, want_tunnel: bool) -> Result<Session, String> {
    state.status("connecting over USB");
    let pipe = Rc::new(claim(state).await?);
    let mux = Mux::new();
    usb::start(pipe.clone(), mux.clone());
    let result = async {
        within(HANDSHAKE_TIMEOUT, "usbmux handshake", mux.ready()).await?;
        let provider = MuxProvider::new(mux.clone());
        let info = within(LOCKDOWN_TIMEOUT, "lockdown", pairing::read_info(&provider)).await?;
        if info.udid.is_empty() {
            return Err("lockdown did not report a UDID".to_string());
        }
        pairing::ensure_paired(&provider, &info.udid, host_name, &|t| state.status(t)).await?;
        let (mut tunnel, mut tunnel_error) = (None, None);
        if want_tunnel && major(&info.product_version) >= 17 {
            state.status("opening the CoreDevice tunnel");
            match within(TUNNEL_TIMEOUT, "CoreDevice tunnel", Tunnel::open(&provider)).await {
                Ok(t) => tunnel = Some(t),
                Err(e) => {
                    state.status(&e);
                    tunnel_error = Some(e);
                }
            }
        } else if want_tunnel {
            tunnel_error = Some(format!("iOS {} has no CoreDevice tunnel (needs iOS 17+)", info.product_version));
        }
        state.status("connected");
        Ok((provider, info, tunnel, tunnel_error))
    }
    .await;
    match result {
        Ok((provider, info, tunnel, tunnel_error)) => Ok(Session { pipe, provider, info, tunnel, tunnel_error }),
        Err(e) => {
            mux.close(&e);
            pipe.release().await;
            Err(e)
        }
    }
}

fn info_value(s: &Session) -> JsValue {
    let v = js::to_value(&s.info);
    js::set(&v, "usb", &usb::describe(&s.pipe.device));
    let tunnel = match &s.tunnel {
        Some(t) => js::obj(&[("mtu", JsValue::from(t.mtu() as u32)), ("services", js::to_value(&t.services()))]),
        None => JsValue::NULL,
    };
    js::set(&v, "tunnel", &tunnel);
    js::set(&v, "tunnelError", &s.tunnel_error.clone().map(JsValue::from).unwrap_or(JsValue::NULL));
    v
}

/// The stored pair record for `udid` (plist bytes), or `null`: lets the caller mirror it to the gateway.
#[wasm_bindgen(js_name = iosPairRecord)]
pub fn ios_pair_record(udid: &str) -> Option<Uint8Array> {
    pairing::get_record(udid).map(|b| Uint8Array::from(b.as_slice()))
}

/// Store a pair record for `udid` (e.g. one mirrored from the gateway) so `connect()` skips the Trust prompt.
#[wasm_bindgen(js_name = iosStorePairRecord)]
pub fn ios_store_pair_record(udid: &str, record: &[u8]) -> Result<(), JsValue> {
    pairing::put_record(udid, record).map_err(js::error)
}

/// Forget the stored pair record for `udid`.
#[wasm_bindgen(js_name = iosForgetPairRecord)]
pub fn ios_forget_pair_record(udid: &str) {
    pairing::delete_record(udid)
}
