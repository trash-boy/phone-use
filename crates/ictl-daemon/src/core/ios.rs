//! M4 routes device wait/settle/search/text. Daemon admission, discovery, lease, unlock and caches stay here.
use super::{Daemon, Inner, Route, dispatch::with_unlock_note};
use ictl_execution_core::{
    context::{ExecutionContext, ExecutionError, LocalFuture},
    gesture::{self, CleanupPermit, ContactBackend, ContactRelease},
    model::Knowledge,
};
use ictl_ios::{
    Abort, Bitmap, ImageCodec, InputContext, NativeCodec,
    execution::{self, CoreState, Host, Page},
};
use ictl_protocol::{Delivery, FailureStage, Outcome, Request, Response};
use std::time::Duration;
use std::time::Instant;

fn error(e: impl std::fmt::Display) -> ExecutionError {
    ExecutionError::Backend(e.to_string())
}
fn message(r: Response) -> ExecutionError {
    match r {
        Response::Error { message, .. } => error(message),
        _ => error("Host authorization refused"),
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Scope<'a> {
    d: &'a Daemon,
    admission: &'a crate::tasks::Admission,
    request: &'a Request,
    unknown_approved: bool,
    connection_generation: u64,
}
impl Scope<'_> {
    async fn recheck(&self, g: &mut Inner) -> Result<(), ExecutionError> {
        if g.dev.ios_connection_generation != self.connection_generation {
            return Err(ExecutionError::ContextChanged);
        }
        let id = g.current_id().ok_or_else(|| error("Phone not connected"))?;
        if !g.lease.as_ref().is_some_and(|lease| lease.is_for(id)) {
            return Err(error("Device lease not held by this daemon"));
        }
        self.d.gate.check_open().map_err(error)?;
        if !matches!(self.d.tasks.still(self.admission, self.request), crate::tasks::Still::Admitted) {
            return Err(ExecutionError::Cancelled);
        }
        self.d.scope_recheck(g, self.request, self.admission, self.unknown_approved).await.map_err(message)?;
        if g.dev.ios_connection_generation != self.connection_generation {
            return Err(ExecutionError::ContextChanged);
        }
        Ok(())
    }
}

pub(super) fn selected(enabled: bool, req: &Request) -> bool {
    enabled
        && matches!(
            req,
            Request::TypeText { .. }
                | Request::ReplaceText { .. }
                | Request::WaitFor { .. }
                | Request::WaitForDisappearance { .. }
                | Request::Settle { .. }
                | Request::ScrollCollect(_)
                | Request::TapElement { .. }
        )
}

