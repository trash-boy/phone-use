//! 守护进程核心：唯一持有设备的进程。共享状态、请求分发、快照。
//!
//! 并发模型（全部跑在主循环的 LocalSet 里，单线程协作）：
//! - 设备相关的状态在 `Inner` 里，一把锁串行访问：HID 会话、WDA 会话只能有一个持有者，
//!   也不会出现 toolkit 那种「长请求期间被巡检误判 WDA 挂了」的问题
//! - 每个控制请求一个任务，拿到锁才执行；巡检（`crate::supervise`）拿不到锁就跳过这一轮
//! - 耗时的事不持锁：启动 WDA（含挂开发者镜像，最长约 2 分钟）、重签、会话检查在后台跑，做完再持锁写结果
//! - `status` 读发布出来的快照（watch 通道），不碰锁
//! - 改变手机状态的请求排队超过 [`STALE`] 就放弃，免得点击落到已经变了的屏幕上
//!
//! 分在几个文件里：这里是状态和设备会话的基本操作，`persist` 是存到 `state.json` 的状态和签名描述文件，`dispatch` 是
//! 请求的分流、准入和执行

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use phone_use_ios_device::{Device, DeviceError, DeviceInfo, Rotation, ScreenSize, Tunnel, UsbDevice};
use phone_use_ios_unlock::UnlockConfig;
use phone_use_ios_wda::{WdaClient, http::DeviceTransport};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, watch};

use crate::config::Config;
use crate::eventlog::EventLog;
use crate::machine::DeviceState;
use crate::notify::{self, Dedup, Event};
use crate::platform::ios::{IosPerDevice, IosState};
use crate::protocol::{Delivery, FailureStage, Request, Response};
use crate::watchdog::Heartbeat;

pub const TICK: Duration = Duration::from_secs(10);
/// 改变手机状态的请求排队超过这么久就放弃
pub const STALE: Duration = Duration::from_secs(30);

pub(crate) mod dispatch;
pub(crate) mod ios;
mod persist;
#[cfg(test)]
pub(crate) mod tests;
mod unlock;

pub(crate) use dispatch::in_background;
#[cfg(feature = "ios-signing")]
pub use persist::wda_profile;
pub use persist::{ButtonWays, DetachedWda, DeviceProfile, Persisted, ResignRecord, wda_profile_expiry};

/// 一次请求的附带条件（来自请求里的 [`phone_use_protocol::CANCEL_ON_CLOSE`]、[`phone_use_protocol::EXPECT_UDID`]）
#[derive(Default)]
pub struct CallCtx {
    pub diagnostic_id: Option<u64>,
    pub trace: Option<phone_use_protocol::TraceContext>,
    pub action_deadline: Option<crate::protocol::ActionDeadline>,
    /// Some for a relay, including when the gateway forbids implicit input.
    pub relay_input_blocked: Option<bool>,
    /// 调用方断开时收到信号。还在排队等设备锁的请求就不执行了；
    /// 已经开始执行的照常做完（中途打断会留下改了一半的 WDA 设置）
    pub gone: Option<tokio::sync::oneshot::Receiver<()>>,
    /// 正在控制的不是这台就不执行
    pub expect_udid: Option<String>,
    /// Identity of the measured display used for this coordinate.
    pub expect_view: Option<String>,
    /// The token of the task this request belongs to ([`phone_use_protocol::TASK`])
    pub task: Option<String>,
    /// The task's step it belongs to ([`phone_use_protocol::TASK_STEP`])
    pub task_step: Option<u64>,
    /// The process that sent it (the socket's peer), when the system says
    pub peer: Option<u32>,
    /// A poll that gives way to actions ([`phone_use_protocol::BACKGROUND`])
    pub background: bool,
    /// A screen stream for a page in low-bandwidth mode ([`phone_use_protocol::LOW_BANDWIDTH`])
    pub low_bandwidth: bool,
    /// Someone watches the screen ([`phone_use_protocol::WATCHED`])
    pub watched: bool,
}

/// Logical points measured on this connection. A different id invalidates queued coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayGeometry {
    pub id: String,
    pub width: f64,
    pub height: f64,
    pub rotation: u16,
}

impl DisplayGeometry {
    pub(crate) fn update(current: &mut Option<Self>, measurement: Option<(ScreenSize, Rotation)>) -> bool {
        let Some((size, rotation)) = measurement else { return current.take().is_some() };
        let width = size.width;
        let height = size.height;
        let rotation = rotation.degrees();
        if current.as_ref().is_some_and(|v| (v.width, v.height, v.rotation) == (width, height, rotation)) {
            return false;
        }
        *current = Some(Self { id: uuid::Uuid::new_v4().to_string(), width, height, rotation });
        true
    }
}

