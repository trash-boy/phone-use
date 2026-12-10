//! Non-iOS devices. Only the channel handle crosses threads; executors and their futures may contain Rc.
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use ictl_adb::server::{AdbServer, DeviceEntry};
use ictl_protocol::{Delivery, FailureStage, Request, Response};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use crate::core::{Daemon, Inner};

const POLL: Duration = Duration::from_secs(2);
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(1);
mod harmony;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub platform: String,
    pub id: String,
    pub name: String,
    pub model: String,
    pub state: String,
}

impl Identity {
    pub fn hint(&self) -> String {
        match self.state.as_str() {
            "device" => String::new(),
            "connecting" if self.platform == "HarmonyOS NEXT" => {
                ictl_l10n::tr!("正在与鸿蒙设备进行 HDC 握手…", "Connecting to HarmonyOS HDC…").into()
            }
            "unauthorized" if self.platform == "HarmonyOS NEXT" => ictl_hdc::UNAUTHORIZED_STATUS.into(),
            "unauthorized" => ictl_l10n::tr!(
                "未授权：请在手机上接受 USB 调试 RSA 授权提示",
                "unauthorized: accept the USB debugging RSA prompt on the phone"
            )
            .into(),
            other => ictl_l10n::trf!("设备不可用：{other}", "Device unavailable: {other}"),
        }
    }

    pub(crate) fn info(&self) -> ictl_device::DeviceInfo {
        ictl_device::DeviceInfo {
            udid: self.id.clone(),
            name: self.name.clone(),
            product_type: self.model.clone(),
            product_version: String::new(),
        }
    }
}

/// Implemented by Android and HarmonyOS. Construct this inside Actor::spawn's factory, never on the caller's
/// thread. Neither the executor nor the future is required to be Send.
pub(crate) trait Executor: 'static {
    fn handle(&mut self, request: Request) -> impl Future<Output = Response>;
    fn take_timing(&self) -> String;
    fn reconcile_input(&mut self) {}
    fn prepare_cancellation(&mut self) -> Option<ictl_adb::execution_core::context::CancelHandle> {
        None
    }
    /// The app scope checks need the foreground identifier. Unknown stays unknown and cannot grant permission.
    fn foreground(&mut self) -> impl Future<Output = Response> {
        async { Response::text("") }
    }
}

impl<S: ictl_adb::Shell + 'static, I: ictl_adb::Images + 'static> Executor for ictl_adb::AndroidExecutor<S, I> {
    async fn handle(&mut self, request: Request) -> Response {
        match serde_json::to_value(request) {
            Ok(json) => self.handle_json(json).await,
            Err(e) => Response::error(e.to_string()).with_failure(Delivery::NotSent, FailureStage::Preflight),
        }
    }
    fn take_timing(&self) -> String {
        self.take_timing()
    }
    fn reconcile_input(&mut self) {
        ictl_adb::AndroidExecutor::reconcile_input(self);
    }
    fn prepare_cancellation(&mut self) -> Option<ictl_adb::execution_core::context::CancelHandle> {
        self.prepare_cancellation()
    }
    async fn foreground(&mut self) -> Response {
        match self.foreground_package().await {
            Ok(package) => Response::text(package),
            Err(e) => Response::error(e.to_string()),
        }
    }
}

// The queued actor, rather than its disappearing waiter, owns the stopped receipt.
tokio::task_local! { static FLIGHT: std::cell::RefCell<Option<ictl_execution_core::control::InFlight>>; }
pub(crate) async fn track_flight<T>(
    flight: Option<ictl_execution_core::control::InFlight>,
    work: impl Future<Output = T>,
) -> (T, Option<ictl_execution_core::control::InFlight>) {
    FLIGHT
        .scope(std::cell::RefCell::new(flight), async {
            let response = work.await;
            (response, FLIGHT.with(|flight| flight.borrow_mut().take()))
        })
        .await
}

enum Operation {
    Reconcile,
    Handle(Request),
    Foreground,
}

struct Call {
    flight: Option<ictl_execution_core::control::InFlight>,
    input_scope: Option<ictl_execution_core::control::InputScope>,
    operation: Operation,
    _pass: Option<crate::admission::Pass>,
    lang: ictl_l10n::Lang,
    reply: oneshot::Sender<(Response, String)>,
}

#[derive(Clone)]
pub(crate) struct Actor(mpsc::Sender<Call>, Option<tokio::sync::watch::Receiver<Identity>>);

