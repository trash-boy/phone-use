//! 一个请求怎么走：分流（[`Lane`]）、准入（取消、过期、设备、任务范围）、拿锁，然后执行

use super::*;
use crate::platform::{Platform, capability_of};

impl Daemon {
    // ------------------------------------------------------------------ 请求处理

    /// 处理一个控制请求。`queued_at`：请求到达的时间，用来放弃排队太久的操作
    pub async fn handle(self: &Arc<Self>, req: Request, queued_at: Instant, ctx: CallCtx) -> Response {
        let trace = ctx.trace.clone();
        use tracing::Instrument;
        let scope = tracing::info_span!(
            "execution",
            trace_id = trace.as_ref().map(|t| t.trace_id.as_str()).unwrap_or(""),
            operation_id = trace.as_ref().map(|t| t.operation_id.as_str()).unwrap_or("")
        );
        let response = Box::pin(self.handle_traced(req, queued_at, ctx)).instrument(scope).await;
        if let Some(trace) = trace {
            tracing::info!(event = "execution_complete", trace_id = %trace.trace_id, operation_id = %trace.operation_id, error = matches!(response, Response::Error { .. }));
        }
        response
    }

    async fn handle_traced(self: &Arc<Self>, req: Request, queued_at: Instant, mut ctx: CallCtx) -> Response {
        // 不需要设备锁的请求
        if matches!(req, Request::Daemon) {
            let mut s = self.snap.borrow().clone();
            if let Some(health) = &mut s.health
                && health.device == ictl_protocol::Availability::Available
                && s.health_checked_at
                    .is_none_or(|at| at.elapsed() >= Duration::from_millis(ictl_protocol::HEALTH_TTL_MS))
            {
                health.device = ictl_protocol::Availability::Stale;
                for capability in health.capabilities.entries.values_mut() {
                    capability.availability = ictl_protocol::Availability::Stale;
                }
                s.state =
                    DeviceState::WdaStarting { last_error: Some("WDA health expired; awaiting a new probe".into()) };
            }
            let unlock = self.unlock_cfg(s.device.as_ref().map(|d| d.udid.as_str()));
            s.unlock_disabled = unlock.disabled_by_failure();
            s.auto_unlock = unlock.enabled();
            s.log_tail = self.log.tail(15);
            s.diagnostics = Some(crate::diagnostics::lock(&self.diagnostics).snapshot());
            s.maintenance = crate::maintenance::active();
            s.instance = Some(self.identity());
            s.task_opening = self.task_opening.load(std::sync::atomic::Ordering::SeqCst);
            // read now: another instance taking or letting go of a device, or being added, publishes nothing here
            let sw =
                self.switchable(s.device.as_ref().map(|d| d.udid.as_str()), s.devices.iter().map(|d| d.udid.as_str()));
            s.elsewhere = sw.elsewhere;
            s.no_auto = sw.no_auto;
            s.no_switch = sw.no_switch;
            let mut value = serde_json::to_value(s).unwrap_or_default();
            let control = self.tasks.fence.snapshot();
            value["control"] = serde_json::json!({"phase":format!("{:?}",control.phase),"generation":control.generation,"inFlight":control.in_flight,"contactHeld":self.tasks.fence.contact_held()});
            return Response::text(serde_json::to_string_pretty(&value).unwrap_or_default());
        }
        // Local human maintenance channel; never part of task recovery polling or a task token.
        if let Request::TaskControl { id, action, approve: true, step, for_pid, .. } = &req
            && id == "current"
            && action == "retry_wda"
        {
            let human = self.tasks.human_maintenance(ctx.task.as_deref(), ctx.peer, *for_pid);
            if !human || *step != Some(self.tasks.fence.snapshot().generation) {
                return Response::error("Only the human controller may Retry WDA with the current control generation")
                    .with_failure(Delivery::NotSent, FailureStage::Preflight);
            }
            let mut g = self.inner.lock().await;
            if let Err(r) = admit(&req, queued_at, &ctx, g.current_id()) {
                return r.with_failure(Delivery::NotSent, FailureStage::Preflight);
            }
            if *step != Some(self.tasks.fence.snapshot().generation)
                || g.ios.starting.is_some()
                || !g.ios.wda_supervisor.retry()
            {
                return Response::error("WDA is not waiting for human Retry")
                    .with_failure(Delivery::NotSent, FailureStage::Preflight);
            }
            self.publish(&g);
            self.wake.notify_one();
            return Response::text("WDA Retry requested; observe again after Ready");
        }
        let checked = if self.controlled_udid().is_some_and(|id| id.contains(':')) {
            req.validate(crate::protocol::ArgPolicy::Compatible).map_err(|e| e.to_string())
        } else {
            check_request(&req)
        };
        if let Err(e) = checked {
            return Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        let reset = matches!(req, Request::UnlockReset | Request::UnlockResetDevice { .. });
        // re-enabling auto-unlock is the user's decision, after checking the passcode: never an AI task's, which could
        // also name a device other than the one it is bound to
        if reset && ctx.task.is_some() {
            return Response::error(ictl_l10n::tr!(
                "AI 任务不能恢复自动解锁：要由人核对密码后在命令行里运行 phone-use unlock-reset",
                "An AI task can't re-enable auto-unlock: a person runs phone-use unlock-reset after checking the passcode"
            ))
            .with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        if let Some(r) = self.tasks.handle(&req, ctx.task.as_deref(), ctx.peer, &mut ctx.gone).await {
            if matches!(&req, Request::TaskControl { action, .. } if matches!(action.as_str(), "handback" | "reconcile"))
                && !matches!(r, Response::Error { .. })
            {
                let mut g = self.inner.lock().await;
                g.elements_cache = None;
                if matches!(&req,Request::TaskControl{action,..} if action=="reconcile") {
                    g.ios.dev.core.reconcile_input();
                    if let Some(actor) =
                        g.non_ios_selected().and_then(|d| g.peers.get(&d.id)).and_then(|d| d.actor.clone())
                    {
                        let reset = actor.reconcile_input().await;
                        if matches!(reset, Response::Error { .. }) {
                            return reset;
                        }
                    }
                } else {
                    g.ios.dev.core.invalidate();
                }
            }
            return r;
        }
        // while a task runs, only it acts on the phone (or the user, after taking over): see `crate::tasks`
        let admitted_generation = self.tasks.fence.snapshot().generation;
        let (admission, waited) =
            match self.tasks.admit(&req, ctx.task.as_deref(), &mut ctx.expect_udid, &mut ctx.gone).await {
                Ok(a) => a,
                Err(r) => return r.with_failure(Delivery::NotSent, FailureStage::Preflight),
            };
        if acts_control(&req) && self.tasks.fence.snapshot().generation != admitted_generation {
            return Response::error("Control generation changed while queued; input not sent")
                .with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        if reset {
            return self.unlock_reset_now(&req, ctx.expect_udid.as_deref());
        }
        // a task limited to some apps: outside them, the action waits for the user (docs/task-control.md §2.6)
        let mut gated = Gated::default();
        if let crate::tasks::Admission::Actor(t) = &admission
            && t.scoped()
        {
            // Scope discovery precedes the executor grant. It cannot smuggle implicit unlock/input.
            match ictl_execution_core::control::InputScope::read_only()
                .run(Box::pin(self.scope_gate(t, &req, ctx.task_step, &mut ctx.gone)))
                .await
            {
                Ok(g) => gated = g,
                Err(r) => return r.with_failure(Delivery::NotSent, FailureStage::Preflight),
            }
        }
        // held while the task was paused or waiting for the user: the time in the queue starts now
        let queued_at = if waited || gated.asked { Instant::now() } else { queued_at };
        // an action of the task that no announced step covers is a step of its own
        let auto = match &admission {
            crate::tasks::Admission::Actor(t) if ctx.task_step.is_none() && req.is_device_action() => {
                Some((t.clone(), self.tasks.auto_step(t, &req)))
            }
            _ => None,
        };
        let t0 = Instant::now();
        let looks =
            crate::tasks::observes(&req) && !matches!(req, Request::ListElements { max_age_ms, .. } if max_age_ms > 0);
        let observation = self.tasks.fence.observation();
        let _active = crate::diagnostics::Diagnostics::active(
            &self.diagnostics,
            ctx.diagnostic_id.unwrap_or(0),
            serde_json::to_value(&req).ok().and_then(|v| v["op"].as_str().map(str::to_owned)).unwrap_or_default(),
        );
        // boxed: the request's state machine is large, and a connection's task shouldn't carry it on the stack
        use ictl_execution_core::control::{ContactRelease, InputScope, Owner};
        let generation = self.tasks.fence.snapshot().generation;
        if acts_control(&req) && generation != admitted_generation {
            return Response::error("Control generation changed during scope approval; input not sent")
                .with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        let owner =
            if matches!(admission, crate::tasks::Admission::Supervisor(_)) { Owner::Human } else { Owner::Actor };
        let lease = if matches!(admission, crate::tasks::Admission::Free) && self.tasks.active().is_some() {
            None // an outside observer cannot borrow the task's automatic-unlock/input grant
        } else {
            self.tasks.fence.lease(owner).ok()
        };
        let changes = acts_control(&req);
        let cleanup = matches!(req, Request::Touch { phase: crate::protocol::TouchPhase::Up, .. });
        let selecting = matches!(req, Request::SelectDevice { .. });
        let switching = selecting && (self.selection_ready() || (lease.is_some() && !self.tasks.fence.contact_held()));
        if changes && !cleanup && lease.is_none() && !switching {
            return self.control_refusal().response();
        }
        // Selection changes host state, never sends input or owns an executor receipt.
        let flight = if selecting {
            None
        } else if cleanup && self.tasks.fence.contact_held() {
            self.tasks.fence.cleanup_contact().ok()
        } else {
            lease.as_ref().and_then(|lease| {
                self.tasks
                    .fence
                    .start_continuation(
                        lease,
                        matches!(req, Request::Touch { phase: crate::protocol::TouchPhase::Move, .. }),
                    )
                    .ok()
            })
        };
        if changes && flight.is_none() && !cleanup && !switching {
            return Response::error("Control fence or active contact blocks input")
                .with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        let input_scope = if flight.is_some() {
            lease.map(InputScope::local).unwrap_or_else(InputScope::read_only)
        } else {
            InputScope::read_only()
        };
        let check = req.clone();
        let (resp, flight) = crate::platform::track_flight(
            flight,
            input_scope.run(Box::pin(self.handle_admitted(req, queued_at, ctx, &admission, gated.unknown_approved))),
        )
        .await;
        if let Some(flight) = flight {
            let implicit_unknown = check.requires_control()
                && matches!(resp, Response::Error { .. })
                && resp.delivery(&check) != Delivery::NotSent;
            let (delivery, release) = if changes || implicit_unknown {
                ictl_execution_core::control::response_facts(&check, &resp)
            } else {
                (Delivery::NotSent, ContactRelease::NotNeeded)
            };
            flight.finish(delivery, release);
        }
        if let Some((t, step)) = auto {
            self.tasks.auto_step_done(&t, step, &resp, t0.elapsed().as_millis() as u64);
        }
        if self.tasks.fence.snapshot().phase == ictl_execution_core::control::ControlPhase::NeedsReconciliation {
            let mut g = self.inner.lock().await;
            g.elements_cache = None;
            g.ios.dev.core.invalidate();
        }
        let valid_observation = match &resp {
            Response::Image { jpeg_base64, .. } => !jpeg_base64.is_empty(),
            Response::Text { text, .. } => !text.is_empty(),
            Response::Error { .. } => false,
        };
        if looks && valid_observation {
            observation.observed();
        }
        resp
    }

    /// Selection may leave a dead backend without borrowing an input grant.
    pub(crate) fn selection_ready(&self) -> bool {
        use ictl_execution_core::control::ControlPhase;
        let control = self.tasks.fence.snapshot();
        matches!(control.phase, ControlPhase::ActorOwned | ControlPhase::Reobserving)
            && control.in_flight == 0
            && !self.tasks.fence.contact_held()
    }

    pub(crate) fn control_refusal(&self) -> crate::error::Error {
        let control = self.tasks.fence.snapshot();
        use ictl_execution_core::control::ControlPhase;
        let message = match control.phase {
            ControlPhase::Reobserving => ictl_l10n::tr!(
                "设备刚重新连接或控制权变化，先截图或读元素再操作；输入未发出",
                "Device reconnected or control changed; take a screenshot or read elements first; input not sent"
            )
            .to_owned(),
            ControlPhase::NeedsReconciliation => {
                let generation = control.generation;
                ictl_l10n::trf!(
                    "上次输入或触点释放状态未知；确认执行已停止、触点已释放后运行 phone-use reconcile --generation {generation} --executor-stopped --contact-released，再截图或读元素；本次输入未发出",
                    "Previous input or contact release is unknown; confirm the executor stopped and contacts released, then run phone-use reconcile --generation {generation} --executor-stopped --contact-released and observe; this input was not sent"
                )
            }
            _ => ictl_l10n::tr!(
                "当前控制权不允许操作；输入未发出",
                "Current control ownership blocks input; input not sent"
            )
            .to_owned(),
        };
        crate::error::Error::preflight(message)
    }

    /// A request's lock, once the tasks still let it through ([`crate::tasks::Tasks::still`]): it may have queued
    /// behind other requests while the user paused, took over or handed back. A task's request waits for the task to
    /// run again, without the lock
    /// `counted`: while it waits for the lock it counts in [`Daemon::waiting`] (background checks give way to it); not
    /// while it waits for a paused task, which may be for minutes: the page's checks go on meanwhile
    pub(super) async fn lock_admitted<'a, T>(
        &self,
        lock: &'a Mutex<T>,
        req: &Request,
        admission: &crate::tasks::Admission,
        queued_at: &mut Instant,
        gone: &mut Option<tokio::sync::oneshot::Receiver<()>>,
        counted: bool,
    ) -> Result<tokio::sync::MutexGuard<'a, T>, Response> {
        use crate::tasks::Still;
        loop {
            let waiting = counted.then(|| Waiting::new(self));
            let g = acquire(lock, gone).await?;
            drop(waiting);
            if !matches!(req, Request::Touch { phase: crate::protocol::TouchPhase::Up, .. })
                && ictl_execution_core::control::InputScope::current().is_some_and(|scope| scope.revoked())
            {
                return Err(Response::error("Control revoked while queued; input not sent")
                    .with_failure(Delivery::NotSent, FailureStage::Preflight));
            }
            match self.tasks.still(admission, req) {
                Still::Admitted => return Ok(g),
                Still::Refused(r) => return Err(r),
                Still::Wait(t) => {
                    drop(g);
                    t.wait_running(gone).await?;
                    *queued_at = Instant::now();
                }
            }
        }
    }

    /// What an action of a scoped task touches, then [`crate::tasks::Task::check_scope`]. The device lock is only held
    /// to look it up, not while the user decides (the user may take over meanwhile)
    async fn scope_gate(
        &self,
        task: &crate::tasks::Task,
        req: &Request,
        step: Option<u64>,
        gone: &mut Option<tokio::sync::oneshot::Receiver<()>>,
    ) -> Result<Gated, Response> {
        use crate::tasks::{Check, Target};
        let Some(check) = crate::tasks::scope_check(req) else { return Ok(Gated::default()) };
        let target = match check {
            Check::Url(u) => Target::Url(u),
            // the page's app is checked once the page is picked, in the Web lane
            Check::Page => return Ok(Gated::default()),
            Check::Always { action, detail } => Target::Always { action, detail },
            Check::Launch(app) => {
                let mut g = self.lock_counted(gone).await?;
                Target::Launch(self.resolve_app(&mut g, &app).await.map_err(Response::error)?)
            }
            Check::Foreground => {
                // the lock is let go before the user is asked (below); the action checks again once it holds it
                let mut g = self.lock_counted(gone).await?;
                Target::Foreground(self.front_app(&mut g).await?)
            }
        };
        let asked = task.check_scope(&target, step, gone).await?;
        // an unknown screen is never let into the scope: the user allowed this action on it, nothing more
        let unknown_approved = asked && target == Target::Foreground(String::new());
        Ok(Gated { asked, unknown_approved })
    }

    /// The device lock for a short look-up on behalf of an action: background checks give way meanwhile
    async fn lock_counted(
        &self,
        gone: &mut Option<tokio::sync::oneshot::Receiver<()>>,
    ) -> Result<tokio::sync::MutexGuard<'_, Inner>, Response> {
        let _waiting = Waiting::new(self);
        acquire(&self.inner, gone).await
    }

    /// The app in front, for a scoped task's check. `Err`: why it can't be told, and so nothing is done
    async fn front_app(&self, g: &mut Inner) -> Result<String, Response> {
        // can't tell which app is in front: a scoped task doesn't act blind
        let unknown = |why: String| {
            Response::error(ictl_l10n::trf!(
                "看不出前台是哪个 App（{why}）；这个任务限定了 App 范围，所以没有操作。稍后截图再试",
                "Can't tell which app is in front ({why}); this task is limited to some apps, so nothing was done. Take a screenshot and try again shortly"
            ))
        };
        if let Some(actor) = g.non_ios_selected().and_then(|d| g.peers.get(&d.id)).and_then(|d| d.actor.clone()) {
            let pass = self
                .gate
                .admit(None)
                .map_err(|e| Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight))?;
            let response = actor.foreground(pass).await;
            return match response {
                Response::Text { text, .. } => Ok(text),
                Response::Error { message, .. } => Err(unknown(message)),
                _ => Err(unknown("unknown foreground app".into())),
            };
        }
        match self.route(g) {
            Route::Wda(w) => w.active_app().await.map_err(|e| unknown(e.to_string())),
            Route::Native => Box::pin(self.native_foreground(g)).await.map_err(|e| unknown(e.to_string())),
            Route::Hid | Route::Unavailable => Err(unknown(ictl_l10n::tr!("WDA 不可用", "WDA unavailable").into())),
        }
    }

    /// A scoped task's action on the app in front, checked again once it holds the device lock: the app may have
    /// changed since [`Self::scope_gate`] looked (it lets the lock go, and a request of the agent's or the user may
    /// come in between). Nobody is asked now (that would hold the lock): out of scope by now, it is refused.
    /// `unknown_approved`: the user just allowed this action on a screen whose app WDA didn't name ([`Gated`]); that
    /// screen, still unnamed, is let through, since an unknown app never joins the scope
    pub(super) async fn scope_recheck(
        &self,
        g: &mut Inner,
        req: &Request,
        admission: &crate::tasks::Admission,
        unknown_approved: bool,
    ) -> Result<(), Response> {
        let crate::tasks::Admission::Actor(t) = admission else { return Ok(()) };
        if !t.scoped() || !matches!(crate::tasks::scope_check(req), Some(crate::tasks::Check::Foreground)) {
            return Ok(());
        }
        let app = self.front_app(g).await?;
        recheck_front(t, &app, unknown_approved)
    }
}

/// [`Daemon::scope_recheck`]'s verdict on the app now in front (`""`: WDA didn't name it)
pub(super) fn recheck_front(t: &crate::tasks::Task, app: &str, unknown_approved: bool) -> Result<(), Response> {
    if app.is_empty() {
        return if unknown_approved {
            Ok(())
        } else {
            Err(crate::tasks::refuse(ictl_l10n::tr!(
                "看不出前台是哪个 App；这个任务限定了 App 范围，所以这一步没有执行。先截图看看再继续",
                "Can't tell which app is in front; this task is limited to some apps, so this step wasn't done. Take a screenshot before going on"
            )))
        };
    }
    if t.within_scope(&crate::tasks::Target::Foreground(app.into())) {
        return Ok(());
    }
    Err(crate::tasks::refuse(&ictl_l10n::trf!(
        "前台 App 刚变成了任务范围以外的 {app}，这一步没有执行。先截图看看再继续",
        "The app in front just became {app}, outside the task's scope; this step wasn't done. Take a screenshot before going on"
    )))
}

impl Daemon {
    /// A task's scope from names or bundle IDs: the bundle IDs, each once. `Err` names the app that isn't there
    pub(crate) async fn resolve_scope(&self, apps: &[String]) -> crate::error::Result<Vec<String>> {
        let apps: Vec<&str> = apps.iter().map(|a| a.trim()).filter(|a| !a.is_empty()).collect();
        if apps.is_empty() {
            return Ok(Vec::new());
        }
        let mut g = self.inner.lock().await;
        let mut out: Vec<String> = Vec::new();
        for a in apps {
            let b = self.resolve_app(&mut g, a).await?;
            if !out.iter().any(|x| x.eq_ignore_ascii_case(&b)) {
                out.push(b);
            }
        }
        Ok(out)
    }

