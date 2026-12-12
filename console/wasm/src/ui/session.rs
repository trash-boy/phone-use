//! `DeviceSession`: the one place views talk to a phone.
//!
//! Views read the signals (`platform`, `state`, `info`, `frame`, `busy`) and call
//! the async methods (`connect`, `tap`, `swipe`, `long_press`, `press`,
//! `type_text`, `screenshot`). They never touch `BrowserClient`, HTTP routes or
//! USB SDKs directly, so the executor behind a session can change without
//! touching any view.
//!
//! ## Executors
//!
//! Today every platform runs through the gateway path ([`BrowserClient`]):
//! `connect` opens WebUSB through the platform SDK bridge (`web/client.mjs`:
//! the iOS usbmux SDK, Tango ADB for Android, the HDC bridge for HarmonyOS) and
//! registers a gateway session; device operations are `POST
//! /api/sessions/{id}/command` and frames come from `/preview` + `screen.jpg`
//! (or the opt-in MJPEG stream on iOS). Android commands already execute in this
//! page: the gateway relays them back over `/device/ws` to the `android` module.
//!
//! The v2 browser executors plug in at three marked points in this file
//! (search for `EXECUTOR:`):
//!
//! 1. [`DeviceSession::connect`]: for iOS, build `crate::ios::IosDevice` from the
//!    WebUSB device (`IosDevice::connect`) instead of the usbmux relay, and fill
//!    [`DeviceInfo`] from `IosDevice::info`; HarmonyOS does the same with the
//!    in-browser HDC executor. The gateway session is still created so AI tasks
//!    and `/mcp` can reach the device through the executor frames (kind 14/15).
//! 2. [`DeviceSession::command`]: manual operations can call the local executor
//!    directly (USB latency) instead of the gateway round trip; keep running them
//!    through `run` so they stay serialised with AI and setup actions.
//! 3. [`DeviceSession::screenshot`] / [`Frame`]: `IosDevice::screenshot` (or a
//!    decoded HEVC frame from the display stream) becomes a `Frame::Still` object
//!    URL, and a WebCodecs live stream becomes a new `Frame` variant rendered by
//!    `screen::LiveScreen`.

use super::*;
use crate::interaction::safety::{Event as InputEvent, Geometry, Interaction, Receipt, Status, receipt};
use phone_use_protocol::Delivery;
use std::{cell::RefCell, future::Future, rc::Rc};

fn command_receipt(reply: &Result<Value, JsValue>) -> Receipt {
    match reply {
        Ok(value) => receipt(value),
        Err(e) => receipt(&value!({"error": {
            "delivery": get(e, "delivery").as_string(),
            "sideEffectDelivery": get(e, "sideEffectDelivery").as_string(),
        }})),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Platform {
    Ios,
    Android,
    Harmony,
}
impl Platform {
    pub const ALL: [Platform; 3] = [Platform::Ios, Platform::Android, Platform::Harmony];
    pub fn id(self) -> &'static str {
        match self {
            Platform::Ios => "ios",
            Platform::Android => "android",
            Platform::Harmony => "harmony",
        }
    }
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }
    pub fn label(self) -> &'static str {
        match self {
            Platform::Ios => "iPhone / iPad",
            Platform::Android => "Android",
            Platform::Harmony => "HarmonyOS NEXT",
        }
    }
    pub fn connect_label(self) -> &'static str {
        match self {
            Platform::Ios => "连接 iPhone",
            Platform::Android => "连接 Android",
            Platform::Harmony => "连接 HarmonyOS",
        }
    }
    pub fn hint(self) -> &'static str {
        match self {
            Platform::Ios => {
                "iOS 17 及以上。保持手机解锁、信任此电脑，并在「设置 › 隐私与安全性」打开开发者模式。iOS 26 及以下会自动签名安装 WebDriverAgent，需先在「设备」页登录 Apple ID。"
            }
            Platform::Android => {
                "Android 8+：打开开发者选项和 USB 调试，在手机上允许 RSA 授权。请先退出本地 adb / scrcpy。"
            }
            Platform::Harmony => {
                "HarmonyOS 5+：打开开发者选项和 USB 调试并允许授权，无需安装 hdc。鸿蒙 2/3/4 请选 Android。"
            }
        }
    }
    /// Android and HarmonyOS have a system back key; iOS does not.
    pub fn has_back(self) -> bool {
        self != Platform::Ios
    }
}

/// Connection lifecycle as the views see it.
#[derive(Clone, PartialEq, Debug)]
pub enum LinkState {
    Idle,
    /// A previous connection still owns the USB interface.
    Releasing,
    /// The browser USB chooser is open.
    Selecting,
    /// Trust / pairing / authorization on the phone.
    Pairing,
    /// Connected; the control service is still starting (label says which).
    Setup(&'static str),
    Ready,
    /// The gateway session exists but the device is not reachable.
    Offline,
    Error(UiText),
}
impl LinkState {
    pub fn label(&self) -> String {
        match self {
            LinkState::Idle => tr("未连接设备").into(),
            LinkState::Releasing => tr("等待 USB 释放").into(),
            LinkState::Selecting => tr("等待 USB 授权").into(),
            LinkState::Pairing => tr("正在配对与准备").into(),
            LinkState::Setup(label) => tr(label).into(),
            LinkState::Ready => tr("可以控制").into(),
            LinkState::Offline => tr("设备离线").into(),
            LinkState::Error(reason) => reason.render(),
        }
    }
    /// CSS tone for status pills.
    pub fn tone(&self) -> &'static str {
        match self {
            LinkState::Ready => "ok",
            LinkState::Error(_) | LinkState::Offline => "error",
            LinkState::Idle => "idle",
            _ => "busy",
        }
    }
    /// Still establishing the USB link (no gateway session yet).
    pub fn connecting(&self) -> bool {
        matches!(self, LinkState::Selecting | LinkState::Pairing)
    }
}

