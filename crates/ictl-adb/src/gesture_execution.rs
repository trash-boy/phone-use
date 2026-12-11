//! Android mechanisms for shared atomic gestures, evidence settle and scroll traversal.
use super::*;
use ictl_execution_core::{
    context::{DeliveryTracker, ExecutionContext, ExecutionError, LocalFuture, RuntimeClock},
    gesture::{self, AtomicGesture, AtomicGestureBackend, CleanupPermit, ContactRelease},
    model::{DeviceBackend, Knowledge, ObservationStamp, Snapshot, SnapshotQuality},
    scroll::{self, ScrollBackend, ScrollPage, ViewportFingerprint},
    selector::{MatchPurpose, rank_matches},
    settle::{self, EvidenceSource, SettlePolicy, StabilityEvidence},
};
use ictl_protocol::{ErrorCode, ScrollCollect, ScrollStop, SettleOutcome, SettleReason, SettleScope, SettleStatus};

pub(super) fn handles(r: &Request) -> bool {
    matches!(
        r,
        Request::Tap { .. }
            | Request::TapSequence { .. }
            | Request::Swipe { .. }
            | Request::LongPress { .. }
            | Request::TapElement { .. }
            | Request::ScrollCollect(_)
            | Request::Settle { .. }
    )
}
fn unavailable() -> ExecutionError {
    ExecutionError::Backend("Android gesture evidence unavailable".into())
}
fn accepted(out: &[u8]) -> bool {
    let out = String::from_utf8_lossy(out);
    !text::reports_error(&out) && !out.contains("Unknown") && !out.contains("Usage:")
}
#[derive(Clone)]
struct Page {
    nodes: Vec<UiNode>,
    snapshot: Snapshot,
    view: View,
    window: String,
    xml: String,
}
fn key(n: &UiNode) -> String {
    format!("{:?}", (&n.id, &n.raw_type, if n.editable() { "" } else { &n.text }, &n.desc, &n.package, &n.window))
}
fn track_node(n: &UiNode) -> ictl_execution_core::identity::TrackNode {
    ictl_execution_core::identity::TrackNode { identifier: n.id.clone(), key: key(n) }
}
impl Page {
    fn candidate(&self, text: &str, selector: &ElementSelector, index: usize) -> Option<(usize, bool)> {
        let found = rank_matches(&self.snapshot, text, selector, MatchPurpose::Tap).ok()?;
        Some((*found.indices.get(index)?, found.fallback))
    }
    fn visible_rows(&self, down: bool) -> Vec<&UiNode> {
        let mut rows: Vec<_> = self.nodes.iter().filter(|n| !n.editable() && listed(n)).collect();
        rows.sort_by(|a, b| {
            let a_y = (a.y + a.bottom) / 2.;
            let b_y = (b.y + b.bottom) / 2.;
            (if down { a_y.total_cmp(&b_y) } else { b_y.total_cmp(&a_y) }).then(a.x.total_cmp(&b.x))
        });
        rows
    }
}
impl Page {
    fn collection_rows<'a>(
        &'a self,
        before: Option<&Self>,
        scan: &ScrollCollect,
    ) -> std::result::Result<Vec<&'a UiNode>, ExecutionError> {
        let page = self.visible_rows(scan.down);
        let old = before.map(|p| p.visible_rows(scan.down)).unwrap_or_default();
        // Adjacent-window sequence overlap preserves repeated labels; fixed edges are not new rows.
        let fixed = |a: &&UiNode, b: &&UiNode| {
            key(a) == key(b)
                && a.x == b.x
                && a.y == b.y
                && old.iter().filter(|n| key(n) == key(a)).count() == 1
                && page.iter().filter(|n| key(n) == key(b)).count() == 1
        };
        let head = old.iter().zip(&page).take_while(|(a, b)| fixed(a, b)).count();
        let tail = old[head..].iter().rev().zip(page[head..].iter().rev()).take_while(|(a, b)| fixed(a, b)).count();
        let old = &old[head..old.len() - tail];
        let moving = &page[head..page.len() - tail];
        let overlap = ictl_execution_core::identity::overlap(
            &old.iter().map(|n| track_node(n)).collect::<Vec<_>>(),
            &moving.iter().map(|n| track_node(n)).collect::<Vec<_>>(),
        )?;
        Ok(moving[overlap..].to_vec())
    }
}
impl ScrollPage for Page {
    type Row = ictl_protocol::ScrollRow;
    fn context_identity(&self) -> Option<String> {
        Some(format!(
            "{}:{}:{}:{}:{:?}",
            self.window,
            self.snapshot.stamp.device_epoch,
            self.snapshot.stamp.control_generation,
            self.snapshot.stamp.geometry_generation,
            (self.view.native_width, self.view.native_height)
        ))
    }
    fn fingerprint(&self) -> Option<ViewportFingerprint> {
        if self.snapshot.quality != SnapshotQuality::Complete
            || self.snapshot.raw_node_count == 0
            || self.nodes.iter().any(|n| n.kind == "ProgressBar")
            || self.snapshot.full_screen_cover != Knowledge::Known(false)
        {
            return None;
        }
        let mut rows = vec![self.context_identity()?];
        rows.extend(self.nodes.iter().map(|n| format!("{}:{}:{}:{}:{}", key(n), n.x, n.y, n.right, n.bottom)));
        Some(ViewportFingerprint(rows))
    }
    fn reachable(&self, text: &str, selector: &ElementSelector, index: usize, exact: bool) -> bool {
        let mut selector = selector.clone();
        if exact && selector.mode == MatchMode::Auto {
            selector.mode = MatchMode::Exact;
        }
        self.candidate(text, &selector, index).is_some()
    }
    fn target_identity(&self, text: &str, selector: &ElementSelector, index: usize) -> Option<String> {
        self.fingerprint()?;
        let (i, _) = self.candidate(text, selector, index)?;
        let n = &self.nodes[i];
        let identity = key(n);
        if !ictl_execution_core::identity::unique_target(&self.nodes.iter().map(track_node).collect::<Vec<_>>(), i) {
            return None;
        }
        Some(format!(
            "{}:{identity}:{}:{}:{}:{}:{:?}:{:?}",
            self.window,
            n.x,
            n.y,
            n.right,
            n.bottom,
            i.checked_sub(1).map(|i| key(&self.nodes[i])),
            self.nodes.get(i + 1).map(key)
        ))
    }
    fn rows(&self, before: Option<&Self>, scan: &ScrollCollect) -> Vec<Self::Row> {
        let moving = self.collection_rows(before, scan).unwrap_or_default();
        let filter = scan.filter.to_lowercase();
        moving
            .iter()
            .filter(|n| {
                filter.is_empty()
                    || [n.text.as_str(), n.desc.as_str(), n.id.as_str(), n.kind.as_str()]
                        .iter()
                        .any(|s| s.to_lowercase().contains(&filter))
            })
            .map(|n| ictl_protocol::ScrollRow {
                kind: n.kind.clone(),
                label: n.label().into(),
                name: n.id.clone(),
                value: String::new(),
            })
            .collect()
    }
    fn contains(&self, scan: &ScrollCollect) -> bool {
        !scan.until.is_empty()
            && self.nodes.iter().filter(|n| !n.editable()).any(|n| {
                [n.text.as_str(), n.desc.as_str(), n.id.as_str()]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&scan.until.to_lowercase()))
            })
    }
    fn identity_frame(&self, at: Duration) -> Option<ictl_execution_core::identity::IdentityFrame> {
        Some(ictl_execution_core::identity::IdentityFrame {
            context: self.context_identity()?,
            revision: self.snapshot.stamp.revision,
            at,
            nodes: self.nodes.iter().map(track_node).collect(),
        })
    }
    fn target_index(&self, text: &str, selector: &ElementSelector, index: usize) -> Option<usize> {
        self.candidate(text, selector, index).map(|(i, _)| i)
    }
    fn validate_collection(&self, before: &Self, scan: &ScrollCollect) -> std::result::Result<(), ExecutionError> {
        self.collection_rows(Some(before), scan).map(|_| ())
    }
}
struct Backend<'a, S, I> {
    ex: &'a mut AndroidExecutor<S, I>,
    last_delivery: Delivery,
    delivery: DeliveryTracker,
    window: Option<String>,
    page: Option<Page>,
    settle: Option<SettleOutcome>,
    pixel_geometry: Option<(u64, u64, Option<u32>, u64)>,
    pixel_generation: u64,
    frozen: Option<Display>,
    side: DeliveryTracker,
    target: DeliveryTracker,
    scrolling: bool,
    stage: FailureStage,
    coordinates_fresh: bool,
}
impl<'a, S: Shell, I: Images> Backend<'a, S, I> {
    fn new(ex: &'a mut AndroidExecutor<S, I>) -> Self {
        Self {
            ex,
            last_delivery: Delivery::NotSent,
            delivery: Default::default(),
            window: None,
            page: None,
            settle: None,
            pixel_geometry: None,
            pixel_generation: 0,
            frozen: None,
            side: Default::default(),
            target: Default::default(),
            scrolling: false,
            stage: FailureStage::Preflight,
            coordinates_fresh: false,
        }
    }
    async fn read_window(&self, cx: &ExecutionContext<'_>) -> std::result::Result<String, ExecutionError> {
        let out = self.ex.core_read("dumpsys window | grep -E 'mCurrentFocus|mFocusedApp'", DISPLAY, cx).await?;
        if let Some(line) = out.lines().find(|line| text::foreground_package(line).is_some()) {
            return Ok(line.trim().to_owned());
        }
        // Empty diagnostics on restricted devices may retain an established screenshot mapping.
        if out.trim().is_empty() && self.ex.view.is_some() {
            return Ok(String::new());
        }
        let activity =
            self.ex.core_read("dumpsys activity activities | grep -m1 topResumedActivity", DISPLAY, cx).await?;
        activity
            .lines()
            .find(|line| text::foreground_package(line).is_some())
            .map(|s| s.trim().to_owned())
            .ok_or_else(unavailable)
    }

