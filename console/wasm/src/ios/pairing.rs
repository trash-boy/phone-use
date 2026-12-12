//! Lockdown (usbmux port 62078) over the page's usbmux: the idevice provider, pairing ("Trust This
//! Computer") and pair-record storage.
//!
//! Records live in `localStorage` as base64 plist XML under `phone-use.ios.pair.<UDID>`, so a reload or
//! replug reuses them without asking the phone again. [`get_record`] / [`put_record`] (and the JS
//! `iosPairRecord` / `iosStorePairRecord`) let the caller mirror them to the gateway.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use idevice::lockdown::LockdownClient;
use idevice::pairing_file::PairingFile;
use idevice::provider::IdeviceProvider;
use idevice::{Idevice, IdeviceError, IdeviceService};

use super::usbmux::Mux;

pub const LOCKDOWN_PORT: u16 = 62078;
const RECORD_PREFIX: &str = "phone-use.ios.pair.";
const BUID_KEY: &str = "phone-use.ios.system-buid";
/// How long to wait for the user to tap "Trust" (and unlock the phone if needed).
pub const PAIRING_TIMEOUT: Duration = Duration::from_secs(120);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// idevice provider over the page's usbmux session.
#[derive(Clone, Debug)]
pub struct MuxProvider {
    mux: Mux,
    label: String,
    pairing: Arc<Mutex<Option<PairingFile>>>,
}

impl MuxProvider {
    pub fn new(mux: Mux) -> Self {
        Self { mux, label: "phone-use-web".into(), pairing: Arc::default() }
    }

    pub fn mux(&self) -> &Mux {
        &self.mux
    }

    pub fn set_pairing(&self, pairing: Option<PairingFile>) {
        *self.pairing.lock().unwrap_or_else(|e| e.into_inner()) = pairing;
    }

