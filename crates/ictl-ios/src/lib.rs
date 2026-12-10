//! The browser-side iOS executor for phones driven natively (iOS 27 and later, no WebDriverAgent): the gateway sends
//! an [`ictl_protocol::Request`], the page answers with the [`ictl_protocol::Response`] the daemon would give for the
//! native route (docs/v2-browser-stack.md, docs/dev/ios27-native.md).
//!
//! The screen is read through remoteAXService ([`ictl_device::ax`]), touches and keys go through CoreDevice HID,
//! text through the pasteboard, apps and links through CoreDevice AppService, the lock state through lockdown. All
//! timing is [`ictl_rt`]'s, so it runs on wasm32 as natively. Pixels are the host's ([`ImageCodec`]).
//!
//! One request at a time (`&mut self`); cancellation uses [`Abort`] and the host awaits completion, including
//! the shared search gesture's explicit contact release. Dropping an in-flight gesture is not cancellation. Between requests the host
//! calls [`IosExecutor::maintain`] when [`IosExecutor::next_maintenance`] says, which closes the HID session (and
//! the screen video it carries) once input has stopped and no live viewer watches.
//!
//! Phones on iOS 17–26 are driven through WebDriverAgent instead: [`WdaExecutor`] (`wda/`), with the same surface
//! and the same pure parts (element matching, screen comparison, scroll collection, screenshot geometry, texts).

mod abort;
mod actions;
mod check;
mod codec;
mod device;
mod error;
pub mod execution;
mod idle;
mod imaging;
mod look;
mod native_backend;
mod screen;
mod scroll;
mod search;
mod text;
pub mod text_execution;
pub use wda::text_core as wda_text;
mod timing;
mod wda;

use std::collections::HashMap;
use std::time::Duration;

use ictl_device::{AppInfo, Device, DeviceInfo, Rotation, ScreenSize, Tunnel};
use ictl_protocol::{Data, Delivery, FailureStage, Outcome, Request, Response};
use ictl_rt::Instant;
use ictl_ui::Tree;

#[doc(hidden)]
pub use abort::CancellableTransport;
pub use abort::{Abort, InputContext};
pub use check::{Plan, check_request, plan};
#[cfg(any(feature = "native-codec", test))]
pub use codec::NativeCodec;
pub use codec::{Bitmap, Crop, ImageCodec, LocalFuture};
pub use error::Error as ExecutionFailure;
pub use ictl_wda::{MjpegStream, http::DeviceTransport};
pub use idle::{DEFAULT_HID_IDLE, Due, hid_close_due};
pub use wda::{WdaExecutor, WdaOptions, WdaProblem};

use error::{Error, Result};
use look::Screen;

/// The app on the home screen and the lock screen
pub(crate) const SPRINGBOARD: &str = "com.apple.springboard";

/// How the executor behaves
#[derive(Debug, Clone)]
pub struct Options {
    /// The HID session (and the screen video it carries) closes this long after the last input, unless a live
    /// viewer watches ([`IosExecutor::set_live_viewers`])
    pub hid_idle: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self { hid_idle: DEFAULT_HID_IDLE }
    }
}

/// Facts that come beside a request on the wire (`lang`, `watched`), not in it
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Meta {
    /// Someone watches the screen live: a swipe doesn't wait for the list to stop, Home isn't preceded by a look
    /// for an alert ([`ictl_protocol::WATCHED`] for the daemon)
    pub watched: bool,
}

/// Where the executor is with the phone, for the gateway's device events ([`IosExecutor::status`])
#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    Preparing,
    Ready,
    Error(String),
}

/// The last swipe's read of the list as it stopped: the next look at the screen starts from it
struct Swiped {
    at: Instant,
    read: ictl_device::ax::AxScreen,
    /// two reads agreed it stood still (a screen with few elements is read once)
    still: bool,
}

