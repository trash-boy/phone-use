//! WebUSB access to an iPhone's usbmux interface, and the pump between it and [`Mux`].
//!
//! web-sys only exposes WebUSB behind `--cfg=web_sys_unstable_apis`, which would have to be set for every
//! build of the workspace; the handful of calls needed here are bound directly instead. Interface selection
//! and claiming follow v1's device-install flow: vendor 0x05ac, the vendor-specific interface with
//! class 255 / subclass 254 / protocol 2, preferring the active configuration, two claim attempts per
//! candidate with a release/close in between.

use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::rc::Rc;
use std::task::Poll;

use futures_util::StreamExt;
use futures_util::stream::FuturesOrdered;
use js_sys::{Array, Object, Promise, Uint8Array};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

use super::usbmux::Mux;
use crate::js;

pub const APPLE_VENDOR_ID: u16 = 0x05ac;
const USBMUX_CLASS: u8 = 255;
const USBMUX_SUBCLASS: u8 = 254;
const USBMUX_PROTOCOL: u8 = 2;
/// Bulk-IN transfers kept queued, and the size of each. A transfer completes at the end of each usbmux
/// packet (short packet), so the size only has to exceed the largest packet (64 KiB); several in flight
/// keep the endpoint busy while the page handles the previous one.
const IN_FLIGHT: usize = 6;
const IN_TRANSFER: u32 = 128 * 1024;
/// Bulk-OUT transfers queued before waiting for one to complete.
const OUT_IN_FLIGHT: usize = 6;

#[wasm_bindgen]
extern "C" {
    /// `USBDevice` (WebUSB).
    #[wasm_bindgen(js_name = USBDevice)]
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub type UsbDevice;
    #[wasm_bindgen(method, getter)]
    fn opened(this: &UsbDevice) -> bool;
    #[wasm_bindgen(method, getter, js_name = vendorId)]
    pub fn vendor_id(this: &UsbDevice) -> u16;
    #[wasm_bindgen(method, getter, js_name = productId)]
    pub fn product_id(this: &UsbDevice) -> u16;
    #[wasm_bindgen(method, getter, js_name = serialNumber)]
    pub fn serial_number(this: &UsbDevice) -> Option<String>;
    #[wasm_bindgen(method, getter, js_name = productName)]
    pub fn product_name(this: &UsbDevice) -> Option<String>;
    #[wasm_bindgen(method, getter)]
    fn configuration(this: &UsbDevice) -> JsValue;
    #[wasm_bindgen(method, getter)]
    fn configurations(this: &UsbDevice) -> Array;
    #[wasm_bindgen(method)]
    fn open(this: &UsbDevice) -> Promise;
    #[wasm_bindgen(method)]
    fn close(this: &UsbDevice) -> Promise;
    #[wasm_bindgen(method, js_name = selectConfiguration)]
    fn select_configuration(this: &UsbDevice, value: u8) -> Promise;
    #[wasm_bindgen(method, js_name = claimInterface)]
    fn claim_interface(this: &UsbDevice, number: u8) -> Promise;
    #[wasm_bindgen(method, js_name = releaseInterface)]
    fn release_interface(this: &UsbDevice, number: u8) -> Promise;
    #[wasm_bindgen(method, js_name = selectAlternateInterface)]
    fn select_alternate_interface(this: &UsbDevice, number: u8, alternate: u8) -> Promise;
    #[wasm_bindgen(method, js_name = clearHalt)]
    fn clear_halt(this: &UsbDevice, direction: &str, endpoint: u8) -> Promise;
    #[wasm_bindgen(method, js_name = transferIn)]
    fn transfer_in(this: &UsbDevice, endpoint: u8, length: u32) -> Promise;
    #[wasm_bindgen(method, js_name = transferOut)]
    fn transfer_out(this: &UsbDevice, endpoint: u8, data: &Uint8Array) -> Promise;
}

fn usb() -> Result<JsValue, String> {
    let navigator = js::get(&js_sys::global(), "navigator");
    let usb = js::get(&navigator, "usb");
    if usb.is_undefined() || usb.is_null() {
        return Err("WebUSB is not available in this browser (use Chrome or Edge over HTTPS)".into());
    }
    Ok(usb)
}

fn js_err(e: JsValue) -> String {
    let m = js::text(&e, "message");
    if m.is_empty() { e.as_string().unwrap_or_else(|| "WebUSB request failed".into()) } else { m }
}

async fn wait(p: Promise) -> Result<JsValue, String> {
    JsFuture::from(p).await.map_err(js_err)
}

/// Show the browser's device chooser, filtered to Apple devices. Needs a user gesture.
pub async fn request_device() -> Result<UsbDevice, String> {
    let usb = usb()?;
    let filter = js::obj(&[("vendorId", JsValue::from(APPLE_VENDOR_ID))]);
    let options = js::obj(&[("filters", Array::of1(&filter).into())]);
    let device = js::invoke(&usb, "requestDevice", &[options]).await.map_err(js_err)?;
    Ok(device.unchecked_into())
}