    /// [`Self::handle`] once the tasks let the request through
    async fn handle_admitted(
        self: &Arc<Self>,
        req: Request,
        mut queued_at: Instant,
        mut ctx: CallCtx,
        admission: &crate::tasks::Admission,
        unknown_approved: bool,
    ) -> Response {
        let text = |r: crate::error::Result<String>| {
            r.map(|t| Response::text_with(t, crate::protocol::Outcome::default()))
                .unwrap_or_else(crate::error::Error::response)
        };
        #[cfg(not(feature = "ios-signing"))]
        if let Request::Resign { force } = &req {
            return self
                .resign_now(*force, ctx.expect_udid.as_deref())
                .await
                .map(Response::text)
                .unwrap_or_else(crate::error::Error::response);
        }
        // Platform-specific lanes also take the common admission path before they are refused.
        if !matches!(lane(&req), Lane::Device | Lane::Select | Lane::Doctor | Lane::Task)
            && (self.controlled_udid().is_some_and(|id| id.contains(':'))
                || matches!(&req, Request::SetupStep { udid, .. } if udid.contains(':')))
        {
            let g = match self.lock_admitted(&self.inner, &req, admission, &mut queued_at, &mut ctx.gone, true).await {
                Ok(g) => g,
                Err(r) => return r.with_failure(Delivery::NotSent, FailureStage::Preflight),
            };
            let target = match &req {
                Request::SetupStep { udid, .. } => Some(udid.as_str()),
                _ => None,
            };
            let platform = g.request_platform(target);
            if let Some(capability) = capability_of(&req).filter(|c| !platform.supports(*c)) {
                if let Err(r) = admit(&req, queued_at, &ctx, g.current_id()) {
                    return r.with_failure(Delivery::NotSent, FailureStage::Preflight);
                }
                if let Err(e) = self.gate.check_open() {
                    return Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight);
                }
                return crate::platform::unsupported_on(platform, capability).response();
            }
        }
        match lane(&req) {
            Lane::Snapshot => unreachable!("handled above"),
            Lane::Task => {
                return Response::error(ictl_l10n::tr!(
                    "task_open、task_events、wda_forward 是流式请求，要用 open_task / task_events / wda-bridge 打开",
                    "task_open, task_events and wda_forward are streaming requests: open them with open_task / task_events / wda-bridge"
                ));
            }
            Lane::Setup => {
                let Request::SetupStep { udid, step } = &req else { unreachable!("lane") };
                if ctx.task.is_some() {
                    return Response::error(ictl_l10n::tr!("AI 任务不能做设置步骤", "An AI task can't do setup steps"))
                        .with_failure(Delivery::NotSent, FailureStage::Preflight);
                }
                return text(self.setup_step(udid, *step).await);
            }
            Lane::Select if matches!(req, Request::PinCurrent { .. }) => {
                let Request::PinCurrent { udid, expect_token } = &req else { unreachable!("lane") };
                if ctx.task.is_some() {
                    return Response::error(ictl_l10n::tr!("AI 任务不能固定设备", "An AI task can't pin the device"))
                        .with_failure(Delivery::NotSent, FailureStage::Preflight);
                }
                return text(self.pin_current(udid, expect_token).await);
            }
            Lane::Select => {
                let Request::SelectDevice { device } = &req else { unreachable!("lane") };
                let controlled = self.inner.lock().await.current_id().map(str::to_owned);
                if let Err(r) = admit(&req, queued_at, &ctx, controlled.as_deref()) {
                    return r.with_failure(Delivery::NotSent, FailureStage::Preflight);
                }
                return text(self.select(device, &mut ctx.gone).await);
            }
            // 重签自己分段持锁：签名、安装要几十秒，期间不挡住别的请求
            Lane::Resign => {
                let Request::Resign { force } = req else { unreachable!("lane") };
                return self
                    .resign_now(force, ctx.expect_udid.as_deref())
                    .await
                    .map(Response::text)
                    .unwrap_or_else(crate::error::Error::response);
            }
            // Web Inspector talks to the page, not to WDA: its own lock, the device lock only to look up the device
            Lane::Web => {
                // a scoped task: the app that shows the page must be in its scope, whatever is in front
                let scoped = match admission {
                    crate::tasks::Admission::Actor(t) if t.scoped() => Some(t.clone()),
                    _ => None,
                };
                // the page's app the user allowed (asked without the lock held), for the next round
                let mut approved: Option<String> = None;
                loop {
                    let mut slot = match self
                        .lock_admitted(&self.web, &req, admission, &mut queued_at, &mut ctx.gone, false)
                        .await
                    {
                        Ok(s) => s,
                        Err(r) => return r.with_failure(Delivery::NotSent, FailureStage::Preflight),
                    };
                    let (device, _pass) = {
                        let g = self.inner.lock().await;
                        if let Err(r) = admit(&req, queued_at, &ctx, g.current_id()) {
                            return r;
                        }
                        if let Err(e) = g.require_request(&req) {
                            return e.response();
                        }
                        let Some(device) = g.ios.device.clone() else {
                            return Response::error(ictl_l10n::tr!("手机未连接", "Phone not connected"));
                        };
                        match self.gate.admit(None) {
                            Ok(p) => (device, p),
                            Err(e) => {
                                return Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight);
                            }
                        }
                    };
                    let (target, expression, timeout_ms) = match &req {
                        Request::WebTargets => return text(self.web_targets(&mut slot, &device).await),
                        Request::WebEval { target, expression, timeout_ms } => (target, expression, *timeout_ms),
                        _ => unreachable!("lane"),
                    };
                    let scope = scoped.as_deref().map(|task| crate::web::Scope { task, approved: approved.as_deref() });
                    let timeout = Duration::from_millis(timeout_ms);
                    match self.web_eval(&mut slot, &device, target, expression, timeout, scope).await {
                        Ok(v) => return text(Ok(v)),
                        Err(crate::web::EvalError::Failed(e)) => return text(Err(e)),
                        Err(crate::web::EvalError::Refused(r)) => {
                            return r.with_failure(Delivery::NotSent, FailureStage::Preflight);
                        }
                        // the user is asked without the Web Inspector held; then everything is looked up again: the
                        // task may have been paused or taken over, the page may have gone or changed
                        Err(crate::web::EvalError::Ask(app)) => {
                            drop(slot);
                            let t = scoped.as_ref().expect("asked only for a scoped task");
                            let target = crate::tasks::Target::Foreground(app.clone());
                            if let Err(r) = t.check_scope(&target, ctx.task_step, &mut ctx.gone).await {
                                return r.with_failure(Delivery::NotSent, FailureStage::Preflight);
                            }
                            approved = Some(app);
                            queued_at = Instant::now();
                        }
                    }
                }
            }
            // an install can take minutes and doesn't hold the device lock; installs queue among themselves
            Lane::Install => {
                if ctx.gone.as_mut().is_some_and(|g| g.try_recv().is_ok()) {
                    return cancelled();
                }
                loop {
                    match self.tasks.still(admission, &req) {
                        crate::tasks::Still::Admitted => break,
                        crate::tasks::Still::Refused(r) => return r,
                        crate::tasks::Still::Wait(t) => {
                            if let Err(r) = t.wait_running(&mut ctx.gone).await {
                                return r;
                            }
                            queued_at = Instant::now();
                        }
                    }
                }
                let (device, pass) = {
                    let g = self.inner.lock().await;
                    if let Err(r) = admit(&req, queued_at, &ctx, g.current_id()) {
                        return r;
                    }
                    if let Err(e) = g.require_request(&req) {
                        return e.response();
                    }
                    let Some(device) = g.ios.device.clone() else {
                        return Response::error(ictl_l10n::tr!("手机未连接", "Phone not connected"));
                    };
                    // long: a switch is refused while it runs, rather than waiting minutes for it
                    match self.gate.admit(Some(crate::admission::Long::Install)) {
                        Ok(p) => (device, p),
                        Err(e) => return Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight),
                    }
                };
                let Request::InstallApp { path } = req else { unreachable!("lane") };
                // install_app clears the app lists itself once installed
                return text(self.install_app(&device, &pass, &path).await);
            }
            // the checks of this machine first, without the device lock; then the phone's, with it
            Lane::Doctor => {
                if self.controlled_udid().is_some_and(|id| id.contains(':')) {
                    let g = match self
                        .lock_admitted(&self.inner, &req, admission, &mut queued_at, &mut ctx.gone, true)
                        .await
                    {
                        Ok(g) => g,
                        Err(r) => return r.with_failure(Delivery::NotSent, FailureStage::Preflight),
                    };
                    if g.non_ios_selected().is_some() {
                        if let Err(r) = admit(&req, queued_at, &ctx, g.current_id()) {
                            return r.with_failure(Delivery::NotSent, FailureStage::Preflight);
                        }
                        if let Err(e) = self.gate.check_open() {
                            return Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight);
                        }
                        let mut text = self.list_devices_text(&g);
                        if !g.adb_available {
                            text.push_str(&format!("\n{}", crate::platform::adb_hint()));
                        }
                        return Response::text(text);
                    }
                }
                let host = self.doctor_host().await;
                let mut g =
                    match self.lock_admitted(&self.inner, &req, admission, &mut queued_at, &mut ctx.gone, true).await {
                        Ok(g) => g,
                        Err(r) => return r.with_failure(Delivery::NotSent, FailureStage::Preflight),
                    };
                let g = &mut *g;
                if let Err(r) = admit(&req, queued_at, &ctx, g.current_id()) {
                    return r.with_failure(Delivery::NotSent, FailureStage::Preflight);
                }
                if let Err(e) = self.gate.check_open() {
                    return Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight);
                }
                return Response::text(self.doctor(g, host).await);
            }
            // lockdown services of their own (crash reports, uninstalling): taking seconds, they don't hold the
            // device lock, which taps and reads wait for; like installs
            Lane::Apart => {
                if ctx.gone.as_mut().is_some_and(|g| g.try_recv().is_ok()) {
                    return cancelled();
                }
                loop {
                    match self.tasks.still(admission, &req) {
                        crate::tasks::Still::Admitted => break,
                        crate::tasks::Still::Refused(r) => return r,
                        crate::tasks::Still::Wait(t) => {
                            if let Err(r) = t.wait_running(&mut ctx.gone).await {
                                return r;
                            }
                            queued_at = Instant::now();
                        }
                    }
                }
                let mut g = self.inner.lock().await;
                if let Err(r) = admit(&req, queued_at, &ctx, g.current_id()) {
                    return r.with_failure(Delivery::NotSent, FailureStage::Preflight);
                }
                if let Err(e) = g.require_request(&req) {
                    return e.response();
                }
                let Some(device) = g.ios.device.clone() else {
                    return Response::error(ictl_l10n::tr!("手机未连接", "Phone not connected"));
                };
                let pass = match self.gate.admit(None) {
                    Ok(p) => p,
                    Err(e) => return Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight),
                };
                return match req {
                    Request::CrashReports { filter, name } => {
                        drop(g);
                        text(self.crash_reports(&device, &filter, &name).await)
                    }
                    Request::UninstallApp { app } => {
                        // which app: from the lists, with the lock (they are cached there)
                        let bid = match self.uninstall_target_of(&mut g, &app).await {
                            Ok(b) => b,
                            Err(e) => return text(Err(e)),
                        };
                        drop(g);
                        let r = device.uninstall(&bid).await;
                        // an action on the phone: what was read of the screen and the apps is out of date
                        let mut g = self.inner.lock().await;
                        if pass.current() {
                            g.ios.dev.apps.clear();
                            g.elements_cache = None;
                        }
                        drop(g);
                        *self.last_action.lock().unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
                        text(r.map(|()| ictl_l10n::trf!("已卸载 {bid}", "Uninstalled {bid}")).map_err(Into::into))
                    }
                    _ => unreachable!("lane"),
                };
            }
            Lane::Device => {}
        }

        // a check the page repeats anyway: only while nothing else wants the phone ([`ictl_protocol::BACKGROUND`])
        let background = ctx.background && matches!(req, Request::Status | Request::AlertCheck);
        // someone is acting on the phone: a slow check now would sit in WDA's queue before their next action (giving
        // up waiting for its answer doesn't stop WDA working on it)
        let acting = || {
            let last = *self.last_action.lock().unwrap_or_else(|p| p.into_inner());
            last.is_some_and(|t| t.elapsed() < quiet_before(&req))
        };
        let mut g = if background {
            if acting() {
                return gave_way();
            }
            match self.inner.try_lock() {
                Ok(g) if self.waiting.load(std::sync::atomic::Ordering::SeqCst) == 0 => g,
                _ => return gave_way(),
            }
        } else {
            // still let through now that it holds the lock: the task may have been paused or taken over meanwhile
            match self.lock_admitted(&self.inner, &req, admission, &mut queued_at, &mut ctx.gone, true).await {
                Ok(g) => g,
                Err(r) => return r.with_failure(Delivery::NotSent, FailureStage::Preflight),
            }
        };
        let g = &mut *g;
        if let Err(r) = admit(&req, queued_at, &ctx, g.current_id()) {
            return r.with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        // A platform can have changed since the early argument check. iOS still rejects Android-only buttons.
        if g.is_ios_selected()
            && let Err(e) = check_request(&req)
        {
            return Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        // a switch let go of the device lock to wait: nothing reaches the old device meanwhile (listing doesn't)
        if !matches!(req, Request::ListDevices)
            && let Err(e) = self.gate.check_open()
        {
            return Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        if let Err(r) = self.scope_recheck(g, &req, admission, unknown_approved).await {
            return r.with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        if g.ios.dev.core.release_unknown && req.is_device_action() {
            return Response::error("Contact release unknown; reconnect and reconcile before sending input")
                .with_failure(Delivery::Unknown, FailureStage::Preflight);
        }
        if self.tasks.fence.snapshot().phase != ictl_execution_core::control::ControlPhase::ActorOwned {
            g.elements_cache = None;
            g.ios.dev.core.text_readback = None;
        }
        let view = ctx.expect_view.as_deref();
        // 改变界面的操作做完后缓存的元素树就作废；只有调用方声明「不改变布局」的按名字点击（max_age_ms > 0）保留
        let keeps_cache = matches!(req, Request::TapElement { max_age_ms, .. } if max_age_ms > 0);
        let invalidates = req.is_device_action() && !keeps_cache;
        // WDA 卡死（经 XCTest 的请求接连没有应答）：先重启它，这个请求按 WDA 正在启动处理。工具调用接连不断时巡检抢不到设备，
        // 等不到它来重启
        if !self.native(g) && g.ios.runner.as_ref().is_some_and(|r| !r.alive()) {
            self.wda_lost(g, "WDA runner exited");
            self.forget_detached_here(g);
            self.drop_session(g).await;
        }
        if g.ios.wda.as_ref().is_some_and(|w| w.stalled()) {
            self.restart_stalled_wda(g).await;
        }
        if self.wda_blocks_input(g, &req) {
            return Response::error(format!(
                "WDA unavailable ({}): input not sent; wait for Ready and observe again",
                g.ios.wda_supervisor.phase().as_str()
            ))
            .with_failure(Delivery::NotSent, FailureStage::Connect);
        }
        let mut may_continue = |req: &Request| {
            ctx.gone.as_mut().is_none_or(|rx| rx.try_recv().is_err())
                && matches!(self.tasks.still(admission, req), crate::tasks::Still::Admitted)
        };
        let acted = req.is_device_action();
        if let Some(wda) = g.ios.wda.as_mut() {
            wda.guard_input_generation(acted);
        }
        let fresh_read = crate::tasks::observes(&req);
        let session_generation = g.ios.wda.as_ref().map(|w| w.session_generation());
        let response = if background {
            // an action that comes meanwhile gets the phone at once: the check is read-only, dropping it is safe
            let action = self.give_way.notified();
            tokio::pin!(action);
            action.as_mut().enable();
            if self.waiting.load(std::sync::atomic::Ordering::SeqCst) > 0 {
                gave_way()
            } else {
                // dropping it halfway may leave the accessibility session's stream mid-message: the session then
                // counts as closed and is opened again (`ictl_ax::Session`); a check doesn't restart the phone's
                // accessibility daemon either, that is for actions to decide
                let check =
                    BACKGROUND.scope(true, Box::pin(self.dispatch(g, req, view, ctx.watched, &mut may_continue)));
                tokio::select! {
                    r = check => r,
                    () = action => gave_way(),
                }
            }
        } else {
            let acted = req.is_device_action();
            if acted {
                // what an earlier swipe read is no starting point after this action (a tap right after a swipe would
                // be found settled on the screen before the tap); a swipe sets it again as it ends
                g.ios.dev.core.stopped = None;
                g.ios.dev.core.text_readback = None;
                g.ios.dev.settled_frame = None;
            }
            // boxed, like the request in `handle`: two of its large state machine on the stack overflowed a test thread
            let r = match g.selected_platform() {
                Platform::Ios if super::ios::selected(&req) => {
                    Box::pin(self.dispatch_ios_core(
                        g,
                        &req,
                        admission,
                        super::ios::DispatchOptions { unknown_approved, view, watched: ctx.watched },
                        &mut may_continue,
                    ))
                    .await
                }
                Platform::Ios | Platform::Android | Platform::Harmony => {
                    Box::pin(self.dispatch(g, req, view, ctx.watched, &mut may_continue)).await
                }
            };
            if acted {
                *self.last_action.lock().unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
            }
            r
        };
        if let Some(wda) = g.ios.wda.as_mut() {
            wda.guard_input_generation(false);
        }
        let session_changed = session_generation
            .filter(|generation| *generation != 0)
            .zip(g.ios.wda.as_ref().map(|w| w.session_generation()))
            .is_some_and(|(before, after)| before != after);
        if session_changed {
            if acted
                || !fresh_read
                || self.tasks.fence.snapshot().phase != ictl_execution_core::control::ControlPhase::NeedsReconciliation
            {
                self.wda_lost(g, "WDA session changed; observe after recovery");
            }
            g.ios.dev.core.invalidate();
        }
        if invalidates || session_changed {
            g.elements_cache = None;
        }
        self.publish(g);
        response
    }

    pub(super) fn wda_blocks_input(&self, g: &Inner, req: &Request) -> bool {
        let cleanup = matches!(req, Request::Touch { phase: crate::protocol::TouchPhase::Up, .. });
        let hid_fallback = hid_supported(g.info.as_ref())
            && matches!(
                req,
                Request::Tap { .. }
                    | Request::TapSequence { .. }
                    | Request::LongPress { .. }
                    | Request::Swipe { .. }
                    | Request::PressButton { .. }
                    | Request::Touch { .. }
                    | Request::TypeText { .. }
            );
        g.is_ios_selected()
            && !self.native(g)
            && req.is_device_action()
            && !cleanup
            && !hid_fallback
            && !matches!(
                g.ios.wda_supervisor.phase(),
                ictl_execution_core::wda_supervisor::Phase::Ready | ictl_execution_core::wda_supervisor::Phase::Missing
            )
    }

    async fn dispatch(
        &self,
        g: &mut Inner,
        req: Request,
        view: Option<&str>,
        watched: bool,
        may_continue: &mut dyn FnMut(&Request) -> bool,
    ) -> Response {
        match g.selected_platform() {
            Platform::Ios => {}
            Platform::Android | Platform::Harmony if matches!(req, Request::ListDevices) => {}
            Platform::Android | Platform::Harmony => {
                if let Err(e) = g.require_request(&req) {
                    return e.response();
                }
                let id = &g.non_ios_selected().expect("peer platform selected").id;
                let Some(device) = g.peers.get(id) else {
                    return Response::error(ictl_l10n::tr!("手机未连接", "Phone not connected"))
                        .with_failure(Delivery::NotSent, FailureStage::Preflight);
                };
                if device.identity.state != "device" {
                    return Response::error(device.identity.hint())
                        .with_failure(Delivery::NotSent, FailureStage::Preflight);
                }
                let Some(actor) = device.actor.clone() else {
                    return Response::error(device.identity.hint())
                        .with_failure(Delivery::NotSent, FailureStage::Preflight);
                };
                let pass = match self.gate.admit(None) {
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
                                return Response::error(ictl_l10n::tr!("请求已中断，请重新查看屏幕后继续", "Request interrupted; inspect the screen before continuing"))
                                    .with_failure(Delivery::Unknown, FailureStage::Reply);
                            }
                        }
                        response = &mut request => return response,
                    }
                }
            }
        }
        // what the text reports, for clients that act on it (Response::Text.outcome)
        let mut outcome = crate::protocol::Outcome::default();
        // the same facts as data, for programs (Response::Text.data)
        let mut data = None;
        g.ios.dev.unlocked = None;
        let r = match req {
            Request::Observe { limit, snapshot_timeout_ms } => {
                return self
                    .observe(g, limit, snapshot_timeout_ms)
                    .await
                    .map(Response::text)
                    .unwrap_or_else(crate::error::Error::response);
            }
            Request::Status => {
                let (mut text, status) = self.status(g).await;
                if !g.adb_available {
                    text.push_str(&format!("\n{}", crate::platform::adb_hint()));
                }
                data = Some(crate::protocol::Data::Status(status));
                Ok(text)
            }
            // streams on its own connection (`lib::serve_conn` hands it to `screen::stream`); never queued here
            Request::ScreenStream => {
                Err("screen_stream is a streaming request: open it with open_screen_stream".into())
            }
            Request::MjpegStream => Err("mjpeg_stream is a streaming request: open it with open_mjpeg_stream".into()),
            Request::Screenshot { region } => {
                let r = self.screenshot(g, region).await.unwrap_or_else(crate::error::Error::response);
                return with_unlock_note(r, g.ios.dev.unlocked.take());
            }
            Request::ListElements { filter, limit, max_age_ms, keep_locked } => self
                .list_elements(g, &filter, limit, Duration::from_millis(max_age_ms), keep_locked)
                .await
                .map(|(text, elements)| {
                    data = Some(elements);
                    text
                }),

            Request::Tap { .. }
            | Request::TapSequence { .. }
            | Request::LongPress { .. }
            | Request::Swipe { .. }
            | Request::TapElement { .. }
            | Request::ScrollCollect(_)
            | Request::TypeText { .. }
            | Request::ReplaceText { .. }
            | Request::WaitFor { .. }
            | Request::WaitForDisappearance { .. }
            | Request::Settle { .. } => unreachable!("iOS execution core owns this request"),

            Request::PressButton { button } => self.press_button(g, &button, watched).await.map(|(t, alert)| {
                outcome.alert_reported = alert;
                t
            }),
            Request::Touch { phase, x, y } => {
                return self
                    .touch(g, phase, x, y, view)
                    .await
                    .map(|()| Response::text_with("", outcome))
                    .unwrap_or_else(|e| e);
            }
            Request::ListApps { include_system } => self.list_apps(g, include_system).await.map(|a| {
                let apps = a
                    .iter()
                    .map(|a| crate::protocol::AppData { name: a.name.clone(), bundle_id: a.bundle_id.clone() })
                    .collect();
                data = Some(crate::protocol::Data::Apps { apps });
                a.iter().map(|a| format!("{}\t{}", a.name, a.bundle_id)).collect::<Vec<_>>().join("\n")
            }),
            Request::LaunchApp { app } => self.launch_app(g, &app).await.map(|(t, alert)| {
                outcome.alert_reported = alert;
                t
            }),
            Request::TerminateApp { app } => self.terminate_app(g, &app).await,
            Request::OpenUrl { url } => self.open_url(g, &url).await.map(|(t, alert)| {
                outcome.alert_reported = alert;
                t
            }),
            Request::AlertCheck => self.alert_check(g).await.map(|(text, alert)| {
                data = Some(crate::protocol::Data::Alert { text: alert });
                text
            }),

            // answered before the device lock is waited for (`Daemon::unlock_reset_now`)
            Request::UnlockReset | Request::UnlockResetDevice { .. } => unreachable!("unlock_reset_now"),
            Request::ListDevices => Ok(self.list_devices_text(g)),
            // its own lane: a switch lets go of the device lock while it waits ([`crate::switch`])
            Request::AppLogs { process, grep, since_secs, limit, errors_only } => {
                self.app_logs(g, &process, &grep, Duration::from_secs(since_secs), limit, errors_only).await
            }
            Request::Daemon
            | Request::Resign { .. }
            | Request::InstallApp { .. }
            | Request::Doctor
            | Request::CrashReports { .. }
            | Request::UninstallApp { .. }
            | Request::WebTargets
            | Request::WebEval { .. }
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
            | Request::TaskFinish { .. }
            | Request::SelectDevice { .. }
            | Request::SetupStep { .. }
            | Request::WdaForward { .. }
            | Request::PinCurrent { .. } => unreachable!("other lanes"),
        };
        let r = r.map(|t| Response::text_data(t, outcome, data)).unwrap_or_else(crate::error::Error::response);
        with_unlock_note(r, g.ios.dev.unlocked.take())
    }
}

