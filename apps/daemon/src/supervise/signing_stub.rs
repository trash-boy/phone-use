//! Signing-free build: explicit requests fail before delivery; background upkeep is silent.

use std::sync::Arc;

use crate::core::{Daemon, DeviceProfile, Inner, wda_profile_expiry};

impl Daemon {
    pub(super) fn maybe_heal_certificate(self: &Arc<Self>, _g: &mut Inner) {}

    pub(crate) async fn lead_session_checks(self: Arc<Self>) {}

    pub(crate) async fn resign_now(
        self: &Arc<Self>,
        _force: bool,
        _expect: Option<&str>,
    ) -> crate::error::Result<String> {
        Err(crate::error::Error::preflight(phone_use_l10n::ios_signing_unavailable()))
    }

    /// Inspect installed WDA without opening or changing the Apple ID account.
    pub(crate) async fn refresh_device_profile(&self, g: &mut Inner) {
        let Some(device) = g.ios.device.as_ref() else {
            g.ios.dev.device_profile = DeviceProfile::NotChecked;
            return;
        };
        let Some(bundle) = g.persisted.wda_bundle.as_deref() else {
            g.ios.dev.device_profile = DeviceProfile::Missing;
            return;
        };
        g.ios.dev.wda_signed_elsewhere = None;
        g.ios.dev.device_profile = match device.installed_profiles().await {
            Ok(profiles) => match wda_profile_expiry(&profiles, g.persisted.team_id.as_deref(), bundle, &device.udid) {
                Some(expires) => {
                    DeviceProfile::Expires(expires.duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs())
                }
                None => DeviceProfile::Missing,
            },
            Err(e) => DeviceProfile::Unknown(e.to_string()),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Delivery, FailureStage, Request};

    #[tokio::test]
    async fn signing_requests_fail_in_the_callers_language_without_changing_state() {
        let dir = std::env::temp_dir().join(format!("ictl-no-signing-{}", uuid::Uuid::new_v4()));
        let daemon = Daemon::new(crate::Config::from_env(&dir));
        let before = serde_json::to_value(&daemon.inner.lock().await.persisted).unwrap();
        for (lang, expected) in [
            (phone_use_l10n::Lang::Zh, "这个版本没有编译 iOS 签名功能（ios-signing）"),
            (phone_use_l10n::Lang::En, "This build has no iOS signing support (ios-signing feature)"),
        ] {
            for force in [false, true] {
                let response = phone_use_l10n::scope(lang, daemon.resign_now(force, Some("test-device")))
                    .await
                    .unwrap_err()
                    .response();
                assert_eq!(response.delivery(&Request::Resign { force }), Delivery::NotSent);
                assert_eq!(response.failure_stage(), Some(FailureStage::Preflight));
                assert!(matches!(response, crate::protocol::Response::Error { message, .. } if message == expected));
                let request = Request::Resign { force };
                let response = phone_use_l10n::scope(
                    lang,
                    daemon.handle(request.clone(), std::time::Instant::now(), crate::core::CallCtx::default()),
                )
                .await;
                assert_eq!(response.delivery(&request), Delivery::NotSent);
                assert_eq!(response.failure_stage(), Some(FailureStage::Preflight));
                assert!(matches!(response, crate::protocol::Response::Error { message, .. } if message == expected));
            }
        }
        daemon.clone().lead_session_checks().await;
        let mut g = daemon.inner.lock().await;
        daemon.maybe_heal_certificate(&mut g);
        assert!(g.ios.cert_heals.is_empty());
        assert!(g.ios.own_cert.is_none());
        assert!(!g.ios.resigning);
        assert_eq!(serde_json::to_value(&g.persisted).unwrap(), before);
        assert!(!dir.join("account/session-check.json").exists());
        assert!(!dir.join("state.json").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