/// Apple devices this origin was already granted (no chooser needed), e.g. after a replug or reload.
pub async fn permitted_devices() -> Result<Vec<UsbDevice>, String> {
    let usb = usb()?;
    let list = js::invoke(&usb, "getDevices", &[]).await.map_err(js_err)?;
    Ok(Array::from(&list)
        .iter()
        .map(JsCast::unchecked_into::<UsbDevice>)
        .filter(|d| d.vendor_id() == APPLE_VENDOR_ID)
        .collect())
}

#[derive(Clone, Debug)]
struct Candidate {
    configuration: u8,
    interface: u8,
    alternate: u8,
    ep_in: u8,
    ep_out: u8,
    out_packet_size: u32,
}

fn u8_of(v: &JsValue, key: &str) -> u8 {
    js::number(v, key) as u8
}

fn candidates_in(config: &JsValue) -> Vec<Candidate> {
    let mut out = Vec::new();
    let value = u8_of(config, "configurationValue");
    for iface in Array::from(&js::get(config, "interfaces")).iter() {
        let number = u8_of(&iface, "interfaceNumber");
        for alt in Array::from(&js::get(&iface, "alternates")).iter() {
            if u8_of(&alt, "interfaceClass") != USBMUX_CLASS
                || u8_of(&alt, "interfaceSubclass") != USBMUX_SUBCLASS
                || u8_of(&alt, "interfaceProtocol") != USBMUX_PROTOCOL
            {
                continue;
            }
            let endpoints: Vec<JsValue> = Array::from(&js::get(&alt, "endpoints")).iter().collect();
            let find =
                |dir: &str| endpoints.iter().find(|e| js::text(e, "direction") == dir && js::text(e, "type") == "bulk");
            let (Some(i), Some(o)) = (find("in"), find("out")) else { continue };
            out.push(Candidate {
                configuration: value,
                interface: number,
                alternate: u8_of(&alt, "alternateSetting"),
                ep_in: u8_of(i, "endpointNumber"),
                ep_out: u8_of(o, "endpointNumber"),
                out_packet_size: (js::number(o, "packetSize") as u32).max(1),
            });
        }
    }
    out
}

/// usbmux interfaces, those of the active configuration first.
fn candidates(device: &UsbDevice) -> Vec<Candidate> {
    let active = device.configuration();
    let active_value = (!active.is_null() && !active.is_undefined()).then(|| u8_of(&active, "configurationValue"));
    let mut all: Vec<Candidate> = device.configurations().iter().flat_map(|c| candidates_in(&c)).collect();
    all.sort_by_key(|c| Some(c.configuration) != active_value);
    all
}

/// A claimed usbmux interface.
#[derive(Debug)]
pub struct UsbPipe {
    pub device: UsbDevice,
    candidate: Candidate,
}

impl UsbPipe {
    /// Open the device and claim its usbmux interface.
    pub async fn claim(device: UsbDevice) -> Result<Self, String> {
        let list = candidates(&device);
        if list.is_empty() {
            return Err("No Apple usbmux interface found on this device".into());
        }
        let mut last = String::new();
        for c in &list {
            for _attempt in 0..2 {
                match Self::try_claim(&device, c).await {
                    Ok(()) => return Ok(Self { device, candidate: c.clone() }),
                    Err(e) => {
                        last = e;
                        let _ = wait(device.release_interface(c.interface)).await;
                        if device.opened() {
                            let _ = wait(device.close()).await;
                        }
                        sleep_ms(250).await;
                    }
                }
            }
        }
        Err(format!(
            "Could not get exclusive USB access to the iPhone ({last}). Another app is probably using it: close other \
             tabs using this phone, quit iPhone Mirroring and Xcode, eject the iPhone in Finder, then try again."
        ))
    }

    async fn try_claim(device: &UsbDevice, c: &Candidate) -> Result<(), String> {
        if !device.opened() {
            wait(device.open()).await?;
        }
        let active = device.configuration();
        if active.is_null() || active.is_undefined() || u8_of(&active, "configurationValue") != c.configuration {
            wait(device.select_configuration(c.configuration)).await?;
        }
        wait(device.claim_interface(c.interface)).await?;
        wait(device.select_alternate_interface(c.interface, c.alternate)).await?;
        Ok(())
    }

    /// Release the interface and close the device (best effort).
    pub async fn release(&self) {
        let _ = wait(self.device.release_interface(self.candidate.interface)).await;
        let _ = wait(self.device.close()).await;
    }
}

pub async fn sleep_ms(ms: u64) {
    wasmtimer::tokio::sleep(std::time::Duration::from_millis(ms)).await;
}