/// Which path a request takes through [`Daemon::handle`]. Every variant is listed (no `_`), so a new request type
/// doesn't compile until it is given a lane; a lane decides the lock, and every lane but the snapshot and re-signing
/// goes through [`admit`] (cancelled callers, stale actions, the expected device)
pub(super) enum Lane {
    /// `status`'s snapshot: no lock
    Snapshot,
    /// re-signing takes the device lock in short steps
    Resign,
    /// the Web Inspector connection's own lock
    Web,
    /// no device lock; installs queue among themselves
    Install,
    /// `doctor`: this machine's checks without the device lock, the phone's with it
    Doctor,
    /// lockdown services of their own (crash reports, uninstalling), without the device lock
    Apart,
    /// the device lock
    Device,
    /// tasks: the streams are served by the connection (`lib::serve_conn`), the rest before any lane
    Task,
    /// changing the device: the selection latch, the device lock in steps ([`crate::switch`])
    Select,
    /// `setup`'s device steps for the device held: the selection latch, then the device lock ([`crate::setup`])
    Setup,
}

pub(super) fn lane(req: &Request) -> Lane {
    match req {
        Request::Daemon => Lane::Snapshot,
        Request::Resign { .. } => Lane::Resign,
        Request::WebTargets | Request::WebEval { .. } => Lane::Web,
        Request::InstallApp { .. } => Lane::Install,
        Request::Doctor => Lane::Doctor,
        Request::CrashReports { .. } | Request::UninstallApp { .. } => Lane::Apart,
        Request::TaskOpen { .. }
        | Request::TaskEvents { .. }
        | Request::TaskList
        | Request::TaskControl { .. }
        | Request::TaskAgent
        | Request::TaskCheck
        | Request::TaskStep { .. }
        | Request::TaskStepDone { .. }
        | Request::TaskConfirm { .. }
        | Request::TaskNote { .. }
        | Request::TaskFinish { .. } => Lane::Task,
        Request::Status
        | Request::ScreenStream
        | Request::MjpegStream
        | Request::Observe { .. }
        | Request::Screenshot { .. }
        | Request::ListElements { .. }
        | Request::Tap { .. }
        | Request::TapSequence { .. }
        | Request::ScrollCollect(_)
        | Request::TapElement { .. }
        | Request::LongPress { .. }
        | Request::Swipe { .. }
        | Request::TypeText { .. }
        | Request::ReplaceText { .. }
        | Request::PressButton { .. }
        | Request::Touch { .. }
        | Request::ListApps { .. }
        | Request::LaunchApp { .. }
        | Request::TerminateApp { .. }
        | Request::OpenUrl { .. }
        | Request::Settle { .. }
        | Request::AlertCheck
        | Request::WaitFor { .. }
        | Request::WaitForDisappearance { .. }
        | Request::UnlockReset
        | Request::UnlockResetDevice { .. }
        | Request::ListDevices
        | Request::AppLogs { .. } => Lane::Device,
        Request::SelectDevice { .. } => Lane::Select,
        Request::SetupStep { .. } => Lane::Setup,
        Request::PinCurrent { .. } => Lane::Select,
        // a stream, served by the connection (`lib::serve_conn`)
        Request::WdaForward { .. } => Lane::Task,
    }
}

