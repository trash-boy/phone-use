//! The browser-side executor for phones driven through WebDriverAgent (iOS 17–26, where iOS has no accessibility
//! service and HID for us): the same [`phone_use_protocol::Request`]s as [`crate::IosExecutor`], answered the way the
//! daemon's WDA route did (`phone-use-daemon` `tools/`), with WDA reached on the phone's port 8100 through the page's
//! usbmux ([`phone_use_ios_wda::http::DeviceTransport`] over the device's [`idevice::provider::IdeviceProvider`]).
//!
//! WDA itself is started elsewhere (the page launches the signed runner in the background through DVT); this
//! executor only talks to a running one and tells the page where it is ([`WdaExecutor::status`]): `preparing`,
//! `ready`, or `error` with a [`WdaProblem`] — not reachable yet, waiting for the “Enable UI Automation” passcode on
//! the phone (told from testmanagerd's lines in the phone's log, [`phone_use_ios_wda::automation`]), not ready, or stuck.
//!
//! The pure parts (matching elements, comparing screens, scroll collection, screenshot geometry, texts) are the same
//! modules [`crate::IosExecutor`] uses, so the answers read alike. One request at a time (`&mut self`).

mod actions;
mod backend;
mod screen;
#[cfg(test)]
mod tests;
pub mod text_core;

use phone_use_execution::{
    control::{ControlFence, Owner},
    wda_supervisor::{Phase, Supervisor},
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use phone_use_ios_device::{AppInfo, Device, DeviceInfo, ScreenSize};
use phone_use_ios_wda::automation::AutomationState;
use phone_use_ios_wda::http::{DeviceTransport, Transport};
use phone_use_ios_wda::{WdaClient, WdaError};
use phone_use_protocol::{Data, Delivery, FailureStage, Outcome, Request, Response, TouchPhase};
use phone_use_runtime::Instant;
use phone_use_ui::Tree;

use crate::abort::{CancellableTransport, InputContext};
use crate::check::{self, Plan, check_request, plan};
use crate::error::{Error, Result};
use crate::look::Screen;
use crate::{Abort, ImageCodec, Meta};

/// Where WDA listens on the phone, and how long [`WdaExecutor::open`] waits for it
#[derive(Debug, Clone)]
pub struct WdaOptions {
    /// WDA's HTTP server ([`phone_use_ios_wda::WDA_PORT`] unless launched with another `USE_PORT`)
    pub port: u16,
    /// WDA's MJPEG server ([`phone_use_ios_wda::MJPEG_PORT`]); also used by cheap automatic settle probes
    pub mjpeg_port: u16,
    /// [`WdaExecutor::open`] waits this long for WDA to answer before it returns (in `error` if it didn't)
    pub ready_wait: Duration,
}

impl Default for WdaOptions {
    fn default() -> Self {
        Self {
            port: phone_use_ios_wda::WDA_PORT,
            mjpeg_port: phone_use_ios_wda::MJPEG_PORT,
            ready_wait: Duration::from_secs(15),
        }
    }
}

/// Why WDA can't be used now ([`WdaExecutor::status`]'s `problem`)
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WdaProblem {
    /// Nothing answers on WDA's port: not launched yet, or it ended
    Unreachable,
    /// iOS asks for the passcode on the phone (“Enable UI Automation”, after every restart) before WDA can start
    AutomationPasscode,
    /// WDA answers `/status` but isn't ready, or XCTest doesn't answer through it
    NotReady,
    /// Requests went unanswered: WDA is stuck and has to be launched again
    Stuck,
}

#[derive(Debug, Clone, PartialEq)]
enum State {
    Preparing,
    Ready,
    Error(WdaProblem, String),
}

/// While ready, `/status` is asked this often between requests: a WDA that ended shows up on the page
const HEALTH_EVERY: Duration = Duration::from_secs(2);
/// While not ready, WDA is looked for this often (the passcode entered, the runner launched)
const RETRY_EVERY: Duration = Duration::from_secs(2);

pub type RestartWda = Box<dyn Fn() -> crate::LocalFuture<'static, std::result::Result<(), String>>>;

pub struct WdaExecutor<T: Transport + Clone + 'static = DeviceTransport> {
    pub(crate) core: crate::execution::CoreState,
    supervisor: Supervisor,
    health_epoch: u64,
    fence: ControlFence,
    restart: Option<RestartWda>,
    restart_deadline: Option<phone_use_runtime::time::Instant>,
    launch_probe_due: Option<phone_use_runtime::time::Instant>,
    restart_job: Option<crate::LocalFuture<'static, std::result::Result<(), String>>>,
    client: WdaClient<CancellableTransport<T>>,
    input: InputContext,
    /// For a new client once WDA was launched again (its stall count starts over)
    transport: T,
    /// The phone itself (apps through installation_proxy, the log for the passcode prompt); none in tests
    device: Option<Device>,
    info: DeviceInfo,
    images: std::rc::Rc<dyn ImageCodec>,
    options: WdaOptions,
    state: State,
    /// The screen in points as turned at the last read
    screen: Option<ScreenSize>,
    cache: Option<(Instant, Tree)>,
    look: crate::look::Look,
    apps: HashMap<bool, Vec<AppInfo>>,
    /// The phone was last known unlocked: checked, or touched since (a touch keeps it from locking by itself)
    unlocked_at: Option<Instant>,
    /// When WDA last said the phone is unlocked: touches stand in for that check a while (`ensure_unlocked`)
    lock_checked_at: Option<Instant>,
    /// Which Home worked on this phone: XCTest's (`true`) or IOHID's (`false`); IOHID first until known
    home_via_xctest: bool,
    /// WDA's lock worked where the power key didn't
    lock_via_wda: bool,
    /// When WDA was last found answering (or looked for): the next maintenance is due from it
    checked_at: Option<Instant>,
    automation: Arc<Mutex<AutomationState>>,
    /// Reads the phone's log for the passcode prompt while WDA isn't ready
    log_watch: Option<phone_use_runtime::JoinHandle<()>>,
    viewers: usize,
    /// Where the current request's time went besides WDA's own requests ([`Self::take_timing`])
    timings: crate::timing::Timings,
    /// Screenshots take WDA's PNG until then (its MJPEG stream failed or didn't fit)
    mjpeg_off_until: Option<Instant>,
}