impl Actor {
    pub(crate) fn spawn<E: Executor>(factory: impl FnOnce() -> E + Send + 'static) -> std::io::Result<Self> {
        let (tx, mut rx) = mpsc::channel::<Call>(8);
        std::thread::Builder::new().name("phone-use-device".into()).spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            tokio::task::LocalSet::new().block_on(&rt, async move {
                let mut executor = factory();
                while let Some(mut call) = rx.recv().await {
                    if call.reply.is_closed() {
                        if let Some(flight) = call.flight.take() { flight.finish(Delivery::NotSent, ictl_execution_core::control::ContactRelease::NotNeeded); }
                        continue;
                    }
                    let request = match &call.operation { Operation::Handle(req) => Some(req.clone()), Operation::Foreground | Operation::Reconcile => None };
                    let response = {
                        let input = matches!(&call.operation, Operation::Handle(req) if req.requires_control());
                        let cancel = executor.prepare_cancellation();
                        let work = ictl_l10n::scope(call.lang, async {
                            match call.operation {
                                Operation::Handle(request) => executor.handle(request).await,
                                Operation::Foreground => executor.foreground().await,
                                Operation::Reconcile => {executor.reconcile_input();Response::text("Input reconciled")},
                            }
                        });
                        let work = async {
                            if let Some(scope) = call.input_scope { scope.run(work).await } else { work.await }
                        };
                        tokio::pin!(work);
                        tokio::select! {
                            biased;
                            ()=call.reply.closed()=>{
                                if let Some(cancel)=cancel { cancel.cancel(); work.await }
                                else if input { work.await }
                                else { Response::error("Read cancelled").with_failure(Delivery::NotSent, FailureStage::Preflight) }
                            },
                            response=&mut work=>response,
                        }
                    };
                    if let Some(flight) = call.flight.take() {
                        let (delivery, release) = request.as_ref().map_or((Delivery::NotSent, ictl_execution_core::control::ContactRelease::NotNeeded), |req| ictl_execution_core::control::response_facts(req, &response));
                        flight.finish(delivery, release);
                    }
                    let _ = call.reply.send((response, executor.take_timing()));
                }
            });
        })?;
        Ok(Self(tx, None))
    }

    pub(crate) async fn handle_leased(&self, request: Request, pass: Option<crate::admission::Pass>) -> Response {
        self.call(Operation::Handle(request), pass).await
    }

    pub(crate) async fn reconcile_input(&self) -> Response {
        self.call(Operation::Reconcile, None).await
    }

    pub(crate) async fn foreground(&self, pass: crate::admission::Pass) -> Response {
        self.call(Operation::Foreground, Some(pass)).await
    }

    async fn call(&self, operation: Operation, pass: Option<crate::admission::Pass>) -> Response {
        let (reply, rx) = oneshot::channel();
        let call = Call {
            flight: FLIGHT.try_with(|flight| flight.borrow_mut().take()).ok().flatten(),
            input_scope: ictl_execution_core::control::InputScope::current(),
            operation,
            _pass: pass,
            lang: ictl_l10n::lang(),
            reply,
        };
        if let Err(error) = self.0.send(call).await {
            if let Some(flight) = error.0.flight {
                flight.finish(Delivery::NotSent, ictl_execution_core::control::ContactRelease::NotNeeded);
            }
            return Response::error(ictl_l10n::tr!("设备执行线程已停止", "Device actor stopped"))
                .with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        match rx.await {
            Ok((response, timing)) => {
                tracing::debug!(%timing, "foreign device request");
                response
            }
            Err(_) => Response::error(ictl_l10n::tr!("设备执行线程已停止", "Device actor stopped"))
                .with_failure(Delivery::Unknown, FailureStage::Preflight),
        }
    }
}

pub(crate) struct Device {
    pub identity: Identity,
    pub actor: Option<Actor>,
}

pub(crate) async fn discover(server: &AdbServer) -> Result<Vec<DeviceEntry>, ()> {
    tokio::time::timeout(DISCOVERY_TIMEOUT, server.devices()).await.map_err(|_| ())?.map_err(|_| ())
}

pub fn adb_hint() -> &'static str {
    ictl_l10n::tr!(
        "Android：连不上本地 ADB server；安装 Android platform-tools 并运行 adb start-server（ANDROID_ADB_SERVER_PORT，默认 5037）",
        "Android: no local ADB server; install Android platform-tools and run adb start-server (ANDROID_ADB_SERVER_PORT, default 5037)"
    )
}

impl Inner {
    /// Identity used by selection, task binding and leases, independently of the platform's transport.
    pub(crate) fn current_id(&self) -> Option<&str> {
        self.device.as_ref().map(|d| d.udid.as_str()).or(self.foreign_selected.as_deref())
    }
}