/// Says in a request's answer that the phone was unlocked for it first, and how long that took: on the first line,
/// like the other notes about what was done. An action that had to unlock took seconds longer than usual (14-15 s
/// on an iPad through WDA, 8-9 s natively on an iPhone), and nothing in the answer said why
pub(super) fn with_unlock_note(r: Response, unlocked: Option<Duration>) -> Response {
    let Some(took) = unlocked else { return r };
    let note = ictl_l10n::trf!(
        "(手机锁着,先自动解锁了,用时 {:.1} 秒)",
        " (the phone was locked and was unlocked first, which took {:.1} s)",
        took.as_secs_f64()
    );
    let add = |s: String| match s.split_once('\n') {
        Some((first, rest)) => format!("{first}{note}\n{rest}"),
        None => s + &note,
    };
    match r {
        Response::Text { text, outcome, data } => Response::Text { text: add(text), outcome, data },
        Response::Image { jpeg_base64, caption, geometry } => {
            Response::Image { jpeg_base64, caption: add(caption), geometry }
        }
        Response::Error { message, retry_as_gesture, failure, error } => {
            Response::Error { message: add(message), retry_as_gesture, failure, error }
        }
    }
}

fn cancelled() -> Response {
    Response::error(ictl_l10n::tr!(
        "调用方已取消,请求没有执行",
        "The caller cancelled; the request was not carried out"
    ))
}

