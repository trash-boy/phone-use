//! Apple signing facade for builds without the optional signing stack.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::error::ApiError;

pub const DEFAULT_WDA_UNSIGNED: &str = "/usr/share/phone-use/WDA-unsigned.ipa";
pub const SIGNIN_REQUIRED: &str = "apple_signin_required:";

pub struct AppleConfig {
    pub account_dir: Option<PathBuf>,
    pub anisette_url: Option<String>,
    pub wda_unsigned: PathBuf,
    pub fixture: bool,
}

impl Default for AppleConfig {
    fn default() -> Self {
        Self { account_dir: None, anisette_url: None, wda_unsigned: DEFAULT_WDA_UNSIGNED.into(), fixture: false }
    }
}

pub struct Apple;

impl Apple {
    pub fn new(_runtime: &Path, _scope: &str, _config: AppleConfig) -> Self {
        Self
    }

    pub async fn status(&self) -> Value {
        json!({"signedIn": false, "error": phone_use_l10n::ios_signing_unavailable()})
    }

    pub async fn login(&self, _input: &Value) -> Result<Value, ApiError> {
        Err(ApiError::unavailable(phone_use_l10n::ios_signing_unavailable()))
    }

    pub async fn code(&self, _input: &Value) -> Result<Value, ApiError> {
        Err(ApiError::unavailable(phone_use_l10n::ios_signing_unavailable()))
    }

    pub async fn logout(&self) -> Result<Value, ApiError> {
        Err(ApiError::unavailable(phone_use_l10n::ios_signing_unavailable()))
    }

    pub async fn signed_ipa(&self, _udid: &str) -> Option<(PathBuf, u64)> {
        None
    }

    pub async fn wda_sign(&self, _session_id: &str, _udid: &str, _force: bool) -> Result<Value, String> {
        Err(phone_use_l10n::ios_signing_unavailable().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_apple_entry_point_reports_missing_signing_without_touching_disk() {
        let dir = tempfile::tempdir().unwrap();
        let apple = Apple::new(dir.path(), "test", AppleConfig { fixture: true, ..Default::default() });
        for lang in [phone_use_l10n::Lang::Zh, phone_use_l10n::Lang::En] {
            phone_use_l10n::scope(lang, async {
                let expected = phone_use_l10n::ios_signing_unavailable();
                assert_eq!(apple.status().await["error"], expected);
                for error in [
                    apple.login(&json!({})).await.unwrap_err(),
                    apple.code(&json!({})).await.unwrap_err(),
                    apple.logout().await.unwrap_err(),
                ] {
                    assert_eq!(error.status, 503);
                    assert_eq!(error.message, expected);
                }
                assert_eq!(apple.wda_sign("s", "device", true).await.unwrap_err(), expected);
                assert!(apple.signed_ipa("device").await.is_none());
            })
            .await;
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