struct Services<'a> {
    scope: Scope<'a>,
    g: &'a mut Inner,
    core: CoreState,
    input: InputContext,
    unlocked: bool,
    polling: bool,
    unlock_failure: Option<Response>,
}
impl Daemon {
    pub(super) async fn dispatch_ios_core(
        &self,
        g: &mut Inner,
        req: &Request,
        admission: &crate::tasks::Admission,
        unknown_approved: bool,
        may_continue: &mut dyn FnMut(&Request) -> bool,
    ) -> Response {
        if let Err(e) = super::dispatch::check_request(req) {
            return Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        let abort = Abort::new();
        let input = g.dev.ios_input.clone();
        input.reset(abort.clone());
        g.dev.unlocked = None;
        let scope = Scope {
            d: self,
            admission,
            request: req,
            unknown_approved,
            connection_generation: g.dev.ios_connection_generation,
        };
        let mut core = std::mem::take(&mut g.dev.ios_core);
        core.enabled = true;
        let mut host = Services { scope, g, core, input, unlocked: false, polling: false, unlock_failure: None };
        host.core.settle = None;
        let result = {
            let run = host.run(req);
            tokio::pin!(run);
            let mut ticks = tokio::time::interval(Duration::from_millis(20));
            loop {
                tokio::select! {
                    biased;
                    _ = ticks.tick() => { if !may_continue(req) { abort.cancel(); } }
                    result = &mut run => break result,
                }
            }
        };
        if host.polling
            && !host.core.release_unknown
            && let Some(w) = host.scope.d.wda(host.g)
            && w.prepared_session_generation().is_some()
        {
            // Restore settings only in the confirmed existing session. Never recreate one after Unknown.
            let _ = tokio::time::timeout(Duration::from_millis(500), w.end_polling()).await;
        }
        if host.g.dev.ios_connection_generation != host.scope.connection_generation {
            host.core.invalidate();
        }
        // The host's unlock may have sent input outside the shared operation's primary tracker.
        // Preserve its classified failure instead of replacing it with a generic readback failure.
        let response = host.unlock_failure.take().unwrap_or(result);
        let response = host.input.finish(response);
        let response = if host.core.release_unknown {
            ictl_execution_core::control::release_unknown_response(response)
        } else {
            response
        };
        host.g.dev.ios_core = host.core;
        with_unlock_note(response, host.g.dev.unlocked.take())
    }

    /// Final target input retains the legacy hit protection, but prepares first, rechecks scope, then sends once.
    pub(crate) async fn ios_core_tap(
        &self,
        g: &mut Inner,
        point: (f64, f64),
        scope: Scope<'_>,
    ) -> crate::error::Result<()> {
        let input = g.dev.ios_input.clone();
        let map = |e| crate::error::Error::action(input.delivery(), FailureStage::Preflight, e);
        if matches!(self.route(g), Route::Wda(_)) {
            let clock = ictl_execution_core::context::RuntimeClock::default();
            let cx = ExecutionContext::new(&clock, input.core_cancel(), Duration::from_millis(2500));
            cx.run(async {
                self.wda(g)
                    .ok_or_else(|| error("WDA unavailable"))?
                    .set_idle_settings(ictl_wda::IdleSettings::NO_COOL_OFF)
                    .await
                    .map_err(error)
            })
            .await
            .map_err(map)?;
            cx.run(scope.recheck(g)).await.map_err(map)?;
            let w = g.wda.as_mut().ok_or_else(|| map(error("WDA unavailable")))?;
            execution::wda_gesture(
                w,
                &input,
                &mut g.dev.ios_core,
                &ictl_wda::client::tap_steps(point.0, point.1, 50),
                &cx,
            )
            .await
            .map_err(map)
        } else {
            let rotation = self.native_rotation(g).await.ok_or_else(|| map(error("Orientation unknown")))?;
            self.hid(g).await?;
            scope.recheck(g).await.map_err(map)?;
            input.before_send().map_err(|e| map(error(e)))?;
            let h = g.tunnel.as_mut().and_then(|t| t.open_hid()).ok_or_else(|| map(error("HID session closed")))?;
            h.rotation = rotation;
            let down = tokio::time::timeout(Duration::from_millis(200), h.touch(true, point.0, point.1)).await;
            // Up is independent of cancellation, even if Down's acknowledgement was lost.
            if matches!(down, Ok(Ok(()))) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let up = tokio::time::timeout(Duration::from_millis(500), h.touch(false, point.0, point.1)).await;
            g.hid_used = Some(Instant::now());
            if !matches!(up, Ok(Ok(()))) {
                g.dev.ios_core.release_unknown = true;
                input.unknown();
            }
            if matches!(down, Ok(Ok(()))) && matches!(up, Ok(Ok(()))) {
                input.sent();
                Ok(())
            } else {
                input.unknown();
                Err(map(error("Target tap delivery unknown; inspect the screen")))
            }
        }
    }
}
impl Services<'_> {
    async fn run(&mut self, req: &Request) -> Response {
        if self.core.release_unknown && req.is_device_action() {
            return Response::error("Contact release unknown; reconnect and reconcile before sending input")
                .with_failure(Delivery::Unknown, FailureStage::Preflight);
        }
        if let Request::TypeText { text, submit } | Request::ReplaceText { text, submit } = req {
            self.core.text_readback = None;
            if let Err(e) = self.scope.recheck(self.g).await {
                return Response::error(e.to_string()).with_failure(Delivery::NotSent, FailureStage::Preflight);
            }
            // Unlock and flush the previous clipboard transaction before starting the eight-second text budget.
            if let Err(e) = self.scope.d.ensure_unlocked(self.g).await {
                return e.response();
            }
            self.unlocked = true;
            self.scope.d.restore_pasteboard(self.g, false).await;
            let replace = matches!(req, Request::ReplaceText { .. });
            return match self.scope.d.route(self.g) {
                Route::Wda(_) if replace => ictl_ios::wda_text::replace(self, text, *submit).await,
                Route::Native if replace => ictl_ios::text_execution::native_replace(self, text, *submit).await,
                Route::Wda(_) => ictl_ios::wda_text::execute(self, text, *submit).await,
                Route::Native => ictl_ios::text_execution::native(self, text, *submit).await,
                Route::Hid | Route::Unavailable => {
                    Response::error("Text backend unavailable").with_failure(Delivery::NotSent, FailureStage::Preflight)
                }
            };
        }
        let mut outcome = Outcome::default();
        let mut data = None;
        let result = match req {
            Request::WaitFor { text, timeout_ms, selector } => {
                execution::wait(self, text, selector, Duration::from_millis(*timeout_ms), false).await
            }
            Request::WaitForDisappearance { text, timeout_ms, selector } => {
                execution::wait(self, text, selector, Duration::from_millis(*timeout_ms), true).await
            }
            Request::Settle { max_ms, automatic } => {
                if *max_ms > 0
                    && self.core.stopped.is_none()
                    && let Some(tree) = self.scope.d.swiped(self.g).await
                {
                    self.core.stopped = Some((
                        Instant::now(),
                        tree,
                        ictl_protocol::SettleOutcome {
                            status: ictl_protocol::SettleStatus::Stable,
                            scope: Some(ictl_protocol::SettleScope::Tree),
                            reason: None,
                            samples: 2,
                        },
                    ));
                }
                let note = self
                    .core
                    .stopped
                    .as_ref()
                    .map(|(_, tree, _)| ictl_look::observe::alert_note(tree))
                    .unwrap_or_default();
                let result = if *automatic {
                    execution::settle_automatic(self, Duration::from_millis(*max_ms)).await
                } else {
                    execution::settle(self, Duration::from_millis(*max_ms)).await
                };
                result.map(|text| text + &note)
            }
            Request::ScrollCollect(scan) => execution::collect(self, scan).await.map(|(text, rows)| {
                data = Some(rows);
                text
            }),
            Request::TapElement { text, index, max_age_ms, scroll, selector } => {
                let found = if let Some(search) = scroll {
                    execution::find(self, text, selector, *index, *search)
                        .await
                        .map(|r| (r.page.tree, r.scrolls, r.back, r.at_end))
                } else {
                    execution::target_tree(self).await.map(|tree| (tree, 0, 0, false))
                };
                match found {
                    Err(e) => Err(e),
                    Ok((tree, scrolls, back, at_end)) => {
                        let target = crate::tools::TapTarget {
                            text,
                            index: *index,
                            max_age: Duration::from_millis(*max_age_ms),
                            scroll: *scroll,
                            selector,
                        };
                        let input = self.input.clone();
                        // Publish quarantine before the target's independently awaited Up; merge it back afterwards.
                        self.g.dev.ios_core.release_unknown = self.core.release_unknown;
                        let result = self
                            .scope
                            .d
                            .tap_resolved(
                                self.g,
                                target,
                                crate::tools::TapResolution { tree, scrolls, back, at_end },
                                &mut || !input.cancelled(),
                                Some(self.scope),
                            )
                            .await;
                        self.core.release_unknown |= self.g.dev.ios_core.release_unknown;
                        result
                            .map(|(text, missed)| {
                                outcome.tapped_nothing = missed;
                                text
                            })
                            .map_err(|e| {
                                ictl_ios::ExecutionFailure::action(self.input.delivery(), FailureStage::Readback, e)
                            })
                    }
                }
            }
            _ => unreachable!("M4 slice routing"),
        };
        outcome.settle = self.core.settle.take();
        result.map(|text| Response::text_data(text, outcome, data)).unwrap_or_else(ictl_ios::ExecutionFailure::response)
    }
}