/// Takes `lock`, unless the caller goes away first (see [`CallCtx::gone`])
async fn acquire<'a, T>(
    lock: &'a Mutex<T>,
    gone: &mut Option<tokio::sync::oneshot::Receiver<()>>,
) -> Result<tokio::sync::MutexGuard<'a, T>, Response> {
    match gone {
        Some(gone) => tokio::select! {
            biased;
            g = lock.lock() => Ok(g),
            Ok(()) = &mut *gone => Err(cancelled()),
        },
        None => Ok(lock.lock().await),
    }
}

/// How long after an action a background check waits. The alert check takes WDA about 0.8 s on the home screen
/// (it snapshots SpringBoard; not waiting for idle doesn't help) and WDA does one thing at a time, so a tap or a Home
/// press right after it waited that long; the status check is about 0.2 s
fn quiet_before(req: &Request) -> Duration {
    match req {
        Request::AlertCheck => Duration::from_secs(4),
        _ => Duration::from_secs(1),
    }
}

/// A background check that didn't run, or stopped: an action wanted the phone ([`ictl_protocol::Data::Busy`])
fn gave_way() -> Response {
    Response::text_data(
        ictl_l10n::tr!(
            "手机正在执行操作，这次没查，稍后再查",
            "The phone is busy with an action; not checked this time"
        ),
        crate::protocol::Outcome::default(),
        Some(crate::protocol::Data::Busy),
    )
}