    pub fn pairing(&self) -> Option<PairingFile> {
        self.pairing.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl IdeviceProvider for MuxProvider {
    fn connect(&self, port: u16) -> Pin<Box<dyn Future<Output = Result<Idevice, IdeviceError>> + Send>> {
        let (mux, label) = (self.mux.clone(), self.label.clone());
        Box::pin(async move {
            let stream = wasmtimer::tokio::timeout(CONNECT_TIMEOUT, mux.connect(port)).await.map_err(|_| {
                IdeviceError::Socket(std::io::Error::other(format!("connecting to port {port} timed out")))
            })??;
            Ok(Idevice::new(Box::new(stream), label))
        })
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn get_pairing_file(&self) -> Pin<Box<dyn Future<Output = Result<PairingFile, IdeviceError>> + Send>> {
        let pairing = self.pairing();
        Box::pin(async move { pairing.ok_or(IdeviceError::InvalidHostID) })
    }
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok()?
}

fn key(udid: &str) -> String {
    format!("{RECORD_PREFIX}{}", udid.trim().to_uppercase())
}

/// The stored pair record (plist bytes) for `udid`.
pub fn get_record(udid: &str) -> Option<Vec<u8>> {
    let text = storage()?.get_item(&key(udid)).ok()??;
    base64::engine::general_purpose::STANDARD.decode(text).ok()
}

/// Store a pair record (plist bytes) for `udid`, e.g. one mirrored from the gateway. Rejects bytes that are
/// not a usable pair record.
pub fn put_record(udid: &str, bytes: &[u8]) -> Result<(), String> {
    PairingFile::from_bytes(bytes).map_err(|e| format!("invalid pair record: {e}"))?;
    let storage = storage().ok_or("localStorage is not available")?;
    storage
        .set_item(&key(udid), &base64::engine::general_purpose::STANDARD.encode(bytes))
        .map_err(|_| "could not store the pair record".to_string())
}

pub fn delete_record(udid: &str) {
    if let Some(s) = storage() {
        let _ = s.remove_item(&key(udid));
    }
}

/// This browser's SystemBUID (what usbmuxd keeps per host), created once.
fn system_buid() -> String {
    let storage = storage();
    if let Some(buid) = storage.as_ref().and_then(|s| s.get_item(BUID_KEY).ok().flatten()) {
        return buid;
    }
    let buid = uuid_v4();
    if let Some(s) = storage {
        let _ = s.set_item(BUID_KEY, &buid);
    }
    buid
}

fn uuid_v4() -> String {
    let crypto = js_sys::Reflect::get(&js_sys::global(), &"crypto".into()).ok();
    // WebUSB only exists in secure contexts, where crypto.randomUUID always does.
    let uuid = crypto.and_then(|c| crate::js::call(&c, "randomUUID", &[]).ok()).and_then(|v| v.as_string());
    uuid.unwrap_or_else(|| {
        let r = || (js_sys::Math::random() * f64::from(u32::MAX)) as u32;
        format!(
            "{:08x}-{:04x}-4{:03x}-a{:03x}-{:08x}{:04x}",
            r(),
            r() & 0xffff,
            r() & 0xfff,
            r() & 0xfff,
            r(),
            r() & 0xffff
        )
    })
    .to_uppercase()
}

/// Identity readable without pairing.
#[derive(Clone, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LockdownInfo {
    pub udid: String,
    pub name: String,
    pub product_type: String,
    pub product_version: String,
}

/// An idevice error with its cause: `IdeviceError::Socket` alone says only "device socket io failed"
pub fn describe(e: &IdeviceError) -> String {
    match e {
        IdeviceError::Socket(io) => format!("{e}: {io} ({:?})", io.kind()),
        _ => e.to_string(),
    }
}

pub async fn read_info(provider: &MuxProvider) -> Result<LockdownInfo, String> {
    read_info_inner(provider).await.map_err(|e| describe(&e))
}

async fn read_info_inner(provider: &MuxProvider) -> Result<LockdownInfo, IdeviceError> {
    let mut lockdown = LockdownClient::connect(provider).await?;
    let mut get = async |k: &str| -> Result<String, IdeviceError> {
        Ok(lockdown.get_value(Some(k), None).await?.as_string().unwrap_or_default().to_owned())
    };
    Ok(LockdownInfo {
        udid: get("UniqueDeviceID").await?,
        name: get("DeviceName").await.unwrap_or_default(),
        product_type: get("ProductType").await.unwrap_or_default(),
        product_version: get("ProductVersion").await.unwrap_or_default(),
    })
}

/// Make `provider` carry a pair record the phone accepts: the stored one if it still works, otherwise pair
/// now (the phone shows "Trust This Computer"; `status` reports what the user has to do).
pub async fn ensure_paired(
    provider: &MuxProvider,
    udid: &str,
    host_name: &str,
    status: &dyn Fn(&str),
) -> Result<PairingFile, String> {
    if let Some(bytes) = get_record(udid) {
        match PairingFile::from_bytes(&bytes) {
            Ok(record) => match validate(provider, &record).await {
                Ok(()) => {
                    provider.set_pairing(Some(record.clone()));
                    return Ok(record);
                }
                // The phone forgot this host (Settings → Reset Location & Privacy, or another pairing).
                Err(IdeviceError::InvalidHostID) => delete_record(udid),
                Err(e) => return Err(format!("lockdown session failed: {}", describe(&e))),
            },
            Err(_) => delete_record(udid),
        }
    }
    let record = pair(provider, host_name, status).await?;
    let mut stored = record.clone();
    stored.udid = Some(udid.to_owned());
    put_record(udid, &stored.serialize().map_err(|e| e.to_string())?)?;
    provider.set_pairing(Some(record.clone()));
    Ok(record)
}

async fn validate(provider: &MuxProvider, record: &PairingFile) -> Result<(), IdeviceError> {
    let mut lockdown = LockdownClient::connect(provider).await?;
    lockdown.start_session(record).await?;
    Ok(())
}

async fn pair(provider: &MuxProvider, host_name: &str, status: &dyn Fn(&str)) -> Result<PairingFile, String> {
    let buid = system_buid();
    let host_id = uuid_v4();
    let started = wasmtimer::std::Instant::now();
    let mut lockdown = LockdownClient::connect(provider).await.map_err(|e| describe(&e))?;
    status("pairing: tap \u{201c}Trust\u{201d} on the iPhone and enter its passcode");
    loop {
        match lockdown.pair_once(host_id.clone(), buid.clone(), Some(host_name)).await {
            Ok(record) => {
                validate(provider, &record)
                    .await
                    .map_err(|e| format!("the new pair record was rejected: {}", describe(&e)))?;
                status("paired");
                return Ok(record);
            }
            Err(IdeviceError::PairingDialogResponsePending) => {}
            Err(IdeviceError::PasswordProtected) => status("pairing: unlock the iPhone to show the Trust prompt"),
            Err(IdeviceError::UserDeniedPairing) => {
                return Err("Pairing was declined on the iPhone (tapped \u{201c}Don't Trust\u{201d})".into());
            }
            Err(e) => return Err(format!("pairing failed: {}", describe(&e))),
        }
        if started.elapsed() > PAIRING_TIMEOUT {
            return Err("Timed out waiting for \u{201c}Trust This Computer\u{201d} on the iPhone".into());
        }
        super::usb::sleep_ms(1000).await;
    }
}