#[derive(Clone, PartialEq, Default, Debug)]
pub struct DeviceInfo {
    pub name: String,
    pub serial: String,
    pub session_id: String,
    pub device_id: String,
    /// Latest transport progress line ("已连接服务器", "等待设备信任与配对", …).
    pub transport: String,
    pub warning: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Button {
    Home,
    Back,
    Lock,
    VolumeDown,
    VolumeUp,
}
impl Button {
    pub fn id(self) -> &'static str {
        match self {
            Button::Home => "home",
            Button::Back => "back",
            Button::Lock => "lock",
            Button::VolumeDown => "volume_down",
            Button::VolumeUp => "volume_up",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Button::Home => tr("主屏幕"),
            Button::Back => tr("返回"),
            Button::Lock => tr("锁屏"),
            Button::VolumeDown => tr("音量减"),
            Button::VolumeUp => tr("音量加"),
        }
    }
    pub fn icon(self) -> &'static str {
        match self {
            Button::Home => "home",
            Button::Back => "back",
            Button::Lock => "lock",
            Button::VolumeDown => "minus",
            Button::VolumeUp => "plus",
        }
    }
}

/// A captured screen image: an object URL for `screen.jpg` or a data URL fallback.
#[derive(Clone, PartialEq, Debug)]
pub struct Still {
    pub src: String,
    /// Capture metadata (timings, deviceId, elementsError, …) without the bytes.
    pub meta: Value,
}

/// What the live view shows.
#[derive(Clone, PartialEq, Debug)]
pub enum Frame {
    Empty,
    Still(Still),
    /// Continuous MJPEG stream URL (iOS opt-in). Its pixels are scaled, so
    /// pointer mapping uses the device screen size in points.
    Stream(String),
}

/// [`Frame::Stream`] value for the live screen decoded in this page (iOS HEVC via WebCodecs on a canvas)
pub const LOCAL_LIVE: &str = "local:live";
/// Live stream from the embedding viewer, pinned to the attached session device.
pub const VIEWER_LIVE: &str = "viewer:live";

/// A live MJPEG stream counts as stale after this long without a new frame.
pub const LIVE_STALE_MS: u64 = 5000;

/// Order metadata before starting image loads, including full-JSON responses
/// and older gateways that lack revision numbers. A session owns its revisions.
#[derive(Default)]
struct PreviewOrder {
    session: String,
    sequence: u64,
    revision: Option<u64>,
    invalidated: bool,
}

impl PreviewOrder {
    fn accept(&mut self, session: &str, meta: &Value) -> bool {
        if session != self.session {
            *self = Self { session: session.into(), ..Default::default() };
        }
        let sequence = meta["localPreviewSequence"].as_u64().unwrap_or_default();
        let revision = meta["frameRevision"].as_u64();
        let invalidated = meta["frameFresh"] == false;
        if sequence < self.sequence {
            return false;
        }
        // A legacy full-JSON fallback can omit the revision even when a lean
        // response had one. Order it by request without losing the last known revision.
        if let Some(revision) = revision {
            if self.revision.is_some_and(|old| revision < old || (revision == old && self.invalidated && !invalidated))
            {
                return false;
            }
            self.revision = Some(revision);
            self.invalidated = invalidated;
        }
        self.sequence = sequence;
        true
    }
}

#[derive(Clone, Copy)]
pub struct DeviceSession {
    client: StoredValue<BrowserClient, LocalStorage>,
    actions: StoredValue<JsValue, LocalStorage>,
    /// Raw `BrowserClient` view: phase, device, session, error, warning, ….
    pub view: RwSignal<Value>,
    /// `view.session`, memoised so reads borrow instead of cloning every poll.
    pub session: Memo<Value>,
    pub task: Memo<Value>,
    pub local_task_guard: RwSignal<bool>,
    pub platform: Memo<Option<Platform>>,
    pub state: Memo<LinkState>,
    pub info: Memo<DeviceInfo>,
    pub frame: Memo<Frame>,
    /// An action (manual, chat, setup) is in flight for this session.
    pub busy: RwSignal<bool>,
    pub input: RwSignal<Interaction>,
    input_epoch: StoredValue<u64, LocalStorage>,
    pub input_mode: RwSignal<String>,
    /// Element bounds in device points, only used by the embedded local screen.
    pub element_highlight: RwSignal<Value>,
    pub viewer_zoom: RwSignal<String>,
    pub viewer_live_revision: RwSignal<u64>,
    pub frame_at: RwSignal<Option<f64>>,
    pub frame_cutoff: RwSignal<f64>,
    pub recovery_review: RwSignal<bool>,
    pub recovery_visible: RwSignal<bool>,
    had_connection: StoredValue<bool, LocalStorage>,
    recovery_observed: RwSignal<Option<f64>>,
    recovery_actionable: RwSignal<Option<f64>>,
    pub reconcile_after: RwSignal<Option<f64>>,
    input_capture: StoredValue<Option<(JsValue, i32)>, LocalStorage>,
    input_geometry: StoredValue<Option<Geometry>, LocalStorage>,
    geometry_revision: StoredValue<u64, LocalStorage>,
    still: RwSignal<Option<Still>>,
    stream: RwSignal<String>,
    /// The page-local live screen rate and whether it uses screenshots (HarmonyOS), if reported.
    pub live_rate: RwSignal<Option<(f64, bool)>>,
    pending_platform: RwSignal<Option<Platform>>,
    /// Discards image loads that finish after a newer screen or a session change.
    frame_generation: StoredValue<u64, LocalStorage>,
    preview_order: StoredValue<PreviewOrder, LocalStorage>,
    /// Session whose gateway has no `screen.jpg` route; skip straight to base64.
    screen_jpg_unsupported: StoredValue<String, LocalStorage>,
    /// Operation errors go here (the console shows them as toasts).
    report: StoredValue<Rc<dyn Fn(UiText)>, LocalStorage>,
}

/// Release an object URL created for a screenshot; data URLs need no cleanup.
fn revoke(source: &str) {
    if source.starts_with("blob:") {
        let _ = call(&get(&global(), "URL"), "revokeObjectURL", &[source.into()]);
    }
}