impl Host for Services<'_> {
    fn cheap_stability_sources(&self) -> Vec<ictl_execution_core::settle::EvidenceSource> {
        if self.g.wda.as_ref().is_some_and(|w| w.has_cheap_capture()) {
            vec![ictl_execution_core::settle::EvidenceSource::Frame]
        } else {
            vec![]
        }
    }
    fn open_cheap_stream<'a>(
        &'a mut self,
    ) -> LocalFuture<'a, Result<Option<Box<dyn ictl_wda::mjpeg::FrameStream>>, ExecutionError>> {
        Box::pin(async move {
            match self.scope.d.route(self.g) {
                Route::Wda(w) => w.open_mjpeg().await.map_err(|_| ExecutionError::NoCheapEvidence),
                _ => Ok(None),
            }
        })
    }
    fn decode_cheap_frame<'a>(&'a mut self, jpeg: &'a [u8]) -> LocalFuture<'a, Result<Bitmap, ExecutionError>> {
        Box::pin(async move {
            let image = NativeCodec.decode_png(jpeg).await.map_err(error)?;
            self.g.dev.ios_settled_frame = Some((Instant::now(), jpeg.to_vec(), "WDA"));
            Ok(image)
        })
    }
    fn stability_sources(&self) -> Vec<ictl_execution_core::settle::EvidenceSource> {
        let wda = self.g.wda.is_some()
            && self.g.runner.as_ref().is_some_and(|r| r.alive())
            && !self.g.wda_unreachable_until.is_some_and(|until| Instant::now() < until);
        if wda && self.scope.d.cfg.capture_policy == crate::config::CapturePolicy::BoundedRemote {
            self.cheap_stability_sources()
        } else {
            let mut sources = self.cheap_stability_sources();
            sources.push(ictl_execution_core::settle::EvidenceSource::Screenshot);
            sources
        }
    }

    fn input(&self) -> &InputContext {
        &self.input
    }
    fn state(&mut self) -> &mut CoreState {
        &mut self.core
    }
    fn ensure_unlocked<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move {
            if !self.unlocked && !matches!(self.scope.request, Request::Settle { .. }) {
                // Unlock may itself send passcode input and must finish its own cleanup, not be dropped on cancel.
                self.scope.recheck(self.g).await?;
                if let Err(cause) = self.scope.d.ensure_unlocked(self.g).await {
                    let failure = error(cause.to_string());
                    let response = cause.response();
                    if response.delivery(self.scope.request) != Delivery::NotSent {
                        self.input.unknown();
                    }
                    self.unlock_failure = Some(response);
                    return Err(failure);
                }
                self.unlocked = true;
            }
            cx.checkpoint()
        })
    }
    fn recheck<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move { cx.run(self.scope.recheck(self.g)).await })
    }
    fn read_page<'a>(
        &'a mut self,
        verify: bool,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Page, ExecutionError>> {
        Box::pin(async move {
            self.core.stopped = None;
            self.core.text_readback = None;
            let native = matches!(self.scope.d.route(self.g), Route::Native);
            let result = cx
                .run(async {
                    let page = match self.scope.d.route(self.g) {
                        Route::Wda(w) => {
                            self.polling = true;
                            w.begin_polling().await.map_err(error)?;
                            if matches!(
                                self.scope.request,
                                Request::WaitFor { .. } | Request::WaitForDisappearance { .. }
                            ) {
                                execution::read_wda_wait_page(w, &mut self.core, verify).await?
                            } else {
                                execution::read_wda_page(w, &mut self.core, verify).await?
                            }
                        }
                        Route::Native => {
                            let device = self.g.device.clone().ok_or_else(|| error("Phone not connected"))?;
                            let t = self.scope.d.ensure_tunnel(self.g, &device).await.map_err(error)?;
                            let snap =
                                t.ax_screen(cx.remaining().min(crate::tools::AX_WAIT), true).await.map_err(error)?;
                            self.g.ax_used = Some(Instant::now());
                            let (source, size, _) = self.scope.d.ax_render(self.g, &snap).await.map_err(error)?;
                            let mut tree = ictl_ui::Tree::of(&source, size);
                            tree.incomplete |= !snap.app_complete || !snap.overlays_complete;
                            let cover = match ictl_look::observe::cover(&source, snap.springboard_front, &tree) {
                                ictl_look::observe::Cover::Locked => {
                                    return Err(error(ictl_look::observe::wait_locked()));
                                }
                                ictl_look::observe::Cover::Other => Knowledge::Unknown,
                                ictl_look::observe::Cover::None if verify => {
                                    match self.scope.d.native_locked(self.g).await {
                                        Ok(true) => return Err(error(ictl_look::observe::wait_locked())),
                                        Ok(false) => Knowledge::Known(false),
                                        Err(_) => Knowledge::Unknown,
                                    }
                                }
                                ictl_look::observe::Cover::None => Knowledge::Known(false),
                            };
                            execution::native_page(&mut self.core, &source, size, &snap, cover)
                        }
                        Route::Hid | Route::Unavailable => return Err(error(super::wda_unavailable(self.g))),
                    };
                    self.g.elements_cache = Some((Instant::now(), page.tree.clone()));
                    self.g.dev.seen.saw_tree(&page.tree);
                    Ok(page)
                })
                .await;
            if native
                && result.is_err()
                && let Some(t) = self.g.tunnel.as_mut()
            {
                t.discard_ax();
            }
            result
        })
    }
    fn search_input<'a>(
        &'a mut self,
        down: bool,
        x: Option<f64>,
        small: bool,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move {
            if self.core.release_unknown {
                return Err(error("Contact release unknown"));
            }
            let size = cx.run(async { self.scope.d.screen(self.g).await.map_err(error) }).await?;
            let (from, to) = execution::search_points(size, down, x, small)?;
            if matches!(self.scope.d.route(self.g), Route::Wda(_)) {
                self.recheck(cx).await?;
                let w = self.scope.d.wda(self.g).ok_or_else(|| error("WDA unavailable"))?;
                execution::wda_gesture(
                    w,
                    &self.input,
                    &mut self.core,
                    &ictl_wda::client::swipe_steps(from, to, 1000),
                    cx,
                )
                .await
            } else {
                let rotation = cx
                    .run(async {
                        let r =
                            self.scope.d.native_rotation(self.g).await.ok_or_else(|| error("Orientation unknown"))?;
                        self.scope.d.hid(self.g).await.map_err(error)?;
                        Ok(r)
                    })
                    .await?;
                self.recheck(cx).await?;
                let report = gesture::search_drag(&mut Contact { host: self, rotation }, from, to, cx).await;
                if report.delivery == Delivery::Unknown {
                    self.input.unknown();
                }
                if report.release == ContactRelease::Unknown {
                    self.core.release_unknown = true;
                    self.input.unknown();
                    return Err(error("Contact release unknown; reconnect and reconcile"));
                }
                report.result
            }
        })
    }
    fn capture<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Bitmap, ExecutionError>> {
        self.probe_image(cx)
    }
    fn probe_image<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Bitmap, ExecutionError>> {
        Box::pin(async move {
            let native = matches!(self.scope.d.route(self.g), Route::Native);
            cx.run(async {
                let png = match self.scope.d.route(self.g) {
                    Route::Wda(w) => {
                        w.capture_policy(
                            self.scope.d.cfg.capture_policy == crate::config::CapturePolicy::BoundedRemote,
                            self.scope.d.cfg.low_latency,
                        );
                        w.screenshot_probe(cx.remaining()).await.map_err(error)?
                    }
                    Route::Native => {
                        let device = self.g.device.clone().ok_or_else(|| error("Phone not connected"))?;
                        self.scope
                            .d
                            .ensure_tunnel(self.g, &device)
                            .await
                            .map_err(error)?
                            .screenshot_png()
                            .await
                            .map_err(error)?
                    }
                    Route::Hid | Route::Unavailable => return Err(error(super::wda_unavailable(self.g))),
                };
                let image = NativeCodec.decode_png(&png).await.map_err(error)?;
                self.g.dev.ios_settled_frame = Some((Instant::now(), png, if native { "CoreDevice" } else { "WDA" }));
                Ok(image)
            })
            .await
        })
    }
    fn keep_stopped(&mut self, tree: ictl_ui::Tree, proof: ictl_protocol::SettleOutcome) {
        self.g.elements_cache = Some((Instant::now(), tree.clone()));
        self.core.stopped = Some((Instant::now(), tree, proof));
    }
}

