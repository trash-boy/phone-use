//! M4 routes device wait/settle/search/text. Daemon admission, discovery, lease, unlock and caches stay here.
mod text;
use super::{Daemon, Inner, Route, dispatch::with_unlock_note};
use phone_use_execution::{
    context::{ExecutionContext, ExecutionError, LocalFuture},
    gesture::{self, CleanupPermit, ContactBackend, ContactRelease},
    model::Knowledge,
};
use phone_use_ios::{
    Abort, Bitmap, ImageCodec, InputContext, NativeCodec,
    execution::{self, CoreState, Host, Page},
};
use phone_use_protocol::{Delivery, FailureStage, Outcome, Request, Response};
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

fn gesture_error(e: crate::error::Error) -> phone_use_ios::ExecutionFailure {
    match e.response() {
        Response::Error { message, failure, .. } => {
            let (delivery, stage) =
                failure.map(|f| (f.delivery, f.stage)).unwrap_or((Delivery::Unknown, FailureStage::Reply));
            phone_use_ios::ExecutionFailure::action(delivery, stage, message)
        }
        _ => unreachable!("gesture error"),
    }
}

#[derive(Default)]
pub(crate) struct DispatchOptions<'a> {
    pub unknown_approved: bool,
    pub view: Option<&'a str>,
    pub watched: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct Scope<'a> {
    d: &'a Daemon,
    admission: &'a crate::tasks::Admission,
    request: &'a Request,
    unknown_approved: bool,
    connection_generation: u64,
    view: Option<&'a str>,
    watched: bool,
}
impl Scope<'_> {
    async fn recheck(&self, g: &mut Inner) -> Result<(), ExecutionError> {
        if g.ios.dev.connection_generation != self.connection_generation {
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
        if g.ios.dev.connection_generation != self.connection_generation {
            return Err(ExecutionError::ContextChanged);
        }
        Ok(())
    }
}