pub struct IosExecutor {
    core: execution::CoreState,
    input: abort::InputContext,
    device: Device,
    info: DeviceInfo,
    tunnel: Option<Tunnel>,
    images: Box<dyn ImageCodec>,
    options: Options,
    state: State,
    /// The screen in points as turned at the last read of it
    screen: Option<ScreenSize>,
    /// The tree last read, for requests that accept a recent one (`max_age_ms`)
    cache: Option<(Instant, Tree)>,
    look: crate::look::Look,
    /// When the current action started: the screen is read after it reacted
    acted_at: Option<Instant>,
    swiped: Option<Swiped>,
    apps: HashMap<bool, Vec<AppInfo>>,
    bundles: HashMap<i64, String>,
    web_pids: HashMap<i64, bool>,
    /// The finger of the live view, down at this rotation
    touch_rotation: Option<Rotation>,
    hid_used: Option<Instant>,
    viewers: usize,
    ax_restarted: Option<Instant>,
    /// When the phone last read as unlocked, and the interface's rotation last read: asked at most every
    /// [`device::LOCK_FRESH`] / [`device::ROTATION_FRESH`] (each is a lockdown session)
    unlocked_at: Option<Instant>,
    rotation: Option<(Instant, Rotation)>,
    /// Where the current request's time went ([`Self::take_timing`])
    timings: timing::Timings,
    /// Screenshots take the PNG until then (the live video failed or didn't fit)
    video_off_until: Option<Instant>,
}

impl IosExecutor {
    /// The executor for `device`: reads its info (an iPhone/iPad on iOS 27 or later), opens the tunnel and reads the
    /// screen once. `Err` only when the device can't be used at all (unreachable, too old); a tunnel or accessibility
    /// service that isn't up yet leaves it in `error` ([`Self::status`]) and is tried again by the next request or
    /// [`Self::prepare`]
    pub async fn open(device: Device, images: Box<dyn ImageCodec>) -> std::result::Result<Self, String> {
        Self::open_with(device, images, Options::default()).await
    }

    pub async fn open_with(
        device: Device,
        images: Box<dyn ImageCodec>,
        options: Options,
    ) -> std::result::Result<Self, String> {
        let info = device.info().await.map_err(|e| e.to_string())?;
        if info.major_version() < 27 {
            return Err(ictl_l10n::trf!(
                "{} 是 iOS {},浏览器执行器只控制 iOS 27 及以上(更早的系统要用 WDA)",
                "{} runs iOS {}; the browser executor drives iOS 27 and later only (earlier versions need WDA)",
                if info.name.is_empty() { &info.udid } else { &info.name },
                info.product_version
            ));
        }
        let mut me = Self {
            core: execution::CoreState::default(),
            input: abort::InputContext::default(),
            device,
            info,
            tunnel: None,
            images,
            options,
            state: State::Preparing,
            screen: None,
            cache: None,
            look: crate::look::Look::default(),
            acted_at: None,
            swiped: None,
            apps: HashMap::new(),
            bundles: HashMap::new(),
            web_pids: HashMap::new(),
            touch_rotation: None,
            hid_used: None,
            viewers: 0,
            ax_restarted: None,
            unlocked_at: None,
            rotation: None,
            timings: timing::Timings::default(),
            video_off_until: None,
        };
        me.prepare().await;
        Ok(me)
    }

    /// Opens the tunnel if needed and reads the screen through the accessibility service: ready when it reads.
    /// Whether it is ready
    pub async fn prepare(&mut self) -> bool {
        self.state = State::Preparing;
        if self.core.enabled {
            use execution::Host;
            use ictl_execution_core::context::{ExecutionContext, RuntimeClock};
            let clock = RuntimeClock::default();
            let cx = ExecutionContext::new(&clock, self.input.core_cancel(), device::AX_WAIT);
            self.state = match self.read_page(false, &cx).await {
                Ok(_) => State::Ready,
                Err(e) => State::Error(e.to_string()),
            };
            return self.state == State::Ready;
        }
        let r = async {
            let t = self.tunnel().await?;
            if !t.ax_supported() {
                return Err(Error::from(ictl_l10n::tr!(
                    "手机没有提供无障碍服务(remoteAXService):开发者镜像没挂载,或没开开发者模式",
                    "The phone offers no accessibility service (remoteAXService): the developer disk image isn't mounted, or Developer Mode is off"
                )));
            }
            let s = self.ax_snapshot(device::AX_WAIT, false).await?;
            self.ax_render(&s).await?;
            Ok(())
        }
        .await;
        self.state = match r {
            Ok(()) => State::Ready,
            Err(e) => State::Error(e.message),
        };
        self.state == State::Ready
    }