/// How long a read orientation holds: a turn shows sooner in a screenshot that doesn't fit it
pub(crate) const ORIENTATION_FRESH: Duration = Duration::from_secs(10);

/// A client whose sessions set WDA's MJPEG stream to full size (WDA passes the phone's hardware JPEG on instead of
/// re-encoding): screenshots take one frame of it. WDA's idle waits stay short (the executor waits for the screen to
/// settle itself) and the orientation is remembered [`ORIENTATION_FRESH`]: each is a round trip over WebUSB
fn fast_client<T: Transport>(transport: T) -> WdaClient<T> {
    let mut c = WdaClient::new(transport);
    c.fast_stream();
    c.stay_quick();
    c.cache_orientation(ORIENTATION_FRESH);
    c
}

fn lock<S>(m: &Mutex<S>) -> std::sync::MutexGuard<'_, S> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl From<WdaError> for Error {
    fn from(e: WdaError) -> Self {
        e.to_string().into()
    }
}

/// An input that WDA may or may not have carried out, classified as the daemon does (`Error::wda_input`)
pub(crate) fn wda_input(e: WdaError) -> Error {
    let (delivery, stage) = match e {
        WdaError::BeforeInput(_) => (Delivery::NotSent, FailureStage::Preflight),
        WdaError::Unavailable(_) => (Delivery::NotSent, FailureStage::Connect),
        WdaError::Write(_) => (Delivery::Unknown, FailureStage::Send),
        _ => (Delivery::Unknown, FailureStage::Reply),
    };
    Error::action(delivery, stage, e)
}

impl WdaExecutor<DeviceTransport> {
    /// The executor for `device`, WDA reached on its port through the device's provider (the page's usbmux). Reads
    /// the device's info, then waits up to [`WdaOptions::ready_wait`] for WDA. `Err` only when the device can't be
    /// read at all; a WDA that doesn't answer leaves it in `error` ([`Self::status`]), looked for again by
    /// [`Self::maintain`] and the next request
    pub async fn open(
        device: Device,
        images: Box<dyn ImageCodec>,
        options: WdaOptions,
    ) -> std::result::Result<Self, String> {
        let info = device.info().await.map_err(|e| e.to_string())?;
        let transport = DeviceTransport::new(device.provider(), options.port).with_mjpeg_port(options.mjpeg_port);
        let wait = options.ready_wait;
        let mut me = Self::with_transport(transport, info, Some(device), images, options);
        me.wait_ready(wait).await;
        Ok(me)
    }

    /// Where the live view reads WDA's MJPEG stream ([`DeviceTransport::mjpeg_stream`]): a connection of its own,
    /// opened and read without this executor, so requests go on meanwhile
    pub fn live_transport(&self) -> DeviceTransport {
        self.transport.clone()
    }
}