/// 快照：`phone-use status` 显示
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<serde_json::Value>,
    #[serde(skip)]
    pub(crate) health_checked_at: Option<tokio::time::Instant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<phone_use_protocol::HealthSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wda_supervisor: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<crate::diagnostics::HealthDiagnostics>,
    /// Older daemons do not report process identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance: Option<bool>,
    pub state: DeviceState,
    pub device: Option<DeviceInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<phone_use_protocol::TransportKind>,
    /// 已连接的全部设备（读不到名字的只有 UDID）
    #[serde(default)]
    pub devices: Vec<DeviceInfo>,
    #[serde(default)]
    // Wire key kept from before the platform rename; status clients read it.
    #[serde(rename = "foreign_devices")]
    pub peer_devices: Vec<crate::platform::DeviceRecord>,
    #[serde(default)]
    pub adb_available: bool,
    #[serde(default)]
    pub hdc_available: bool,
    #[serde(default)]
    pub display: Option<DisplayGeometry>,
    /// 选定的设备：`IPHONE_UDID` 或运行中选的；None 是自动选
    #[serde(default)]
    pub pinned: Option<String>,
    #[serde(default)]
    pub pinned_by_env: bool,
    pub persisted: Persisted,
    /// 当前这台手机上的 WDA 描述文件
    #[serde(default)]
    pub device_profile: DeviceProfile,
    /// 当前这台手机原生控制（iOS 27 起默认，不用 WDA）。旧的守护进程不报，当作 false
    #[serde(default)]
    pub native: bool,
    pub auto_unlock: bool,
    pub unlock_disabled: bool,
    pub notify_configured: bool,
    pub log_tail: Vec<String>,
    /// Which instance answers ([`InstanceIdentity`]); older daemons don't say
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<InstanceIdentity>,
    /// Tasks being opened now, from before the update intent is looked at until they are listed: an update waits
    /// for none (docs/dev/multi-instance-plan.md 5.3)
    #[serde(default)]
    pub task_opening: usize,
    /// The other connected devices this instance can't switch to, by UDID, read when the
    /// snapshot is asked for; older daemons don't say
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub elsewhere: std::collections::BTreeMap<String, Elsewhere>,
    /// `select auto` is refused: the default instance beside named ones (or a registry that can't be read). Older
    /// daemons don't say
    #[serde(default)]
    pub no_auto: bool,
    /// `select` refuses every device: the default instance can't read the instance registry. Older daemons don't say
    #[serde(default)]
    pub no_switch: bool,
}

/// Why this instance can't switch to a device: who has it (what `select` refuses, read when asked)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Elsewhere {
    /// Another instance controls it now (its lease)
    Controlled(String),
    /// Registered to (or being added as) a named instance that doesn't control it now (its service stopped or not
    /// up yet): the default instance can't take it all the same
    Registered(String),
}

impl Elsewhere {
    /// For a device line, without brackets
    pub fn describe(&self) -> String {
        match self {
            Self::Controlled(n) => phone_use_l10n::trf!("由实例 {n} 控制", "controlled by the instance {n}"),
            Self::Registered(n) => phone_use_l10n::trf!("登记给了实例 {n}", "registered to the instance {n}"),
        }
    }
}

/// Which daemon this is (docs/dev/multi-instance-plan.md 3.2, 4.4): reported by the daemon itself, so a command never
/// infers it from what it would work out on its own
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceIdentity {
    /// `default` or the instance's name
    pub name: String,
    /// [`crate::instance::DEFAULT_ID`] or the id `instance add` gave it
    pub id: String,
    pub data_dir: std::path::PathBuf,
    /// The data root every instance shares
    pub root: std::path::PathBuf,
    /// The instance registry it reads (`instance add` refuses one that isn't the registry it writes)
    #[serde(default)]
    pub registry: std::path::PathBuf,
    pub socket: std::path::PathBuf,
    /// New at every start: a token made with an earlier start's generation is never taken
    pub boot_id: String,
    /// Moves on with every selection written
    pub selection_generation: u64,
}

/// What a process of the phone is, by its number, for a while ([`PidCache::FOR`]). A number is given to another
/// process only once the phone has gone through all of them (iOS: up to 99999), which takes far longer than that; kept
/// for good, an entry could name an app that is long gone, and a task's scope would go by it (a daemon runs for weeks)
#[derive(Debug)]
pub struct PidCache<V> {
    entries: HashMap<i64, (Instant, V)>,
}

impl<V> Default for PidCache<V> {
    fn default() -> Self {
        Self { entries: HashMap::new() }
    }
}

impl<V> PidCache<V> {
    pub const FOR: Duration = Duration::from_secs(10 * 60);
    /// More than this and it starts again (processes come and go)
    const MAX: usize = 200;

    pub fn get(&self, pid: i64) -> Option<&V> {
        self.get_at(pid, Instant::now())
    }