    /// Mounts the developer disk image when the phone has none: iOS 27 offers the accessibility, screenshot and HID
    /// services only with it, and forgets it at every restart. `assets` is awaited only then; `sign` sends the TSS
    /// request (see [`ictl_device::Tunnel::mount_ddi_with`]). `Some(version)` when it mounted one (the tunnel is
    /// opened again for the new services and the screen read), `None` when one was there
    pub async fn ensure_ddi<A, F, Fut>(&mut self, assets: A, sign: F) -> std::result::Result<Option<String>, String>
    where
        A: std::future::Future<Output = std::result::Result<ictl_device::Cryptex1Assets, String>>,
        F: FnOnce(ictl_device::TSSRequest) -> Fut,
        Fut: std::future::Future<Output = std::result::Result<plist::Value, String>>,
    {
        let t = self.tunnel().await.map_err(String::from)?;
        if t.ddi_mounted().await.map_err(|e| e.to_string())?.is_some() {
            return Ok(None);
        }
        let assets = assets.await?;
        let t = self.tunnel().await.map_err(String::from)?;
        let version = t.mount_ddi_with(&assets, sign).await.map_err(|e| e.to_string())?;
        // the RSD handshake lists the services the image brings only on a new tunnel
        self.drop_tunnel().await;
        self.prepare().await;
        Ok(Some(version))
    }

