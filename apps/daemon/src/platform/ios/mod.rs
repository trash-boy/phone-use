//! iOS transport, supervision, and session state owned by the daemon.

mod driver;
pub(crate) use driver::IosDriver;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use phone_use_ios_device::{AppInfo, Device, Rotation, Tunnel};
use phone_use_ios_wda::{WdaClient, WdaRunner, http::DeviceTransport};
use tokio::task::JoinHandle;

use crate::core::{DeviceProfile, DisplayGeometry, PidCache, Prepared};
use crate::machine::{Backoff, Misses};
use crate::supervise::StartOutcome;

/// iOS state with daemon lifetime. Only `dev` is replaced wholesale on device changes.
pub(crate) struct IosState {
    pub mux: crate::machine::MuxWatch,
    pub usbmuxd: Option<tokio::process::Child>,
    pub usbmuxd_started: Option<Instant>,
    pub usbmuxd_retry_at: Option<Instant>,
    pub usbmuxd_delay: Duration,
    pub health_misses: crate::machine::HealthMisses,
    pub health_link_down: crate::machine::LinkDown,
    pub health_sample: Option<(u64, Instant, phone_use_ios_wda::Result<bool>, Duration)>,
    pub wda_unreachable_until: Option<Instant>,
    pub dev: IosPerDevice,
    pub device: Option<Device>,
    /// HID 和截图用的隧道（HID 会话归它所有）
    pub tunnel: Option<Tunnel>,
    pub wda_supervisor: phone_use_execution::wda_supervisor::Supervisor,
    pub wda_health_epoch: u64,
    /// Identity and control generation of an idle WDA loss. Survives a USB
    /// reconnect, but must never apply to a different device or handback.
    pub pending_wda_read: Option<(String, u64)>,
    pub wda_checked_at: Option<tokio::time::Instant>,
    pub runner: Option<WdaRunner>,
    pub wda: Option<WdaClient<DeviceTransport>>,
    /// 后台启动 WDA 的任务（含挂开发者镜像），巡检里收结果
    pub starting: Option<JoinHandle<StartOutcome>>,
    #[cfg_attr(not(feature = "ios-signing"), allow(dead_code))]
    pub resigning: bool,
    pub wda_misses: Misses,
    pub backoff: Backoff,
    /// Last HID activity. The media stream closes after [`phone_use_ios::DEFAULT_HID_IDLE`] without a viewer or touch.
    pub hid_used: Option<Instant>,
    /// The marker of the HID session open now ([`crate::hidmark`]), removed when it closes properly
    pub hid_marker: Option<std::path::PathBuf>,
    /// Phones an earlier daemon left "viewed remotely" (it ended with a HID session open), and the tries at clearing
    /// that so far ([`crate::hidmark`])
    pub hid_orphans: HashMap<String, u32>,
    /// 原生控制：无障碍会话最近一次使用的时间；空闲超过 [`crate::supervise::AX_IDLE`] 就关掉
    pub ax_used: Option<Instant>,
    /// 原生控制：后台挂开发者镜像（结果：挂上的版本，已挂载为 None；失败时带上「是不是挂载这一步」）
    pub preparing: Option<JoinHandle<Prepared>>,
    /// Control pages watching the screen media stream (`screen.rs`): while there are any, the HID session (which owns
    /// the stream) stays open however long it is idle
    pub screen_viewers: usize,
    /// Of those, the pages in low-bandwidth mode ([`phone_use_protocol::LOW_BANDWIDTH`]): while there are any, the HID
    /// session's video is capped at [`phone_use_ios_device::LOW_BANDWIDTH_BITRATE`]
    pub low_bandwidth_viewers: usize,
    /// 各设备最近一次因为证书自动重签的时间（按 UDID，换设备、重插也记着）：[`crate::supervise::resign::CERT_HEAL_EVERY`] 内
    /// 不再自动重签同一台，免得重签也治不好时反复签
    #[cfg_attr(not(feature = "ios-signing"), allow(dead_code))]
    pub cert_heals: HashMap<String, Instant>,
    /// 本机的签名证书还在不在团队里，和查的时间（会话检查、自动重签前联网查；doctor 显示它，不在持锁时联网）
    #[cfg_attr(not(feature = "ios-signing"), allow(dead_code))]
    pub own_cert: Option<(Instant, bool)>,
    pub next_resign: Instant,
}

