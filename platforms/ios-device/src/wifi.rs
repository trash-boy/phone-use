//! Native usbmuxd endpoints. Only pairing records go through the mux for a network device.
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;

use idevice::pairing_file::PairingFile;
use idevice::provider::{IdeviceProvider, TcpProvider, UsbmuxdProvider};
use idevice::usbmuxd::{Connection, UsbmuxdDevice};
use idevice::{Idevice, IdeviceError, IdeviceService, lockdown::LockdownClient};

use crate::{Device, DeviceError, MuxTransport, QUERY, Result, UsbDevice, limit};

#[cfg(test)]
mod tests;

impl UsbDevice {
    pub(crate) fn from_mux(dev: UsbmuxdDevice) -> Option<Self> {
        let transport = match dev.connection_type {
            Connection::Usb => MuxTransport::Usb,
            Connection::Network(addr) => MuxTransport::Network { addr, scope_id: dev.scope_id },
            Connection::Unknown(_) => return None,
        };
        Some(Self { udid: dev.udid, device_id: dev.device_id, transport })
    }
}

/// Resolve pairing lazily so discovery never reads credentials or blocks on other phones.
/// A missing or revoked record must fail before dialing any port, including WDA.
#[derive(Debug)]
pub(super) struct NetworkProvider {
    pub mux: Arc<UsbmuxdProvider>,
    pub addr: IpAddr,
    pub scope_id: Option<u32>,
}

type ProviderFuture<T> = Pin<Box<dyn Future<Output = std::result::Result<T, IdeviceError>> + Send>>;

impl IdeviceProvider for NetworkProvider {
    fn connect(&self, port: u16) -> ProviderFuture<Idevice> {
        let (addr, scope_id, label) = (self.addr, self.scope_id, self.label().to_owned());
        let record = self.get_pairing_file();
        Box::pin(async move {
            let tcp = TcpProvider { addr, scope_id, label, pairing_file: record.await? };
            tcp.connect(port).await
        })
    }

    fn label(&self) -> &str {
        self.mux.label()
    }

    fn get_pairing_file(&self) -> ProviderFuture<PairingFile> {
        self.mux.get_pairing_file()
    }
}

impl Device {
    /// Change wireless lockdown on a trusted device over its wired connection.
    pub async fn set_wifi_connections(&self, enabled: bool) -> Result<()> {
        if self.transport != MuxTransport::Usb {
            return Err(DeviceError::InvalidInput(phone_use_l10n::text!(
                "请先通过 USB 连接并信任这台电脑",
                "Connect via USB and trust this computer first"
            )));
        }
        limit(phone_use_l10n::text!("设置无线连接", "configure wireless connections"), QUERY, async {
            let record = self.provider.get_pairing_file().await.map_err(|e| match e {
                IdeviceError::UnexpectedResponse(_) => DeviceError::NotPaired,
                other => other.into(),
            })?;
            let mut lockdown = LockdownClient::connect(&*self.provider).await?;
            lockdown.start_session(&record).await?;
            set_wireless_value(&mut lockdown, enabled).await
        })
        .await
    }
}

async fn set_wireless_value(lockdown: &mut LockdownClient, enabled: bool) -> Result<()> {
    let domain = Some("com.apple.mobile.wireless_lockdown");
    match lockdown.set_value("EnableWifiConnections", enabled.into(), domain).await {
        // Older lockdown versions use the debugging key. Do not retry transport or trust errors.
        Err(IdeviceError::UnknownErrorType(e)) if matches!(e.split_whitespace().next(),
            Some("InvalidKey" | "UnknownKey" | "MissingKey" | "InvalidArgument" | "SetProhibited")) => {
            lockdown.set_value("EnableWifiDebugging", enabled.into(), domain).await?;
        }
        result => result?,
    }
    Ok(())
}