    /// For the gateway's device events: `state` (`ready`, `preparing`, `error` with `error`), the device's info, the
    /// screen in points, whether the HID session is open and live viewers
    pub fn status(&self) -> serde_json::Value {
        let (state, error) = match &self.state {
            State::Preparing => ("preparing", None),
            State::Ready => ("ready", None),
            State::Error(e) => ("error", Some(e.as_str())),
        };
        serde_json::json!({
            "platform": "ios",
            "native": true,
            "state": state,
            "error": error,
            "info": self.info,
            "screen": self.screen,
            "hid": self.hid_open(),
            "viewers": self.viewers,
        })
    }

    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }
    /// Fixed for the life of the browser session; switch only with an idle request queue.
    /// Host-confirmed human reconciliation; ordinary observations never clear an unknown contact.
    pub fn reconcile_input(&mut self) {
        self.core.reconcile_input();
        self.cache = None;
        self.swiped = None;
        self.look = Default::default();
    }

    pub fn set_execution_core_enabled(&mut self, enabled: bool) {
        self.core.enabled = enabled;
    }

    /// How many live viewers watch the screen video. While any does, the HID session (which carries the video)
    /// stays open
    pub fn set_live_viewers(&mut self, n: usize) {
        self.viewers = n;
    }

    /// The HID session's screen video for a live viewer (HEVC, [`ictl_device::ScreenFeed`]), the session opened
    /// for it if needed. Count the viewer with [`Self::set_live_viewers`] so it isn't closed under them
    pub async fn screen_feed(&mut self) -> std::result::Result<ictl_device::ScreenFeed, String> {
        let h = self.hid().await.map_err(String::from)?;
        h.screen_feed().ok_or_else(|| "the HID session has no screen video".to_owned())
    }

    /// When [`Self::maintain`] has something to do; `None`: nothing until the next request
    pub fn next_maintenance(&self) -> Option<Instant> {
        if self.state != State::Ready {
            return Some(Instant::now() + Duration::from_secs(1));
        }
        match self.hid_due(Instant::now()) {
            Due::Never => None,
            Due::Now => Some(Instant::now()),
            Due::At(t) => Some(t),
        }
    }

    /// Housekeeping between requests: closes the HID session once it has been idle ([`Options::hid_idle`]) with no
    /// live viewer
    pub async fn maintain(&mut self) {
        if self.state != State::Ready && !(self.core.enabled && self.screen.is_some()) {
            self.prepare().await;
        }
        if self.hid_due(Instant::now()) == Due::Now
            && let Some(t) = self.tunnel.as_mut()
        {
            tracing::debug!("closing the idle HID session");
            t.close_hid().await;
        }
    }

    fn hid_due(&self, now: Instant) -> Due {
        hid_close_due(
            self.hid_open(),
            self.touch_rotation.is_some(),
            self.viewers,
            self.hid_used,
            self.options.hid_idle,
            now,
        )
    }

    fn hid_open(&self) -> bool {
        self.tunnel.as_ref().is_some_and(Tunnel::hid_open)
    }

    /// Closes the tunnel (the HID session and its screen video first). Call before letting go of the device
    pub async fn close(mut self) {
        self.drop_tunnel().await;
    }

    /// A request as the gateway sends it: the [`Request`] JSON, with `lang` and `watched` beside its fields
    pub async fn handle_json(&mut self, value: serde_json::Value) -> Response {
        self.handle_json_with_abort(value, Abort::new()).await
    }

    pub async fn handle_json_with_abort(&mut self, value: serde_json::Value, abort: Abort) -> Response {
        // `ictl_protocol::LANG` and `WATCHED`, which live with the daemon's socket client (not built for the browser)
        let lang = value.get("lang").and_then(|v| v.as_str()).and_then(ictl_l10n::parse);
        let meta = Meta { watched: value.get("watched").and_then(serde_json::Value::as_bool).unwrap_or(false) };
        let run = async {
            match serde_json::from_value::<Request>(value) {
                Ok(req) => self.handle_with_abort(req, meta, abort).await,
                Err(e) => Response::error(ictl_l10n::trf!("请求格式不对:{e}", "Malformed request: {e}"))
                    .with_failure(Delivery::NotSent, FailureStage::Preflight),
            }
        };
        match lang {
            Some(l) => ictl_l10n::scope(l, run).await,
            None => run.await,
        }
    }

    pub async fn handle(&mut self, req: Request) -> Response {
        Box::pin(self.handle_with(req, Meta::default())).await
    }

    /// Where the last request's time went, stage by stage (`png=1x3412 ax=2x380`; empty when nothing was timed)
    pub fn take_timing(&mut self) -> String {
        let s = self.timings.summary();
        self.timings.clear();
        s
    }

    pub async fn handle_with(&mut self, req: Request, meta: Meta) -> Response {
        Box::pin(self.handle_with_abort(req, meta, Abort::new())).await
    }

    pub async fn handle_with_abort(&mut self, req: Request, meta: Meta, abort: Abort) -> Response {
        self.input.reset(abort);
        self.core.settle = None;
        if self.core.release_unknown && req.is_device_action() {
            return Response::error("Contact release unknown; reconnect and reconcile before sending input")
                .with_failure(Delivery::Unknown, FailureStage::Preflight);
        }
        if let Err(e) = self.input.check() {
            return e.response();
        }
        self.timings.clear();
        if let Err(e) = check_request(&req) {
            return Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        match plan(&req) {
            Plan::Unsupported(why) => {
                return Response::error(check::unsupported_text(&req, why))
                    .with_failure(Delivery::NotSent, FailureStage::Preflight);
            }
            Plan::Local => return self.local(&req),
            Plan::Read | Plan::Act => {}
        }
        let independent = self.core.enabled
            && matches!(
                req,
                Request::Screenshot { .. }
                    | Request::Observe { .. }
                    | Request::PressButton { .. }
                    | Request::Tap { .. }
                    | Request::TapSequence { .. }
                    | Request::LongPress { .. }
                    | Request::Swipe { .. }
                    | Request::Touch { .. }
            );
        let budgeted = self.core.enabled && execution::owns_budget(&req);
        if self.state != State::Ready && !independent && !budgeted && !Box::pin(self.prepare()).await {
            let State::Error(e) = &self.state else { unreachable!("not ready") };
            let message = ictl_l10n::trf!("手机还没准备好:{e}", "The phone isn't ready: {e}");
            return Response::error(message).with_failure(Delivery::NotSent, FailureStage::Connect);
        }
        let observation =
            matches!(req, Request::Screenshot { .. } | Request::ListElements { .. } | Request::Observe { .. });
        let acted = req.is_device_action();
        let keeps_cache = matches!(req, Request::TapElement { max_age_ms, .. } if max_age_ms > 0);
        if acted {
            self.core.stopped = None;
            self.core.text_readback = None;
            self.look.start_action(&req);
            self.acted_at = Some(Instant::now());
            self.swiped = None;
        }
        let r = Box::pin(self.dispatch(req, meta)).await;
        if acted {
            self.look.end_action();
            if !keeps_cache {
                self.cache = None;
            }
        }
        if !self.input.cancelled()
            && let Response::Error { message, failure, .. } = &r
            && (observation || failure.is_some_and(|f| f.stage == FailureStage::Connect))
        {
            self.state = State::Error(message.clone());
        }
        let r = self.input.finish(r);
        if self.core.release_unknown { ictl_execution_core::control::release_unknown_response(r) } else { r }
    }

    /// What is answered without the phone
    fn local(&self, req: &Request) -> Response {
        match req {
            Request::Daemon => Response::text(serde_json::to_string_pretty(&self.snapshot()).unwrap_or_default()),
            Request::ListDevices => Response::text_with(
                ictl_l10n::trf!(
                    "{}\t{}\tiOS {}(正在控制)",
                    "{}\t{}\tiOS {} (controlled)",
                    self.info.udid,
                    self.info.name,
                    self.info.product_version
                ),
                Outcome::default(),
            ),
            _ => Response::error("not a local request"),
        }
    }

    /// The daemon's state snapshot ([`Request::Daemon`]), the fields the gateway and MCP read
    fn snapshot(&self) -> serde_json::Value {
        let state = match &self.state {
            State::Ready => serde_json::json!({"state": "ready"}),
            State::Preparing => serde_json::json!({"state": "preparing", "last_error": null}),
            State::Error(e) => serde_json::json!({"state": "preparing", "last_error": e}),
        };
        let display = self.screen.map(|s| {
            let rotation = self.rotation.map_or(0, |(_, r)| r.degrees());
            serde_json::json!({"id": format!("{}x{}@{rotation}", s.width, s.height), "width": s.width, "height": s.height, "rotation": rotation})
        });
        serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "executor": "browser",
            "state": state,
            "device": self.info,
            "devices": [self.info],
            "display": display,
            "pinned": null,
            "pinned_by_env": false,
            "persisted": {"team_id": null, "selected_udid": null},
            "device_profile": {},
            "native": true,
            "auto_unlock": false,
            "unlock_disabled": false,
            "notify_configured": false,
            "log_tail": [],
            "task_opening": 0,
            "no_auto": false,
            "no_switch": false,
        })
    }

    async fn dispatch(&mut self, req: Request, meta: Meta) -> Response {
        let mut outcome = Outcome::default();
        let mut data = None;
        let r: Result<String> = match req {
            Request::Status => {
                let (text, status) = Box::pin(self.status_text()).await;
                data = Some(Data::Status(status));
                Ok(text)
            }
            Request::Screenshot { region } => {
                return Box::pin(self.screenshot(region)).await.unwrap_or_else(Error::response);
            }
            Request::Observe { limit, snapshot_timeout_ms } => {
                return Box::pin(self.observe(limit, snapshot_timeout_ms))
                    .await
                    .map(Response::text)
                    .unwrap_or_else(Error::response);
            }
            Request::ListElements { filter, limit, max_age_ms, keep_locked } => {
                Box::pin(self.list_elements(&filter, limit, Duration::from_millis(max_age_ms), keep_locked)).await.map(
                    |(t, d)| {
                        data = Some(d);
                        t
                    },
                )
            }
            Request::ScrollCollect(ref scan) => Box::pin(self.scroll_collect(scan)).await.map(|(t, d)| {
                data = Some(d);
                t
            }),
            Request::Tap { x, y, count } => Box::pin(self.tap(x, y, count)).await,
            Request::TapSequence { points } => Box::pin(self.tap_sequence(&points)).await,
            Request::TapElement { ref text, index, max_age_ms, scroll, ref selector } => {
                let target =
                    actions::TapTarget { text, index, max_age: Duration::from_millis(max_age_ms), scroll, selector };
                Box::pin(self.tap_element(target)).await.map(|(t, missed)| {
                    outcome.tapped_nothing = missed;
                    if missed {
                        self.look.before_action = None;
                    }
                    t
                })
            }
            Request::LongPress { x, y, seconds } => Box::pin(self.long_press(x, y, seconds)).await,
            Request::Swipe { from, to, seconds, hold } => {
                Box::pin(self.swipe(from, to, seconds, hold, meta.watched)).await
            }
            Request::TypeText { text, submit } => {
                if self.core.enabled {
                    return Box::pin(crate::text_execution::native(self, &text, submit)).await;
                }
                outcome.field_verified = (!text.is_empty()).then_some(false);
                Box::pin(self.type_text(&text, submit, &mut outcome.field_verified)).await
            }
            Request::ReplaceText { text, submit } if self.core.enabled => {
                return Box::pin(text_execution::native_replace(self, &text, submit)).await;
            }
            Request::ReplaceText { text, submit } => {
                Box::pin(self.replace_text(&text, submit)).await.map(|(t, delivery)| {
                    outcome.delivery = Some(delivery);
                    outcome.field_verified = Some(true);
                    t
                })
            }
            Request::PressButton { button } => {
                Box::pin(self.press_button(&button, meta.watched)).await.map(|(t, alert)| {
                    outcome.alert_reported = alert;
                    t
                })
            }
            Request::Touch { phase, x, y } => {
                return Box::pin(self.touch(phase, x, y))
                    .await
                    .map(|()| Response::text_with("", outcome))
                    .unwrap_or_else(|e| e);
            }
            Request::ListApps { include_system } => Box::pin(self.list_apps(include_system)).await.map(|a| {
                let apps = a
                    .iter()
                    .map(|a| ictl_protocol::AppData { name: a.name.clone(), bundle_id: a.bundle_id.clone() })
                    .collect();
                data = Some(Data::Apps { apps });
                a.iter().map(|a| format!("{}\t{}", a.name, a.bundle_id)).collect::<Vec<_>>().join("\n")
            }),
            Request::LaunchApp { app } => Box::pin(self.launch_app(&app)).await.map(|(t, alert)| {
                outcome.alert_reported = alert;
                t
            }),
            Request::TerminateApp { app } => Box::pin(self.terminate_app(&app)).await,
            Request::OpenUrl { url } => Box::pin(self.open_url(&url)).await.map(|(t, alert)| {
                outcome.alert_reported = alert;
                t
            }),
            Request::Settle { max_ms, automatic } => {
                if self.core.enabled && automatic {
                    crate::execution::settle_automatic(self, Duration::from_millis(max_ms)).await
                } else {
                    Box::pin(self.settle(Duration::from_millis(max_ms))).await
                }
            }
            Request::AlertCheck => Box::pin(self.alert()).await.map(|(text, alert)| {
                data = Some(Data::Alert { text: alert });
                text
            }),
            Request::WaitFor { ref text, timeout_ms, ref selector } => {
                Box::pin(self.wait_for(text, selector, Duration::from_millis(timeout_ms), false)).await
            }
            Request::WaitForDisappearance { ref text, timeout_ms, ref selector } => {
                Box::pin(self.wait_for(text, selector, Duration::from_millis(timeout_ms), true)).await
            }
            other => return Response::error(format!("unexpected request {other:?}")),
        };
        outcome.settle = self.core.settle.take();
        r.map(|t| Response::text_data(t, outcome, data)).unwrap_or_else(Error::response)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod host_tests;