impl IosState {
    pub(crate) fn new(now: Instant, hid_orphans: HashMap<String, u32>) -> Self {
        Self {
            mux: Default::default(),
            usbmuxd: None,
            usbmuxd_started: None,
            usbmuxd_retry_at: None,
            usbmuxd_delay: Duration::ZERO,
            health_misses: Default::default(),
            health_link_down: Default::default(),
            health_sample: None,
            wda_unreachable_until: None,
            dev: IosPerDevice::default(),
            device: None,
            tunnel: None,
            wda_supervisor: Default::default(),
            wda_health_epoch: 1,
            pending_wda_read: None,
            wda_checked_at: None,
            runner: None,
            wda: None,
            starting: None,
            resigning: false,
            wda_misses: Misses::default(),
            backoff: Backoff::default(),
            hid_used: None,
            hid_marker: None,
            hid_orphans,
            ax_used: None,
            preparing: None,
            screen_viewers: 0,
            low_bandwidth_viewers: 0,
            cert_heals: HashMap::new(),
            own_cert: None,
            // 启动一分钟后再做第一次重签检查和会话验证，先让设备就绪
            next_resign: now + Duration::from_secs(60),
        }
    }
}

/// What is known about the device being controlled. Replaced as a whole when that device goes away or changes
/// ([`crate::core::Daemon::forget_device`]), so a new field can't be left holding the previous device's value
#[derive(Default)]
pub(crate) struct IosPerDevice {
    /// A blind HID paste leaves its prompt up until the user answers it.
    pub pending_paste: Option<(Instant, phone_use_ios_device::PendingRestore)>,
    pub core: phone_use_ios::execution::CoreState,
    pub input: phone_use_ios::InputContext,
    pub connection_generation: u64,
    pub settled_frame: Option<(Instant, Vec<u8>, &'static str)>,
    pub display: Option<DisplayGeometry>,
    /// Last complete measurement; passive partial samples never extend this window.
    pub display_verified_at: Option<Instant>,
    /// 这台手机上的 WDA 描述文件
    pub device_profile: DeviceProfile,
    /// 那份描述文件里没有本机签名私钥的证书（Some(true)）：WDA 是别的机器、旧的数据目录签的，或本机的证书是后来才
    /// 新建的。这时 WDA 起不来多半是签它的证书被吊销了，用本机的证书重签就好（[`crate::core::Daemon::heal_certificate`]）。
    /// None：不知道（没读到描述文件、本机还没签过名）
    pub wda_signed_elsewhere: Option<bool>,
    /// 最近一次由 WDA 或 SpringBoard 确认的界面旋转及读取时间。只在短暂掉线时给 HID 使用，不持久化
    pub last_rotation: Option<(Instant, Rotation)>,
    /// 开发者镜像连续挂载失败次数，到 3 次清缓存重新下载
    pub ddi_failures: u32,
    /// 原生控制就绪后，上次查开发者镜像和无障碍服务还在不在的时间，和接连几次没查成（[`crate::supervise::native::Liveness`]）
    pub alive_checked: Option<Instant>,
    pub alive_misses: u32,
    /// 最近一次经本进程锁屏的时间（自动解锁要等锁屏过渡走完，见 [`crate::tools::LOCK_SETTLE`]）
    pub last_lock: Option<Instant>,
    /// The orientation of the finger the web viewer is moving (`Request::Touch`), worked out when it touched down
    pub touch_rotation: Option<Rotation>,
    /// Only live touch reports renew this deadline; video/AX traffic must not keep a lost pointer alive.
    pub touch_updated: Option<Instant>,
    pub apps: HashMap<bool, Vec<AppInfo>>,
    /// Log capture for `AppLogs` (developer tools), started by the first request
    pub log_capture: Option<crate::devtools::Capture>,
    /// 原生控制：上次因为无障碍服务不应答而重启手机上 axauditd 的时间（`tools::native::AX_RESTART_EVERY` 内只重启一次）
    pub ax_restarted: Option<Instant>,
    /// Whether taking over the WDA another instance left on this device was tried ([`crate::core::Daemon::take_over_wda`]): once
    /// per device connection
    pub wda_takeover_tried: bool,
    /// How long the request being handled spent unlocking the phone first ([`crate::core::Daemon::ensure_unlocked`]); taken by
    /// [`crate::core::Daemon::dispatch`], which says so in the answer
    pub unlocked: Option<Duration>,
    /// 原生控制：进程号 → Bundle ID（前台 App 由无障碍服务给进程号）
    pub bundles: PidCache<String>,
    /// 原生控制：进程号 → 是不是网页内容进程（WebKit WebContent，网页的元素来自它）
    pub web_pids: PidCache<bool>,
}