impl DeviceSession {
    pub(super) fn new(
        client: BrowserClient,
        actions: JsValue,
        busy: RwSignal<bool>,
        report: Rc<dyn Fn(UiText)>,
    ) -> Self {
        let view = RwSignal::new(value_from_js(client.snapshot()));
        let session = Memo::new(move |_| view.with(|v| v["session"].clone()));
        let pending_platform = RwSignal::new(None);
        let platform = Memo::new(move |_| {
            let id = session.with(|s| string(s, "platform"));
            let id = if id.is_empty() { view.with(|v| string(&v["device"], "platform")) } else { id };
            Platform::from_id(&id).or_else(|| pending_platform.get())
        });
        let state = Memo::new(move |_| {
            view.with(|v| {
                let s = &v["session"];
                if !v["error"].is_null() {
                    return LinkState::Error(match &v["error"] {
                        Value::String(e) => UiText::Raw(e.clone()),
                        other => UiText::Raw(string(other, "message")),
                    });
                }
                match v["phase"].as_str().unwrap_or_default() {
                    "selecting" => LinkState::Selecting,
                    "pairing" => LinkState::Pairing,
                    _ if s.is_null() => {
                        if v["cleanupPending"] == true {
                            LinkState::Releasing
                        } else {
                            LinkState::Idle
                        }
                    }
                    _ if s["state"] != "connected" => LinkState::Offline,
                    _ if s["health"]["capabilities"]["entries"]["wda"]["constraints"]["phase"] == "failed" => {
                        LinkState::Error(
                            s["health"]["capabilities"]["entries"]["wda"]["reason"]
                                .as_str()
                                .map(|s| UiText::Raw(s.to_owned()))
                                .unwrap_or_else(|| "WDA 恢复失败，需要人工重试".into()),
                        )
                    }
                    _ if s["health"]["capabilities"]["entries"]["wda"]["constraints"]["phase"] == "recovering" => {
                        LinkState::Setup("WDA 恢复中")
                    }
                    _ if s["health"]["capabilities"]["entries"]["wda"]["constraints"]["phase"] == "needs_human" => {
                        LinkState::Error(
                            s["health"]["capabilities"]["entries"]["wda"]["reason"]
                                .as_str()
                                .map(|s| UiText::Raw(s.to_owned()))
                                .unwrap_or_else(|| "WDA 等待人工处理".into()),
                        )
                    }
                    _ if s["ready"] != true => LinkState::Setup("原生服务启动中"),
                    _ if s["daemon"]["state"]["state"] != "ready" => LinkState::Setup(match platform.get() {
                        Some(Platform::Android) => "Android 控制准备中",
                        Some(Platform::Harmony) => "HarmonyOS HDC 握手与授权中",
                        _ => "WDA 准备中",
                    }),
                    _ if v["phase"] != "connected" => LinkState::Setup("正在连接"),
                    _ => LinkState::Ready,
                }
            })
        });
        let info = Memo::new(move |_| {
            view.with(|v| DeviceInfo {
                name: string(&v["device"], "productName"),
                serial: string(&v["device"], "serialNumber"),
                session_id: string(&v["session"], "id"),
                device_id: string(&v["session"], "deviceId"),
                transport: string(v, "transportStatus"),
                warning: string(v, "warning"),
            })
        });
        let still = RwSignal::new(None::<Still>);
        let stream = RwSignal::new(String::new());
        let live_rate = RwSignal::new(None);
        let frame = Memo::new(move |_| {
            let url = stream.get();
            if !url.is_empty() { Frame::Stream(url) } else { still.get().map_or(Frame::Empty, Frame::Still) }
        });
        let device = Self {
            client: StoredValue::new_local(client.clone()),
            actions: StoredValue::new_local(actions),
            view,
            session,
            local_task_guard: RwSignal::new(false),
            task: Memo::new(move |_| session.with(|s| s["task"].clone())),
            platform,
            state,
            info,
            frame,
            busy,
            input: RwSignal::new(Interaction { stale: true, ..Interaction::default() }),
            input_epoch: StoredValue::new_local(0),
            input_mode: RwSignal::new("auto".into()),
            element_highlight: RwSignal::new(Value::Null),
            viewer_zoom: RwSignal::new(
                preferences::read("ictl.zoom")
                    .filter(|v| v == "fit" || v.parse::<f64>().is_ok_and(|z| z.is_finite() && (0.5..=2.0).contains(&z)))
                    .unwrap_or_else(|| "fit".into()),
            ),
            viewer_live_revision: RwSignal::new(0),
            frame_at: RwSignal::new(None),
            frame_cutoff: RwSignal::new(0.0),
            recovery_review: RwSignal::new(false),
            recovery_visible: RwSignal::new(false),
            had_connection: StoredValue::new_local(false),
            recovery_observed: RwSignal::new(None),
            recovery_actionable: RwSignal::new(None),
            reconcile_after: RwSignal::new(None),
            input_capture: StoredValue::new_local(None),
            input_geometry: StoredValue::new_local(None),
            geometry_revision: StoredValue::new_local(0),
            still,
            stream,
            live_rate,
            pending_platform,
            frame_generation: StoredValue::new_local(0),
            preview_order: StoredValue::new_local(PreviewOrder::default()),
            screen_jpg_unsupported: StoredValue::new_local(String::new()),
            report: StoredValue::new_local(report),
        };
        let subscription = client.clone();
        // The subscription lives as long as the page.
        let _ = client.subscribe(callback(move |_| {
            view.set(value_from_js(subscription.snapshot()));
            JsValue::UNDEFINED
        }));
        let previous = StoredValue::new_local((String::new(), Value::Null, false));
        Effect::new(move |_| {
            let current = (
                device.session.with(|s| string(s, "id")),
                device.session.with(|s| {
                    value!([s["mcpActivity"]["control"]["phase"], s["mcpActivity"]["control"]["generation"]])
                }),
                device.control_available(),
            );
            let old = previous.get_value();
            if current != old {
                device.cancel_input("连接或控制权改变");
                if current.0 != old.0 {
                    device.input_geometry.set_value(None);
                    device.geometry_revision.update_value(|revision| *revision += 1);
                    device.reset_input();
                }
                if current.0 != old.0 || current.1 != old.1 || !current.2 {
                    device.frame_at.set(None);
                    device.input.update(|s| {
                        s.stale = true;
                        s.frame_current = false;
                        s.frame_stamp = None;
                    });
                    device.frame_cutoff.set(now());
                }
                previous.set_value(current);
            }
        });
        let had_connection = device.had_connection;
        Effect::new(move |_| {
            let ready = device.ready();
            if ready {
                had_connection.set_value(true);
                remember_connection();
            } else if had_connection.get_value() {
                device.recovery_review.set(true);
                device.recovery_visible.set(true);
                device.recovery_observed.set(None);
                device.recovery_actionable.set(None);
            }
            if ready && !device.input.with(|s| s.stale) {
                if device.recovery_observed.get_untracked().is_none() {
                    device.recovery_observed.set(Some(now()));
                }
                if !device.recovery_review.get()
                    && device.control_available()
                    && device.recovery_actionable.get_untracked().is_none()
                {
                    device.recovery_actionable.set(Some(now()));
                }
            }
        });
        device.watch();
        device
    }

