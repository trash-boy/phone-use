use std::net::SocketAddr;
use std::time::Duration;

use idevice::remote_pairing::PeerDevice;
use phone_use_runtime::mdns::{self, Service};

use super::{PairedDevice, RemotePairingStore, store::Record};
use crate::{DeviceError, Result, Tunnel};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceKind {
    RemotePairing,
    ManualPairing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEndpoint {
    pub kind: ServiceKind,
    pub addr: SocketAddr,
    pub instance: String,
    pub identifier: Option<String>,
    /// Unmatched services remain available for explicit PIN pairing.
    pub paired: Option<PairedDevice>,
}

impl RemoteEndpoint {
    /// Connect an authenticated browse result without accepting a separate device ID.
    pub async fn open_tunnel(&self, store: &RemotePairingStore) -> Result<Tunnel> {
        if self.kind == ServiceKind::ManualPairing {
            return Err(DeviceError::InvalidInput(phone_use_l10n::text!(
                "请重新搜索设备，使用配对后的无线服务建隧道",
                "Rediscover the device and open the tunnel on its regular RemotePairing service"
            )));
        }
        let device = self.paired.as_ref().ok_or(DeviceError::NotPaired)?;
        store.open_tunnel(&device.udid, self.addr).await
    }
}

impl RemotePairingStore {
    /// Background discovery never connects to an unpaired or setup-only service.
    pub async fn discover_devices(&self, budget: Duration) -> Result<Vec<crate::UsbDevice>> {
        if self.records()?.is_empty() {
            return Ok(Vec::new());
        }
        let services = mdns::browse("_remotepairing._tcp.local.", mdns::MULTICAST, budget).await?;
        self.devices(services)
    }

    pub(super) fn devices(&self, services: Vec<Service>) -> Result<Vec<crate::UsbDevice>> {
        let records = self.records()?;
        let mut devices = Vec::new();
        for service in services {
            let result = endpoint(ServiceKind::RemotePairing, service, &records);
            let Some(peer) = result.paired else { continue };
            let Some(record) = records.iter().find(|r| r.device.udid == peer.udid) else { continue };
            devices.push(crate::UsbDevice {
                udid: peer.udid,
                device_id: 0,
                transport: crate::MuxTransport::RemotePairing {
                    addr: result.addr,
                    store: self.clone(),
                    revision: record.keys.e_public_key.to_bytes(),
                },
            });
        }
        devices.sort_by_key(|d| (d.udid.clone(), d.transport.network_address()));
        Ok(devices)
    }

    /// Both browses share the same time budget. Keep IPv4 and IPv6 alternatives and
    /// distinguish the setup-only service even when both use the same instance name.
    pub async fn discover(&self, budget: Duration) -> Result<Vec<RemoteEndpoint>> {
        let (normal, manual) = tokio::try_join!(
            mdns::browse("_remotepairing._tcp.local.", mdns::MULTICAST, budget),
            mdns::browse("_remotepairing-manual-pairing._tcp.local.", mdns::MULTICAST, budget),
        )?;
        let records = self.records()?;
        Ok(normal
            .into_iter()
            .map(|s| endpoint(ServiceKind::RemotePairing, s, &records))
            .chain(manual.into_iter().map(|s| endpoint(ServiceKind::ManualPairing, s, &records)))
            .collect())
    }
}

pub(super) fn endpoint(kind: ServiceKind, service: Service, records: &[Record]) -> RemoteEndpoint {
    let values = |key: &'static str| {
        service.txt.iter().filter_map(move |item| {
            let (k, v) = std::str::from_utf8(item).ok()?.split_once('=')?;
            (k.eq_ignore_ascii_case(key) && !v.is_empty()).then_some(v)
        })
    };
    let mut ids = values("identifier");
    let identifier = ids.next().filter(|id| ids.all(|other| other == *id));
    // The rotating identifier is not a UDID. Only associate a unique authenticated match.
    let paired = identifier.and_then(|id| {
        let mut matches = records.iter().filter(|record| {
            record
                .keys
                .alt_irk()
                .is_some_and(|irk| values("authTag").any(|tag| PeerDevice::validate_auth_tag(irk, id, tag)))
        });
        let first = matches.next()?;
        matches.next().is_none().then(|| first.device.clone())
    });
    RemoteEndpoint {
        kind,
        addr: service.addr,
        instance: service.instance,
        identifier: identifier.map(str::to_owned),
        paired,
    }
}
