//! Installing an app from the bytes of an .ipa (AFC upload to `PublicStaging`, then installation_proxy), and what
//! the phone says about an installed app: its version and the provisioning profile it was installed with (misagent),
//! which tells how long a self-signed app (WDA) still launches. Works in the browser too: no file system.

use std::time::{Duration, UNIX_EPOCH};

use idevice::{
    IdeviceService,
    afc::{AfcClient, opcode::AfcFopenMode},
    installation_proxy::InstallationProxyClient,
    utils::installation::helpers::{PUBLIC_STAGING, PackageType, determine_package_type, ensure_public_staging},
};

use crate::{Device, DeviceError, Result, limit};

/// One app as installation_proxy describes it
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledApp {
    pub bundle_id: String,
    pub name: String,
    /// `CFBundleShortVersionString` (what the user sees, "1.2")
    pub version: Option<String>,
    /// `CFBundleVersion` (the build)
    pub build: Option<String>,
    /// Where it is installed on the phone
    pub path: Option<String>,
    /// The certificate it is signed with (`SignerIdentity`, "Apple Development: …"), when the phone gives it
    pub signer_identity: Option<String>,
}

/// installation_proxy's `Lookup` entry for one app
pub fn parse_installed(bundle_id: &str, info: &plist::Value) -> Option<InstalledApp> {
    let d = info.as_dictionary()?;
    let text = |k: &str| d.get(k).and_then(|v| v.as_string()).filter(|s| !s.is_empty()).map(str::to_owned);
    Some(InstalledApp {
        bundle_id: text("CFBundleIdentifier").unwrap_or_else(|| bundle_id.to_owned()),
        name: text("CFBundleDisplayName").or_else(|| text("CFBundleName")).unwrap_or_default(),
        version: text("CFBundleShortVersionString"),
        build: text("CFBundleVersion"),
        path: text("Path"),
        signer_identity: text("SignerIdentity"),
    })
}

/// A provisioning profile installed on the phone (misagent), the parts that matter for a self-signed app
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSummary {
    pub name: String,
    pub uuid: String,
    /// The team the app ID belongs to (the prefix of `application-identifier`)
    pub team_id: String,
    /// The app ID after the team (`com.example.app`, or `*` for a wildcard profile)
    pub app_id: String,
    /// When it expires, in milliseconds since 1970 (JavaScript's `Date`); after that the app no longer launches
    pub expires_ms: u64,
    pub devices: Vec<String>,
}

/// Reads a .mobileprovision: a CMS envelope around an XML plist, taken from `<?xml` to `</plist>` (not verified).
/// None for anything else
pub fn parse_profile(data: &[u8]) -> Option<ProfileSummary> {
    fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
        hay.windows(needle.len()).position(|w| w == needle)
    }
    let start = find(data, b"<?xml")?;
    let end = find(&data[start..], b"</plist>")? + start + b"</plist>".len();
    let v: plist::Value = plist::from_bytes(&data[start..end]).ok()?;
    let d = v.as_dictionary()?;
    let text = |k: &str| d.get(k).and_then(|v| v.as_string()).unwrap_or_default().to_owned();
    let expires = std::time::SystemTime::from(d.get("ExpirationDate")?.as_date()?);
    let app_identifier = d
        .get("Entitlements")
        .and_then(|e| e.as_dictionary()?.get("application-identifier")?.as_string())
        .unwrap_or_default();
    let (team_id, app_id) = app_identifier.split_once('.').unwrap_or(("", app_identifier));
    Some(ProfileSummary {
        name: text("Name"),
        uuid: text("UUID"),
        team_id: team_id.to_owned(),
        app_id: app_id.to_owned(),
        expires_ms: expires.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64),
        devices: d
            .get("ProvisionedDevices")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_string().map(str::to_owned)).collect())
            .unwrap_or_default(),
    })
}

/// The profile `bundle_id` was installed with on the phone `udid`: one for exactly that app ID (of `team` when
/// given) listing this phone; the one expiring last when it was installed more than once (as v1's `wda_profile`)
pub fn app_profile(profiles: &[Vec<u8>], bundle_id: &str, udid: &str, team: Option<&str>) -> Option<ProfileSummary> {
    profiles
        .iter()
        .filter_map(|p| parse_profile(p))
        .filter(|p| {
            p.app_id == bundle_id
                && team.is_none_or(|t| p.team_id == t)
                && p.devices.iter().any(|d| d.eq_ignore_ascii_case(udid))
        })
        .max_by_key(|p| p.expires_ms)
}

