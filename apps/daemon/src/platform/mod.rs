//! Peer platform registry. Only the channel handle crosses threads; executors and their futures may contain Rc.
use std::sync::Arc;
use std::time::Duration;

#[cfg(target_os = "macos")]
pub use phone_use_android::server::pattern as android_pattern;
use phone_use_android::server::{AdbServer, DeviceEntry};
use phone_use_protocol::Request;
use serde::{Deserialize, Serialize};

use crate::core::{Daemon, Inner};

const POLL: Duration = Duration::from_secs(2);
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(1);
mod actor;
mod android;
mod harmony;
pub(crate) use harmony::HarmonyRoutes;
pub(crate) mod ios;
mod wifi;
pub(crate) use actor::{Actor, Executor, PeerDriver, track_flight};
use android::AndroidDiscovery;
pub(crate) use wifi::Wifi;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Platform {
    #[serde(rename = "iOS")]
    Ios,
    #[serde(rename = "Android")]
    Android,
    #[serde(rename = "HarmonyOS NEXT")]
    Harmony,
}

impl std::fmt::Display for Platform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Ios => "iOS",
            Self::Android => "Android",
            Self::Harmony => "HarmonyOS NEXT",
        })
    }
}

impl Platform {
    /// Transport identity prefixes are unchanged; an unrecognized colon ID still takes the non-iOS preflight.
    pub(crate) fn of_id(id: &str) -> Self {
        if id.starts_with("harmony:") {
            Self::Harmony
        } else if id.contains(':') {
            Self::Android
        } else {
            Self::Ios
        }
    }

    pub fn supports(self, capability: Capability) -> bool {
        match self {
            Self::Ios => capability != Capability::AndroidKeyguard,
            Self::Android | Self::Harmony => match capability {
                Capability::AndroidKeyguard => self == Self::Android,
                Capability::Status
                | Capability::Screenshot
                | Capability::Elements
                | Capability::Input
                | Capability::Apps
                | Capability::OpenUrl
                | Capability::WaitFor
                | Capability::ScrollCollect
                | Capability::Settle
                | Capability::Alerts => true,
                Capability::ScreenStream
                | Capability::Touch
                | Capability::Signing
                | Capability::Unlock
                | Capability::Setup
                | Capability::PortForward
                | Capability::AppLogs
                | Capability::CrashReports
                | Capability::InstallApp
                | Capability::UninstallApp
                | Capability::WebInspector => false,
            },
        }
    }