    pub(super) fn client(self) -> BrowserClient {
        self.client.get_value()
    }
    /// The task action queue (`run`, `stop`).
    pub(super) fn actions(self) -> JsValue {
        self.actions.get_value()
    }
    fn report(self, message: UiText) {
        if !message.is_empty() {
            (self.report.get_value())(message);
        }
    }
    pub fn geometry_generation(self) -> u64 {
        self.geometry_revision.get_value()
    }
    pub fn bind_geometry(self, mut geometry: Geometry) -> Geometry {
        geometry.generation = 0;
        if self
            .input_geometry
            .get_value()
            .is_none_or(|old| old.changed(geometry, self.input.with_untracked(|s| s.active.is_some())))
        {
            if self.input_geometry.get_value().is_some() {
                self.cancel_input("画面几何改变");
            }
            self.geometry_revision.update_value(|revision| *revision += 1);
        }
        self.input_geometry.set_value(Some(geometry));
        geometry.generation = self.geometry_generation();
        geometry
    }
    pub fn session_id(self) -> String {
        self.session.with_untracked(|s| string(s, "id"))
    }
    pub(super) fn is_current(self, session_id: &str) -> bool {
        !session_id.is_empty() && self.view.with_untracked(|v| v["session"]["id"] == session_id)
    }
    /// A gateway session exists or the USB link is being established.
    pub fn occupied(self) -> bool {
        !self.session.with(Value::is_null) || self.state.with(LinkState::connecting)
    }
    pub fn ready(self) -> bool {
        self.state.with(|s| *s == LinkState::Ready)
    }
    /// An AI task owns the device.
    pub fn task_running(self) -> bool {
        self.task.with(|task| {
            !task.is_null() && !["completed", "failed", "stopped"].contains(&task["state"].as_str().unwrap_or_default())
        })
    }
    pub fn can_control(self) -> bool {
        !self.recovery_review.get() && self.control_available()
    }
    pub fn control_available(self) -> bool {
        self.ready()
            && self.session.with(|s| s["canOperate"] != false)
            && !self.task_running()
            && !self.local_task_guard.get()
            && self.session.with(|s| {
                s["mcpActivity"]["control"]["phase"]
                    .as_str()
                    .is_none_or(|phase| matches!(phase, "ActorOwned" | "HumanOwned"))
            })
    }
    pub fn recovery_timing_text(self) -> String {
        self.view.with(|v| {
            let t = &v["recoveryTimings"];
            let start = t["reconnect"].as_f64();
            let point = |at: Option<f64>| {
                start.zip(at).map(|(s, a)| format!("{:.0}ms", (a - s).max(0.0))).unwrap_or_else(|| tr("待完成").into())
            };
            let human = self
                .recovery_observed
                .get()
                .zip(self.recovery_actionable.get())
                .map(|(a, b)| format!("{:.0}ms", (b - a).max(0.0)))
                .unwrap_or_else(|| tr("待核对（无时限）").into());
            trf(
                "重连 {} → hello {} → 能力 {} → 新观察 {} → 可操作 {}；核对/授权等待 {}（不计技术预算）",
                &[
                    (point(start)).to_string(),
                    (point(t["hello"].as_f64())).to_string(),
                    (point(t["capabilities"].as_f64())).to_string(),
                    (point(self.recovery_observed.get())).to_string(),
                    (point(self.recovery_actionable.get())).to_string(),
                    (human).to_string(),
                ],
            )
        })
    }
    pub fn viewer_attached(self) -> bool {
        crate::mount::embedded() && self.session.with(|s| s["localAttached"] == true)
    }
    pub fn stream_is_local(self) -> bool {
        self.stream.with_untracked(|u| u == LOCAL_LIVE || u == VIEWER_LIVE)
    }
    pub fn live(self) -> bool {
        matches!(self.frame.get(), Frame::Stream(_))
    }
    /// The MJPEG stream delivered a frame recently.
    pub fn live_fresh(self) -> bool {
        // the page-local stream is drawn straight from the phone: no gateway freshness to check
        if self.stream.with(|u| u == LOCAL_LIVE || u == VIEWER_LIVE) {
            return true;
        }
        self.session.with(|s| s["preview"]["ageMs"].as_u64().is_some_and(|age| age <= LIVE_STALE_MS))
    }
    /// Device screen size in points, oriented like the given image.
    pub fn screen_points(self, landscape: bool) -> Option<(f64, f64)> {
        let (w, h) = self
            .session
            .with_untracked(|s| {
                let screen = &s["daemon"]["persisted"]["screen"];
                Some((screen["width"].as_f64()?, screen["height"].as_f64()?))
            })
            .or_else(|| {
                // Android: the executor's screenshot coordinates, which its taps take
                let view = get(&self.local_session(), "view");
                Some((get(&view, "width").as_f64()?, get(&view, "height").as_f64()?))
            })?;
        Some(if landscape { (h.max(w), h.min(w)) } else { (h.min(w), h.max(w)) })
    }

    /// Run a gateway operation through the shared action queue: one at a time per
    /// session, `busy` while running, errors reported, session refreshed after.
    pub(super) fn run(self, operation: impl FnOnce(BrowserClient) -> Promise + 'static) -> impl Future<Output = ()> {
        let mut operation = Some(operation);
        let client = self.client();
        let action = callback(move |_| {
            operation.take().map(|operation| operation(client.clone()).into()).unwrap_or(JsValue::UNDEFINED)
        });
        let pending = call(&self.actions.get_value(), "run", &[action]);
        async move {
            if let Ok(pending) = pending {
                let _ = resolved(pending).await;
            }
        }
    }