/// How far an install is, 0..=1: uploading counts for the first half, installation_proxy's percentage for the rest
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InstallStage {
    /// bytes sent of the total
    Upload(usize, usize),
    /// installation_proxy's `PercentComplete`
    Install(u64),
}

pub fn install_progress(stage: InstallStage) -> f64 {
    match stage {
        InstallStage::Upload(_, 0) => 0.5,
        InstallStage::Upload(sent, total) => 0.5 * (sent.min(total) as f64 / total as f64),
        InstallStage::Install(p) => 0.5 + 0.5 * (p.min(100) as f64 / 100.0),
    }
}

/// AFC writes in pieces of this size, each a progress step
const UPLOAD_PIECE: usize = 1 << 20;

/// The file every install goes through (idevice's name: v1's `Device::install` uses it too, hence one at a time)
const REMOTE_IPA: &str = "idevice.ipa";

impl Device {
    /// What the phone says about `bundle_id`; None when it isn't installed
    pub async fn installed_app(&self, bundle_id: &str) -> Result<Option<InstalledApp>> {
        limit(phone_use_l10n::text!("查询 App", "look up an app"), Duration::from_secs(30), async {
            let mut proxy = InstallationProxyClient::connect(&*self.provider).await?;
            let found = proxy.get_apps(Some("Any"), Some(vec![bundle_id.to_owned()])).await?;
            Ok(found.get(bundle_id).and_then(|info| parse_installed(bundle_id, info)))
        })
        .await
    }

    /// Installs (or replaces) the app in `ipa`, an .ipa's bytes: uploaded to `PublicStaging` over AFC, then
    /// installation_proxy `Install`. `progress` gets 0..=1 ([`install_progress`]). Returns its bundle ID
    pub async fn install_ipa(&self, ipa: &[u8], mut progress: impl FnMut(f64)) -> Result<String> {
        // one at a time: every install goes through the same file on the phone (see `Device::install`)
        let _one_at_a_time = crate::INSTALLING.lock().await;
        let bundle_id = match determine_package_type(&ipa).await? {
            PackageType::Ipa(b) => b,
            _ => {
                return Err(DeviceError::InvalidInput(phone_use_l10n::text!(
                    "不是 .ipa（Payload/*.app 里没有 Info.plist）",
                    "not an .ipa (no Info.plist in Payload/*.app)"
                )));
            }
        };
        let remote = format!("{PUBLIC_STAGING}/{REMOTE_IPA}");
        progress(install_progress(InstallStage::Upload(0, ipa.len())));
        // a few dozen MB at USB 2 speed, then the phone checks the signature
        limit(phone_use_l10n::text!("上传安装包", "upload the package"), Duration::from_secs(600), async {
            let mut afc = AfcClient::connect(&*self.provider).await?;
            ensure_public_staging(&mut afc).await?;
            let mut fd = afc.open(&remote, AfcFopenMode::WrOnly).await?;
            let mut sent = 0;
            let mut written = Ok(());
            for piece in ipa.chunks(UPLOAD_PIECE) {
                written = fd.write_entire(piece).await;
                if written.is_err() {
                    break;
                }
                sent += piece.len();
                progress(install_progress(InstallStage::Upload(sent, ipa.len())));
            }
            // closed even when a write failed: the phone keeps the descriptor otherwise
            let closed = fd.close().await;
            written?;
            closed?;
            Ok(())
        })
        .await?;
        let progress = std::cell::RefCell::new(progress);
        limit(phone_use_l10n::text!("安装", "install"), Duration::from_secs(600), async {
            let mut proxy = InstallationProxyClient::connect(&*self.provider).await?;
            let mut options = plist::Dictionary::new();
            options.insert("CFBundleIdentifier".into(), bundle_id.clone().into());
            proxy
                .install_with_callback(
                    remote,
                    Some(plist::Value::Dictionary(options)),
                    |(percent, ())| {
                        (progress.borrow_mut())(install_progress(InstallStage::Install(percent)));
                        async {}
                    },
                    (),
                )
                .await?;
            Ok(())
        })
        .await?;
        (progress.borrow_mut())(1.0);
        Ok(bundle_id)
    }