pub(crate) fn selected(req: &Request) -> bool {
    matches!(
        req,
        Request::Tap { .. }
            | Request::TapSequence { .. }
            | Request::LongPress { .. }
            | Request::Swipe { .. }
            | Request::TypeText { .. }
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
    pub(crate) async fn dispatch_ios_core(
        &self,
        g: &mut Inner,
        req: &Request,
        admission: &crate::tasks::Admission,
        options: DispatchOptions<'_>,
        may_continue: &mut dyn FnMut(&Request) -> bool,
    ) -> Response {
        if let Err(e) = super::dispatch::check_request(req) {
            return Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        let abort = Abort::new();
        let input = g.ios.dev.input.clone();
        input.reset(abort.clone());
        g.ios.dev.unlocked = None;
        let scope = Scope {
            d: self,
            admission,
            request: req,
            unknown_approved: options.unknown_approved,
            view: options.view,
            watched: options.watched,
            connection_generation: g.ios.dev.connection_generation,
        };
        let core = std::mem::take(&mut g.ios.dev.core);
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
        if host.g.ios.dev.connection_generation != host.scope.connection_generation {
            host.core.invalidate();
        }
        // The host's unlock may have sent input outside the shared operation's primary tracker.
        // Preserve its classified failure instead of replacing it with a generic readback failure.
        let response = host.unlock_failure.take().unwrap_or(result);
        let response = host.input.finish(response);
        let response = if host.core.release_unknown {
            phone_use_execution::control::release_unknown_response(response)
        } else if matches!(req, Request::ScrollCollect(_)) && host.input.delivery() == Delivery::Sent {
            // search_input awaited the WDA atomic receipt / native Up before page analysis.
            phone_use_execution::control::released_response(response)
        } else {
            response
        };
        host.g.ios.dev.core = host.core;
        with_unlock_note(response, host.g.ios.dev.unlocked.take())
    }

    /// Final target input retains Tree hit protection, but prepares first, rechecks scope, then sends once.
    pub(crate) async fn ios_core_tap(
        &self,
        g: &mut Inner,
        point: (f64, f64),
        scope: Scope<'_>,
    ) -> crate::error::Result<()> {
        let input = g.ios.dev.input.clone();
        let map = |e| crate::error::Error::action(input.delivery(), FailureStage::Preflight, e);
        if matches!(self.route(g), Route::Wda(_)) {
            let clock = phone_use_execution::context::RuntimeClock::default();
            let cx = ExecutionContext::new(&clock, input.core_cancel(), Duration::from_millis(2500));
            cx.run(async {
                self.wda(g)
                    .ok_or_else(|| error("WDA unavailable"))?
                    .set_idle_settings(phone_use_ios_wda::IdleSettings::NO_COOL_OFF)
                    .await
                    .map_err(error)
            })
            .await
            .map_err(map)?;
            cx.run(scope.recheck(g)).await.map_err(map)?;
            let w = g.ios.wda.as_mut().ok_or_else(|| map(error("WDA unavailable")))?;
            execution::wda_gesture(
                w,
                &input,
                &mut g.ios.dev.core,
                &phone_use_ios_wda::client::tap_steps(point.0, point.1, 50),
                &cx,
            )
            .await
            .map_err(map)
        } else {
            let rotation = self.native_rotation(g).await.ok_or_else(|| map(error("Orientation unknown")))?;
            self.hid(g).await?;
            scope.recheck(g).await.map_err(map)?;
            input.before_send().map_err(|e| map(error(e)))?;
            let h = g.ios.tunnel.as_mut().and_then(|t| t.open_hid()).ok_or_else(|| map(error("HID session closed")))?;
            h.rotation = rotation;
            let down = tokio::time::timeout(Duration::from_millis(200), h.touch(true, point.0, point.1)).await;
            // Up is independent of cancellation, even if Down's acknowledgement was lost.
            if matches!(down, Ok(Ok(()))) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let up = tokio::time::timeout(Duration::from_millis(500), h.touch(false, point.0, point.1)).await;
            g.ios.hid_used = Some(Instant::now());
            if !matches!(up, Ok(Ok(()))) {
                g.ios.dev.core.release_unknown = true;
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
    fn gesture_result(
        &mut self,
        result: crate::error::Result<String>,
    ) -> Result<String, phone_use_ios::ExecutionFailure> {
        match result {
            Ok(text) => {
                self.input.sent();
                Ok(text)
            }
            Err(error) => {
                let error = gesture_error(error);
                match error.failure.map(|f| f.0).unwrap_or(Delivery::Unknown) {
                    Delivery::NotSent => self.input.not_sent(),
                    Delivery::Sent => self.input.sent(),
                    Delivery::Unknown => {
                        self.input.unknown();
                        self.core.release_unknown = true;
                    }
                }
                Err(error)
            }
        }
    }
    async fn run(&mut self, req: &Request) -> Response {
        if self.core.release_unknown && req.is_device_action() {
            return Response::error("Contact release unknown; reconnect and reconcile before sending input")
                .with_failure(Delivery::Unknown, FailureStage::Preflight);
        }
        if matches!(
            req,
            Request::Tap { .. } | Request::TapSequence { .. } | Request::LongPress { .. } | Request::Swipe { .. }
        ) {
            if let Err(error) = Daemon::check_coordinate_view(self.g, self.scope.view) {
                return error.response();
            }
            if let Err(error) = self.input.check() {
                return error.response();
            }
            if let Err(error) = self.scope.recheck(self.g).await {
                return Response::error(error.to_string()).with_failure(Delivery::NotSent, FailureStage::Preflight);
            }
        }
        if let Request::TypeText { text, submit } | Request::ReplaceText { text, submit } = req {
            self.core.text_readback = None;
            if let Err(e) = self.scope.recheck(self.g).await {
                return Response::error(e.to_string()).with_failure(Delivery::NotSent, FailureStage::Preflight);
            }
            // Unlock before starting the eight-second text budget; shared text execution owns clipboard cleanup.
            if let Err(e) = self.scope.d.ensure_unlocked(self.g).await {
                return e.response();
            }
            self.unlocked = true;
            let replace = matches!(req, Request::ReplaceText { .. });
            // Tunnel/paste and native AX futures are large; keep them off every daemon dispatch frame.
            return Box::pin(self.text(text, *submit, replace)).await;
        }
        let mut outcome = Outcome::default();
        let mut data = None;
        let result = match req {
            Request::Tap { x, y, count } => {
                let result = self.scope.d.tap(self.g, *x, *y, *count, self.scope.view).await;
                self.gesture_result(result)
            }
            Request::TapSequence { points } => {
                let result = self.scope.d.tap_sequence(self.g, points).await;
                self.gesture_result(result)
            }
            Request::LongPress { x, y, seconds } => {
                let result = self.scope.d.long_press(self.g, *x, *y, *seconds, self.scope.view).await;
                self.gesture_result(result)
            }
            Request::Swipe { from, to, seconds, hold } => {
                let stroke = crate::tools::Stroke { from: *from, to: *to, seconds: *seconds, hold: *hold };
                let result = self.scope.d.swipe(self.g, stroke, self.scope.view).await;
                match self.gesture_result(result) {
                    Ok(text) if self.scope.watched => Ok(text),
                    Ok(text) => {
                        let note = execution::settle_after_scroll(self)
                            .await
                            .unwrap_or_else(|_| execution::unconfirmed_scroll_note());
                        Ok(text + &note)
                    }
                    Err(e) => Err(e),
                }
            }
            Request::WaitFor { text, timeout_ms, selector } => {
                execution::wait(self, text, selector, Duration::from_millis(*timeout_ms), false).await
            }
            Request::WaitForDisappearance { text, timeout_ms, selector } => {
                execution::wait(self, text, selector, Duration::from_millis(*timeout_ms), true).await
            }
            Request::Settle { max_ms, automatic, scope } => {
                let note = self
                    .core
                    .stopped
                    .as_ref()
                    .map(|(_, tree, _)| phone_use_perception::observe::alert_note(tree))
                    .unwrap_or_default();
                let result = if *scope == Some(phone_use_protocol::SettleScope::Tree) {
                    execution::settle_elements(self, Duration::from_millis(*max_ms), *automatic).await
                } else if *automatic {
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
            Request::TapElement { text, index, scroll, selector, .. } => {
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
                        let target = crate::tools::TapTarget { text, index: *index, scroll: *scroll, selector };
                        let input = self.input.clone();
                        // Publish quarantine before the target's independently awaited Up; merge it back afterwards.
                        self.g.ios.dev.core.release_unknown = self.core.release_unknown;
                        let result = self
                            .scope
                            .d
                            .tap_resolved(
                                self.g,
                                target,
                                crate::tools::TapResolution { tree, scrolls, back, at_end },
                                &mut || !input.cancelled(),
                                self.scope,
                            )
                            .await;
                        self.core.release_unknown |= self.g.ios.dev.core.release_unknown;
                        result
                            .map(|(text, missed)| {
                                outcome.tapped_nothing = missed;
                                text
                            })
                            .map_err(|e| {
                                phone_use_ios::ExecutionFailure::action(
                                    self.input.delivery(),
                                    FailureStage::Readback,
                                    e,
                                )
                            })
                    }
                }
            }
            _ => unreachable!("M4 slice routing"),
        };
        outcome.settle = self.core.settle.take();
        result
            .map(|text| Response::text_data(text, outcome, data))
            .unwrap_or_else(phone_use_ios::ExecutionFailure::response)
    }
}

impl Host for Services<'_> {
    fn cheap_stability_sources(&self) -> Vec<phone_use_execution::settle::EvidenceSource> {
        if self.g.ios.wda.as_ref().is_some_and(|w| w.has_cheap_capture()) {
            vec![phone_use_execution::settle::EvidenceSource::Frame]
        } else {
            vec![]
        }
    }
    fn open_cheap_stream<'a>(
        &'a mut self,
    ) -> LocalFuture<'a, Result<Option<Box<dyn phone_use_ios_wda::mjpeg::FrameStream>>, ExecutionError>> {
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
            self.g.ios.dev.settled_frame = Some((Instant::now(), jpeg.to_vec(), "WDA"));
            Ok(image)
        })
    }
    fn stability_sources(&self) -> Vec<phone_use_execution::settle::EvidenceSource> {
        let wda = self.g.ios.wda.is_some()
            && self.g.ios.runner.as_ref().is_some_and(|r| r.alive())
            && !self.g.ios.wda_unreachable_until.is_some_and(|until| Instant::now() < until);
        if wda && self.scope.d.cfg.capture_policy == crate::config::CapturePolicy::BoundedRemote {
            self.cheap_stability_sources()
        } else {
            let mut sources = self.cheap_stability_sources();
            sources.push(phone_use_execution::settle::EvidenceSource::Screenshot);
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
                            let device = self.g.ios.device.clone().ok_or_else(|| error("Phone not connected"))?;
                            let t = self.scope.d.ensure_tunnel(self.g, &device).await.map_err(error)?;
                            let snap =
                                t.ax_screen(cx.remaining().min(crate::tools::AX_WAIT), true).await.map_err(error)?;
                            self.g.ios.ax_used = Some(Instant::now());
                            let (source, size, _) = self.scope.d.ax_render(self.g, &snap).await.map_err(error)?;
                            let mut tree = phone_use_ui::Tree::of(&source, size);
                            tree.incomplete |= !snap.app_complete || !snap.overlays_complete;
                            let cover =
                                match phone_use_perception::observe::cover(&source, snap.springboard_front, &tree) {
                                    phone_use_perception::observe::Cover::Locked => {
                                        return Err(error(phone_use_perception::observe::wait_locked()));
                                    }
                                    phone_use_perception::observe::Cover::Other => Knowledge::Unknown,
                                    phone_use_perception::observe::Cover::None if verify => {
                                        match self.scope.d.native_locked(self.g).await {
                                            Ok(true) => {
                                                return Err(error(phone_use_perception::observe::wait_locked()));
                                            }
                                            Ok(false) => Knowledge::Known(false),
                                            Err(_) => Knowledge::Unknown,
                                        }
                                    }
                                    phone_use_perception::observe::Cover::None => Knowledge::Known(false),
                                };
                            execution::native_page(&mut self.core, &source, size, &snap, cover)
                        }
                        Route::Hid | Route::Unavailable => {
                            return Err(error(super::wda_down(&self.g.state, self.g.info.as_ref())));
                        }
                    };
                    self.g.elements_cache = Some((Instant::now(), page.tree.clone()));
                    Ok(page)
                })
                .await;
            if native
                && result.is_err()
                && let Some(t) = self.g.ios.tunnel.as_mut()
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
                    &phone_use_ios_wda::client::swipe_steps(from, to, 1000),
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
                        let device = self.g.ios.device.clone().ok_or_else(|| error("Phone not connected"))?;
                        self.scope
                            .d
                            .ensure_tunnel(self.g, &device)
                            .await
                            .map_err(error)?
                            .screenshot_png()
                            .await
                            .map_err(error)?
                    }
                    Route::Hid | Route::Unavailable => {
                        return Err(error(super::wda_down(&self.g.state, self.g.info.as_ref())));
                    }
                };
                let image = NativeCodec.decode_png(&png).await.map_err(error)?;
                self.g.ios.dev.settled_frame = Some((Instant::now(), png, if native { "CoreDevice" } else { "WDA" }));
                Ok(image)
            })
            .await
        })
    }
    fn keep_stopped(&mut self, tree: phone_use_ui::Tree, proof: phone_use_protocol::SettleOutcome) {
        self.g.elements_cache = Some((Instant::now(), tree.clone()));
        self.core.stopped = Some((Instant::now(), tree, proof));
    }
}