impl ictl_ios::wda_text::WdaHost for Services<'_> {
    type Transport = ictl_wda::http::DeviceTransport;
    fn text_client(&mut self) -> Result<&mut ictl_wda::WdaClient<Self::Transport>, ExecutionError> {
        self.scope.d.wda(self.g).ok_or_else(|| error("WDA unavailable"))
    }
    fn text_unlock<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>> {
        self.ensure_unlocked(cx)
    }
}
impl ictl_ios::text_execution::NativeHost for Services<'_> {
    fn text_unlock<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>> {
        self.ensure_unlocked(cx)
    }
    fn text_tunnel<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move {
            cx.run(async {
                let device = self.g.device.clone().ok_or_else(|| error("Phone not connected"))?;
                self.scope.d.ensure_tunnel(self.g, &device).await.map(|_| ()).map_err(error)
            })
            .await
        })
    }
    fn open_text_tunnel(&mut self) -> Option<&mut ictl_device::Tunnel> {
        self.g.tunnel.as_mut()
    }
    fn text_tree<'a>(
        &'a mut self,
        screen: &'a ictl_device::ax::AxScreen,
    ) -> LocalFuture<'a, Result<ictl_ui::Tree, ExecutionError>> {
        Box::pin(async move {
            self.g.ax_used = Some(Instant::now());
            let (source, size, _) = self.scope.d.ax_render(self.g, screen).await.map_err(error)?;
            let mut tree = ictl_ui::Tree::of(&source, size);
            tree.incomplete |= !screen.app_complete || !screen.overlays_complete;
            Ok(tree)
        })
    }
    fn text_hid<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move { cx.run(async { self.scope.d.hid(self.g).await.map(|_| ()).map_err(error) }).await })
    }
    fn text_rotation<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<ictl_device::Rotation, ExecutionError>> {
        Box::pin(async move {
            cx.run(async { self.scope.d.native_rotation(self.g).await.ok_or_else(|| error("Orientation unknown")) })
                .await
        })
    }
    fn text_hid_used(&mut self) {
        self.g.hid_used = Some(Instant::now());
    }
    fn text_readback(&mut self, tree: ictl_ui::Tree) {
        self.g.elements_cache = Some((Instant::now(), tree.clone()));
        self.g.dev.seen.saw_tree(&tree);
        self.core.text_readback = Some((Instant::now(), tree));
    }
}