    fn get_at(&self, pid: i64, now: Instant) -> Option<&V> {
        self.entries.get(&pid).filter(|(at, _)| now.saturating_duration_since(*at) < Self::FOR).map(|(_, v)| v)
    }

    pub fn insert(&mut self, pid: i64, v: V) {
        self.insert_at(pid, v, Instant::now());
    }

    fn insert_at(&mut self, pid: i64, v: V, now: Instant) {
        // an entry renewed takes no room
        if self.entries.len() >= Self::MAX && !self.entries.contains_key(&pid) {
            self.entries.retain(|_, (at, _)| now.saturating_duration_since(*at) < Self::FOR);
            if self.entries.len() >= Self::MAX {
                self.entries.clear();
            }
        }
        self.entries.insert(pid, (now, v));
    }

    pub fn remove(&mut self, pid: i64) {
        self.entries.remove(&pid);
    }
}

/// What preparing a phone for native control gives: the developer disk image's version if it was mounted just now,
/// and what became of the WDA launched in the background earlier (if one was recorded for it); failed, whether it was
/// the mount itself
pub(crate) type Prepared =
    std::result::Result<(Option<String>, Option<(String, crate::detached::StoppedWda)>), (DeviceError, bool)>;

pub(crate) struct Inner {
    pub persisted: Persisted,
    pub ios: IosState,
    pub state: DeviceState,
    pub info: Option<DeviceInfo>,
    /// 最近一轮巡检时 USB 上接着的全部设备
    pub connected: Vec<UsbDevice>,
    pub peers: std::collections::BTreeMap<String, crate::platform::Device>,
    pub harmony: crate::platform::HarmonyRoutes,
    pub selected: Option<crate::platform::DeviceRef>,
    /// Latest wireless ADB states before USB preference collapses duplicate routes.
    pub adb_wifi: std::collections::BTreeMap<String, String>,
    pub adb_available: bool,
    pub hdc_available: bool,
    /// The lease of the device this instance controls or is to control (docs/dev/multi-instance-plan.md 4.1)
    pub lease: Option<crate::lease::Lease>,
    /// 每次 USB 接入的设备信息；字段不齐时限制重试频率
    pub infos: HashMap<String, crate::devices::CachedInfo>,
    /// 连续列不出设备的次数（usbmuxd 抖一下不立刻当成离线）
    pub list_errors: u32,
    pub offline_since: Option<Instant>,
    /// The device that went offline, for the notification once it has been gone long enough (its details are gone)
    pub offline_target: Option<crate::notify::Target>,
    /// 最近一次读到的元素树。只在调用方允许（max_age_ms）时复用；改变界面的操作做完就清掉
    pub elements_cache: Option<(Instant, phone_use_ui::Tree)>,
    pub dedup: Dedup,
}

pub struct Daemon {
    pub(crate) wifi: crate::platform::Wifi,
    pub(crate) diagnostics: Arc<std::sync::Mutex<crate::diagnostics::Diagnostics>>,
    pub cfg: Config,
    pub log: EventLog,
    pub(crate) inner: Mutex<Inner>,
    snap: watch::Sender<Snapshot>,
    /// The kept Web Inspector connection (developer tools), separate from `inner` so a slow page doesn't hold up
    /// taps and screenshots; see [`crate::web`]
    pub(crate) web: Mutex<Option<crate::web::WebConn>>,
    pub(crate) heartbeat: crate::watchdog::Heartbeat,
    /// AI tasks: who may act on the phone while one runs (see [`crate::tasks`])
    pub(crate) tasks: crate::tasks::Tasks,
    /// A supervision round is due now, not at the next [`TICK`]: starting WDA finished, so its outcome is taken
    /// (ready seconds sooner after a restart or a hang)
    pub(crate) wake: Arc<tokio::sync::Notify>,
    /// Recheck HID when a session opens, the last viewer leaves or a finger lifts.
    pub(crate) hid_wake: tokio::sync::Notify,
    /// Actions waiting for the device lock: a background check doesn't start while there are any
    /// ([`phone_use_protocol::BACKGROUND`])
    waiting: std::sync::atomic::AtomicUsize,
    /// An action started waiting: a background check that runs gives the phone up
    give_way: tokio::sync::Notify,
    /// When the last action was done: background checks wait for a quiet moment (`dispatch::quiet_before`)
    last_action: std::sync::Mutex<Option<Instant>>,
    /// Details of devices other than the controlled one, read in the background (a lockdown query can take up to
    /// 15 s, which the device lock shouldn't wait for); taken into [`Inner::infos`] at the next round
    pub(crate) probed: crate::devices::Probed,
    /// The interface rotation (degrees) for the pages watching the screen video, sampled once for all of them
    /// while any watches (see [`crate::screen`])
    pub(crate) rotation: watch::Sender<Option<u32>>,
    /// The rotation sampler is running
    pub(crate) rotation_sampling: std::sync::atomic::AtomicBool,
    /// New at every start ([`InstanceIdentity::boot_id`])
    pub(crate) boot_id: String,
    /// Work on the device without the device lock, and switching devices ([`crate::admission`])
    pub(crate) gate: Arc<crate::admission::Gate>,
    /// Held while the selected device changes, and while a task is opened (docs/dev/multi-instance-plan.md 4.1):
    /// taken before the device lock, never after
    pub(crate) select_latch: tokio::sync::Mutex<()>,
    /// A lease taken in the background after a probe let go of it, for the next round ([`crate::lease`])
    pub(crate) claimed: std::sync::Mutex<Option<crate::lease::Lease>>,
    /// The device that background claim is for; another chosen meanwhile cancels it (what it gets is let go of)
    pub(crate) claim_for: std::sync::Mutex<Option<String>>,
    /// That background claim is under way
    pub(crate) claiming: std::sync::atomic::AtomicBool,
    /// At most this many other devices' details are read at once
    pub(crate) probes: Arc<tokio::sync::Semaphore>,
    /// The `wda-bridge` connections open ([`crate::forward`])
    pub(crate) forwards: Arc<crate::forward::Forwards>,
    /// Tasks being opened now ([`Snapshot::task_opening`])
    pub(crate) task_opening: std::sync::atomic::AtomicUsize,
    /// Counts the selections written since the start ([`InstanceIdentity::selection_generation`])
    pub(crate) selection_generation: std::sync::atomic::AtomicU64,
}