    pub(crate) fn require(self, capability: Capability) -> crate::error::Result<()> {
        if self.supports(capability) { Ok(()) } else { Err(unsupported_on(self, capability)) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeviceRef {
    pub platform: Platform,
    pub id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    Status,
    Screenshot,
    Elements,
    Input,
    Apps,
    OpenUrl,
    WaitFor,
    ScrollCollect,
    Settle,
    Alerts,
    ScreenStream,
    Touch,
    Signing,
    Unlock,
    AndroidKeyguard,
    Setup,
    PortForward,
    AppLogs,
    CrashReports,
    InstallApp,
    UninstallApp,
    WebInspector,
}

impl Capability {
    fn label(self) -> &'static str {
        match self {
            Self::Status => phone_use_l10n::tr!("设备状态", "Device status"),
            Self::Screenshot => phone_use_l10n::tr!("截图", "Screenshot"),
            Self::Elements => phone_use_l10n::tr!("读取元素", "Read elements"),
            Self::Input => phone_use_l10n::tr!("输入", "Input"),
            Self::Apps => phone_use_l10n::tr!("App 控制", "App control"),
            Self::OpenUrl => phone_use_l10n::tr!("打开链接", "Open URL"),
            Self::WaitFor => phone_use_l10n::tr!("等待元素", "Wait for elements"),
            Self::ScrollCollect => phone_use_l10n::tr!("滚动收集", "Scroll collection"),
            Self::Settle => phone_use_l10n::tr!("等待界面稳定", "Settle"),
            Self::Alerts => phone_use_l10n::tr!("检查弹窗", "Alert check"),
            Self::ScreenStream => phone_use_l10n::tr!("屏幕流", "Screen stream"),
            Self::Touch => phone_use_l10n::tr!("连续触控", "Continuous touch"),
            Self::Signing => phone_use_l10n::tr!("WDA 签名", "WDA signing"),
            Self::Unlock => phone_use_l10n::tr!("解锁", "Unlock"),
            Self::AndroidKeyguard => phone_use_l10n::tr!("安卓系统解锁", "Android keyguard"),
            Self::Setup => phone_use_l10n::tr!("设备设置", "Device setup"),
            Self::PortForward => phone_use_l10n::tr!("端口转发", "Port forwarding"),
            Self::AppLogs => phone_use_l10n::tr!("App 日志", "App logs"),
            Self::CrashReports => phone_use_l10n::tr!("崩溃报告", "Crash reports"),
            Self::InstallApp => phone_use_l10n::tr!("安装 App", "Install app"),
            Self::UninstallApp => phone_use_l10n::tr!("卸载 App", "Uninstall app"),
            Self::WebInspector => phone_use_l10n::tr!("Web Inspector", "Web Inspector"),
        }
    }
}

pub(crate) fn unsupported_on(platform: Platform, capability: Capability) -> crate::error::Error {
    let capability = capability.label();
    crate::error::Error::preflight(phone_use_l10n::trf!(
        "{platform} 设备不支持：{capability}",
        "{capability} is not supported on {platform}"
    ))
}

/// Host requests have no device capability. Every request must be classified explicitly.
pub fn capability_of(req: &Request) -> Option<Capability> {
    use Capability::*;
    match req {
        Request::Status => Some(Status),
        Request::Screenshot { .. } => Some(Screenshot),
        Request::Observe { .. } | Request::ListElements { .. } => Some(Elements),
        Request::Tap { .. }
        | Request::TapSequence { .. }
        | Request::TapElement { .. }
        | Request::Swipe { .. }
        | Request::LongPress { .. }
        | Request::TypeText { .. }
        | Request::ReplaceText { .. }
        | Request::PressButton { .. } => Some(Input),
        Request::ListApps { .. } | Request::LaunchApp { .. } | Request::TerminateApp { .. } => Some(Apps),
        Request::OpenUrl { .. } => Some(OpenUrl),
        Request::WaitFor { .. } | Request::WaitForDisappearance { .. } => Some(WaitFor),
        Request::ScrollCollect(..) => Some(ScrollCollect),
        Request::Settle { .. } => Some(Settle),
        Request::AlertCheck => Some(Alerts),
        Request::ScreenStream | Request::MjpegStream => Some(ScreenStream),
        Request::Touch { .. } => Some(Touch),
        Request::Resign { .. } => Some(Signing),
        Request::UnlockReset | Request::UnlockResetDevice { .. } => Some(Unlock),
        Request::AndroidUnlock { .. } => Some(AndroidKeyguard),
        Request::SetupStep { .. } => Some(Setup),
        Request::WdaForward { .. } => Some(PortForward),
        Request::AppLogs { .. } => Some(AppLogs),
        Request::CrashReports { .. } => Some(CrashReports),
        Request::InstallApp { .. } => Some(InstallApp),
        Request::UninstallApp { .. } => Some(UninstallApp),
        Request::WebTargets | Request::WebEval { .. } => Some(WebInspector),
        Request::Daemon
        | Request::Doctor
        | Request::WifiPair { .. }
        | Request::WifiIosPair { .. }
        | Request::WifiIosPin { .. }
        | Request::WifiIosList
        | Request::WifiPairQr { .. }
        | Request::WifiConnect { .. }
        | Request::WifiDisconnect { .. }
        | Request::WifiEnable { .. }
        | Request::WifiList
        | Request::ListDevices
        | Request::SelectDevice { .. }
        | Request::PinCurrent { .. }
        | Request::TaskOpen { .. }
        | Request::TaskEvents { .. }
        | Request::TaskList
        | Request::TaskControl { .. }
        | Request::TaskAgent
        | Request::TaskCheck
        | Request::TaskStep { .. }
        | Request::TaskStepDone { .. }
        | Request::TaskConfirm { .. }
        | Request::TaskNote { .. }
        | Request::TaskFinish { .. } => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub platform: Platform,
    pub id: String,
    pub name: String,
    pub model: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<phone_use_protocol::TransportKind>,
    /// Actual ADB route, which can change while the selected ID stays fixed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adb_serial: Option<String>,
}

impl DeviceRecord {
    pub fn hint(&self) -> String {
        match self.state.as_str() {
            "device" => String::new(),
            "connecting" if self.platform == Platform::Harmony => {
                phone_use_l10n::tr!("正在与鸿蒙设备进行 HDC 握手…", "Connecting to HarmonyOS HDC…").into()
            }
            "unauthorized" if self.platform == Platform::Harmony => phone_use_harmony::UNAUTHORIZED_STATUS.into(),
            "unauthorized" => phone_use_l10n::tr!(
                "未授权：请在手机上接受 ADB 调试 RSA 授权提示",
                "unauthorized: accept the ADB debugging RSA prompt on the phone"
            )
            .into(),
            other => phone_use_l10n::trf!("设备不可用：{other}", "Device unavailable: {other}"),
        }
    }

    pub(crate) fn info(&self) -> phone_use_ios_device::DeviceInfo {
        phone_use_ios_device::DeviceInfo {
            udid: self.id.clone(),
            name: self.name.clone(),
            product_type: self.model.clone(),
            product_version: String::new(),
        }
    }
}

pub(crate) struct Device {
    pub identity: DeviceRecord,
    pub actor: Option<Actor>,
}

pub(crate) async fn discover(server: &AdbServer) -> Result<Vec<DeviceEntry>, ()> {
    tokio::time::timeout(DISCOVERY_TIMEOUT, server.devices()).await.map_err(|_| ())?.map_err(|_| ())
}

pub fn adb_hint() -> &'static str {
    phone_use_l10n::tr!(
        "Android：连不上本地 ADB server；安装 Android platform-tools 并运行 adb start-server（ANDROID_ADB_SERVER_PORT，默认 5037）",
        "Android: no local ADB server; install Android platform-tools and run adb start-server (ANDROID_ADB_SERVER_PORT, default 5037)"
    )
}

impl Inner {
    /// Absence of a selection keeps the legacy iOS path, even with no current device.
    pub(crate) fn selected_platform(&self) -> Platform {
        self.selected.as_ref().map_or(Platform::Ios, |d| d.platform)
    }

    pub(crate) fn is_ios_selected(&self) -> bool {
        self.selected_platform() == Platform::Ios
    }

    pub(crate) fn non_ios_selected(&self) -> Option<&DeviceRef> {
        self.selected.as_ref().filter(|d| d.platform != Platform::Ios)
    }

    /// Preserve the current-device precedence used by admission, task binding and leases.
    pub(crate) fn current_id(&self) -> Option<&str> {
        self.ios.device.as_ref().map(|d| d.udid.as_str()).or_else(|| self.non_ios_selected().map(|d| d.id.as_str()))
    }

    pub(crate) fn current_transport(&self) -> Option<phone_use_protocol::TransportKind> {
        if let Some(device) = &self.ios.device {
            Some(device.transport())
        } else {
            self.peers.get(self.current_id()?).and_then(|p| p.identity.transport)
        }
    }

    pub(crate) fn peer_endpoint<'a>(&'a self, peer: &'a Device) -> Option<&'a str> {
        if peer.identity.transport != Some(phone_use_protocol::TransportKind::Wifi) {
            return None;
        }
        match peer.identity.platform {
            Platform::Android => peer.identity.adb_serial.as_deref(),
            Platform::Harmony => self.harmony_endpoint(peer.actor.as_ref()?),
            Platform::Ios => None,
        }
    }

    pub(crate) fn peer_via(peer: &Device) -> Option<&'static str> {
        if peer.identity.transport != Some(phone_use_protocol::TransportKind::Wifi) {
            return None;
        }
        match peer.identity.platform {
            Platform::Android => Some("ADB"),
            Platform::Harmony => Some("HDC"),
            Platform::Ios => None,
        }
    }

    pub(crate) fn current_via(&self) -> Option<&'static str> {
        if let Some(device) = &self.ios.device {
            return (device.transport() == phone_use_protocol::TransportKind::Wifi)
                .then_some(if device.is_remote_pairing() { "RemotePairing" } else { "usbmuxd" });
        }
        Self::peer_via(self.peers.get(self.current_id()?)?)
    }