struct Contact<'a, 'b> {
    host: &'a mut Services<'b>,
    rotation: ictl_device::Rotation,
}
impl ContactBackend for Contact<'_, '_> {
    fn contact<'a>(
        &'a mut self,
        initial: bool,
        point: (f64, f64),
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
        Box::pin(async move {
            cx.checkpoint().map_err(|e| ExecutionError::BeforeSend(Box::new(e)))?;
            if initial {
                self.host.recheck(cx).await.map_err(|e| ExecutionError::BeforeSend(Box::new(e)))?;
            }
            self.host
                .input
                .before_send()
                .map_err(|_| ExecutionError::BeforeSend(Box::new(ExecutionError::ContextChanged)))?;
            let h = self
                .host
                .g
                .tunnel
                .as_mut()
                .and_then(|t| t.open_hid())
                .ok_or_else(|| ExecutionError::BeforeSend(Box::new(error("HID session closed"))))?;
            h.rotation = self.rotation;
            let r =
                tokio::time::timeout(cx.remaining().min(Duration::from_millis(200)), h.contact_sample(point, cx)).await;
            self.host.g.hid_used = Some(Instant::now());
            if let Ok(Err(e @ ExecutionError::BeforeSend(_))) = r {
                return Err(e);
            }
            if matches!(r, Ok(Ok(()))) {
                self.host.input.sent();
                Ok(Delivery::Sent)
            } else {
                self.host.input.unknown();
                Ok(Delivery::Unknown)
            }
        })
    }
    fn release<'a>(
        &'a mut self,
        permit: CleanupPermit,
        point: (f64, f64),
    ) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move {
            if permit.point() != point || !permit.validate() {
                return Err(ExecutionError::ContextChanged);
            }
            let h = self
                .host
                .g
                .tunnel
                .as_mut()
                .and_then(|t| t.open_hid())
                .ok_or_else(|| error("Old contact unavailable"))?;
            h.rotation = self.rotation;
            h.touch(false, point.0, point.1).await.map_err(error)
        })
    }
}

#[cfg(test)]
mod tests;