impl Daemon {
    /// Whether an action was done in the last `within`, or one waits for the device lock: slow background requests
    /// to WDA wait for a quiet moment ([`phone_use_protocol::BACKGROUND`], the screen size in `sample_display`)
    pub(crate) fn acting_now(&self, within: Duration) -> bool {
        self.waiting.load(std::sync::atomic::Ordering::SeqCst) > 0
            || self.last_action.lock().unwrap_or_else(|p| p.into_inner()).is_some_and(|t| t.elapsed() < within)
    }
}

/// 停掉 HID 会话（屏幕媒体流），隧道保留。媒体流不停的话手机一直以为「配对的电脑」在看屏幕：
/// 灵动岛常驻图标、不会自动锁屏，本进程退出、拔插数据线都清不掉（iOS 27 真机）
pub(crate) async fn close_hid(g: &mut Inner) {
    g.ios.dev.touch_rotation = None;
    g.ios.dev.touch_updated = None;
    if let Some(t) = g.ios.tunnel.as_mut() {
        let had_hid = t.hid_open();
        t.close_hid().await;
        if had_hid && g.ios.wda.is_none() {
            g.ios.dev.core.reconcile_input();
        }
    }
    hid_closed(g);
}

/// The HID session was closed properly: its marker goes, and with it any state an earlier daemon left on that phone
/// (closing a session clears it, see [`crate::hidmark`])
fn hid_closed(g: &mut Inner) {
    g.ios.hid_used = None;
    if let Some(p) = g.ios.hid_marker.take() {
        if let Some(udid) = p.file_name().and_then(|n| n.to_str()) {
            g.ios.hid_orphans.remove(udid);
        }
        let _ = std::fs::remove_file(p);
    }
}

/// 丢掉隧道。一律走这里：先停 HID 媒体流再断（见 [`close_hid`]）
pub(crate) async fn drop_tunnel(g: &mut Inner) {
    g.ios.dev.connection_generation = g.ios.dev.connection_generation.wrapping_add(1);
    g.ios.dev.core.invalidate();
    g.ios.dev.settled_frame = None;
    g.ios.dev.touch_rotation = None;
    g.ios.dev.touch_updated = None;
    if let Some(t) = g.ios.tunnel.take() {
        // boxed: the future holds the whole tunnel, and every tool that may drop it would carry that
        Box::pin(t.close()).await;
        if g.ios.wda.is_none() {
            g.ios.dev.core.reconcile_input();
        }
    }
    if g.ios.wda.is_none() && let Some(device) = &g.ios.device {
        device.reset_remote_tunnel().await;
    }
    hid_closed(g);
}

/// 一台设备的简短说明：`名字(型号 iOS 版本,UDID)`，英文是 `name (model iOS version, UDID)`；读不到名字时只有 UDID
pub fn device_label(i: &DeviceInfo) -> String {
    if let Some((platform, _)) = i.udid.split_once(':') {
        return format!("{} ({platform}, {})", i.name, i.udid);
    }
    if i.name.is_empty() && i.product_type.is_empty() {
        i.udid.clone()
    } else {
        let (name, model, version, udid) = (&i.name, &i.product_type, &i.product_version, &i.udid);
        phone_use_l10n::trf!("{name}({model} iOS {version},{udid})", "{name} ({model} iOS {version}, {udid})")
    }
}

