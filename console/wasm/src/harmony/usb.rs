//! WebUSB pipe to the HDC interface (class 0xff / subclass 0x50 / protocol 0x01), via the page's `USBDevice`.
use crate::js::*;
use anyhow::{Result, anyhow, bail};
use js_sys::{Array, Uint8Array};
use phone_use_harmony::{HDC_USB_CLASS, HDC_USB_PROTOCOL, HDC_USB_SUBCLASS, Transport};
use wasm_bindgen::JsValue;

pub const MAX_READ_BYTES: u32 = 65536;

pub fn js_err(e: JsValue) -> anyhow::Error {
    anyhow!(message(&e))
}

#[derive(Clone, Debug)]
pub struct HdcInterface {
    pub configuration_value: f64,
    pub interface_number: f64,
    pub alternate_setting: f64,
    pub ep_in: f64,
    pub ep_out: f64,
    pub max_packet_size: usize,
}

/// The first alternate setting with the HDC class triple and a bulk IN/OUT endpoint pair.
pub fn find_hdc_interface(device: &JsValue) -> Option<HdcInterface> {
    for config in Array::from(&get(device, "configurations")).iter() {
        for iface in Array::from(&get(&config, "interfaces")).iter() {
            for alt in Array::from(&get(&iface, "alternates")).iter() {
                if number(&alt, "interfaceClass") != HDC_USB_CLASS as f64
                    || number(&alt, "interfaceSubclass") != HDC_USB_SUBCLASS as f64
                    || number(&alt, "interfaceProtocol") != HDC_USB_PROTOCOL as f64
                {
                    continue;
                }
                let endpoints = Array::from(&get(&alt, "endpoints"));
                let find =
                    |dir: &str| endpoints.iter().find(|e| text(e, "direction") == dir && text(e, "type") == "bulk");
                if let (Some(ep_in), Some(ep_out)) = (find("in"), find("out")) {
                    let packet = number(&ep_out, "packetSize");
                    return Some(HdcInterface {
                        configuration_value: number(&config, "configurationValue"),
                        interface_number: number(&iface, "interfaceNumber"),
                        alternate_setting: number(&alt, "alternateSetting"),
                        ep_in: number(&ep_in, "endpointNumber"),
                        ep_out: number(&ep_out, "endpointNumber"),
                        max_packet_size: if packet > 0.0 { packet as usize } else { 512 },
                    });
                }
            }
        }
    }
    None
}

/// Open the device and claim the HDC interface exclusively.
pub async fn claim(device: &JsValue) -> Result<HdcInterface, JsValue> {
    if !truth(&get(device, "opened")) {
        invoke(device, "open", &[]).await?;
    }
    let found = find_hdc_interface(device).ok_or_else(|| {
        error("未找到 HarmonyOS HDC USB 接口（请确认已在手机开启开发者选项与 USB 调试，并关闭本机 hdc）")
    })?;
    let current = get(device, "configuration");
    if !truth(&current) || number(&current, "configurationValue") != found.configuration_value {
        invoke(device, "selectConfiguration", &[found.configuration_value.into()]).await?;
    }
    if invoke(device, "claimInterface", &[found.interface_number.into()]).await.is_err() {
        return Err(error("无法独占鸿蒙 USB 调试接口：请先退出本机 hdc / DevEco Studio 并关闭其他占用标签页"));
    }
    if found.alternate_setting != 0.0 {
        invoke(device, "selectAlternateInterface", &[found.interface_number.into(), found.alternate_setting.into()])
            .await?;
    }
    Ok(found)
}

/// Clear a halt left on the bulk endpoints (a phone that reset its USB function mid-transfer may leave one; on
/// Windows closing and reopening the device doesn't clear it). Best effort: errors are ignored.
pub async fn clear_halts(device: &JsValue, iface: &HdcInterface) -> String {
    let result = |r: Result<JsValue, JsValue>| match r {
        Ok(_) => "ok".to_owned(),
        Err(e) => message(&e),
    };
    let r_in = result(invoke(device, "clearHalt", &["in".into(), iface.ep_in.into()]).await);
    let r_out = result(invoke(device, "clearHalt", &["out".into(), iface.ep_out.into()]).await);
    format!("clearHalt in={r_in} out={r_out}")
}

#[derive(Clone)]
pub struct WebUsb {
    pub device: JsValue,
    pub iface: HdcInterface,
}

impl WebUsb {
    /// One bulk-IN transfer; `None` when the endpoint stalled and was cleared.
    pub async fn read(&self) -> Result<Option<Vec<u8>>> {
        let res = invoke(&self.device, "transferIn", &[self.iface.ep_in.into(), MAX_READ_BYTES.into()])
            .await
            .map_err(js_err)?;
        match text(&res, "status").as_str() {
            "ok" => {}
            "stall" => {
                invoke(&self.device, "clearHalt", &["in".into(), self.iface.ep_in.into()]).await.map_err(js_err)?;
                return Ok(None);
            }
            other => bail!("USB transferIn status: {other}"),
        }
        let data = get(&res, "data");
        if !truth(&data) {
            return Ok(Some(Vec::new()));
        }
        let view = Uint8Array::new_with_byte_offset_and_length(
            &get(&data, "buffer"),
            number(&data, "byteOffset") as u32,
            number(&data, "byteLength") as u32,
        );
        Ok(Some(view.to_vec()))
    }

    pub async fn release(&self) {
        if truth(&get(&self.device, "opened")) {
            let _ = invoke(&self.device, "releaseInterface", &[self.iface.interface_number.into()]).await;
            let _ = invoke(&self.device, "close", &[]).await;
        }
    }
}

impl Transport for WebUsb {
    async fn write(&self, transfer: Vec<u8>) -> Result<()> {
        let data = Uint8Array::from(transfer.as_slice());
        let res =
            invoke(&self.device, "transferOut", &[self.iface.ep_out.into(), data.into()]).await.map_err(js_err)?;
        let status = text(&res, "status");
        if status != "ok" {
            bail!("USB transferOut status: {status}");
        }
        Ok(())
    }
}