    /// Open the USB chooser and start a session. The chooser is dispatched
    /// synchronously, so call this directly from the click handler.
    pub fn connect(
        self,
        platform: Platform,
        access_token: String,
        api_base: String,
    ) -> impl Future<Output = Result<(), String>> {
        self.clear_frame();
        self.pending_platform.set(Some(platform));
        // EXECUTOR: iOS (`crate::ios::IosDevice::connect`) and the HarmonyOS
        // executor take over the USB device here; BrowserClient keeps creating the
        // gateway session and executor relay.
        let pending = self
            .client()
            .connect(json(value!({"apiBase": api_base, "accessToken": access_token, "platform": platform.id()})));
        async move { resolved(pending.into()).await.map(|_| ()).map_err(|e| message(&e)) }
    }
    /// Principal boundary: discard content, recovery evidence and interaction state together.
    pub fn reset_principal(self) {
        self.had_connection.set_value(false);
        self.recovery_review.set(false);
        self.recovery_visible.set(false);
        self.recovery_observed.set(None);
        self.recovery_actionable.set(None);
        self.reconcile_after.set(None);
        self.disconnect();
        self.input.set(Interaction::default());
    }
    pub fn disconnect(self) {
        self.clear_frame();
        self.pending_platform.set(None);
        let _ = self.client().disconnect();
    }

    fn reset_input(self) {
        self.input_epoch.update_value(|epoch| *epoch += 1);
        self.reconcile_after.set(None);
        self.input.set(Interaction { stale: true, ..Interaction::default() });
    }

    /// An interaction reset reuses operation IDs, even when reconnecting to the same device.
    pub(super) fn input_guard(self) -> impl Fn() -> bool {
        let epoch = self.input_epoch.get_value();
        let session = self.session_id();
        let device = self.info.with_untracked(|i| i.device_id.clone());
        move || {
            self.input_epoch.get_value() == epoch
                && self.is_current(&session)
                && self.info.with_untracked(|i| i.device_id == device)
        }
    }

    /// Single-flight discrete queue. The gateway/host owns any physical contact and its cleanup.
    pub fn input_event(self, event: InputEvent) {
        if matches!(event, InputEvent::Move { .. }) {
            // Classification sees every sample; the 20ms frame tick publishes the latest overlay.
            self.input.update_untracked(|s| s.apply(event));
        } else {
            self.input.update(|s| s.apply(event));
        }
        if self.input.with_untracked(|s| s.active.is_none()) {
            self.release_capture();
        }
    }
    pub fn remember_capture(self, target: JsValue, id: i32) {
        self.input_capture.set_value(Some((target, id)));
    }
    pub fn release_capture(self) {
        let capture = self.input_capture.get_value();
        self.input_capture.set_value(None);
        if let Some((target, id)) = capture {
            let _ = call(&target, "releasePointerCapture", &[id.into()]);
        }
    }
    pub fn cancel_input(self, reason: &str) {
        if self.input.with_untracked(|s| s.active.is_some() || !s.queue.is_empty() || s.flight.is_some()) {
            self.input.update(|s| s.cancel(now(), reason));
        }
        self.release_capture();
    }
    pub fn pump_input(self) {
        if self.busy.get_untracked() || !untrack(|| self.can_control()) {
            return;
        }
        let op = self.input.with_untracked(|s| {
            if s.flight.is_some() || s.blocked || s.stale { None } else { s.queue.first().cloned() }
        });
        let Some(op) = op else {
            return;
        };
        self.input_event(InputEvent::Dispatch { now: now() });
        if self.input.with_untracked(|s| s.flight.as_ref().is_none_or(|f| f.id != op.id)) {
            return;
        }
        let current = self.input_guard();
        let control = self.session.with_untracked(|s| {
            value!([s["mcpActivity"]["control"]["phase"], s["mcpActivity"]["control"]["generation"]])
        });
        spawn_local(async move {
            if !current() {
                return;
            }
            self.run(move |client| {
                if !untrack(|| self.can_control())
                    || self.session.with_untracked(|s| {
                        value!([s["mcpActivity"]["control"]["phase"], s["mcpActivity"]["control"]["generation"]])
                            != control
                    })
                    || self.input.with_untracked(|s| s.stale || s.blocked)
                    || op.geometry.generation != self.geometry_generation()
                {
                    self.input_event(InputEvent::Reply { now: now(), id: op.id, status: Status::NotSent });
                    return Promise::resolve(&JsValue::UNDEFINED);
                }
                let pending = client
                    .command(op.command["tool"].as_str().unwrap_or_default().into(), json(op.command["args"].clone()));
                future_to_promise(async move {
                    let result = resolved(pending.into()).await;
                    if !current() {
                        return Ok(JsValue::UNDEFINED);
                    }
                    let status = command_receipt(&result.map(value_from_js)).status;
                    self.input_event(InputEvent::Reply { now: now(), id: op.id, status });
                    if status == Status::Unknown {
                        self.report("操作结果未知，先核对；不会自动重试".into());
                    }
                    if status == Status::NotSent {
                        self.report("操作未发送".into());
                    }
                    if status == Status::Sent && !self.stream_is_local() {
                        self.capture(self.session_id());
                    }
                    Ok(JsValue::UNDEFINED)
                })
            })
            .await;
        });
    }
    pub fn wda_retry_available(self) -> bool {
        !self.viewer_attached()
            && self.platform.get() == Some(Platform::Ios)
            && (self.state.with(|s| matches!(s, LinkState::Error(_)))
                || self.session.with(|s| {
                    matches!(
                        s["health"]["capabilities"]["entries"]["wda"]["constraints"]["phase"].as_str(),
                        Some("failed" | "needs_human")
                    )
                }))
    }
    pub fn retry_wda(self) {
        spawn_local(self.run(|client| {
            crate::js::call(&client.local_session(), "retryWda", &[])
                .map(|value| Promise::resolve(&value))
                .unwrap_or_else(|error| Promise::reject(&error))
        }));
    }
    pub async fn press(self, button: Button) -> Result<(), UiText> {
        self.command_reply("phone_press_button", value!({"button": button.id()})).await.map(|_| ())
    }
    pub async fn type_text(self, text: String, submit: bool) -> Delivery {
        self.command("phone_type_text", value!({"text": text, "submit": submit})).await.0
    }
    /// Capture a fresh screen into `frame`.
    pub async fn screenshot(self) -> Result<(), UiText> {
        let session_id = self.session_id();
        if session_id.is_empty() {
            return Err("请先连接设备".into());
        }
        let outcome = Rc::new(RefCell::new(None));
        let slot = outcome.clone();
        self.run(move |client| {
            if !self.is_current(&session_id) {
                return Promise::resolve(&JsValue::UNDEFINED);
            }
            // EXECUTOR: a local executor's screenshot (or a decoded live-stream frame) goes here.
            let pending = client.screen(self.lean_screen(&session_id));
            future_to_promise(async move {
                let result = resolved(pending.into()).await;
                *slot.borrow_mut() = Some(result.as_ref().map(|_| ()).map_err(|e| UiText::from(e.clone())));
                self.accept_screen(&session_id, result?);
                Ok(JsValue::UNDEFINED)
            })
        })
        .await;
        outcome.take().unwrap_or_else(|| Err("设备正忙，请稍后再试".into()))
    }

