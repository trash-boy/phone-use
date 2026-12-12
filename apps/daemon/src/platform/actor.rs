//! Only the channel handle crosses threads; executors and their futures may contain Rc.
use super::DeviceRecord;
use phone_use_protocol::{Delivery, FailureStage, Request, Response};
use std::future::Future;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// Implemented by Android and HarmonyOS. Construct this inside Actor::spawn's factory, never on the caller's
/// thread. Neither the executor nor the future is required to be Send.
pub(crate) trait Executor: 'static {
    fn handle(&mut self, request: Request) -> impl Future<Output = Response>;
    fn take_timing(&self) -> String;
    fn reconcile_input(&mut self) {}
    fn prepare_cancellation(&mut self) -> Option<phone_use_android::execution_core::context::CancelHandle> {
        None
    }
    /// The app scope checks need the foreground identifier. Unknown stays unknown and cannot grant permission.
    fn foreground(&mut self) -> impl Future<Output = Response> {
        async { Response::text("") }
    }
}

// The queued actor, rather than its disappearing waiter, owns the stopped receipt.
tokio::task_local! { static FLIGHT: std::cell::RefCell<Option<phone_use_execution::control::InFlight>>; }
pub(crate) async fn track_flight<T>(
    flight: Option<phone_use_execution::control::InFlight>,
    work: impl Future<Output = T>,
) -> (T, Option<phone_use_execution::control::InFlight>) {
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

pub(super) struct Call {
    flight: Option<phone_use_execution::control::InFlight>,
    input_scope: Option<phone_use_execution::control::InputScope>,
    operation: Operation,
    _pass: Option<crate::admission::Pass>,
    lang: phone_use_l10n::Lang,
    reply: oneshot::Sender<(Response, String)>,
}

#[derive(Clone)]
pub(crate) struct Actor(pub(super) mpsc::Sender<Call>, pub(super) Option<tokio::sync::watch::Receiver<DeviceRecord>>);

impl Actor {
    pub(crate) fn spawn<E: Executor>(factory: impl FnOnce() -> E + Send + 'static) -> std::io::Result<Self> {
        let (tx, mut rx) = mpsc::channel::<Call>(8);
        std::thread::Builder::new().name("phone-use-device".into()).spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            tokio::task::LocalSet::new().block_on(&rt, async move {
                let mut executor = factory();
                while let Some(mut call) = rx.recv().await {
                    if call.reply.is_closed() {
                        if let Some(flight) = call.flight.take() { flight.finish(Delivery::NotSent, phone_use_execution::control::ContactRelease::NotNeeded); }
                        continue;
                    }
                    let request = match &call.operation { Operation::Handle(req) => Some(req.clone()), Operation::Foreground | Operation::Reconcile => None };
                    let response = {
                        let input = matches!(&call.operation, Operation::Handle(req) if req.requires_control());
                        let cancel = executor.prepare_cancellation();
                        let work = phone_use_l10n::scope(call.lang, async {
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
                        let (delivery, release) = request.as_ref().map_or((Delivery::NotSent, phone_use_execution::control::ContactRelease::NotNeeded), |req| phone_use_execution::control::response_facts(req, &response));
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
            input_scope: phone_use_execution::control::InputScope::current(),
            operation,
            _pass: pass,
            lang: phone_use_l10n::lang(),
            reply,
        };
        if let Err(error) = self.0.send(call).await {
            if let Some(flight) = error.0.flight {
                flight.finish(Delivery::NotSent, phone_use_execution::control::ContactRelease::NotNeeded);
            }
            return Response::error(phone_use_l10n::tr!("设备执行线程已停止", "Device actor stopped"))
                .with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        match rx.await {
            Ok((response, timing)) => {
                tracing::debug!(%timing, "peer device request");
                response
            }
            Err(_) => Response::error(phone_use_l10n::tr!("设备执行线程已停止", "Device actor stopped"))
                .with_failure(Delivery::Unknown, FailureStage::Preflight),
        }
    }
}

/// Daemon-side driver for the Android/HarmonyOS actors. The actor keeps ownership of in-flight input.
pub(crate) struct PeerDriver;

impl PeerDriver {
    pub(crate) async fn handle(
        d: &crate::core::Daemon,
        g: &mut crate::core::Inner,
        req: Request,
        may_continue: &mut dyn FnMut(&Request) -> bool,
    ) -> Response {
        if let Err(e) = g.require_request(&req) {
            return e.response();
        }
        let id = &g.non_ios_selected().expect("peer platform selected").id;
        let Some(device) = g.peers.get(id) else {
            return Response::error(phone_use_l10n::tr!("手机未连接", "Phone not connected"))
                .with_failure(Delivery::NotSent, FailureStage::Preflight);
        };
        if device.identity.state != "device" {
            return Response::error(device.identity.hint()).with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        let Some(actor) = device.actor.clone() else {
            return Response::error(device.identity.hint()).with_failure(Delivery::NotSent, FailureStage::Preflight);
        };
        let pass = match d.gate.admit(None) {
            Ok(p) => p,
            Err(e) => return Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight),
        };
        let check = req.clone();
        let request = actor.handle_leased(req, Some(pass));
        tokio::pin!(request);
        let mut ticks = tokio::time::interval(Duration::from_millis(50));
        loop {
            tokio::select! {
                biased;
                _ = ticks.tick() => {
                    if !may_continue(&check) {
                        return Response::error(phone_use_l10n::tr!("请求已中断，请重新查看屏幕后继续", "Request interrupted; inspect the screen before continuing"))
                            .with_failure(Delivery::Unknown, FailureStage::Reply);
                    }
                }
                response = &mut request => return response,
            }
        }
    }
}