impl<T: Transport + Clone + 'static> WdaExecutor<T> {
    /// An executor on any transport to WDA (a test's fake, another host's). `device`: for the app list and the
    /// passcode prompt; without it those say they can't. Starts `preparing`: call [`Self::prepare`] or
    /// [`Self::wait_ready`]
    pub fn with_transport(
        transport: T,
        info: DeviceInfo,
        device: Option<Device>,
        images: Box<dyn ImageCodec>,
        options: WdaOptions,
    ) -> Self {
        let input = InputContext::default();
        let core = crate::execution::CoreState::default();
        let health_epoch = core.text_epoch();
        Self {
            core,
            health_epoch,
            supervisor: Supervisor::default(),
            fence: ControlFence::default(),
            restart: None,
            restart_job: None,
            restart_deadline: None,
            launch_probe_due: None,
            client: fast_client(CancellableTransport { transport: transport.clone(), input: input.clone() }),
            input,
            transport,
            device,
            info,
            images: images.into(),
            options,
            state: State::Preparing,
            screen: None,
            cache: None,
            look: crate::look::Look::default(),
            apps: HashMap::new(),
            unlocked_at: None,
            lock_checked_at: None,
            home_via_xctest: false,
            lock_via_wda: false,
            checked_at: None,
            automation: Arc::new(Mutex::new(AutomationState::default())),
            log_watch: None,
            viewers: 0,
            timings: crate::timing::Timings::default(),
            mjpeg_off_until: None,
        }
    }

    /// The browser host supplies setup/DVT startup, never a business action.
    pub fn set_restart(&mut self, restart: RestartWda) {
        self.restart = Some(restart);
    }

    /// Confirmed human reconciliation. Retire old evidence and require a fresh observation.
    pub fn reconcile_input(&mut self) -> bool {
        let snapshot = self.fence.snapshot();
        if snapshot.in_flight != 0 {
            return false;
        }
        if snapshot.phase == phone_use_execution::control::ControlPhase::NeedsReconciliation {
            if self.fence.reconcile(snapshot.generation).is_err() {
                return false;
            }
        } else {
            self.fence.backend_lost();
        }
        self.core.reconcile_input();
        self.cache = None;
        self.look = Default::default();
        true
    }

    /// Explicit local human Retry. Routine readiness/prepare calls cannot reset Failed.
    pub fn retry_wda(&mut self) -> bool {
        self.supervisor.retry()
    }

    fn lost(&mut self, problem: WdaProblem, message: String) {
        self.state = State::Error(problem, message.clone());
        if matches!(self.supervisor.phase(), Phase::Ready | Phase::Missing | Phase::Launching) {
            self.supervisor.lost(phone_use_runtime::time::Instant::now(), message);
            self.fence.backend_lost();
            self.core.invalidate();
            self.client.invalidate_session();
            self.cache = None;
            self.look = crate::look::Look::default();
            self.screen = None;
            self.unlocked_at = None;
            self.lock_checked_at = None;
        }
        if problem == WdaProblem::AutomationPasscode {
            self.supervisor.needs_human("Enable UI Automation passcode required");
        }
        self.watch_automation();
    }

    /// Looks for WDA once: ready when `/status` says so and XCTest answers through it. Whether it is ready
    pub async fn prepare(&mut self) -> bool {
        if self.restart.is_some()
            && matches!(self.supervisor.phase(), Phase::Recovering | Phase::Launching | Phase::Failed | Phase::Stopped)
        {
            return false;
        }
        self.state = State::Preparing;
        if self.client.stalled() {
            self.core.invalidate();
            // launched again since (or still stuck: then it stalls again)
            self.client.invalidate_session();
        }
        let r = self.probe().await;
        self.checked_at = Some(Instant::now());
        match r {
            Ok(()) => {
                self.state = State::Ready;
                self.supervisor.ready(phone_use_runtime::time::Instant::now());
                self.stop_watch();
                *lock(&self.automation) = AutomationState::default();
            }
            Err((problem, message)) => {
                tracing::debug!("WDA not ready: {message}");
                if self.supervisor.phase() == Phase::Launching
                    && self.restart_deadline.is_some_and(|deadline| phone_use_runtime::time::Instant::now() < deadline)
                    && problem != WdaProblem::AutomationPasscode
                {
                    self.state = State::Error(problem, message);
                    self.launch_probe_due = Some(phone_use_runtime::time::Instant::now() + Duration::from_millis(500));
                    self.watch_automation();
                } else {
                    self.lost(problem, message);
                }
            }
        }
        self.state == State::Ready
    }

    /// [`Self::prepare`] every half second until WDA is ready or `timeout` is over. Whether it is ready
    pub async fn wait_ready(&mut self, timeout: Duration) -> bool {
        let t0 = phone_use_runtime::time::Instant::now();
        if self.supervisor.phase() == Phase::Missing {
            self.supervisor.begin_launch(t0);
            self.restart_deadline = Some(t0 + phone_use_execution::wda_supervisor::LAUNCH_TIMEOUT);
        }
        loop {
            if self.prepare().await {
                return true;
            }
            if t0.elapsed() >= timeout {
                return false;
            }
            phone_use_runtime::time::sleep(Duration::from_millis(500).min(timeout.saturating_sub(t0.elapsed()))).await;
        }
    }

    async fn probe(&mut self) -> std::result::Result<(), (WdaProblem, String)> {
        let port = self.options.port;
        match self.client.ready().await {
            Ok(true) => {}
            Ok(false) => {
                return Err((
                    WdaProblem::NotReady,
                    phone_use_l10n::tr!(
                        "WDA 在运行,但还没就绪(/status 说 not ready),稍等",
                        "WDA is running but not ready yet (/status says not ready); wait a moment"
                    )
                    .into(),
                ));
            }
            Err(e) => {
                if lock(&self.automation).needs_passcode() {
                    return Err((
                        WdaProblem::AutomationPasscode,
                        phone_use_l10n::tr!(
                            "WDA 在等手机上的「Enable UI Automation」:手机重启后第一次要在手机上输入锁屏密码(手机要先解锁,密码框才弹得出来)",
                            "WDA waits for “Enable UI Automation” on the phone: after a restart iOS asks for the passcode on the phone the first time (unlock the phone first so the prompt can show)"
                        )
                        .into(),
                    ));
                }
                return Err((
                    WdaProblem::Unreachable,
                    phone_use_l10n::trf!(
                        "连不上手机上的 WDA(端口 {port}):还没启动,或已经退出({e})",
                        "WDA on the phone doesn't answer (port {port}): not started yet, or it ended ({e})"
                    ),
                ));
            }
        }
        if let Err(e) = self.client.xctest_responsive().await {
            return Err((
                WdaProblem::NotReady,
                phone_use_l10n::trf!(
                    "WDA 的 /status 正常,但经 XCTest 的请求没有应答:{e}",
                    "WDA answers /status, but requests through XCTest don't: {e}"
                ),
            ));
        }
        match self.client.screen_size().await {
            Ok(s) => self.screen = Some(s),
            Err(e) => tracing::debug!("WDA screen size: {e}"),
        }
        Ok(())
    }

    /// Reads the phone's log for testmanagerd's “Enabling Automation Mode” while WDA isn't ready: iOS then waits for
    /// the passcode on the phone, and WDA's server doesn't come up until it is entered
    fn watch_automation(&mut self) {
        if self.log_watch.is_some() {
            return;
        }
        let Some(device) = &self.device else { return };
        let provider = device.provider();
        let state = self.automation.clone();
        self.log_watch = Some(phone_use_runtime::spawn(async move {
            let mut log =
                match phone_use_ios_device::oslog::start(&*provider, phone_use_ios_device::oslog::flags::LIVE).await {
                    Ok(l) => l,
                    Err(e) => {
                        tracing::info!(
                            "the phone's log can't be read, so the automation passcode prompt can't be told: {e}"
                        );
                        return;
                    }
                };
            while let Ok(e) = log.next().await {
                if let Some(signal) = lock(&state).observe(&e.filename, &e.message) {
                    tracing::debug!(event = "testmanagerd_signal", ?signal);
                }
            }
        }));
    }

    fn stop_watch(&mut self) {
        if let Some(h) = self.log_watch.take() {
            h.abort();
        }
    }

    /// For the page and the gateway's device events: `state` (`ready`, `preparing`, `error` with `error` and
    /// `problem`), `deviceState` (the gateway's event state: `ready`, `wda_starting`, `needs_automation_pin`), the
    /// device's info, the screen in points and WDA's port
    pub fn status(&self) -> serde_json::Value {
        let (state, error, problem) = match &self.state {
            State::Preparing => ("preparing", None, None),
            State::Ready => ("ready", None, None),
            State::Error(p, e) => ("error", Some(e.as_str()), Some(*p)),
        };
        let device_state = match &self.state {
            State::Ready => "ready",
            State::Error(WdaProblem::AutomationPasscode, _) => "needs_automation_pin",
            _ => "wda_starting",
        };
        let device_state = if self.supervisor.phase() == Phase::Failed { "failed" } else { device_state };
        serde_json::json!({
            "supervisor": self.supervisor_status(),
            "health": self.supervisor.health(self.health_epoch),
            "platform": "ios",
            "native": false,
            "wda": true,
            "state": state,
            "error": error,
            "problem": problem,
            "deviceState": device_state,
            "info": self.info,
            "screen": self.screen,
            "port": self.options.port,
            "hid": false,
            "viewers": self.viewers,
        })
    }

    fn supervisor_status(&self) -> serde_json::Value {
        serde_json::json!({"phase": self.supervisor.phase().as_str(), "revision":self.supervisor.revision(),
            "generation":self.supervisor.generation(), "attempt":self.supervisor.attempts(),
            "maxRestarts":phone_use_execution::wda_supervisor::MAX_RESTARTS, "reason":self.supervisor.reason(),
            "retryInMs":self.supervisor.due().map(|at|at.saturating_duration_since(phone_use_runtime::time::Instant::now()).as_millis() as u64)})
    }

    /// A launch may release reads early after stable UI and foreground checks.
    /// A read cannot consume the launch barrier or authorize input.
    pub async fn observation_context(&mut self) -> Option<String> {
        self.guard_snapshot().await.map(|(context, _)| context)
    }

    /// The pre-input context and its independent verification screenshot must
    /// both be acquired after the launch barrier, even on a fast launch.
    pub async fn frame_guard_context(&mut self) -> Option<String> {
        self.client.wait_for_launch_input().await;
        self.observation_context().await
    }

    /// Only report a foreground identity after a fresh, unobstructed read
    /// in the same WDA generation and orientation as the observation.
    pub async fn observed_app(&mut self, before: &str) -> Option<String> {
        if !self.client.guard_unobstructed().await {
            return None;
        }
        let (after, app) = self.guard_snapshot().await?;
        (before == after).then_some(app)
    }

    async fn guard_snapshot(&mut self) -> Option<(String, String)> {
        self.look.settled_frame = None;
        let (app, rotation) = self.client.capture_app_rotation().await?;
        let rotation = match rotation {
            Some(r) => r,
            None => self.device.as_ref()?.interface_rotation().await.ok()??,
        };
        Some((format!("{}:{rotation:?}:{app}", self.client.session_generation()), app))
    }

    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }

    /// Kept for the page's bookkeeping (the live view of a WDA phone is WDA's MJPEG stream: [`Self::live_stream`])
    pub fn set_live_viewers(&mut self, n: usize) {
        self.viewers = n;
    }

    /// When [`Self::maintain`] has something to do: WDA looked for again (every [`RETRY_EVERY`] while not ready,
    /// [`HEALTH_EVERY`] while ready)
    pub fn next_maintenance(&self) -> Option<Instant> {
        if self.restart.is_some() {
            match self.supervisor.phase() {
                Phase::Failed | Phase::Stopped => return None,
                Phase::Recovering => {
                    return self.supervisor.due().map(|at| {
                        Instant::now() + at.saturating_duration_since(phone_use_runtime::time::Instant::now())
                    });
                }
                Phase::Missing => return Some(Instant::now()),
                Phase::Launching => {
                    return Some(
                        Instant::now()
                            + self.launch_probe_due.map_or(Duration::from_millis(500), |at| {
                                at.saturating_duration_since(phone_use_runtime::time::Instant::now())
                            }),
                    );
                }
                _ => {}
            }
        }
        let every = if self.state == State::Ready { HEALTH_EVERY } else { RETRY_EVERY };
        Some(self.checked_at.map_or_else(Instant::now, |t| t + every))
    }

    /// Housekeeping between requests: is WDA still there (while ready), has it come up (while not)
    pub async fn maintain(&mut self) {
        if self.restart.is_some() && self.maintain_supervisor().await {
            return;
        }
        if self.next_maintenance().is_some_and(|at| at > Instant::now()) {
            return;
        }
        if self.state == State::Ready {
            self.checked_at = Some(Instant::now());
            match self.probe().await {
                Ok(()) if !self.client.stalled() => {
                    self.supervisor.ready(phone_use_runtime::time::Instant::now());
                    return;
                }
                Ok(()) => self.lost(WdaProblem::Stuck, "WDA stalled".into()),
                Err((problem, message)) => self.lost(problem, message),
            }
            return;
        }
        self.prepare().await;
    }

    /// Poll the single host worker without holding the session lock across startup. The host maintenance
    /// loop polls at most once per tick; the worker owns its cleanup, including late JS completion.
    async fn maintain_supervisor(&mut self) -> bool {
        if let Some(job) = self.restart_job.as_mut() {
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            let std::task::Poll::Ready(result) = job.as_mut().poll(&mut cx) else {
                return true;
            };
            self.restart_job = None;
            if let Err(message) = result {
                self.lost(WdaProblem::Unreachable, message);
                return true;
            }
        }
        if self.supervisor.phase() == Phase::Launching {
            if self.launch_probe_due.is_some_and(|at| at > phone_use_runtime::time::Instant::now()) {
                return true;
            }
            self.launch_probe_due = Some(phone_use_runtime::time::Instant::now() + Duration::from_millis(500));
            let deadline = self.restart_deadline.expect("launch has a bounded probe deadline");
            match phone_use_runtime::time::timeout_at(deadline, self.probe()).await {
                Ok(Ok(())) => {
                    self.supervisor.ready(phone_use_runtime::time::Instant::now());
                    self.state = State::Ready;
                    self.checked_at = Some(Instant::now());
                    self.stop_watch();
                }
                Ok(Err((problem, message))) if problem == WdaProblem::AutomationPasscode => self.lost(problem, message),
                Ok(Err((problem, message))) if phone_use_runtime::time::Instant::now() < deadline => {
                    self.state = State::Error(problem, message);
                    self.watch_automation();
                }
                _ => self.lost(WdaProblem::Unreachable, "WDA startup/probe timed out".into()),
            }
            return true;
        }
        if matches!(self.supervisor.phase(), Phase::Failed | Phase::Stopped) {
            return true;
        }
        if self.supervisor.begin_launch(phone_use_runtime::time::Instant::now()) {
            let job = self.restart.as_ref().expect("host restart configured")();
            let deadline =
                phone_use_runtime::time::Instant::now() + phone_use_execution::wda_supervisor::LAUNCH_TIMEOUT;
            self.restart_deadline = Some(deadline);
            self.launch_probe_due = None;
            self.restart_job = Some(Box::pin(async move {
                phone_use_runtime::time::timeout_at(deadline, job)
                    .await
                    .unwrap_or_else(|_| Err("WDA host startup timed out".into()))
            }));
            return true;
        }
        self.supervisor.phase() == Phase::Recovering
    }

    /// Stops reading the phone's log. WDA keeps running on the phone
    pub async fn close(mut self) {
        self.supervisor.stop();
        self.restart_job = None;
        self.stop_watch();
    }

    /// A request as the gateway sends it: the [`Request`] JSON, with `lang` and `watched` beside its fields
    pub async fn handle_json(&mut self, value: serde_json::Value) -> Response {
        self.handle_json_with_abort(value, Abort::new()).await
    }

    pub async fn handle_json_with_abort(&mut self, value: serde_json::Value, abort: Abort) -> Response {
        let lang = value.get("lang").and_then(|v| v.as_str()).and_then(phone_use_l10n::parse);
        let meta = Meta { watched: value.get("watched").and_then(serde_json::Value::as_bool).unwrap_or(false) };
        let run = async {
            match serde_json::from_value::<Request>(value) {
                Ok(req) => self.handle_with_abort(req, meta, abort).await,
                Err(e) => Response::error(phone_use_l10n::trf!("请求格式不对:{e}", "Malformed request: {e}"))
                    .with_failure(Delivery::NotSent, FailureStage::Preflight),
            }
        };
        match lang {
            Some(l) => phone_use_l10n::scope(l, run).await,
            None => run.await,
        }
    }

    pub async fn handle(&mut self, req: Request) -> Response {
        self.handle_with(req, Meta::default()).await
    }

    /// Where the last request's time went: WDA's requests by kind and the executor's stages (`mjpeg=1x180
    /// get_source=2x900 decode=1x40`; empty when nothing was timed)
    pub fn take_timing(&mut self) -> String {
        for (kind, n, ms) in self.client.take_timings() {
            self.timings.merge(&kind, n, ms);
        }
        let s = self.timings.summary();
        self.timings.clear();
        s
    }

    pub async fn handle_with(&mut self, req: Request, meta: Meta) -> Response {
        self.handle_with_abort(req, meta, Abort::new()).await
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
        let _ = self.client.take_timings();
        if let Err(e) = check_request(&req) {
            return Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        match plan(&req) {
            Plan::Unsupported(why) => {
                return Response::error(unsupported_text(&req, why))
                    .with_failure(Delivery::NotSent, FailureStage::Preflight);
            }
            Plan::Local if !matches!(req, Request::Status) => return self.local(&req),
            _ => {}
        }
        if let Request::Touch { phase, .. } = req {
            return touch_unsupported(phase);
        }
        if self.restart.is_some() && !matches!(req, Request::Status) && self.supervisor.phase() != Phase::Ready {
            return Response::error(format!(
                "WDA unavailable ({}): {}",
                self.supervisor.phase().as_str(),
                self.supervisor.reason().unwrap_or("waiting for host supervisor")
            ))
            .with_failure(Delivery::NotSent, FailureStage::Connect);
        }
        let budgeted = crate::execution::owns_budget(&req);
        if !matches!(req, Request::Status) && self.state != State::Ready && !budgeted && !self.prepare().await {
            let State::Error(_, e) = &self.state else { unreachable!("not ready") };
            let message = phone_use_l10n::trf!("WDA 还没准备好:{e}", "WDA isn't ready: {e}");
            return Response::error(message).with_failure(Delivery::NotSent, FailureStage::Connect);
        }
        if req.is_device_action() {
            self.client.wait_for_launch_input().await;
            if let Err(e) = self.input.check() {
                return e.response();
            }
        }
        let observation = self.fence.observation();
        let observes = matches!(
            req,
            Request::Screenshot { .. } | Request::Observe { .. } | Request::ListElements { max_age_ms: 0, .. }
        );
        let host_flight = if self.restart.is_some() && req.is_device_action() {
            let Some(flight) = self.fence.lease(Owner::Actor).ok().and_then(|lease| self.fence.start(&lease).ok())
            else {
                return Response::error("WDA recovered; take a fresh observation before input")
                    .with_failure(Delivery::NotSent, FailureStage::Preflight);
            };
            Some(flight)
        } else {
            None
        };
        let request = req.clone();
        let acted = req.is_device_action();
        let keeps_cache = matches!(req, Request::TapElement { max_age_ms, .. } if max_age_ms > 0);
        if acted {
            self.core.stopped = None;
            self.look.settled_frame = None;
        }
        // another app in front can be turned otherwise (a landscape game): an iPhone's MJPEG frame stays portrait
        // whatever the interface does, so only WDA's answer tells, and the next look at the screen asks it. Gestures
        // keep the remembered orientation (a round trip each over WebUSB)
        let switches_app = matches!(
            req,
            Request::LaunchApp { .. }
                | Request::OpenUrl { .. }
                | Request::TerminateApp { .. }
                | Request::PressButton { .. }
        );
        self.client.guard_input_generation(acted);
        let session_generation = self.client.session_generation();
        let r = Box::pin(self.dispatch(req, meta)).await;
        self.client.guard_input_generation(false);
        if session_generation != 0 && self.client.session_generation() != session_generation {
            if self.restart.is_some()
                && (acted
                    || self.fence.snapshot().phase != phone_use_execution::control::ControlPhase::NeedsReconciliation)
            {
                self.lost(WdaProblem::NotReady, "WDA session changed; waiting for host recovery".into());
            }
            self.core.invalidate();
            self.cache = None;
            self.look = crate::look::Look::default();
        }
        // a gesture the phone took resets its auto-lock: it is still unlocked (a button may have locked it)
        if acted && !switches_app && self.unlocked_at.is_some() && !matches!(r, Response::Error { .. }) {
            self.unlocked_at = Some(Instant::now());
        }
        if switches_app {
            self.client.forget_orientation();
        }
        if acted && !keeps_cache {
            self.cache = None;
        }
        if let Some(why) = self.client.stall_reason() {
            self.lost(
                WdaProblem::Stuck,
                phone_use_l10n::trf!(
                    "WDA 卡住了({}),要重新启动它",
                    "WDA is stuck ({}) and has to be started again",
                    why.describe()
                ),
            );
        } else if matches!(r, Response::Error { .. }) {
            // perhaps WDA went away: looked at by the next maintenance, now
            self.checked_at = None;
        }
        let r = self.input.finish(r);
        let r = if self.core.release_unknown { phone_use_execution::control::release_unknown_response(r) } else { r };
        if let Some(flight) = host_flight {
            let (delivery, release) = phone_use_execution::control::response_facts(&request, &r);
            flight.finish(delivery, release);
        }
        if self.restart.is_some() && observes && !matches!(r, Response::Error { .. }) {
            observation.observed();
        }
        r
    }

    /// What is answered without the phone
    fn local(&self, req: &Request) -> Response {
        match req {
            Request::Daemon => Response::text(serde_json::to_string_pretty(&self.snapshot()).unwrap_or_default()),
            Request::ListDevices => Response::text_with(
                phone_use_l10n::trf!(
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
            State::Preparing => serde_json::json!({"state": "wda_starting", "last_error": null}),
            State::Error(WdaProblem::AutomationPasscode, _) => serde_json::json!({"state": "needs_automation_pin"}),
            State::Error(_, e) => serde_json::json!({"state": "wda_starting", "last_error": e}),
        };
        let state = if self.supervisor.phase() == Phase::Failed {
            serde_json::json!({"state":"failed", "last_error":self.supervisor.reason()})
        } else {
            state
        };
        let display = self.screen.map(
            |s| serde_json::json!({"id": format!("{}x{}", s.width, s.height), "width": s.width, "height": s.height}),
        );
        serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "executor": "browser",
            "supervisor":self.supervisor_status(),
            "health":self.supervisor.health(self.health_epoch),
            "state": state,
            "device": self.info,
            "devices": [self.info],
            "display": display,
            "pinned": null,
            "pinned_by_env": false,
            "persisted": {"team_id": null, "selected_udid": null},
            "device_profile": {},
            "native": false,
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
                let (text, status) = self.status_text().await;
                data = Some(Data::Status(status));
                Ok(text)
            }
            Request::Screenshot { region } => return self.screenshot(region).await.unwrap_or_else(Error::response),
            Request::Observe { limit, snapshot_timeout_ms } => {
                return self
                    .observe(limit, snapshot_timeout_ms)
                    .await
                    .map(Response::text)
                    .unwrap_or_else(Error::response);
            }
            Request::ListElements { filter, limit, max_age_ms, keep_locked } => self
                .list_elements(&filter, limit, Duration::from_millis(max_age_ms), keep_locked)
                .await
                .map(|(t, d)| {
                    data = Some(d);
                    t
                }),
            Request::ScrollCollect(ref scan) => self.scroll_collect(scan).await.map(|(t, d)| {
                data = Some(d);
                t
            }),
            Request::Tap { x, y, count } => self.tap(x, y, count).await.inspect(|_| {
                outcome.delivery = Some(self.input.delivery());
            }),
            Request::TapSequence { points } => self.tap_sequence(&points).await,
            Request::TapElement { ref text, index, scroll, ref selector, .. } => {
                let target = crate::actions::TapTarget { text, index, scroll, selector };
                self.tap_element(target).await.map(|(t, missed)| {
                    outcome.tapped_nothing = missed;
                    t
                })
            }
            Request::LongPress { x, y, seconds } => self.long_press(x, y, seconds).await,
            Request::Swipe { from, to, seconds, hold } => self.swipe(from, to, seconds, hold, meta.watched).await,
            Request::TypeText { text, submit } => {
                return text_core::execute(self, &text, submit).await;
            }
            Request::ReplaceText { text, submit } => {
                return text_core::replace(self, &text, submit).await;
            }
            Request::PressButton { button } => self.press_button(&button, meta.watched).await.map(|(t, alert)| {
                outcome.alert_reported = alert;
                t
            }),
            Request::ListApps { include_system } => self.list_apps(include_system).await.map(|a| {
                let apps = a
                    .iter()
                    .map(|a| phone_use_protocol::AppData { name: a.name.clone(), bundle_id: a.bundle_id.clone() })
                    .collect();
                data = Some(Data::Apps { apps });
                a.iter().map(|a| format!("{}\t{}", a.name, a.bundle_id)).collect::<Vec<_>>().join("\n")
            }),
            Request::LaunchApp { app } => self.launch_app(&app).await.map(|(t, alert)| {
                outcome.alert_reported = alert;
                t
            }),
            Request::TerminateApp { app } => self.terminate_app(&app).await,
            Request::OpenUrl { url } => self.open_url(&url).await.map(|(t, alert)| {
                outcome.alert_reported = alert;
                t
            }),
            Request::Settle { max_ms, automatic, scope } => {
                if scope == Some(phone_use_protocol::SettleScope::Tree) {
                    crate::execution::settle_elements(self, Duration::from_millis(max_ms), automatic).await
                } else if automatic {
                    crate::execution::settle_automatic(self, Duration::from_millis(max_ms)).await
                } else {
                    self.settle(Duration::from_millis(max_ms)).await
                }
            }
            Request::AlertCheck => self.alert().await.map(|(text, alert)| {
                data = Some(Data::Alert { text: alert });
                text
            }),
            Request::WaitFor { ref text, timeout_ms, ref selector } => {
                self.wait_for(text, selector, Duration::from_millis(timeout_ms), false).await
            }
            Request::WaitForDisappearance { ref text, timeout_ms, ref selector } => {
                self.wait_for(text, selector, Duration::from_millis(timeout_ms), true).await
            }
            other => return Response::error(format!("unexpected request {other:?}")),
        };
        outcome.settle = self.core.settle.take();
        r.map(|t| Response::text_data(t, outcome, data)).unwrap_or_else(Error::response)
    }
}

