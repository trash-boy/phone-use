//! One authenticated adapter per device generation. Only tunnel establishment
//! takes the lock. Long-running services and HTTP/MJPEG streams run independently.
use std::{future::Future, net::SocketAddr, pin::Pin, sync::Arc};

use idevice::{
    Idevice, IdeviceError,
    pairing_file::PairingFile,
    provider::{IdeviceProvider, RsdConnection, RsdConnectionFuture},
};
use tokio::sync::Mutex;

use super::{DeviceError, LABEL, RemotePairingStore, Result};

#[derive(Debug, Clone)]
pub(crate) struct RemoteProvider {
    store: RemotePairingStore,
    udid: String,
    addr: SocketAddr,
    revision: [u8; 32],
    link: Arc<Mutex<Option<RsdConnection>>>,
}

impl RemoteProvider {
    pub(crate) fn new(store: RemotePairingStore, udid: String, addr: SocketAddr, revision: [u8; 32]) -> Self {
        Self { store, udid, addr, revision, link: Arc::default() }
    }

    pub(crate) fn current(&self) -> Result<bool> {
        Ok(self.store.load(&self.udid)?.is_some_and(|r| r.keys.e_public_key.to_bytes() == self.revision))
    }

    pub(crate) async fn reset(&self) {
        self.link.lock().await.take();
    }

    pub(crate) async fn connection(&self) -> Result<RsdConnection> {
        let mut slot = self.link.lock().await;
        if !self.current()? {
            slot.take();
            return Err(DeviceError::NotPaired);
        }
        if let Some(link) = &*slot {
            return Ok(link.clone());
        }
        let link = self.store.connection(&self.udid, self.addr, Some(self.revision)).await?;
        *slot = Some(link.clone());
        Ok(link)
    }

    #[cfg(test)]
    pub(super) async fn seed(&self, link: RsdConnection) {
        *self.link.lock().await = Some(link);
    }
}

impl IdeviceProvider for RemoteProvider {
    fn rsd(&self) -> Option<RsdConnectionFuture> {
        let provider = self.clone();
        Some(Box::pin(async move {
            provider.connection().await.map_err(|e| match e {
                DeviceError::NotPaired => IdeviceError::InvalidHostID,
                DeviceError::PasswordProtected => IdeviceError::PasswordProtected,
                DeviceError::NotConnected => IdeviceError::DeviceNotFound,
                other => IdeviceError::UnexpectedResponse(other.to_string()),
            })
        }))
    }

    fn connect(&self, port: u16) -> Pin<Box<dyn Future<Output = std::result::Result<Idevice, IdeviceError>> + Send>> {
        let link = self.rsd().expect("RemotePairing provider");
        Box::pin(async move {
            let stream = link.await?.adapter.connect(port).await?;
            Ok(Idevice::new(Box::new(stream), LABEL))
        })
    }

    fn label(&self) -> &str {
        LABEL
    }

    fn get_pairing_file(&self) -> Pin<Box<dyn Future<Output = std::result::Result<PairingFile, IdeviceError>> + Send>> {
        Box::pin(async { Err(IdeviceError::InvalidHostID) })
    }
}
