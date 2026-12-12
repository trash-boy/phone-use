use std::{cell::Cell, future::Future, rc::Rc};

use anyhow::{Context, Result, bail};
use futures_util::lock::Mutex;
use nusb::{
    Endpoint,
    descriptors::TransferType,
    transfer::{Buffer, Bulk, In, Out, TransferError},
};

use crate::{HDC_USB_CLASS, HDC_USB_PROTOCOL, HDC_USB_SUBCLASS, Transport};

/// Pipe boundary used by both native USB and hardware-free connection tests.
pub trait Usb: Transport + Clone + 'static {
    fn packet_size(&self) -> usize;
    fn read(&self) -> impl Future<Output = Result<Vec<u8>>>;
}

pub trait UsbProvider {
    type Pipe: Usb;
    /// Always enumerate afresh by serial: a USB function reset invalidates the old device object.
    fn open(&self, serial: &str, clear_halts: bool) -> impl Future<Output = Result<Self::Pipe>>;
}

#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub serial: String,
    pub product: String,
}

pub async fn discover() -> Result<Vec<DeviceInfo>> {
    Ok(nusb::list_devices()
        .await?
        .filter(|d| d.interfaces().any(|i| is_hdc(i.class(), i.subclass(), i.protocol())))
        .filter_map(|d| {
            let serial = d.serial_number()?.trim_end_matches('\0').to_owned();
            if serial.is_empty() {
                return None;
            }
            Some(DeviceInfo { serial, product: d.product_string().unwrap_or("HarmonyOS NEXT").to_owned() })
        })
        .collect())
}

fn is_hdc(class: u8, subclass: u8, protocol: u8) -> bool {
    (class, subclass, protocol) == (HDC_USB_CLASS, HDC_USB_SUBCLASS, HDC_USB_PROTOCOL)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct HdcInterface {
    config: u8,
    number: u8,
    alt: u8,
    ep_in: u8,
    ep_out: u8,
    packet: usize,
}

pub(super) fn find_interface(config: nusb::descriptors::ConfigurationDescriptor<'_>) -> Option<HdcInterface> {
    for alt in config.interface_alt_settings() {
        if !is_hdc(alt.class(), alt.subclass(), alt.protocol()) {
            continue;
        }
        let input = alt.endpoints().find(|e| e.transfer_type() == TransferType::Bulk && e.address() & 0x80 != 0);
        let output = alt.endpoints().find(|e| e.transfer_type() == TransferType::Bulk && e.address() & 0x80 == 0);
        if let (Some(input), Some(output)) = (input, output) {
            return Some(HdcInterface {
                config: config.configuration_value(),
                number: alt.interface_number(),
                alt: alt.alternate_setting(),
                ep_in: input.address(),
                ep_out: output.address(),
                packet: output.max_packet_size().max(1),
            });
        }
    }
    None
}

#[derive(Clone)]
pub struct NativeUsb(Rc<Pipe>);
struct Pipe {
    input: Mutex<Endpoint<Bulk, In>>,
    output: Mutex<Endpoint<Bulk, Out>>,
    packet: usize,
    failed: Cell<bool>,
}

pub struct NativeUsbProvider;

fn open_error(e: nusb::Error) -> anyhow::Error {
    if e.kind() == nusb::ErrorKind::PermissionDenied {
        anyhow::anyhow!(
            "HarmonyOS USB permission denied：请安装 phone-use 的 70-phone-use-hdc.rules udev 规则，运行 sudo udevadm control --reload-rules 后拔插手机（macOS 无需规则）：{e}"
        )
    } else {
        e.into()
    }
}

impl UsbProvider for NativeUsbProvider {
    type Pipe = NativeUsb;
    async fn open(&self, serial: &str, clear_halts: bool) -> Result<NativeUsb> {
        let info = nusb::list_devices()
            .await?
            .find(|d| {
                d.serial_number().is_some_and(|s| s.trim_end_matches('\0') == serial)
                    && d.interfaces().any(|i| is_hdc(i.class(), i.subclass(), i.protocol()))
            })
            .context("鸿蒙 USB 设备未连接")?;
        let device = info.open().await.map_err(open_error)?;
        let found = device
            .configurations()
            .find_map(find_interface)
            .context("未找到 HarmonyOS HDC USB bulk IN/OUT 接口（ff/50/01）")?;
        if device.active_configuration().ok().map(|c| c.configuration_value()) != Some(found.config) {
            device.set_configuration(found.config).await.map_err(open_error)?;
        }
        let interface = device
            .claim_interface(found.number)
            .await
            .map_err(open_error)
            .context("无法独占鸿蒙 USB 调试接口：请先退出本机 hdc / DevEco Studio")?;
        if found.alt != 0 {
            interface.set_alt_setting(found.alt).await?;
        }
        let mut input = interface.endpoint::<Bulk, In>(found.ep_in)?;
        let mut output = interface.endpoint::<Bulk, Out>(found.ep_out)?;
        // A healthy pipe must not be cleared: real phones reset their USB function on CLEAR_FEATURE(HALT).
        if clear_halts {
            let _ = input.clear_halt().await;
            let _ = output.clear_halt().await;
        }
        tracing::debug!(?found, %serial, clear_halts, "claimed HDC USB interface");
        Ok(NativeUsb(Rc::new(Pipe {
            input: Mutex::new(input),
            output: Mutex::new(output),
            packet: found.packet,
            failed: Cell::new(false),
        })))
    }
}

impl Transport for NativeUsb {
    async fn write(&self, transfer: Vec<u8>) -> Result<()> {
        let length = transfer.len();
        if self.0.failed.get() {
            bail!("HDC USB pipe closed after a cancelled or failed write");
        }
        struct Write<'a> {
            ep: futures_util::lock::MutexGuard<'a, Endpoint<Bulk, Out>>,
            failed: &'a Cell<bool>,
            complete: bool,
        }
        impl Drop for Write<'_> {
            fn drop(&mut self) {
                if !self.complete {
                    self.failed.set(true);
                    self.ep.cancel_all();
                }
            }
        }
        let mut write = Write { ep: self.0.output.lock().await, failed: &self.0.failed, complete: false };
        if self.0.failed.get() {
            bail!("HDC USB pipe closed after a cancelled or failed write");
        }
        write.ep.submit(transfer.into());
        let done = write.ep.next_complete().await;
        done.status?;
        if done.actual_len != length {
            bail!("short HDC USB write: {}/{length}", done.actual_len);
        }
        write.complete = true;
        // Preserve each transfer verbatim, including an empty transfer (a real USB ZLP).
        // encode_usb_message already emits HDC's zero-length *header* at packet boundaries;
        // appending another USB ZLP here would differ from WebUSB and can reset the phone.
        Ok(())
    }
}

impl Usb for NativeUsb {
    fn packet_size(&self) -> usize {
        self.0.packet
    }
    async fn read(&self) -> Result<Vec<u8>> {
        let mut ep = self.0.input.lock().await;
        let length = 65536_usize.div_ceil(ep.max_packet_size()) * ep.max_packet_size();
        loop {
            ep.submit(Buffer::new(length));
            let done = ep.next_complete().await;
            match done.status {
                Ok(()) => return Ok(done.buffer.to_vec()),
                // Like WebUSB: only clear the read pipe when it actually stalls.
                Err(TransferError::Stall) => {
                    ep.clear_halt().await?;
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}