/// WDA 不可用时的说明。HID 后备路线靠 iOS 27 起才有的 CoreDevice 屏幕服务，低版本不能说「照常用」
pub(crate) fn wda_down(state: &DeviceState, info: Option<&DeviceInfo>) -> String {
    // 没接设备时 WDA 不会自己起来，也没有 HID 后备
    if matches!(state, DeviceState::Absent) {
        return phone_use_l10n::trf!(
            "WDA 不可用(手机未连接)\n{}",
            "WDA unavailable (phone not connected)\n{}",
            crate::devices::wifi_hint()
        );
    }
    if let DeviceState::WdaFailed { .. } = state {
        return state.describe();
    }
    // 原生控制（iOS 27 起不用 WDA）：只是还没准备好
    if let DeviceState::Preparing { .. } = state {
        return phone_use_l10n::trf!(
            "手机还没准备好({}),通常几秒到半分钟;截图、点击、滑动、按键可照常用",
            "The phone isn't ready yet ({}), usually a few seconds to half a minute; screenshots, taps, swipes and buttons still work",
            state.describe()
        );
    }
    let fallback = if hid_supported(info) {
        phone_use_l10n::tr!("截图/点击/滑动/按键可照常用", "screenshots/taps/swipes/buttons still work")
    } else {
        phone_use_l10n::tr!(
            "这台手机 iOS 低于 27,没有 HID 后备路线,WDA 恢复前截图、点击等操作都用不了",
            "this phone runs iOS below 27 and has no HID fallback, so screenshots, taps etc. don't work until WDA is back"
        )
    };
    // 状态还是「就绪」：WDA 在两次巡检之间刚掉线，下一轮巡检才会发现并重新拉起
    let why = if *state == DeviceState::Ready {
        phone_use_l10n::tr!("刚掉线", "just dropped").to_owned()
    } else {
        state.describe()
    };
    phone_use_l10n::trf!(
        "WDA 不可用({why}),守护进程一般 1~2 分钟内会拉起;{fallback}",
        "WDA unavailable ({why}), the daemon usually restarts it within 1-2 minutes; {fallback}"
    )
}

/// How an action reaches the device in use, decided once per action ([`Daemon::route`]). An action that has a way for
/// each matches all four (no `_`): a new action then has to say what it does natively and with WDA down too, which
/// is where a forgotten branch used to hide.
///
/// Not for fallback chains: an action that tries WDA and goes on over HID when WDA turns out unreachable (taps,
/// swipes, typing, buttons, screenshots) starts with `self.wda(g)` and falls through, since the route was WDA when it
/// started. Nor for questions only WDA answers (its snapshot limits, `doctor`)
pub(crate) enum Route<'a> {
    /// WDA is up
    Wda(&'a mut WdaClient<DeviceTransport>),
    /// iOS 27 and later driven natively, without WDA
    Native,
    /// WDA is down on a device that has the HID fallback (iOS 27 and later set to use WDA): screenshots, touches and
    /// buttons go over HID
    Hid,
    /// WDA is down and there is no HID fallback (below iOS 27)
    Unavailable,
}

/// The error for an action that needs WDA while it is down ([`wda_down`])
pub(crate) fn wda_unavailable(g: &Inner) -> crate::error::Error {
    wda_down(&g.state, g.info.as_ref()).into()
}

/// HID 后备路线（免 WDA 截图、点击）只有 iOS 27 起能用；不知道版本时照常尝试
pub(crate) fn hid_supported(info: Option<&DeviceInfo>) -> bool {
    info.is_none_or(|i| matches!(i.major_version(), 0 | 27..))
}

