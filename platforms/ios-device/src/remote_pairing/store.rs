use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use idevice::remote_pairing::RpPairingFile;
use plist::{Dictionary, Value};

use super::{PairedDevice, RemotePairingStore};
use crate::{DeviceError, Result};

pub(super) struct Record {
    pub device: PairedDevice,
    pub keys: RpPairingFile,
}

fn invalid_record() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid RemotePairing record")
}

const MAX_RECORD_BYTES: u64 = 64 * 1024;

fn validate_keys(keys: &RpPairingFile) -> io::Result<()> {
    if keys.alt_irk().map(<[u8]>::len) != Some(16) || keys.identifier.is_empty()
        || keys.e_private_key.verifying_key() != keys.e_public_key
    {
        return Err(invalid_record());
    }
    Ok(())
}

impl RemotePairingStore {
    /// Use the caller's data directory, independently of usbmuxd and Xcode records.
    pub fn new(data_dir: &Path) -> Self {
        Self { dir: data_dir.join("remote-pairing") }
    }

    /// Only public metadata leaves the pairing store, including for offline devices.
    pub fn paired_devices(&self) -> Result<Vec<PairedDevice>> {
        let mut devices: Vec<_> = self.records()?.into_iter().map(|r| r.device).collect();
        devices.sort_by(|a, b| a.udid.cmp(&b.udid));
        Ok(devices)
    }

    /// Do not race a consent dialog that could put the removed record back.
    pub fn forget(&self, udid: &str) -> Result<()> {
        let _guard = super::PAIRING.try_lock().map_err(|_| DeviceError::PairingPending)?;
        self.load(udid)?.ok_or(DeviceError::NotPaired)?;
        fs::remove_file(self.path(udid)?)?;
        Ok(())
    }

    fn path(&self, udid: &str) -> Result<PathBuf> {
        // The UDID can come from the network. Never use an instance name or TXT identifier here.
        if !(1..=64).contains(&udid.len()) || !udid.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-')
            || !udid.bytes().any(|c| c.is_ascii_hexdigit())
        {
            return Err(DeviceError::InvalidInput(phone_use_l10n::text!("无效的设备 UDID", "Invalid device UDID")));
        }
        Ok(self.dir.join(format!("{udid}.plist")))
    }

    pub(super) fn save(&self, record: &Record) -> Result<()> {
        let path = self.path(&record.device.udid)?;
        validate_keys(&record.keys)?;
        // Keep the keys at the root so idevice can also read this plist directly.
        let mut dict: Dictionary = plist::from_bytes(&record.keys.to_bytes()).map_err(|_| invalid_record())?;
        dict.insert("udid".into(), record.device.udid.clone().into());
        dict.insert("name".into(), record.device.name.clone().into());
        dict.insert("model".into(), record.device.model.clone().into());
        fs::create_dir_all(&self.dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&self.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tmp.as_file().set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        plist::to_writer_xml(&mut tmp, &dict).map_err(io::Error::other)?;
        tmp.flush()?;
        if tmp.as_file().metadata()?.len() > MAX_RECORD_BYTES {
            return Err(invalid_record().into());
        }
        tmp.as_file().sync_all()?;
        tmp.persist(path).map_err(|e| e.error)?;
        Ok(())
    }

    pub(super) fn load(&self, udid: &str) -> Result<Option<Record>> {
        let path = self.path(udid)?;
        let meta = match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        if !meta.is_file() {
            return Err(invalid_record().into());
        }
        // Check permissions on the same file descriptor we read, even during an atomic replacement.
        let file = fs::File::open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() > MAX_RECORD_BYTES {
            return Err(invalid_record().into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "RemotePairing plist must be private").into());
            }
        }
        let mut bytes = Vec::new();
        file.take(MAX_RECORD_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            return Err(invalid_record().into());
        }
        let dict: Dictionary = plist::from_bytes(&bytes).map_err(|_| invalid_record())?;
        let field = |key| dict.get(key).and_then(Value::as_string).ok_or_else(invalid_record);
        if field("udid")? != udid {
            return Err(invalid_record().into());
        }
        // idevice logs the entire dictionary at debug level, including the private key.
        let keys = tracing::dispatcher::with_default(&tracing::Dispatch::none(), || RpPairingFile::from_bytes(&bytes))
            .map_err(|_| invalid_record())?;
        validate_keys(&keys)?;
        let device = PairedDevice { udid: udid.into(), name: field("name")?.into(), model: field("model")?.into() };
        Ok(Some(Record { device, keys }))
    }

    pub(super) fn ensure_current(&self, record: &Record) -> Result<()> {
        match self.load(&record.device.udid)? {
            Some(current) if current.keys.e_public_key == record.keys.e_public_key => Ok(()),
            _ => Err(DeviceError::NotPaired),
        }
    }

    pub(super) fn records(&self) -> Result<Vec<Record>> {
        let entries = match fs::read_dir(&self.dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            other => other?,
        };
        let mut records = Vec::new();
        for entry in entries {
            let name = entry?.file_name();
            let Some(udid) = name.to_str().and_then(|s| s.strip_suffix(".plist")) else { continue };
            // A single stale or damaged record must not hide the other devices.
            match self.load(udid) {
                Ok(Some(record)) => records.push(record),
                Ok(None) => (),
                Err(_) => tracing::warn!("Skipping unreadable RemotePairing record"),
            }
        }
        Ok(records)
    }
}