impl Daemon {
    pub(crate) fn spawn_discovery(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let weak = Arc::downgrade(self);
        tokio::task::spawn_local(async move {
            let server = AdbServer::default();
            let mut ticks = tokio::time::interval(POLL);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticks.tick().await;
                let found = discover(&server).await;
                let harmony = ictl_hdc::native::discover().await;
                let Some(d) = weak.upgrade() else { break };
                let mut g = d.inner.lock().await;
                let before: Vec<_> = g.foreign.values().map(|d| d.identity.clone()).collect();
                let available = g.adb_available;
                d.note_android(&mut g, &server, found);
                // Enumeration failure is not evidence that every HDC device disconnected.
                match harmony {
                    Ok(found) => d.note_harmony(&mut g, found),
                    Err(e) => tracing::debug!("HarmonyOS discovery: {e}"),
                }
                let changed = available != g.adb_available
                    || before != g.foreign.values().map(|d| d.identity.clone()).collect::<Vec<_>>();
                if changed {
                    d.publish(&g);
                    d.wake.notify_one();
                }
            }
        })
    }

    pub(crate) fn note_android(&self, g: &mut Inner, server: &AdbServer, found: Result<Vec<DeviceEntry>, ()>) {
        g.adb_available = found.is_ok();
        let entries = found.unwrap_or_default();
        g.foreign.retain(|id, d| {
            d.identity.platform != "Android" || entries.iter().any(|e| id == &format!("android:{}", e.serial))
        });
        for e in entries {
            let id = format!("android:{}", e.serial);
            let ready = e.ready();
            let identity = Identity {
                platform: "Android".into(),
                id: id.clone(),
                name: e.model.clone(),
                model: e.model,
                state: e.state,
            };
            let device = g.foreign.entry(id).or_insert_with(|| Device { identity: identity.clone(), actor: None });
            device.identity = identity;
            if !ready {
                device.actor = None;
            } else if device.actor.as_ref().is_none_or(|a| a.0.is_closed()) {
                let shell = server.shell(e.serial.clone());
                match Actor::spawn(move || ictl_adb::AndroidExecutor::new(e.serial, shell, ictl_adb::NativeImages)) {
                    Ok(actor) => device.actor = Some(actor),
                    Err(e) => tracing::warn!("starting Android actor: {e}"),
                }
            }
        }
    }

    pub(crate) async fn online_foreign(&self, g: &mut Inner, id: &str) {
        if g.current_id() != Some(id) {
            self.forget_device(g).await;
            g.device = None;
            g.foreign_selected = Some(id.to_owned());
        }
        if let Some(device) = g.foreign.get(id) {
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

pub(crate) fn iphone_only_error() -> crate::error::Error {
    crate::error::Error::preflight(ictl_l10n::tr!("此操作仅 iPhone 支持", "This operation is iPhone only"))
}

pub(crate) fn iphone_only() -> Response {
    iphone_only_error().response()
}

/// Services implemented by the foreign executor. All remaining platform services fail before any transport I/O.
pub(crate) fn supported(req: &Request) -> bool {
    matches!(
        req,
        Request::Status
            | Request::Screenshot { .. }
            | Request::ListElements { .. }
            | Request::Observe { .. }
            | Request::Tap { .. }
            | Request::TapSequence { .. }
            | Request::TapElement { .. }
            | Request::Swipe { .. }
            | Request::LongPress { .. }
            | Request::TypeText { .. }
            | Request::ReplaceText { .. }
            | Request::PressButton { .. }
            | Request::ListApps { .. }
            | Request::LaunchApp { .. }
            | Request::TerminateApp { .. }
            | Request::OpenUrl { .. }
            | Request::WaitFor { .. }
            | Request::WaitForDisappearance { .. }
            | Request::ScrollCollect(..)
            | Request::Settle { .. }
            | Request::AlertCheck
    )
}

/// Local Android identities, also used when registering a named instance without a running daemon.
pub async fn android_ids() -> Vec<String> {
    discover(&AdbServer::default())
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|e| format!("android:{}", e.serial))
        .collect()
}

/// Local foreign identities, including HDC phones that have not yet authorized this host.
pub async fn local_ids() -> Vec<String> {
    let mut ids = android_ids().await;
    if let Ok(devices) = ictl_hdc::native::discover().await {
        ids.extend(devices.into_iter().map(|d| format!("harmony:{}", d.serial)));
    }
    ids
}

#[cfg(test)]
mod tests;
