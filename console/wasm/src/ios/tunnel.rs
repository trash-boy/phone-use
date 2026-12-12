//! CoreDeviceProxy tunnel and RSD in the page: the browser counterpart of `phone_use_ios_device::Device::open_tunnel`.
//!
//! Lockdown starts `com.apple.internal.devicecompute.CoreDeviceProxy`; its CDTunnel carries IPv6 packets that
//! jktcp (a userspace TCP stack) turns into connections to RSD services. The RSD handshake is idevice's: it
//! sends the host's own handshake (with `RemoteXPCVersionFlags`) before reading the phone's, the step whose
//! absence made large replies such as screenshots fail in go-ios (#885).

use std::collections::BTreeMap;

use idevice::core_device::{ImageFormat, ScreenCaptureServiceClient};
use idevice::core_device_proxy::CoreDeviceProxy;
use idevice::rsd::RsdHandshake;
use idevice::tcp::handle::AdapterHandle;
use idevice::{IdeviceError, IdeviceService, ReadWrite, RsdService};

use super::pairing::MuxProvider;

/// IPv6 (40) + TCP (20) header bytes inside the tunnel MTU.
const TCP_IP_HEADERS: usize = 60;

/// An open tunnel with the phone's RSD service list.
#[derive(Debug)]
pub struct Tunnel {
    adapter: AdapterHandle,
    handshake: RsdHandshake,
    mtu: usize,
    /// The screenshot connection, kept: a new one repeats the service handshake.
    screenshots: Option<ScreenCaptureServiceClient<Box<dyn ReadWrite>>>,
}

/// One RSD service as listed in the handshake.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceInfo {
    pub port: u16,
    pub uses_remote_xpc: bool,
    pub service_version: Option<i64>,
}

impl Tunnel {
    /// Start CoreDeviceProxy over lockdown (the provider must carry a pair record) and do the RSD handshake.
    /// A locked phone fails with `PasswordProtected`.
    pub async fn open(provider: &MuxProvider) -> Result<Self, IdeviceError> {
        let proxy = CoreDeviceProxy::connect(provider).await?;
        let rsd_port = proxy.tunnel_info().server_rsd_port;
        let mtu = proxy.tunnel_info().mtu as usize;
        let mut adapter = proxy.create_software_tunnel()?;
        // Let the phone send full tunnel-MTU segments (16000-byte MTU) instead of its 1024-byte default.
        adapter.set_advertised_mss(mtu.saturating_sub(TCP_IP_HEADERS).clamp(1220, u16::MAX as usize) as u16);
        let mut adapter = adapter.to_async_handle();
        let stream = adapter.connect(rsd_port).await?;
        let handshake = RsdHandshake::new(stream).await?;
        Ok(Self { adapter, handshake, mtu, screenshots: None })
    }

    pub fn mtu(&self) -> usize {
        self.mtu
    }

    pub fn handshake(&self) -> &RsdHandshake {
        &self.handshake
    }

    /// Adapter and handshake for idevice's `RsdService::connect_rsd` and friends.
    pub fn parts(&mut self) -> (&mut AdapterHandle, &mut RsdHandshake) {
        (&mut self.adapter, &mut self.handshake)
    }

    pub fn has_service(&self, name: &str) -> bool {
        self.handshake.services.contains_key(name)
    }

    pub fn services(&self) -> BTreeMap<String, ServiceInfo> {
        self.handshake
            .services
            .iter()
            .map(|(name, s)| {
                (
                    name.clone(),
                    ServiceInfo {
                        port: s.port,
                        uses_remote_xpc: s.uses_remote_xpc,
                        service_version: s.service_version,
                    },
                )
            })
            .collect()
    }

    /// A TCP connection through the tunnel to `port` on the phone.
    pub async fn connect(&mut self, port: u16) -> Result<Box<dyn ReadWrite>, IdeviceError> {
        Ok(Box::new(self.adapter.connect(port).await?))
    }

    /// A TCP connection to an RSD service by name.
    pub async fn connect_service(&mut self, name: &str) -> Result<Box<dyn ReadWrite>, IdeviceError> {
        let port = self.handshake.services.get(name).map(|s| s.port).ok_or(IdeviceError::ServiceNotFound)?;
        self.connect(port).await
    }

    /// PNG screenshot through `com.apple.coredevice.screencaptureservice`, reusing the connection.
    pub async fn screenshot_png(&mut self) -> Result<Vec<u8>, IdeviceError> {
        if let Some(c) = self.screenshots.as_mut() {
            match c.take_screenshot(None, ImageFormat::Png).await {
                Ok(png) => return Ok(png),
                Err(_) => self.screenshots = None,
            }
        }
        let mut c = ScreenCaptureServiceClient::connect_rsd(&mut self.adapter, &mut self.handshake).await?;
        let png = c.take_screenshot(None, ImageFormat::Png).await?;
        self.screenshots = Some(c);
        Ok(png)
    }

    pub async fn close(mut self) {
        self.screenshots = None;
        let _ = self.adapter.close().await;
    }
}