impl Daemon {
    pub fn new(cfg: Config) -> Arc<Self> {
        let log = EventLog::new(&cfg.logs());
        unlock::migrate_unlock_disabled(&cfg, &log);
        let persisted = Persisted::load(&cfg.state_file());
        let now = Instant::now();
        let inner = Inner {
            ios: IosState::new(now, crate::hidmark::left_over(&cfg.hid_marker_dir())),
            persisted,
            state: DeviceState::Absent,
            info: None,
            connected: Vec::new(),
            peers: Default::default(),
            harmony: Default::default(),
            selected: None,
            adb_wifi: Default::default(),
            adb_available: false,
            hdc_available: false,
            lease: None,
            infos: HashMap::new(),
            list_errors: 0,
            offline_since: Some(now),
            offline_target: None,
            elements_cache: None,
            dedup: Dedup::default(),
        };
        let first = Snapshot {
            control: None,
            health: None,
            wda_supervisor: None,
            health_checked_at: None,
            diagnostics: None,
            version: Some(env!("CARGO_PKG_VERSION").into()),
            pid: Some(std::process::id()),
            maintenance: None,
            state: DeviceState::Absent,
            device: None,
            transport: None,
            devices: Vec::new(),
            peer_devices: Vec::new(),
            adb_available: false,
            hdc_available: false,
            display: None,
            pinned: cfg.udid.clone().or_else(|| inner.persisted.selected_udid.clone()),
            pinned_by_env: cfg.udid.is_some(),
            persisted: inner.persisted.clone(),
            device_profile: DeviceProfile::NotChecked,
            native: false,
            auto_unlock: false,
            unlock_disabled: cfg
                .unlock_disabled()
                .device(cfg.udid.as_deref().or(inner.persisted.selected_udid.as_deref()).unwrap_or(unlock::NO_DEVICE))
                .is_disabled(),
            notify_configured: cfg.notify.any(),
            log_tail: Vec::new(),
            instance: None,
            task_opening: 0,
            elsewhere: Default::default(),
            no_auto: false,
            no_switch: false,
        };
        let (snap, _) = watch::channel(first);
        let tasks = crate::tasks::Tasks::load(Some(cfg.data_dir.join("tasks")));
        Arc::new(Self {
            wifi: crate::platform::Wifi::new(&cfg.data_dir, Default::default()),
            diagnostics: Arc::default(),
            cfg,
            log,
            inner: Mutex::new(inner),
            snap,
            web: Mutex::new(None),
            heartbeat: Heartbeat::new(),
            tasks,
            wake: Arc::default(),
            hid_wake: tokio::sync::Notify::new(),
            waiting: std::sync::atomic::AtomicUsize::new(0),
            give_way: tokio::sync::Notify::new(),
            last_action: std::sync::Mutex::new(None),
            probed: Default::default(),
            rotation: watch::channel(None).0,
            rotation_sampling: std::sync::atomic::AtomicBool::new(false),
            boot_id: uuid::Uuid::new_v4().to_string(),
            gate: Arc::default(),
            select_latch: tokio::sync::Mutex::new(()),
            claimed: std::sync::Mutex::new(None),
            claim_for: std::sync::Mutex::new(None),
            claiming: std::sync::atomic::AtomicBool::new(false),
            probes: Arc::new(tokio::sync::Semaphore::new(crate::devices::PROBES_AT_ONCE)),
            forwards: Arc::default(),
            task_opening: std::sync::atomic::AtomicUsize::new(0),
            selection_generation: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// Which daemon this is, as `Request::Daemon` reports it
    pub fn identity(&self) -> InstanceIdentity {
        InstanceIdentity {
            name: self.cfg.instance_name().to_owned(),
            id: self.cfg.instance_id.clone(),
            data_dir: self.cfg.data_dir.clone(),
            root: self.cfg.root.clone(),
            registry: self.cfg.registry_dir(),
            socket: self.cfg.socket.clone(),
            boot_id: self.boot_id.clone(),
            selection_generation: self.selection_generation.load(std::sync::atomic::Ordering::SeqCst),
        }
    }

    /// 选定的设备：`IPHONE_UDID` 优先，其次是运行中选的
    pub(crate) fn pinned(&self, g: &Inner) -> Option<String> {
        self.cfg.udid.clone().or_else(|| g.persisted.selected_udid.clone())
    }

    /// 接着的全部设备，读不到名字的只有 UDID
    pub(crate) fn connected_infos(&self, g: &Inner) -> Vec<DeviceInfo> {
        g.connected
            .iter()
            .map(|d| {
                g.infos
                    .get(&d.udid)
                    .and_then(|entry| entry.value.clone())
                    .unwrap_or_else(|| DeviceInfo { udid: d.udid.clone(), ..Default::default() })
            })
            .chain(g.peers.values().map(|d| d.identity.info()))
            .collect()
    }

    pub(crate) fn notify(&self, g: &mut Inner, e: Event) {
        if !g.dedup.should_send(&e, Instant::now()) {
            return;
        }
        // 通知和事件日志按守护进程自己的语言：触发它的可能是另一种语言的请求（例如自动解锁失败）
        // the device it is about; one that went offline has lost its details, so the one kept then
        let target = match (&e, &g.offline_target) {
            (Event::DeviceOffline { .. }, Some(t)) => t.clone(),
            _ => phone_use_l10n::in_own_lang(|| notify::Target::of(g.info.as_ref())),
        };
        let (title, body) = phone_use_l10n::in_own_lang(|| e.title_body(&target));
        self.log.log(&phone_use_l10n::log_trf!("通知：{title}", "Notification: {title}"));
        let cfg = self.cfg.notify.clone();
        if cfg.any() {
            tokio::spawn(async move {
                notify::send(&cfg, &title, &body).await;
            });
        }
    }

    pub(crate) fn set_state(&self, g: &mut Inner, s: DeviceState) {
        if g.state != s {
            self.log.log(&phone_use_l10n::log_trf!(
                "状态：{}",
                "State: {}",
                phone_use_l10n::in_own_lang(|| s.describe())
            ));
            g.state = s;
        }
    }

    /// 重读这台手机上的 WDA 描述文件（misagent，一次约几十毫秒）
    #[cfg(feature = "ios-signing")]
    pub(crate) async fn refresh_device_profile(&self, g: &mut Inner) {
        let Some(d) = g.ios.device.clone() else {
            g.ios.dev.device_profile = DeviceProfile::NotChecked;
            return;
        };
        let Some(bundle) = g.persisted.wda_bundle.clone() else {
            g.ios.dev.device_profile = DeviceProfile::Missing;
            return;
        };
        g.ios.dev.wda_signed_elsewhere = None;
        g.ios.dev.device_profile = match d.installed_profiles().await {
            Ok(ps) => match wda_profile(&ps, g.persisted.team_id.as_deref(), &bundle, &d.udid) {
                Some(p) => {
                    let keys = self.account().local_public_keys();
                    g.ios.dev.wda_signed_elsewhere = (!keys.is_empty()).then(|| !p.signed_with_any(&keys));
                    DeviceProfile::Expires(p.expires.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs())
                }
                None => DeviceProfile::Missing,
            },
            Err(e) => {
                tracing::warn!(
                    "{}",
                    phone_use_l10n::log_trf!(
                        "读手机上的描述文件失败，按签名记录算：{e}",
                        "Reading the provisioning profiles on the phone failed, going by the signing record: {e}"
                    )
                );
                DeviceProfile::Unknown(e.to_string())
            }
        };
    }

    /// 丢掉整个会话：runner、WDA 客户端、正在后台启动的任务、隧道（先停 HID 媒体流）
    pub(crate) async fn drop_session(&self, g: &mut Inner) {
        Box::pin(self.restore_deferred_paste(g, false)).await;
        crate::diagnostics::lock(&self.diagnostics).stop(phone_use_ios_wda::diagnostics::StopReason::Unattributed);
        if let Some(h) = g.ios.starting.take() {
            h.abort();
        }
        if let Some(h) = g.ios.preparing.take() {
            h.abort();
        }
        if let Some(r) = g.ios.runner.take() {
            r.stop();
        }
        g.ios.wda = None;
        g.ios.dev.display = None;
        g.ios.dev.display_verified_at = None;
        g.elements_cache = None;
        drop_tunnel(g).await;
        g.ios.wda_misses.reset();
        g.ios.health_misses.reset();
        g.ios.health_link_down.reset();
        g.ios.health_sample = None;
        g.ios.wda_unreachable_until = None;
    }

    pub(crate) async fn ensure_tunnel<'a>(
        &self,
        g: &'a mut Inner,
        device: &Device,
    ) -> Result<&'a mut Tunnel, DeviceError> {
        if g.ios.tunnel.is_none() {
            // boxed: the tunnel's handshake is a large future (about 35 KB), and nearly every tool may open one
            g.ios.tunnel = Some(Box::pin(device.open_tunnel()).await?);
        }
        Ok(g.ios.tunnel.as_mut().expect("刚建好"))
    }

    /// 不再控制当前这台（断开、重新接入、换设备）：停掉它的会话，清掉关于它的一切
    pub(crate) async fn forget_device(&self, g: &mut Inner) {
        // A transport handoff keeps the lease but must retire every socket on the old endpoint.
        self.forwards.invalidate();
        crate::diagnostics::lock(&self.diagnostics).stop(if g.ios.device.is_some() {
            phone_use_ios_wda::diagnostics::StopReason::DeviceReplacement
        } else {
            phone_use_ios_wda::diagnostics::StopReason::DeviceOffline
        });
        Box::pin(self.restore_deferred_paste(g, false)).await;
        self.drop_session(g).await;
        g.ios.wda_supervisor = Default::default();
        g.ios.wda_health_epoch += 1;
        g.ios.wda_checked_at = None;
        g.ios.dev = IosPerDevice::default();
    }

    pub(crate) fn note_wda_unavailable(&self, g: &mut Inner) {
        g.ios.wda_unreachable_until = Some(Instant::now() + Duration::from_secs(5));
    }

    /// WDA 可用就返回客户端（本进程 runner 存活）
    pub(crate) fn wda<'a>(&self, g: &'a mut Inner) -> Option<&'a mut WdaClient<DeviceTransport>> {
        if g.ios.wda_unreachable_until.is_some_and(|until| Instant::now() < until) {
            return None;
        }
        if g.ios.runner.as_ref().is_some_and(|r| r.alive()) { g.ios.wda.as_mut() } else { None }
    }

    /// How an action reaches the device in use now ([`Route`])
    pub(crate) fn route<'a>(&self, g: &'a mut Inner) -> Route<'a> {
        let native = self.native(g);
        let hid = hid_supported(g.info.as_ref());
        match self.wda(g) {
            Some(w) => Route::Wda(w),
            None if native => Route::Native,
            None if hid => Route::Hid,
            None => Route::Unavailable,
        }
    }

    #[cfg(feature = "ios-signing")]
    pub(crate) fn account(&self) -> phone_use_ios_sign::AccountDir {
        self.cfg.account()
    }

    /// The device being controlled, from the last published snapshot (no lock)
    pub(crate) fn controlled_udid(&self) -> Option<String> {
        self.snap.borrow().device.as_ref().map(|d| d.udid.clone()).filter(|u| !u.is_empty())
    }

    pub(crate) fn discovery_target(&self) -> Option<String> {
        let snapshot = self.snap.borrow();
        snapshot.pinned.clone().or_else(|| snapshot.device.as_ref().map(|d| d.udid.clone()))
    }

    /// Returns once the daemon no longer controls `udid` (another device was selected, or this one went away)
    pub(crate) async fn controlled_changes_from(&self, udid: &str) {
        let mut snap = self.snap.subscribe();
        loop {
            let now = snap.borrow_and_update().device.as_ref().map(|d| d.udid.clone()).filter(|u| !u.is_empty());
            if !now.is_some_and(|u| u.eq_ignore_ascii_case(udid)) || snap.changed().await.is_err() {
                return;
            }
        }
    }

    /// Tests: pretend the daemon controls `udid`
    #[cfg(test)]
    pub(crate) fn fake_controlled(&self, udid: &str) {
        self.snap.send_modify(|s| s.device = Some(DeviceInfo { udid: udid.into(), ..Default::default() }));
    }

    /// 发布快照给不拿锁的读者（`status`）。日志尾巴在读的时候再取
    pub(crate) fn publish(&self, g: &Inner) {
        self.heartbeat.beat();
        self.tasks.device_is(g.current_id());
        let unlock = self.unlock_cfg(g.ios.device.as_ref().map(|d| d.udid.as_str()));
        let pinned = self.pinned(g);
        let devices = self.connected_infos(g);
        // USB identity is available even when lockdown refuses the metadata connection.
        let device = g.current_id().map(|selected| {
            g.info
                .as_ref()
                .or_else(|| devices.iter().find(|info| info.udid == selected))
                .cloned()
                .unwrap_or_else(|| DeviceInfo { udid: selected.to_owned(), ..Default::default() })
        });
        self.snap.send_replace(Snapshot {
            control: None,
            health_checked_at: g.ios.wda_checked_at,
            health: (!self.native(g) && g.ios.device.is_some())
                .then(|| g.ios.wda_supervisor.health(g.ios.wda_health_epoch)),
            wda_supervisor: g.ios.device.is_some().then(|| {
                if self.native(g) { serde_json::json!({"phase":"not_required"}) } else { self.wda_supervisor_status(g) }
            }),
            diagnostics: None,
            version: Some(env!("CARGO_PKG_VERSION").into()),
            pid: Some(std::process::id()),
            maintenance: None,
            state: g.state.clone(),
            transport: g.current_transport(),
            device,
            devices,
            peer_devices: g.peers.values().map(|d| d.identity.clone()).collect(),
            adb_available: g.adb_available,
            hdc_available: g.hdc_available,
            display: g.ios.dev.display.clone(),
            pinned,
            pinned_by_env: self.cfg.udid.is_some(),
            persisted: g.persisted.clone(),
            device_profile: g.ios.dev.device_profile.clone(),
            native: self.native(g),
            auto_unlock: unlock.enabled(),
            unlock_disabled: unlock.disabled_by_failure(),
            notify_configured: self.cfg.notify.any(),
            log_tail: Vec::new(),
            instance: None,
            task_opening: 0,
            elsewhere: Default::default(),
            no_auto: false,
            no_switch: false,
        });
    }

    pub async fn shutdown(&self) {
        crate::diagnostics::lock(&self.diagnostics).stop(phone_use_ios_wda::diagnostics::StopReason::DaemonShutdown);
        // what was let in on the device ends first, within the exit's budget (systemd allows 30 s): new work is
        // refused, the streams end, the rest is waited for. Long work (a re-signing) isn't: the process ends, and the
        // kernel lets go of the lease with it, after the work's own threads
        self.gate.close();
        self.gate.revoke_streams();
        if let Err(left) = self.gate.drain(crate::switch::EXIT_DRAIN).await {
            tracing::warn!("exiting with {left} operations on the device still under way");
        }
        let mut g = self.inner.lock().await;
        self.log.log(phone_use_l10n::log_tr!("收到停止信号,退出", "Received stop signal, exiting"));
        // 停 HID 媒体流、runner（经系统的 usbmuxd）
        self.drop_session(&mut g).await;
        if let Some(mut child) = g.ios.usbmuxd.take() {
            let _ = child.kill().await;
        }
        // the lease stays held until the process ends, and the kernel lets go of it: a re-signing's thread may still be
        // installing on the device after this returns (docs/dev/multi-instance-plan.md 10.5)
        if let Some(l) = g.lease.take() {
            std::mem::forget(l);
        }
    }
}