    async fn recheck(&self, cx: &ExecutionContext<'_>) -> std::result::Result<(), ExecutionError> {
        cx.checkpoint()?;
        if let Some(window) = &self.window
            && self.read_window(cx).await? != *window
        {
            return Err(ExecutionError::ContextChanged);
        }
        if let Some(frozen) = self.frozen {
            let current = self.ex.core_view(cx).await.map_err(|_| unavailable())?;
            if !current.shows(&frozen) {
                return Err(ExecutionError::ContextChanged);
            }
        }
        cx.checkpoint()
    }
    async fn coordinates(&mut self, cx: &ExecutionContext<'_>) -> std::result::Result<View, ExecutionError> {
        let view = self.ex.core_view(cx).await.map_err(|_| unavailable())?;
        if self.ex.view.is_some_and(|old| !old.shows(&view.display())) {
            return Err(ExecutionError::ContextChanged);
        }
        self.ex.view = Some(view);
        self.frozen = Some(view.display());
        if self.window.is_none() {
            self.window = Some(self.read_window(cx).await?);
        }
        self.coordinates_fresh = true;
        Ok(view)
    }
    async fn input(
        &mut self,
        intent: AtomicGesture,
        cx: &ExecutionContext<'_>,
    ) -> std::result::Result<(), ExecutionError> {
        let r = gesture::atomic_gesture(self, intent, cx).await;
        self.delivery.record(r.delivery);
        if self.scrolling {
            self.side.record(r.delivery);
        } else {
            self.target.record(r.delivery);
        }
        if r.delivery == Delivery::Unknown || r.release == ContactRelease::Unknown {
            self.ex.core_input_unknown = true;
        } else if r.delivery == Delivery::Sent && r.release == ContactRelease::Released {
            self.ex.core_input_unknown = false;
        }
        if r.release == ContactRelease::Unknown {
            return Err(unavailable());
        }
        r.result
    }
    async fn settle(
        &mut self,
        max: u64,
        automatic: bool,
        cx: &ExecutionContext<'_>,
    ) -> std::result::Result<SettleOutcome, ExecutionError> {
        if self.delivery.finish() != Delivery::NotSent {
            self.stage = FailureStage::Readback;
        }
        let policy = if max == 0 {
            SettlePolicy::explicit(Duration::ZERO)
        } else if automatic {
            SettlePolicy::automatic()
        } else {
            SettlePolicy::explicit(Duration::from_millis(max))
        };
        let r = settle::settle(self, policy, cx).await?;
        let (status, reason) = match r.status {
            settle::SettleStatus::Stable => (SettleStatus::Stable, None),
            settle::SettleStatus::TimedOut => (SettleStatus::TimedOut, Some(SettleReason::BudgetExceeded)),
            settle::SettleStatus::Unverified(reason) => (
                SettleStatus::Unverified,
                Some(match reason {
                    settle::Unverified::NoCheapEvidence => SettleReason::NoCheapEvidence,
                    settle::Unverified::BudgetExceeded => SettleReason::BudgetExceeded,
                    settle::Unverified::Disabled => SettleReason::Disabled,
                }),
            ),
        };
        let out = SettleOutcome {
            status,
            reason,
            scope: r.source.map(|s| {
                if matches!(s, EvidenceSource::Frame | EvidenceSource::Screenshot) {
                    SettleScope::Pixels
                } else {
                    SettleScope::Tree
                }
            }),
            samples: r.samples,
        };
        self.settle = Some(out);
        if automatic && self.delivery.finish() != Delivery::NotSent {
            self.ex.core_settle_cache = Some((ictl_rt::Instant::now(), out));
        }
        Ok(out)
    }
}
impl<S: Shell, I: Images> AtomicGestureBackend for Backend<'_, S, I> {
    fn input_delivery(&self) -> Delivery {
        self.last_delivery
    }
    fn execute<'a>(
        &'a mut self,
        intent: AtomicGesture,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<Delivery, ExecutionError>> {
        Box::pin(async move {
            self.last_delivery = Delivery::NotSent;
            if !std::mem::take(&mut self.coordinates_fresh) {
                self.recheck(cx).await?;
            }
            cx.checkpoint()?;
            let command = match intent {
                AtomicGesture::Tap { at } => format!("input tap {:.0} {:.0} 2>&1", at.0, at.1),
                AtomicGesture::Stroke { from, to, duration } => format!(
                    "input swipe {:.0} {:.0} {:.0} {:.0} {} 2>&1",
                    from.0,
                    from.1,
                    to.0,
                    to.1,
                    duration.as_millis()
                ),
            };
            self.ex.core_stopped = None;
            self.ex.core_text_snapshot = None;
            self.ex.core_settle_cache = None;
            ictl_execution_core::control::input_boundary().map_err(|_| ExecutionError::ContextChanged)?;
            self.stage = FailureStage::Send;
            self.last_delivery = Delivery::Unknown;
            // Persist possible contact ownership before the send, even if an embedding host wrongly drops us.
            self.ex.core_input_unknown = true;
            let out = self.ex.shell.gesture(&command, SHELL.min(cx.remaining())).await;
            if out
                .as_ref()
                .err()
                .is_some_and(|e| matches!(e.downcast_ref::<ExecutionError>(), Some(ExecutionError::BeforeSend(_))))
            {
                self.last_delivery = Delivery::NotSent;
                self.ex.core_input_unknown = false;
                self.stage = FailureStage::Connect;
                return Err(unavailable());
            }
            if let Ok(out) = out
                && accepted(&out)
            {
                self.last_delivery = Delivery::Sent;
                Ok(Delivery::Sent)
            } else {
                Err(unavailable())
            }
        })
    }
    fn release<'a>(
        &'a mut self,
        permit: CleanupPermit,
        point: (f64, f64),
    ) -> LocalFuture<'a, std::result::Result<(), ExecutionError>> {
        Box::pin(async move {
            let out = self
                .ex
                .shell
                .release_contact(permit, point, Duration::from_millis(500))
                .await
                .map_err(|_| unavailable())?;
            if accepted(&out) { Ok(()) } else { Err(unavailable()) }
        })
    }
}
impl<S: Shell, I: Images> DeviceBackend for Backend<'_, S, I> {
    fn snapshot<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<Snapshot, ExecutionError>> {
        Box::pin(async move { Ok(self.page(cx).await?.snapshot) })
    }
    fn stability_sources(&self) -> Vec<EvidenceSource> {
        self.ex.images.stability_sources()
    }
    fn stability_probe<'a>(
        &'a mut self,
        source: EvidenceSource,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<Option<StabilityEvidence>, ExecutionError>> {
        Box::pin(async move {
            let Some(p) = cx.run(async { self.ex.images.stability_pixels().await.map_err(|_| unavailable()) }).await?
            else {
                return Ok(None);
            };
            if p.source != source || p.age > cx.now() {
                return Ok(None);
            }
            let geometry = p.geometry.map(|d| (d.width.to_bits(), d.height.to_bits(), d.orientation, p.source_epoch));
            if self.pixel_geometry != geometry {
                self.pixel_generation += 1;
                self.pixel_geometry = geometry;
            }
            let fingerprint = settle::pixel_fingerprint(p.width, p.height, &p.rgba).ok_or_else(unavailable)?;
            cx.checkpoint()?;
            Ok(Some(StabilityEvidence {
                sequence: p.sequence,
                captured_at: cx.now().saturating_sub(p.age),
                stamp: ObservationStamp {
                    device_epoch: self.ex.core_epoch,
                    geometry_generation: self.pixel_generation,
                    ..Default::default()
                },
                foreground: Knowledge::Unknown,
                fingerprint,
                reliable: true,
                loading: Knowledge::Unknown,
            }))
        })
    }
}
impl<S: Shell, I: Images> ScrollBackend for Backend<'_, S, I> {
    type Page = Page;
    fn page<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<Page, ExecutionError>> {
        Box::pin(async move {
            if self.delivery.finish() != Delivery::NotSent {
                self.stage = FailureStage::Readback;
            }
            let window = self.read_window(cx).await?;
            if self.window.as_ref().is_some_and(|old| *old != window) {
                return Err(ExecutionError::ContextChanged);
            }
            let xml = self.ex.dump_core(cx).await?;
            if self.read_window(cx).await? != window {
                return Err(ExecutionError::ContextChanged);
            }
            let (nodes, screen) = text::ui_nodes(&xml).ok_or_else(unavailable)?;
            let view = match (self.ex.view, screen) {
                (Some(view), _) => view,
                (_, Some((w, h))) => View::for_native(w, h),
                _ => self.coordinates(cx).await?,
            };
            let rotation = xml.split_once("<hierarchy").and_then(|(_, s)| s.split_once('>')).and_then(|(body, _)| {
                text::attributes(body).into_iter().find(|(k, _)| *k == "rotation").and_then(|(_, v)| v.parse().ok())
            });
            let geometry = core::GeometryEvidence { screen, rotation };
            if self.ex.core_geometry != Some(geometry) {
                self.ex.core_geometry_generation += 1;
                self.ex.core_geometry = Some(geometry);
            }
            self.ex.core_revision += 1;
            let mut snapshot = core::mapped(
                &nodes,
                ObservationStamp {
                    device_epoch: self.ex.core_epoch,
                    geometry_generation: self.ex.core_geometry_generation,
                    revision: self.ex.core_revision,
                    ..Default::default()
                },
                cx.now(),
            );
            (snapshot.raw_node_count, snapshot.quality) = core::raw_evidence(&xml);
            if text::unresolved_window_cover(&xml) {
                snapshot.full_screen_cover = Knowledge::Unknown;
            }
            let page = Page { nodes, snapshot, view, window: window.clone(), xml };
            if self.page.as_ref().is_some_and(|p| p.context_identity() != page.context_identity()) {
                return Err(ExecutionError::ContextChanged);
            }
            self.window = Some(window);
            self.ex.view = Some(view);
            self.page = Some(page.clone());
            Ok(page)
        })
    }
    fn scroll<'a>(
        &'a mut self,
        down: bool,
        x: Option<f64>,
        small: bool,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<(), ExecutionError>> {
        Box::pin(async move {
            let view = self.coordinates(cx).await?;
            let x = match x {
                Some(x) => view.to_native(x, view.height * 0.5).ok_or(ExecutionError::ContextChanged)?.0 as f64,
                None => view.native_width * 0.5,
            };
            let (from, to) = if down { (0.675, 0.325) } else { (0.325, 0.675) };
            let from = (x, view.native_height * from);
            let mut to = (x, view.native_height * to);
            if small {
                to.1 = from.1 + (to.1 - from.1) * 0.25;
            }
            self.scrolling = true;
            let result = self.input(AtomicGesture::Stroke { from, to, duration: Duration::from_secs(1) }, cx).await;
            self.scrolling = false;
            result?;
            self.settle(400, true, cx).await?;
            Ok(())
        })
    }
}
fn error(ex: &mut impl TraceOwner, code: ErrorCode, delivery: Delivery, stage: FailureStage) -> Response {
    let error = ictl_protocol::ExecutionError::new(code, delivery, stage, ex.trace());
    let message = if code == ErrorCode::ContextChanged {
        ictl_l10n::tr!(
            "屏幕方向、窗口或目标已变化，请重新观察",
            "The screen turned or the window/target changed; refresh before input"
        )
    } else {
        ictl_l10n::tr!(
            "动作未完成，请观察屏幕后再操作；不会自动重发",
            "Action did not complete; inspect the screen before continuing. Input is not retried"
        )
    };
    Response::Error {
        message: message.into(),
        retry_as_gesture: false,
        failure: Some(ictl_protocol::ActionFailure { delivery, stage }),
        error: Some(Box::new(error)),
    }
}
trait TraceOwner {
    fn trace(&mut self) -> ictl_protocol::TraceContext;
}
impl<S, I> TraceOwner for AndroidExecutor<S, I> {
    fn trace(&mut self) -> ictl_protocol::TraceContext {
        self.core_trace.take().map(|t| *t).unwrap_or_else(|| {
            let id = format!("{:016x}", core::next_device_epoch());
            ictl_protocol::TraceContext {
                trace_id: id.clone(),
                operation_id: id.clone(),
                span_id: id,
                ..Default::default()
            }
        })
    }
}
fn code(e: &ExecutionError, unknown: bool) -> ErrorCode {
    if unknown {
        return ErrorCode::OperationNeedsReconciliation;
    }
    match e {
        ExecutionError::Cancelled => ErrorCode::Cancelled,
        ExecutionError::BudgetExhausted => ErrorCode::DeadlineExceeded,
        ExecutionError::ContextChanged | ExecutionError::AmbiguousIdentity => ErrorCode::ContextChanged,
        ExecutionError::InvalidSelector => ErrorCode::InvalidArgument,
        _ => ErrorCode::InsufficientObservation,
    }
}
impl<S: Shell, I: Images> AndroidExecutor<S, I> {
    pub(super) async fn gesture_core(&mut self, req: Request) -> Response {
        let clock = RuntimeClock::default();
        let budget = match &req {
            Request::Settle { max_ms, automatic: true, .. } => Duration::from_millis((*max_ms).clamp(1, 400)),
            Request::Settle { max_ms, .. } => Duration::from_millis((*max_ms).clamp(1, 30000)),
            Request::TapElement { scroll: Some(s), .. } => Duration::from_secs(u64::from(s.max) * 8 + 8),
            Request::ScrollCollect(s) => Duration::from_secs(u64::from(s.max_scrolls) * 8 + 8),
            _ => Duration::from_secs(30),
        };
        let cx = ExecutionContext::new(&clock, self.core_cancel.clone(), budget);
        if matches!(req,Request::Swipe{hold,..} if hold>0.) {
            return error(self, ErrorCode::UnsupportedParameter, Delivery::NotSent, FailureStage::Preflight);
        }
        let is_search = matches!(req, Request::TapElement { .. });
        let mut b = Backend::new(self);
        let result: std::result::Result<Response, ExecutionError> = async {
            cx.checkpoint()?;
            match req {
                Request::Settle { max_ms, automatic, .. } => {
                    let cached = b.ex.core_settle_cache.take().filter(|(at, _)| at.elapsed() <= Duration::from_secs(1));
                    let out = if max_ms > 0
                        && b.ex.core_stopped.as_ref().is_some_and(|(at, _)| at.elapsed() <= Duration::from_secs(1))
                    {
                        SettleOutcome {
                            status: SettleStatus::Stable,
                            reason: None,
                            scope: Some(SettleScope::Tree),
                            samples: 2,
                        }
                    } else if max_ms > 0 && automatic && cached.is_some() {
                        cached.unwrap().1
                    } else {
                        b.settle(max_ms, automatic, &cx).await?
                    };
                    let msg = if out.status == SettleStatus::Stable {
                        ictl_l10n::tr!("画面已稳定（仅限已核验的证据范围）", "Screen stable within the evidence scope")
                    } else {
                        ictl_l10n::tr!("尚未确认画面稳定", "Screen stability unverified")
                    };
                    Ok(Response::text_with(msg, Outcome { settle: Some(out), ..Default::default() }))
                }
                Request::Tap { x, y, count } => {
                    let view = b.coordinates(&cx).await?;
                    let (nx, ny) = to_native(&view, x, y).map_err(|_| ExecutionError::ContextChanged)?;
                    for _ in 0..count {
                        b.input(AtomicGesture::Tap { at: (nx as f64, ny as f64) }, &cx).await?;
                    }
                    Ok(text(ictl_l10n::trf!("已点击 ({x:.0}, {y:.0})", "Tapped ({x:.0}, {y:.0})")))
                }
                Request::TapSequence { points } => {
                    let view = b.coordinates(&cx).await?;
                    let native = points
                        .iter()
                        .map(|&(x, y)| to_native(&view, x, y).map_err(|_| ExecutionError::ContextChanged))
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                    for (x, y) in native {
                        b.input(AtomicGesture::Tap { at: (x as f64, y as f64) }, &cx).await?;
                    }
                    Ok(text(ictl_l10n::trf!("已依次点击 {} 个点", "Tapped {} points in turn", points.len())))
                }
                Request::LongPress { x, y, seconds } => {
                    let view = b.coordinates(&cx).await?;
                    let p = to_native(&view, x, y).map_err(|_| ExecutionError::ContextChanged)?;
                    let p = (p.0 as f64, p.1 as f64);
                    b.input(AtomicGesture::Stroke { from: p, to: p, duration: Duration::from_secs_f64(seconds) }, &cx)
                        .await?;
                    Ok(text(ictl_l10n::trf!("已长按 ({x:.0}, {y:.0})", "Long-pressed ({x:.0}, {y:.0})")))
                }
                Request::Swipe { from, to, seconds, .. } => {
                    let view = b.coordinates(&cx).await?;
                    let a = to_native(&view, from.0, from.1).map_err(|_| ExecutionError::ContextChanged)?;
                    let z = to_native(&view, to.0, to.1).map_err(|_| ExecutionError::ContextChanged)?;
                    b.input(
                        AtomicGesture::Stroke {
                            from: (a.0 as f64, a.1 as f64),
                            to: (z.0 as f64, z.1 as f64),
                            duration: Duration::from_secs_f64(if seconds > 0. { seconds } else { 0.3 }),
                        },
                        &cx,
                    )
                    .await?;
                    b.settle(400, true, &cx).await?;
                    Ok(Response::text_with(
                        ictl_l10n::trf!(
                            "已滑动 ({:.0},{:.0}) → ({:.0},{:.0})",
                            "Swiped ({:.0},{:.0}) → ({:.0},{:.0})",
                            from.0,
                            from.1,
                            to.0,
                            to.1
                        ),
                        Outcome { delivery: Some(b.delivery.finish()), settle: b.settle, ..Default::default() },
                    ))
                }
                Request::TapElement { text: wanted, index, scroll: search, selector, .. } => {
                    let first = b.page(&cx).await?;
                    let r = scroll::find_with_scroll(
                        &mut b,
                        first,
                        &wanted,
                        &selector,
                        index,
                        search.unwrap_or(ScrollSearch { max: 0, down: true }),
                        &cx,
                    )
                    .await?;
                    if r.scrolls + r.back > 0 {
                        b.ex.core_stopped = Some((ictl_rt::Instant::now(), r.page.xml.clone()));
                    }
                    if let Some((i, fallback)) = r.page.candidate(&wanted, &selector, index) {
                        let n = &r.page.nodes[i];
                        let (x, y) = center(n);
                        let e = element(&r.page.view, n);
                        let (vx, vy) = e.center();
                        b.input(AtomicGesture::Tap { at: (x as f64, y as f64) }, &cx).await?;
                        let note = contains_note(fallback);
                        let message = ictl_l10n::trf!(
                            "已点击 {} \"{}\" @({vx:.0},{vy:.0}){note}",
                            "Tapped {} \"{}\" @({vx:.0},{vy:.0}){note}",
                            e.kind,
                            e.label
                        );
                        Ok(if b.side.finish() == Delivery::NotSent {
                            text(message)
                        } else {
                            Response::text_with(
                                message,
                                Outcome {
                                    delivery: Some(b.target.finish()),
                                    side_effect_delivery: Some(b.side.finish()),
                                    ..Default::default()
                                },
                            )
                        })
                    } else {
                        Ok(Response::text_with(
                            ictl_l10n::trf!(
                                "没找到包含 \"{wanted}\" 的元素，先列一下元素或截图看看屏幕",
                                "No element with \"{wanted}\"; list the elements or take a screenshot first"
                            ),
                            Outcome {
                                tapped_nothing: true,
                                side_effect_delivery: if b.side.finish() == Delivery::NotSent {
                                    None
                                } else {
                                    Some(b.side.finish())
                                },
                                delivery: if r.scrolls + r.back > 0 { Some(Delivery::NotSent) } else { None },
                                ..Default::default()
                            },
                        ))
                    }
                }
                Request::ScrollCollect(scan) => {
                    let r = scroll::scroll_collect(&mut b, &scan, &cx).await?;
                    if r.scrolls > 0 {
                        b.ex.core_stopped = Some((ictl_rt::Instant::now(), r.page.xml.clone()));
                    }
                    let matched = if r.reason == ScrollStop::Found {
                        r.page
                            .nodes
                            .iter()
                            .find(|n| {
                                !n.editable()
                                    && [n.text.as_str(), n.desc.as_str(), n.id.as_str()]
                                        .iter()
                                        .any(|s| s.to_lowercase().contains(&scan.until.to_lowercase()))
                            })
                            .map(|n| {
                                Box::new(ictl_protocol::ScrollMatch {
                                    element: element(&r.page.view, n),
                                    point: element(&r.page.view, n).center(),
                                })
                            })
                    } else {
                        None
                    };
                    Ok(Response::Text {
                        text: ictl_l10n::trf!(
                            "滑动 {} 次，收集 {} 行",
                            "Scrolled {} times, collected {} rows",
                            r.scrolls,
                            r.rows.len()
                        ),
                        outcome: Some(Outcome { delivery: Some(b.delivery.finish()), ..Default::default() }),
                        data: Some(Data::ScrollCollection {
                            stop_reason: r.reason,
                            scrolls: r.scrolls,
                            rows: r.rows,
                            matched,
                        }),
                    })
                }
                _ => unreachable!(),
            }
        }
        .await;
        match result {
            Ok(r) => r,
            Err(e) => {
                let delivery = if is_search { b.target.finish() } else { b.delivery.finish() };
                let unknown = b.ex.core_input_unknown;
                let mut response = error(b.ex, code(&e, unknown), delivery, b.stage);
                if let Response::Error { error: Some(error), .. } = &mut response {
                    error.side_effect_delivery =
                        if b.side.finish() == Delivery::NotSent { None } else { Some(b.side.finish()) };
                }
                response
            }
        }
    }
}