/// Run the USB side of `mux` on `pipe` until either fails or the mux is closed: bulk-IN transfers are fed
/// to the mux, its outgoing packets written to bulk-OUT. A USB failure closes the mux with the reason.
pub fn start(pipe: Rc<UsbPipe>, mux: Mux) {
    let (reader_pipe, reader_mux) = (pipe.clone(), mux.clone());
    wasm_bindgen_futures::spawn_local(async move {
        let reason = read_loop(&reader_pipe, &reader_mux).await;
        reader_mux.close(&reason);
    });
    wasm_bindgen_futures::spawn_local(async move {
        let reason = write_loop(&pipe, &mux).await;
        mux.close(&reason);
    });
}

type Local<T> = Pin<Box<dyn Future<Output = T>>>;

fn transfer_in(pipe: &UsbPipe) -> Local<Result<JsValue, String>> {
    Box::pin(wait(pipe.device.transfer_in(pipe.candidate.ep_in, IN_TRANSFER)))
}

async fn read_loop(pipe: &UsbPipe, mux: &Mux) -> String {
    let mut queue: FuturesOrdered<Local<Result<JsValue, String>>> = FuturesOrdered::new();
    for _ in 0..IN_FLIGHT {
        queue.push_back(transfer_in(pipe));
    }
    let mut stalls = 0;
    loop {
        if let Some(reason) = mux.closed() {
            return reason;
        }
        let result = match queue.next().await {
            Some(r) => r,
            None => return "USB reader stopped".into(),
        };
        let result = match result {
            Ok(r) => r,
            Err(e) => return format!("USB read failed: {e}"),
        };
        match js::text(&result, "status").as_str() {
            "ok" => stalls = 0,
            "stall" if stalls < 3 => {
                stalls += 1;
                if let Err(e) = wait(pipe.device.clear_halt("in", pipe.candidate.ep_in)).await {
                    return format!("USB read stalled: {e}");
                }
                queue.push_back(transfer_in(pipe));
                continue;
            }
            other => return format!("USB read failed: {other}"),
        }
        let data = js::get(&result, "data");
        if let Some(view) = data.dyn_ref::<js_sys::DataView>() {
            let bytes = Uint8Array::new_with_byte_offset_and_length(
                &view.buffer(),
                view.byte_offset() as u32,
                view.byte_length() as u32,
            )
            .to_vec();
            if !bytes.is_empty()
                && let Err(e) = mux.feed(&bytes)
            {
                return format!("usbmux protocol error: {e}");
            }
        }
        queue.push_back(transfer_in(pipe));
    }
}

enum Event {
    Frame(Option<Vec<u8>>),
    Sent(Result<(), String>),
}

async fn write_loop(pipe: &UsbPipe, mux: &Mux) -> String {
    let mut queue: FuturesOrdered<Local<Result<(), String>>> = FuturesOrdered::new();
    loop {
        let event = poll_fn(|cx| {
            if let Poll::Ready(Some(r)) = queue.poll_next_unpin(cx) {
                return Poll::Ready(Event::Sent(r));
            }
            if queue.len() < OUT_IN_FLIGHT
                && let Poll::Ready(f) = mux.poll_frame(cx)
            {
                return Poll::Ready(Event::Frame(f));
            }
            Poll::Pending
        })
        .await;
        match event {
            Event::Sent(Ok(())) => {}
            Event::Sent(Err(e)) => return format!("USB write failed: {e}"),
            Event::Frame(None) => return mux.closed().unwrap_or_else(|| "usbmux closed".into()),
            Event::Frame(Some(frame)) => {
                let zlp = (frame.len() as u32).is_multiple_of(pipe.candidate.out_packet_size);
                // Uint8Array::from copies into the JS heap: the transfer outlives this wasm borrow.
                let sent = pipe.device.transfer_out(pipe.candidate.ep_out, &Uint8Array::from(frame.as_slice()));
                // A packet that fills whole USB packets is terminated by a zero-length packet.
                let end = zlp.then(|| pipe.device.transfer_out(pipe.candidate.ep_out, &Uint8Array::new_with_length(0)));
                queue.push_back(Box::pin(async move {
                    let r = wait(sent).await?;
                    let status = js::text(&r, "status");
                    if status != "ok" {
                        return Err(status);
                    }
                    if let Some(end) = end {
                        wait(end).await?;
                    }
                    Ok(())
                }));
            }
        }
    }
}

/// A short description for logs and `info()` before lockdown answers.
pub fn describe(device: &UsbDevice) -> JsValue {
    let o = Object::new();
    js::set(&o, "vendorId", &JsValue::from(device.vendor_id()));
    js::set(&o, "productId", &JsValue::from(device.product_id()));
    js::set(&o, "serialNumber", &device.serial_number().map(JsValue::from).unwrap_or(JsValue::NULL));
    js::set(&o, "productName", &device.product_name().map(JsValue::from).unwrap_or(JsValue::NULL));
    o.into()
}