impl<T: Transport + Clone + 'static> Drop for WdaExecutor<T> {
    fn drop(&mut self) {
        self.stop_watch();
    }
}

/// The answer to a request [`plan`] doesn't take: the WDA-only ones are not done from the browser either
fn unsupported_text(req: &Request, why: &str) -> String {
    if why != check::WDA_ONLY {
        return check::unsupported_text(req, why);
    }
    let op = serde_json::to_value(req).ok().and_then(|v| v["op"].as_str().map(str::to_owned)).unwrap_or_default();
    phone_use_l10n::trf!(
        "浏览器执行器不支持 {op}:画面由页面直接推送,WDA 由页面启动、签名由网关负责",
        "{op} is not supported in the browser executor: the page streams the screen and launches WDA, the gateway signs it"
    )
}

/// The live view's finger: WDA takes whole gestures only, so the page sends the gesture once it is lifted
fn touch_unsupported(phase: TouchPhase) -> Response {
    Response::Error {
        message: phone_use_l10n::tr!(
            "这台手机经 WDA 控制(iOS 低于 27),不能逐点跟手触摸;整个手势做完后一次发送",
            "This phone is driven through WDA (iOS below 27), which can't follow a finger point by point; send the whole gesture once it is done"
        )
        .into(),
        retry_as_gesture: matches!(phase, TouchPhase::Prepare | TouchPhase::Down),
        failure: Some(phone_use_protocol::ActionFailure { delivery: Delivery::NotSent, stage: FailureStage::Preflight }),
        error: None,
    }
}
