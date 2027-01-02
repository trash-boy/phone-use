//! Native iOS 17+ RemotePairing. Pair once using either wireless service or a trusted USB
//! device. Rediscover the normal service after setup (the manual port cannot create tunnels).
//! Use [`RemotePairingStore::open_tunnel`] with the matched UDID and current service address.

mod discovery;
mod provider;
pub(crate) use provider::RemoteProvider;
use idevice::provider::RsdConnection;
mod store;
#[cfg(any(target_os = "macos", test))]
mod system;
#[cfg(test)]
mod tests;

use std::future::Future;
use std::net::{Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use idevice::remote_pairing::{
    RemotePairingClient, RemotePairingLockdownService, RpPairingFile, RpPairingSocket, RpPairingSocketProvider,
    TunnelInfo, connect_tls_psk_tunnel_native, errors::RemotePairingError,
};
use idevice::tcp::adapter::Adapter;
use idevice::{IdeviceError, IdeviceService};
use tokio::net::TcpStream;

use crate::{Device, DeviceError, LABEL, MuxTransport, Result, Tunnel, limit};
pub use discovery::{RemoteEndpoint, ServiceKind};
use store::Record;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RemotePairingStore {
    dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedDevice {
    pub udid: String,
    pub name: String,
    pub model: String,
}

/// A setup code, preserving leading zeros. Never included in logs or the saved record.
#[derive(Clone)]
pub struct PairingPin(String);

impl PairingPin {
    pub fn new(pin: &str) -> Result<Self> {
        if pin.len() != 6 || !pin.bytes().all(|c| c.is_ascii_digit()) {
            return Err(DeviceError::InvalidInput(phone_use_l10n::text!(
                "配对码须为 6 位数字", "Enter the six digits of the pairing code"
            )));
        }
        Ok(Self(pin.into()))
    }
}

// Only one user consent dialog at a time. Reject overlap instead of queueing a stale PIN.
static PAIRING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const CONSENT_TIMEOUT: Duration = Duration::from_secs(120);

fn pairing_error(error: IdeviceError) -> DeviceError {
    match error {
        IdeviceError::RemotePairing(RemotePairingError::PairingRejected(_)) => DeviceError::PairingDenied,
        IdeviceError::RemotePairing(RemotePairingError::PairVerifyFailed) => DeviceError::NotPaired,
        other => other.into(),
    }
}

async fn wireless_client(addr: SocketAddr) -> Result<RemotePairingClient<RpPairingSocket<TcpStream>>> {
    let stream = TcpStream::connect(addr).await?;
    stream.set_nodelay(true)?;
    Ok(RemotePairingClient::new(RpPairingSocket::new(stream), LABEL))
}

impl RemotePairingStore {
    /// Called only when the phone requests a PIN. The callback may wait for interactive input.
    /// Drop the pairing future to cancel. The same flow accepts either advertised TCP service.
    pub async fn pair_wireless<Fut>(&self, addr: SocketAddr, pin: impl Fn() -> Fut) -> Result<PairedDevice>
    where
        Fut: Future<Output = PairingPin>,
    {
        let _guard = PAIRING.try_lock().map_err(|_| DeviceError::PairingPending)?;
        limit(phone_use_l10n::text!("无线配对", "wireless pairing"), CONSENT_TIMEOUT, async {
            self.setup(wireless_client(addr).await?, None, pin).await
        })
        .await
    }

    /// Bootstrap through a trusted, wired lockdown connection. Consent-only devices never call `pin`.
    pub async fn pair_usb<Fut>(&self, device: &Device, pin: impl Fn() -> Fut) -> Result<PairedDevice>
    where
        Fut: Future<Output = PairingPin>,
    {
        if device.transport != MuxTransport::Usb {
            return Err(DeviceError::InvalidInput(phone_use_l10n::text!(
                "请先通过 USB 连接并信任这台电脑", "Connect via USB and trust this computer first"
            )));
        }
        let _guard = PAIRING.try_lock().map_err(|_| DeviceError::PairingPending)?;
        limit(phone_use_l10n::text!("USB 引导配对", "USB RemotePairing setup"), CONSENT_TIMEOUT, async {
            let service = RemotePairingLockdownService::connect(&*device.provider).await?;
            self.setup(service.into_client(LABEL)?, Some(&device.udid), pin).await
        })
        .await
    }

    async fn setup<R, Fut>(
        &self,
        mut client: RemotePairingClient<R>,
        expected: Option<&str>,
        pin: impl Fn() -> Fut,
    ) -> Result<PairedDevice>
    where
        R: RpPairingSocketProvider,
        Fut: Future<Output = PairingPin>,
    {
        let saved = match expected {
            Some(udid) => self.load(udid)?,
            None => None,
        };
        // A constant display name must not give every installation the same host identifier.
        let mut keys = saved.as_ref().map(|r| r.keys.clone())
            .unwrap_or_else(|| RpPairingFile::generate(&uuid::Uuid::new_v4().to_string()));
        client.attempt_pair_verify().await?;
        match client.validate_pairing(&mut keys).await {
            Ok(()) => return saved.map(|r| r.device).ok_or(DeviceError::NotPaired),
            Err(IdeviceError::RemotePairing(RemotePairingError::PairVerifyFailed)) => (),
            Err(e) => return Err(pairing_error(e)),
        }
        client.pair(&mut keys, || async { pin().await.0 }).await.map_err(pairing_error)?;
        self.save_peer(expected, client.paired_peer_device()?, keys)
    }

    fn save_peer(
        &self,
        expected: Option<&str>,
        peer: &idevice::remote_pairing::PeerDevice,
        keys: RpPairingFile,
    ) -> Result<PairedDevice> {
        if expected.is_some_and(|udid| !udid.eq_ignore_ascii_case(&peer.remotepairing_udid)) {
            return Err(DeviceError::Idevice("RemotePairing USB device identity mismatch".into()));
        }
        let device = PairedDevice {
            udid: expected.unwrap_or(&peer.remotepairing_udid).to_owned(),
            name: peer.name.clone(),
            model: peer.model.clone(),
        };
        let record = Record { device, keys };
        self.save(&record)?;
        Ok(record.device)
    }

    /// Verify only, never initiate a pairing dialog on reconnect. `addr` is the current
    /// `_remotepairing._tcp` endpoint, not the listener port or a lockdown address.
    pub async fn open_tunnel(&self, udid: &str, addr: SocketAddr) -> Result<Tunnel> {
        let link = self.connection(udid, addr, None).await?;
        Ok(Tunnel::new(link.adapter, link.handshake))
    }

    async fn connection(&self, udid: &str, addr: SocketAddr, revision: Option<[u8; 32]>) -> Result<RsdConnection> {
        let Some(mut record) = self.load(udid)? else {
            #[cfg(target_os = "macos")]
            if system::probe(udid).await.is_some() {
                return Err(DeviceError::InvalidInput(phone_use_l10n::text!(
                    "Xcode 已无线配对。请用 USB 连接并信任此电脑，执行一次 USB 引导配对后即可拔线。",
                    "Xcode is paired over Wi-Fi. Connect and trust this computer over USB, run USB pairing once, then unplug."
                )));
            }
            return Err(DeviceError::NotPaired);
        };
        if revision.is_some_and(|r| r != record.keys.e_public_key.to_bytes()) {
            return Err(DeviceError::NotPaired);
        }
        limit(phone_use_l10n::text!("建无线隧道", "open the wireless tunnel"), Duration::from_secs(30), async {
            let mut client = wireless_client(addr).await?;
            client.attempt_pair_verify().await?;
            client.validate_pairing(&mut record.keys).await.map_err(pairing_error)?;
            let port = client.create_tcp_listener().await?;
            if port == 0 {
                return Err(DeviceError::Idevice("Invalid RemotePairing listener port".into()));
            }
            let mut listener = addr;
            listener.set_port(port); // retain the scope ID of a link-local address
            let tunnel = connect_rsd(listener, client.encryption_key(), udid).await?;
            // A concurrent re-pair may have replaced the record during the handshake.
            self.ensure_current(&record)?;
            Ok(tunnel)
        })
        .await
    }
}

async fn connect_rsd(listener: SocketAddr, key: &[u8], udid: &str) -> Result<RsdConnection> {
    let (adapter, rsd_port, address) = connect_adapter(listener, key).await?;
    let tunnel = Tunnel::from_adapter(adapter.to_async_handle(), rsd_port).await?;
    // Some versions omit sensitive properties. Reject any explicit conflicting identity.
    if let Some(id) = tunnel.handshake.properties.get("UniqueDeviceID")
        && !id.as_string().is_some_and(|id| id.eq_ignore_ascii_case(udid))
    {
        return Err(DeviceError::Idevice("RemotePairing RSD device identity mismatch".into()));
    }
    Ok(RsdConnection { adapter: tunnel.adapter, handshake: tunnel.handshake, address })
}

fn parameters(info: &TunnelInfo) -> Result<(Ipv6Addr, Ipv6Addr, usize)> {
    let invalid = || DeviceError::Idevice("Invalid CDTunnel IPv6 parameters".into());
    let client: Ipv6Addr = info.client_address.parse().map_err(|_| invalid())?;
    let server: Ipv6Addr = info.server_address.parse().map_err(|_| invalid())?;
    if info.mtu < 1280 || info.server_rsd_port == 0 || client == server
        || [client, server].iter().any(|ip| ip.is_unspecified() || ip.is_multicast())
    {
        return Err(invalid());
    }
    // Match CoreDeviceProxy's MSS cap, allowing for the IPv6 and TCP headers.
    Ok((client, server, usize::from(info.mtu).min(8192) - 60))
}

async fn connect_adapter(addr: SocketAddr, key: &[u8]) -> Result<(Adapter, u16, Ipv6Addr)> {
    let stream = TcpStream::connect(addr).await?;
    stream.set_nodelay(true)?;
    let cd_tunnel = connect_tls_psk_tunnel_native(stream, key).await?;
    let (client, server, mss) = parameters(&cd_tunnel.info)?;
    let port = cd_tunnel.info.server_rsd_port;
    let mut adapter = Adapter::new(Box::new(cd_tunnel.into_inner()), client.into(), server.into());
    adapter.set_mss(mss);
    Ok((adapter, port, server))
}