/// What [`Daemon::scope_gate`] found: whether the user was asked, and whether what they allowed was an action on a
/// screen whose app is unknown (it doesn't join the scope, so [`Daemon::scope_recheck`] needs to know)
#[derive(Debug, Default, Clone, Copy)]
struct Gated {
    asked: bool,
    unknown_approved: bool,
}

tokio::task_local! {
    /// A background check is being dispatched ([`ictl_protocol::BACKGROUND`]): it may be dropped halfway for an action
    /// and has no business with side effects such as restarting the phone's accessibility daemon
    static BACKGROUND: bool;
}

/// Whether the request being dispatched is a background check ([`BACKGROUND`])
pub(crate) fn in_background() -> bool {
    BACKGROUND.try_with(|b| *b).unwrap_or(false)
}

/// An action waiting for the device lock, counted in [`Daemon::waiting`] until it has it
pub(super) struct Waiting<'a>(&'a Daemon);

impl<'a> Waiting<'a> {
    pub(super) fn new(d: &'a Daemon) -> Self {
        d.waiting.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        d.give_way.notify_waiters();
        Self(d)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Checks done once a request got its lock: the caller's expected device ([`CallCtx::expect_udid`]) and, for actions,
/// how long it queued ([`STALE`])
pub(super) fn admit(
    req: &Request,
    queued_at: Instant,
    ctx: &CallCtx,
    controlled: Option<&str>,
) -> Result<(), Response> {
    if let Some(want) = &ctx.expect_udid
        && controlled != Some(want.as_str())
    {
        return Err(Response::error(ictl_l10n::trf!(
            "正在控制的设备变了(原来是 {want},现在{}),没有执行;先用 phone_list_devices 确认",
            "The controlled device changed (it was {want}, now {}); not carried out. Check with phone_list_devices first",
            controlled.map_or(ictl_l10n::tr!("没有设备", "there is no device").into(), |u| ictl_l10n::trf!(
                "是 {u}",
                "it is {u}"
            ))
        )));
    }
    if req.requires_control() && ctx.action_deadline.is_some_and(|d| d.expired().unwrap_or(true)) {
        tracing::warn!(event = "action_admission_rejected", diagnostic_id = ?ctx.diagnostic_id, stage = "daemon_lock");
        return Err(Response::error("Action expired before dispatch; request was not sent")
            .with_failure(Delivery::NotSent, FailureStage::Preflight));
    }
    if req.is_device_action() && queued_at.elapsed() > STALE {
        return Err(Response::error(ictl_l10n::trf!(
            "守护进程正忙,这个操作排队超过 {} 秒,已放弃执行(以免落到已经变化的屏幕上);先截图看看再重试",
            "The daemon is busy and this action waited in the queue for more than {} seconds, so it was dropped (it could have landed on a changed screen); take a screenshot and try again",
            STALE.as_secs()
        )));
    }
    Ok(())
}

/// iOS preflight: common argument checks plus the buttons an iPhone has. Foreign executors check their own keys.
/// Checked before the device lock is taken and the element cache dropped: a request that can't run doesn't cost
/// the next one its cached tree
pub(super) fn check_request(req: &Request) -> Result<(), String> {
    req.validate(crate::protocol::ArgPolicy::Compatible)?;
    if let Request::PressButton { button } = req {
        ictl_device::hid::Button::check(button)?;
    }
    Ok(())
}

fn acts_control(req: &Request) -> bool {
    req.is_device_action()
        || matches!(req, Request::Resign { .. } | Request::UnlockReset | Request::UnlockResetDevice { .. })
}