    pub(crate) fn current_endpoint(&self) -> Option<String> {
        if let Some(device) = &self.ios.device {
            device.network_address()
        } else {
            self.peer_endpoint(self.peers.get(self.current_id()?)?).map(str::to_owned)
        }
    }

    /// A named non-iOS target also fails preflight when the current selection is iOS or absent.
    pub(crate) fn request_platform(&self, id: Option<&str>) -> Platform {
        self.non_ios_selected().map_or_else(|| id.map_or(Platform::Ios, Platform::of_id), |d| d.platform)
    }

    pub(crate) fn require(&self, capability: Capability) -> crate::error::Result<()> {
        self.selected_platform().require(capability)
    }

    pub(crate) fn require_request(&self, req: &Request) -> crate::error::Result<()> {
        if let Some(capability) = capability_of(req) {
            match req {
                Request::SetupStep { udid, .. } => self.request_platform(Some(udid)).require(capability)?,
                _ => self.require(capability)?,
            }
        }
        Ok(())
    }
}

impl Daemon {
    pub(crate) fn spawn_discovery(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let weak = Arc::downgrade(self);
        tokio::task::spawn_local(async move {
            let mut android = AndroidDiscovery::default();
            let mut ticks = tokio::time::interval(POLL);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticks.tick().await;
                let Some(d) = weak.upgrade() else { break };
                let server = &d.wifi.server;
                let mut found = discover(server).await;
                if d.cfg.wifi_only && let Ok(entries) = &mut found {
                    entries.retain(|e| e.transport() == phone_use_protocol::TransportKind::Wifi);
                }
                if let Ok(entries) = &found {
                    let selected = d.discovery_target();
                    android.identify(server, entries, selected.as_deref()).await;
                    d.wifi.learn_serials(&android, entries);
                    d.wifi.reconnect(entries, &android);
                } else {
                    // A restarted ADB server can reuse transport IDs.
                    android = AndroidDiscovery::default();
                }
                let harmony = if d.cfg.wifi_only {
                    Ok(Vec::new())
                } else {
                    phone_use_harmony::native::discover().await
                };
                let mut g = d.inner.lock().await;
                let before: Vec<_> = g.peers.values().map(|d| d.identity.clone()).collect();
                let available = g.adb_available;
                let hdc_available = g.hdc_available;
                g.hdc_available = harmony.is_ok();
                android.note_android(&mut g, server, found);
                // Enumeration failure is not evidence that every HDC device disconnected.
                match harmony {
                    Ok(found) => d.note_harmony(&mut g, found),
                    Err(e) => {
                        tracing::debug!("HarmonyOS discovery: {e}");
                        d.refresh_harmony_wifi(&mut g);
                    }
                }
                g.hdc_available |= g.peers.values().any(|d| d.identity.platform == Platform::Harmony && d.identity.state == "device");
                let changed = available != g.adb_available
                    || hdc_available != g.hdc_available
                    || before != g.peers.values().map(|d| d.identity.clone()).collect::<Vec<_>>();
                if changed {
                    d.publish(&g);
                    d.wake.notify_one();
                }
            }
        })
    }

    pub(crate) async fn online_peer(&self, g: &mut Inner, id: &str) {
        if g.current_id() != Some(id) {
            self.forget_device(g).await;
            g.ios.device = None;
            g.selected = Some(DeviceRef {
                platform: g.peers.get(id).map_or_else(|| Platform::of_id(id), |d| d.identity.platform),
                id: id.to_owned(),
            });
        }
        if let Some(device) = g.peers.get(id) {
            g.info = Some(device.identity.info());
            let state = if device.actor.is_some() && device.identity.state == "device" {
                crate::machine::DeviceState::Ready
            } else {
                crate::machine::DeviceState::NeedsTrust
            };
            self.set_state(g, state);
            g.offline_since = None;
        }
    }
}

/// Local Android identities, also used when registering a named instance without a running daemon.
pub async fn android_ids() -> Vec<String> {
    let server = AdbServer::default();
    let entries = discover(&server).await.unwrap_or_default();
    let mut android = AndroidDiscovery::default();
    android.identify(&server, &entries, None).await;
    android.routes(entries).into_keys().collect()
}

/// Local peer identities, including HDC phones that have not yet authorized this host.
pub async fn local_ids() -> Vec<String> {
    let mut ids = android_ids().await;
    if let Ok(devices) = phone_use_harmony::native::discover().await {
        ids.extend(devices.into_iter().map(|d| format!("harmony:{}", d.serial)));
    }
    ids
}

#[cfg(test)]
mod tests;