    pub(super) async fn command_reply(self, tool: &'static str, args: Value) -> Result<Value, UiText> {
        self.command(tool, args).await.1
    }

    /// Keep primary delivery separate from execution errors and any subsequent screen refresh.
    async fn command(self, tool: &'static str, args: Value) -> (Delivery, Result<Value, UiText>) {
        if self.input.with_untracked(|s| s.blocked) {
            self.input.update(|s| s.notice = "操作结果未知，先核对并刷新画面后再输入".into());
            return (Delivery::NotSent, Err("Unknown · 先核对".into()));
        }
        if !untrack(|| self.can_control()) || self.busy.get_untracked() {
            return (Delivery::NotSent, Err("设备当前不可操作".into()));
        }
        let current = self.input_guard();
        let session_id = self.session_id();
        let outcome = Rc::new(RefCell::new(None));
        let slot = outcome.clone();
        self.run(move |client| {
            if !current() {
                return Promise::resolve(&JsValue::UNDEFINED);
            }
            let pending = client.command(tool.into(), json(args));
            future_to_promise(async move {
                let reply = resolved(pending.into()).await.map(value_from_js);
                if !current() {
                    return Ok(JsValue::UNDEFINED);
                }
                let Receipt { primary, status } = command_receipt(&reply);
                // Waiting observes the screen. Its result does not acknowledge an input.
                let input = tool != "phone_wait_for";
                if input {
                    self.input_event(InputEvent::CommandReply { now: now(), status });
                }
                let result = match reply {
                    Err(e) => Err(UiText::from(e)),
                    Ok(v) if v["kind"] == "error" => {
                        let reason = string(&v, "message");
                        Err(if reason.is_empty() {
                            "设备操作失败。已经发出的操作不会自动重试。".into()
                        } else {
                            reason.into()
                        })
                    }
                    Ok(_) if input && status == Status::Unknown => Err("操作结果未知，先核对；不会自动重试".into()),
                    Ok(_) if input && status == Status::NotSent => Err("操作未发送".into()),
                    Ok(v) => Ok(v),
                };
                if let Err(e) = &result {
                    self.report(e.clone());
                }
                let refresh = result.is_ok() && !self.stream_is_local();
                *slot.borrow_mut() = Some((primary, result));
                if refresh {
                    let screen = resolved(client.screen(self.lean_screen(&session_id)).into()).await;
                    if current() {
                        match screen {
                            Ok(image) => self.accept_screen(&session_id, image),
                            Err(e) => self.report(UiText::Format("刷新屏幕失败（{}）", vec![e.into()])),
                        }
                    }
                }
                Ok(JsValue::UNDEFINED)
            })
        })
        .await;
        outcome.take().unwrap_or_else(|| (Delivery::NotSent, Err("设备正忙，请稍后再试".into())))
    }

    /// Panel reads use ordinary commands for operators. View visitors use the host's
    /// existing read endpoints, which preserve keep_locked without widening command grants.
    pub(super) async fn panel_read(self, tool: &'static str, args: Value) -> Result<Value, UiText> {
        let session_id = self.session_id();
        let device_id = self.info.with_untracked(|i| i.device_id.clone());
        if !self.viewer_attached() || !self.ready() || self.busy.get_untracked() {
            return Err("设备正忙或离线，请稍后再试".into());
        }
        let view_only = self.session.with_untracked(|s| s["canOperate"] == false);
        let route = match tool {
            "phone_list_apps" if args["include_system"] == true => "apps?system=1",
            "phone_list_apps" => "apps?system=0",
            "phone_list_elements" => "elements?filter=",
            _ => return Err("不支持的面板读取".into()),
        };
        let outcome = Rc::new(RefCell::new(None));
        let slot = outcome.clone();
        self.run(move |client| {
            if !self.is_current(&session_id) || self.info.with_untracked(|i| i.device_id != device_id) {
                return Promise::resolve(&JsValue::UNDEFINED);
            }
            let pending =
                if view_only { client.viewer_panel(route, false) } else { client.command(tool.into(), json(args)) };
            future_to_promise(async move {
                let result = resolved(pending.into()).await.map(value_from_js).map_err(UiText::from);
                let result = result.and_then(|v| {
                    if !self.is_current(&session_id) || self.info.with_untracked(|i| i.device_id != device_id) {
                        return Err("设备已切换，请重新读取".into());
                    }
                    if v["kind"] == "error" {
                        return Err(string(&v, "message").into());
                    }
                    let data = if view_only { v } else { v["data"].clone() };
                    let field = if tool == "phone_list_apps" { "apps" } else { "elements" };
                    if !data[field].is_array() {
                        return Err("设备没有返回结构化列表，请检查 daemon 版本。".into());
                    }
                    Ok(data)
                });
                *slot.borrow_mut() = Some(result);
                Ok(JsValue::UNDEFINED)
            })
        })
        .await;
        outcome.take().unwrap_or_else(|| Err("设备正忙，请稍后再试".into()))
    }