impl phone_use_ios::wda_text::WdaHost for Services<'_> {
    type Transport = phone_use_ios_wda::http::DeviceTransport;
    fn text_client(&mut self) -> Result<&mut phone_use_ios_wda::WdaClient<Self::Transport>, ExecutionError> {
        self.scope.d.wda(self.g).ok_or_else(|| error("WDA unavailable"))
    }
    fn text_unlock<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>> {
        self.ensure_unlocked(cx)
    }
}
impl phone_use_ios::text_execution::NativeHost for Services<'_> {
    fn text_unlock<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>> {
        self.ensure_unlocked(cx)
    }
    fn text_tunnel<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move {
            cx.run(async {
                let device = self.g.ios.device.clone().ok_or_else(|| error("Phone not connected"))?;
                self.scope.d.ensure_tunnel(self.g, &device).await.map(|_| ()).map_err(error)
            })
            .await
        })
    }
    fn open_text_tunnel(&mut self) -> Option<&mut phone_use_ios_device::Tunnel> {
        self.g.ios.tunnel.as_mut()
    }
    fn text_tree<'a>(
        &'a mut self,
        screen: &'a phone_use_ios_device::ax::AxScreen,
    ) -> LocalFuture<'a, Result<phone_use_ui::Tree, ExecutionError>> {
        Box::pin(async move {
            self.g.ios.ax_used = Some(Instant::now());
            let (source, size, _) = self.scope.d.ax_render(self.g, screen).await.map_err(error)?;
            let mut tree = phone_use_ui::Tree::of(&source, size);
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
    ) -> LocalFuture<'a, Result<phone_use_ios_device::Rotation, ExecutionError>> {
        Box::pin(async move {
            cx.run(async { self.scope.d.native_rotation(self.g).await.ok_or_else(|| error("Orientation unknown")) })
                .await
        })
    }
    fn text_hid_used(&mut self) {
        self.g.ios.hid_used = Some(Instant::now());
    }
    fn text_readback(&mut self, tree: phone_use_ui::Tree) {
        self.g.elements_cache = Some((Instant::now(), tree.clone()));
        self.core.text_readback = Some((Instant::now(), tree));
    }
}

struct Contact<'a, 'b> {
    host: &'a mut Services<'b>,
    rotation: phone_use_ios_device::Rotation,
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
                .ios
                .tunnel
                .as_mut()
                .and_then(|t| t.open_hid())
                .ok_or_else(|| ExecutionError::BeforeSend(Box::new(error("HID session closed"))))?;
            h.rotation = self.rotation;
            let r =
                tokio::time::timeout(cx.remaining().min(Duration::from_millis(200)), h.contact_sample(point, cx)).await;
            self.host.g.ios.hid_used = Some(Instant::now());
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
                .ios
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