    /// The provisioning profile `bundle_id` was installed with on this phone ([`app_profile`]), `team` when known
    pub async fn app_profile(&self, bundle_id: &str, team: Option<&str>) -> Result<Option<ProfileSummary>> {
        Ok(app_profile(&self.installed_profiles().await?, bundle_id, &self.udid, team))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(app_identifier: &str, devices: &[&str], expires_secs: u64) -> Vec<u8> {
        let mut ent = plist::Dictionary::new();
        ent.insert("application-identifier".into(), app_identifier.into());
        let mut d = plist::Dictionary::new();
        d.insert("Name".into(), "iOS Team Provisioning Profile: test".into());
        d.insert("UUID".into(), "0F0E-UUID".into());
        let at = UNIX_EPOCH + Duration::from_secs(expires_secs);
        d.insert("ExpirationDate".into(), plist::Value::Date(at.into()));
        d.insert("ProvisionedDevices".into(), plist::Value::Array(devices.iter().map(|s| (*s).into()).collect()));
        d.insert("Entitlements".into(), plist::Value::Dictionary(ent));
        let mut xml = Vec::new();
        plist::Value::Dictionary(d).to_writer_xml(&mut xml).unwrap();
        // inside a fake CMS envelope
        let mut out = vec![0x30, 0x82, 0x01, 0x00];
        out.extend(xml);
        out.extend([0x00, 0xa0]);
        out
    }

    const WDA: &str = "com.example.WebDriverAgentRunner.xctrunner";
    const PHONE: &str = "00008130-0019295E012B803A";

    #[test]
    fn a_profile_is_read_out_of_its_envelope() {
        let p = parse_profile(&profile(&format!("TEAM1.{WDA}"), &[PHONE], 2_000_000_000)).unwrap();
        assert_eq!((p.team_id.as_str(), p.app_id.as_str()), ("TEAM1", WDA));
        assert_eq!(p.expires_ms, 2_000_000_000_000);
        assert_eq!(p.devices, [PHONE]);
        assert_eq!(p.uuid, "0F0E-UUID");
        assert!(parse_profile(b"not a profile").is_none());
    }

    #[test]
    fn the_app_profile_is_the_latest_one_for_that_app_on_this_phone() {
        let ps = vec![
            profile(&format!("TEAM1.{WDA}"), &[PHONE], 1_000),
            profile("TEAM1.com.example.other", &[PHONE], 9_000),
            profile(&format!("TEAM2.{WDA}"), &[PHONE], 5_000),
            profile(&format!("TEAM1.{WDA}"), &["00008020-000925043499002E"], 8_000),
            profile(&format!("TEAM1.{WDA}"), &[&PHONE.to_lowercase()], 2_000),
            b"garbage".to_vec(),
        ];
        let exp = |team| app_profile(&ps, WDA, PHONE, team).map(|p| p.expires_ms / 1000);
        assert_eq!(exp(Some("TEAM1")), Some(2_000));
        assert_eq!(exp(None), Some(5_000));
        assert_eq!(exp(Some("TEAM3")), None);
        assert_eq!(app_profile(&ps, WDA, "00008101-AAAA", None), None);
    }

    #[test]
    fn an_installed_app_reads_its_versions() {
        let mut d = plist::Dictionary::new();
        d.insert("CFBundleIdentifier".into(), WDA.into());
        d.insert("CFBundleName".into(), "WebDriverAgentRunner-Runner".into());
        d.insert("CFBundleShortVersionString".into(), "9.15.1".into());
        d.insert("CFBundleVersion".into(), "1".into());
        d.insert("Path".into(), "/private/var/containers/Bundle/Application/X/WebDriverAgentRunner-Runner.app".into());
        let app = parse_installed(WDA, &plist::Value::Dictionary(d)).unwrap();
        assert_eq!(app.name, "WebDriverAgentRunner-Runner");
        assert_eq!((app.version.as_deref(), app.build.as_deref()), (Some("9.15.1"), Some("1")));
        assert_eq!(app.signer_identity, None);
        assert!(parse_installed(WDA, &plist::Value::Boolean(true)).is_none());
    }

    #[test]
    fn install_progress_is_upload_then_install() {
        assert_eq!(install_progress(InstallStage::Upload(0, 10)), 0.0);
        assert_eq!(install_progress(InstallStage::Upload(5, 10)), 0.25);
        assert_eq!(install_progress(InstallStage::Upload(10, 10)), 0.5);
        assert_eq!(install_progress(InstallStage::Upload(0, 0)), 0.5);
        assert_eq!(install_progress(InstallStage::Install(0)), 0.5);
        assert_eq!(install_progress(InstallStage::Install(50)), 0.75);
        assert_eq!(install_progress(InstallStage::Install(250)), 1.0);
    }

    /// The bundle ID comes out of the package itself (idevice's reader, the same on wasm)
    #[tokio::test]
    async fn not_an_ipa_is_refused_before_anything_is_sent() {
        assert!(determine_package_type(&b"PK not really".to_vec()).await.is_err());
    }
}