    /// Start the live screen: the phone's own video, decoded in this page (see [`LOCAL_LIVE`]); nothing is
    /// streamed through the gateway.
    pub async fn start_live(self) -> Result<(), UiText> {
        if self.viewer_attached() {
            self.invalidate_frame();
            self.stream.set(VIEWER_LIVE.into());
            return Ok(());
        }
        let local = self.client().local_session();
        if local.is_null() {
            return Err("实时画面需要手机直接连在这个浏览器上".into());
        }
        self.invalidate_frame();
        self.stream.set(LOCAL_LIVE.into());
        Ok(())
    }
    pub fn reconnect_viewer_live(self) {
        if self.viewer_attached() && self.live() {
            self.invalidate_frame();
            self.element_highlight.set(Value::Null);
            self.viewer_live_revision.update(|revision| *revision += 1);
        }
    }
    pub fn stop_live(self) {
        let was_live = self.stream_is_local();
        self.invalidate_frame();
        self.stream.set(String::new());
        self.live_rate.set(None);
        // the shown screenshot is from before the live view (commands skip theirs meanwhile): take a fresh one
        if was_live && untrack(|| self.can_control()) {
            spawn_local(async move {
                let _ = self.screenshot().await;
            });
        }
        let local = self.client().local_session();
        if !local.is_null()
            && let Ok(pending) = crate::js::call(&local, "stopLive", &[])
        {
            spawn_local(async move {
                let _ = resolved(pending).await;
            });
        }
    }
    /// The page-local session that draws the live screen on a canvas
    pub fn local_session(self) -> JsValue {
        self.client().local_session()
    }

    fn invalidate_frame(self) {
        self.cancel_input("画面来源改变");
        self.frame_at.set(None);
        self.frame_cutoff.set(now());
        self.input.update(|s| {
            s.stale = true;
            s.frame_current = false;
            s.frame_stamp = None;
        });
    }
    /// Drop the shown frame and any image load still in flight.
    fn clear_frame(self) {
        self.cancel_input("连接或画面已清除");
        self.reset_input();
        self.frame_at.set(None);
        self.frame_generation.update_value(|g| *g += 1);
        self.stream.set(String::new());
        if let Some(old) = self.still.get_untracked() {
            revoke(&old.src);
        }
        self.still.set(None);
    }
    /// Whether previews can omit the base64 image because `screen.jpg` serves it.
    fn lean_screen(self, session_id: &str) -> bool {
        self.screen_jpg_unsupported.get_value() != session_id
    }
    fn accept_screen(self, session_id: &str, screen: JsValue) {
        if !self.is_current(session_id) || screen.is_null() || screen.is_undefined() {
            return;
        }
        // A complete JSON image is already atomic. A lean response must bind the
        // binary fetch to this session's exact frame, including its freshness.
        let base64 = get(&screen, "imageBase64");
        let metadata = copy(&screen);
        let _ = js_sys::Reflect::delete_property(metadata.unchecked_ref::<js_sys::Object>(), &"imageBase64".into());
        let meta = value_from_js(metadata);
        if meta.is_null() || meta["deviceId"] != self.session.with_untracked(|s| s["deviceId"].clone()) {
            return;
        }
        if self.preview_order.try_update_value(|order| order.accept(session_id, &meta)) != Some(true) {
            return;
        }
        self.frame_generation.update_value(|g| *g += 1);
        let generation = self.frame_generation.get_value();
        let old_stamp = self.still.with_untracked(|s| s.as_ref().map(|s| s.meta["capturedAt"].clone()));
        let previous = old_stamp
            .as_ref()
            .filter(|stamp| !stamp.is_null() && *stamp == &meta["capturedAt"])
            .and(self.frame_at.get_untracked());
        let received_at = crate::interaction::safety::observation_stamp(
            now(),
            meta["localRequestedAt"].as_f64().unwrap_or_else(now),
            self.frame_cutoff.get_untracked(),
            meta["frameFresh"] != false,
            meta["frameAgeMs"].as_f64().unwrap_or(0.0),
            previous,
        );
        let session_id = session_id.to_string();
        let blob = meta["frameETag"]
            .as_str()
            .filter(|s| !s.is_empty() && !base64.is_string())
            .map(|tag| self.client().screen_image(Some(tag.to_owned())));
        spawn_local(async move {
            let current = || self.frame_generation.get_value() == generation && self.is_current(&session_id);
            let src = match blob {
                Some(pending) => match resolved(pending.into()).await {
                    Ok(url) => url.as_string(),
                    Err(e) => {
                        if !current() {
                            return;
                        }
                        let changed = get(&e, "status").as_f64() == Some(412.0);
                        if truth(&get(&e, "unsupported")) {
                            self.screen_jpg_unsupported.set_value(session_id.clone());
                        } else if !changed {
                            return;
                        }
                        if changed && !self.frame.with_untracked(|frame| matches!(frame, Frame::Stream(_))) {
                            self.invalidate_frame();
                        }
                        None
                    }
                },
                None if base64.is_string() => base64.as_string().map(|b| format!("data:image/jpeg;base64,{b}")),
                None => {
                    if !current() {
                        return;
                    }
                    // Older gateways may understand image=0 but not frame binding.
                    self.screen_jpg_unsupported.set_value(session_id.clone());
                    None
                }
            };
            let Some(src) = src else {
                // Missing binding or an evicted revision: request one atomic JSON
                // replacement. Never combine the old geometry with newer pixels.
                if let Ok(full) = resolved(self.client().screen(false).into()).await
                    && current()
                    && get(&full, "imageBase64").is_string()
                {
                    self.accept_screen(&session_id, full);
                }
                return;
            };
            if !current() {
                revoke(&src);
                return;
            }
            if let Some(old) = self.still.get_untracked() {
                revoke(&old.src);
            }
            self.still.set(Some(Still { src, meta }));
            self.frame_at.set(Some(received_at));
        });
    }
    /// Fire-and-forget capture used by the automatic refresh paths.
    fn capture(self, session_id: String) {
        let pending = self.client().screen(self.lean_screen(&session_id));
        spawn_local(async move {
            if let Ok(image) = resolved(pending.into()).await {
                self.accept_screen(&session_id, image);
            }
        });
    }

