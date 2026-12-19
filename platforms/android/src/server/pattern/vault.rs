//! macOS default keychain. An atomic second item disarms this device before
//! sending, including if the daemon crashes before it can verify the result.
use super::Pattern;
#[cfg(test)]
use super::tests::SecKeychain;
use anyhow::{Result, anyhow, ensure};
#[cfg(not(test))]
use security_framework::os::macos::keychain::SecKeychain;
use std::hash::{BuildHasher, RandomState};

const SERVICE: &str = "Phone Use Android pattern v1";
const STOP: &str = "Phone Use Android pattern suspended v1";
const MISSING: i32 = -25300; // errSecItemNotFound

fn keychain_error() -> anyhow::Error {
    anyhow!(phone_use_l10n::tr!("无法访问本机钥匙串", "Cannot access the local keychain"))
}

fn account(device: &str) -> Result<&str> {
    let serial = device.strip_prefix("android:").unwrap_or_default();
    ensure!(
        !serial.is_empty()
            && serial.len() <= 128
            && serial.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
        "{}",
        phone_use_l10n::tr!("需要本机 USB 安卓设备", "A local USB Android device is required")
    );
    Ok(serial)
}

fn exists(chain: &SecKeychain, service: &str, serial: &str) -> Result<bool> {
    match chain.find_generic_password(service, serial) {
        Ok(_) => Ok(true),
        Err(e) if e.code() == MISSING => Ok(false),
        Err(_) => Err(keychain_error()),
    }
}
fn remove(chain: &SecKeychain, service: &str, serial: &str) -> Result<()> {
    match chain.find_generic_password(service, serial) {
        Ok((_, item)) => item.delete(),
        Err(e) if e.code() == MISSING => return Ok(()),
        Err(_) => return Err(keychain_error()),
    }
    if exists(chain, service, serial)? {
        return Err(keychain_error());
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Missing,
    Enabled,
    Suspended,
}

pub fn status(device: &str) -> Result<Status> {
    let serial = account(device)?;
    let chain = SecKeychain::default().map_err(|_| keychain_error())?;
    Ok(if exists(&chain, STOP, serial)? {
        Status::Suspended
    } else if exists(&chain, SERVICE, serial)? {
        Status::Enabled
    } else {
        Status::Missing
    })
}

/// Only an explicit, confirmed local enrollment clears a previous failure.
pub fn save(device: &str, pattern: &Pattern) -> Result<()> {
    let serial = account(device)?;
    let chain = SecKeychain::default().map_err(|_| keychain_error())?;
    chain.set_generic_password(SERVICE, serial, &pattern.0).map_err(|_| keychain_error())?;
    remove(&chain, STOP, serial)
}
pub fn clear(device: &str) -> Result<()> {
    let serial = account(device)?;
    let chain = SecKeychain::default().map_err(|_| keychain_error())?;
    remove(&chain, SERVICE, serial)?;
    remove(&chain, STOP, serial)
}

/// Add, never upsert. A concurrent attempt or an earlier unverified input
/// already owns this slot. Read the pattern only after winning the slot.
pub(super) fn claim(device: &str) -> Result<(Pattern, u64)> {
    let serial = account(device)?;
    let chain = SecKeychain::default().map_err(|_| keychain_error())?;
    let generation = RandomState::new().hash_one(serial);
    chain.add_generic_password(STOP, serial, &generation.to_le_bytes()).map_err(|_| keychain_error())?;
    let (bytes, _) = chain.find_generic_password(SERVICE, serial).map_err(|_| keychain_error())?;
    Ok((Pattern::new(bytes.as_ref())?, generation))
}

// Clearing or replacing a pattern retires any pending claim. A late result
// must never remove the failure marker belonging to another attempt.
pub(super) fn check_claim(device: &str, generation: u64, verified: bool) -> Result<()> {
    let chain = SecKeychain::default().map_err(|_| keychain_error())?;
    let serial = account(device)?;
    let (bytes, item) = chain.find_generic_password(STOP, serial).map_err(|_| keychain_error())?;
    let current: &[u8] = bytes.as_ref();
    ensure!(current == generation.to_le_bytes(), "Retired pattern attempt");
    if verified {
        item.delete();
        if exists(&chain, STOP, serial)? {
            return Err(keychain_error());
        }
    }
    Ok(())
}