    /// Session lifecycle effects: status polling, and the automatic frame updates
    /// (task observations, finished external MCP calls, stale live streams).
    fn watch(self) {
        let session_id = Memo::new(move |_| self.session.with(|s| string(s, "id")));
        // A stream belongs to one session and is never restarted automatically.
        Effect::new(move |_| {
            let _ = session_id.get();
            self.stream.set(String::new());
        });
        // A phone on this page shows its own video at once (Android's scrcpy, an iPhone's WDA MJPEG or iOS 27's
        // HEVC): screenshots through the gateway would lag a second or more behind it. Once per session, so
        // stopping it sticks.
        let auto_live = StoredValue::new_local(String::new());
        Effect::new(move |_| {
            let id = session_id.get();
            let viewer = self.viewer_attached();
            let ready =
                self.ready() && (viewer || matches!(self.platform.get(), Some(Platform::Android | Platform::Ios)));
            if id.is_empty() || !ready || auto_live.get_value() == id || (!viewer && self.local_session().is_null()) {
                return;
            }
            auto_live.set_value(id);
            if untrack(|| self.stream.get().is_empty()) {
                self.invalidate_frame();
                self.stream.set(if viewer { VIEWER_LIVE } else { LOCAL_LIVE }.into());
            }
        });
        // Show every task observation as the model receives it. While a task owns the
        // device, `/preview` returns the gateway's cached observation without a capture.
        // When the task ends, one on-demand frame shows the final result.
        let task_frame = Memo::new(move |_| {
            let ended = !self.task.with(Value::is_null) && !self.task_running();
            self.task.with(|task| {
                let observation = string(task, "observationId");
                let captured = ended || (!observation.is_empty() && task["state"] != "observing");
                (session_id.get(), string(task, "id"), observation, captured)
            })
        });
        Effect::new(move |_| {
            let (session, task, _, captured) = task_frame.get();
            let android = untrack(|| self.platform.get() == Some(Platform::Android));
            if session.is_empty() || task.is_empty() || !captured || android || untrack(|| !self.ready()) {
                return;
            }
            self.capture(session);
        });
        // Refresh the frame whenever an external MCP tool call finishes.
        let mcp_done = Memo::new(move |_| {
            self.session.with(|s| {
                let revision = s["mcpActivity"]["revision"].as_u64().unwrap_or(0);
                let running = s["mcpActivity"]["events"]
                    .as_array()
                    .and_then(|a| a.last())
                    .is_some_and(|e| e["status"] == "running");
                (session_id.get(), revision, running)
            })
        });
        let last_mcp = StoredValue::new_local((String::new(), 0u64));
        Effect::new(move |_| {
            let (session, revision, running) = mcp_done.get();
            let (previous_session, previous) = last_mcp.get_value();
            if session.is_empty() || previous_session != session {
                last_mcp.set_value((session, revision));
                return;
            }
            if revision == 0 || revision <= previous || running {
                return;
            }
            last_mcp.set_value((session.clone(), revision));
            if untrack(|| !self.ready() || self.task_running() || !self.stream.get().is_empty()) {
                return;
            }
            self.capture(session);
        });
        // A multipart response can stay open across upstream retries without an error
        // event, so a stream without frames for 5 s is released and one screenshot
        // replaces it.
        let stream_started = StoredValue::new_local((String::new(), 0.0));
        Effect::new(move |_| {
            self.view.track();
            let url = self.stream.get();
            if url.is_empty() || url == LOCAL_LIVE || url == VIEWER_LIVE {
                stream_started.set_value((String::new(), 0.0));
                return;
            }
            let (previous, mut started) = stream_started.get_value();
            if previous != url {
                started = now();
                stream_started.set_value((url, started));
            }
            if now() - started >= LIVE_STALE_MS as f64 && !untrack(|| self.live_fresh()) {
                self.report("实时画面暂停（链路拥塞或无新帧），已改回截图".into());
                self.stop_live();
                if untrack(|| self.can_control()) {
                    spawn_local(async move {
                        let _ = self.screenshot().await;
                    });
                }
            }
        });
        let poll_stop = StoredValue::new_local(JsValue::NULL);
        let stop_polling = move || {
            let previous = poll_stop.get_value();
            if previous.is_function() {
                let _ = apply(&previous, &JsValue::UNDEFINED, &[]);
            }
            poll_stop.set_value(JsValue::NULL);
        };
        Effect::new(move |_| {
            let id = session_id.get();
            self.busy.set(false); // An old session's pending capture cannot block this one.
            stop_polling();
            if id.is_empty() {
                self.clear_frame();
                return;
            }
            let origin = id;
            let stop = start_session_polling(
                self.client().into(),
                obj(&[
                    // iPhone captures are explicit or task-driven; idle status polling
                    // must not create screenshot traffic on the shared USB link.
                    (
                        "screenshots",
                        (untrack(|| self.platform.get()) == Some(Platform::Android)
                            || self.session.with_untracked(|s| s["localAttached"] == true))
                        .into(),
                    ),
                    // nor while the page shows the phone's own video
                    ("previewActive", callback(move |_| self.stream_is_local().into())),
                    (
                        "onScreen",
                        callback(move |image| {
                            if image.is_null() {
                                self.clear_frame();
                            } else {
                                self.accept_screen(&origin, image);
                            }
                            JsValue::UNDEFINED
                        }),
                    ),
                    (
                        "onError",
                        callback(move |e| {
                            self.report(e.as_string().unwrap_or_default().into());
                            JsValue::UNDEFINED
                        }),
                    ),
                ]),
            );
            poll_stop.set_value(stop);
        });
        let close = callback(move |event| {
            self.cancel_input("pagehide");
            // A persisted page is suspended in BFCache, not leaving the session forever.
            // Keep its picture/session for pageshow; ordinary cancellation never tears down pixels.
            if !truth(&get(&event, "persisted")) {
                self.disconnect();
                stop_polling();
            }
            JsValue::UNDEFINED
        });
        let _ = call(&global(), "addEventListener", &["pagehide".into(), close]);
    }
}
