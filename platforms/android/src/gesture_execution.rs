//! Android mechanisms for shared atomic gestures, evidence settle and scroll traversal.
use super::*;
use phone_use_execution::{
    context::{DeliveryTracker, ExecutionContext, ExecutionError, LocalFuture, RuntimeClock},
    gesture::{self, AtomicGesture, AtomicGestureBackend, CleanupPermit, ContactRelease},
    model::{DeviceBackend, Knowledge, ObservationStamp, Snapshot, SnapshotQuality},
    scroll::{self, ScrollBackend, ScrollPage, ViewportFingerprint},
    selector::{MatchPurpose, rank_matches},
    settle::{self, EvidenceSource, SettlePolicy, StabilityEvidence},
};
use phone_use_protocol::{
    ErrorCode, ScrollCollect, ScrollStop, SettleOutcome, SettleReason, SettleScope, SettleStatus,
};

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
    format!("{:?}", (&n.id, &n.raw_type, if n.editable() { "" } else { &n.text }, &n.desc, &n.package, &n.window_key))
}
fn track_node(n: &UiNode) -> phone_use_execution::identity::TrackNode {
    phone_use_execution::identity::TrackNode { identifier: n.id.clone(), key: key(n) }
}
impl Page {
    fn candidate(&self, text: &str, selector: &ElementSelector, index: usize) -> Option<(usize, bool)> {
        let found = rank_matches(&self.snapshot, text, selector, MatchPurpose::Tap).ok()?;
        Some((*found.indices.get(index)?, found.fallback))
    }
    fn visible_rows(&self, down: bool) -> Vec<&UiNode> {
        let mut rows: Vec<_> = self
            .nodes
            .iter()
            .filter(|n| !n.editable() && listed(n) && (!n.text.is_empty() || !n.desc.is_empty()))
            .collect();
        rows.sort_by(|a, b| {
            let a_y = (a.y + a.bottom) / 2.;
            let b_y = (b.y + b.bottom) / 2.;
            (if down { a_y.total_cmp(&b_y) } else { b_y.total_cmp(&a_y) }).then(a.x.total_cmp(&b.x))
        });
        rows
    }
}
impl Page {
    fn collection_rows<'a>(&'a self, before: Option<&Self>, scan: &ScrollCollect) -> Vec<&'a UiNode> {
        let page = self.visible_rows(scan.down);
        let old = before.map(|p| p.visible_rows(scan.down)).unwrap_or_default();
        let evidence = |rows: &[&UiNode]| {
            rows.iter()
                .map(|n| phone_use_execution::collection::Row { key: key(n), bounds: [n.x, n.y, n.right, n.bottom] })
                .collect::<Vec<_>>()
        };
        phone_use_execution::collection::new_indices(&evidence(&old), &evidence(&page))
            .into_iter()
            .map(|i| page[i])
            .collect()
    }
}

impl ScrollPage for Page {
    type Row = phone_use_protocol::ScrollRow;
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
        if !phone_use_execution::identity::unique_target(&self.nodes.iter().map(track_node).collect::<Vec<_>>(), i) {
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
        let moving = self.collection_rows(before, scan);
        let filter = scan.filter.to_lowercase();
        moving
            .iter()
            .filter(|n| {
                filter.is_empty()
                    || [n.text.as_str(), n.desc.as_str(), n.id.as_str(), n.kind.as_str()]
                        .iter()
                        .any(|s| s.to_lowercase().contains(&filter))
            })
            .map(|n| phone_use_protocol::ScrollRow {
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
    fn identity_frame(&self, at: Duration) -> Option<phone_use_execution::identity::IdentityFrame> {
        Some(phone_use_execution::identity::IdentityFrame {
            context: self.context_identity()?,
            revision: self.snapshot.stamp.revision,
            at,
            nodes: self.nodes.iter().map(track_node).collect(),
        })
    }
    fn target_index(&self, text: &str, selector: &ElementSelector, index: usize) -> Option<usize> {
        self.candidate(text, selector, index).map(|(i, _)| i)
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
    scoped_pixels: bool,
    visual_anchor: Option<((u32, u32), Vec<u8>, u64)>,
    capture_sequence: u64,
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
            scoped_pixels: false,
            visual_anchor: None,
            capture_sequence: 0,
        }
    }
    async fn read_window(&self, cx: &ExecutionContext<'_>) -> std::result::Result<String, ExecutionError> {
        if self.ex.shell.requires_live_geometry() {
            cx.checkpoint()?;
            let start = phone_use_runtime::Instant::now();
            let result = cx
                .run(async {
                    guarded_window(&self.ex.shell, DISPLAY.min(cx.remaining()))
                        .await
                        .map_err(|e| ExecutionError::Backend(e.to_string()))?
                        .ok_or(ExecutionError::ContextChanged)
                })
                .await;
            self.ex.time("dumpsys", start);
            return result;
        }
        let out = self.ex.core_read(FOCUS, DISPLAY, cx).await?;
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
        // Once the display is mapped, its live viewport and the current
        // window are independent reads. Await both before any input. Keep
        // first-use discovery sequential when it might need a screenshot.
        let (view, window) = if self.ex.view.is_some() && self.window.is_none() {
            let (geometry, focus) = futures_util::future::join(self.ex.core_view(cx), self.read_window(cx)).await;
            cx.checkpoint()?;
            (geometry.map_err(|_| unavailable())?, Some(focus?))
        } else {
            (self.ex.core_view(cx).await.map_err(|_| unavailable())?, None)
        };
        if self.ex.view.is_some_and(|old| !old.shows(&view.display())) {
            return Err(ExecutionError::ContextChanged);
        }
        self.ex.view = Some(view);
        self.frozen = Some(view.display());
        if self.window.is_none() {
            self.window = Some(match window {
                Some(w) => w,
                None => self.read_window(cx).await?,
            });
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
        } else if self.scoped_pixels {
            SettlePolicy::observation(Duration::from_millis(max), automatic)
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
            self.ex.core_settle_cache = Some((phone_use_runtime::Instant::now(), out));
        }
        Ok(out)
    }
}
impl<S: Shell, I: Images> Backend<'_, S, I> {
    async fn settle_tree(
        &mut self,
        automatic: bool,
        cx: &ExecutionContext<'_>,
    ) -> std::result::Result<SettleOutcome, ExecutionError> {
        let mut samples = 0;
        let mut previous: Option<Page> = None;
        let result = async {
            loop {
                // Observation may span launch/window transitions. Each sample remains window-bound;
                // only two complete samples with the same context can establish stability below.
                self.window = None;
                self.page = None;
                let page = match cx.run(self.page(cx)).await {
                    Ok(page) => page,
                    Err(ExecutionError::ContextChanged) => {
                        // The foreground changed during this dump: discard the torn sample and its anchor.
                        previous = None;
                        cx.sleep(Duration::from_millis(250)).await?;
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                samples += 1;
                if let Some(old) = &previous
                    && old.context_identity() == page.context_identity()
                    && page.fingerprint().is_some()
                    && old.fingerprint() == page.fingerprint()
                {
                    return Ok::<_, ExecutionError>(page);
                }
                previous = Some(page);
                cx.sleep(Duration::from_millis(250)).await?;
            }
        }
        .await;
        let out = match result {
            Ok(page) => {
                // This is newer than a text verification snapshot; follow-up elements must use it.
                self.ex.core_text_snapshot = None;
                self.ex.core_stopped = Some((phone_use_runtime::Instant::now(), page.xml));
                SettleOutcome { status: SettleStatus::Stable, reason: None, scope: Some(SettleScope::Tree), samples }
            }
            Err(ExecutionError::BudgetExhausted) => SettleOutcome {
                status: if automatic { SettleStatus::Unverified } else { SettleStatus::TimedOut },
                reason: Some(SettleReason::BudgetExceeded),
                scope: Some(SettleScope::Tree),
                samples,
            },
            Err(e) => return Err(e),
        };
        self.ex.core_settle_cache = Some((phone_use_runtime::Instant::now(), out));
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
            if !self.ex.shell.gesture_current_at(self.window.as_deref(), intent, self.frozen) {
                return Err(ExecutionError::ContextChanged);
            }
            self.ex.core_stopped = None;
            self.ex.core_text_snapshot = None;
            self.ex.core_settle_cache = None;
            phone_use_execution::control::input_boundary().map_err(|_| ExecutionError::ContextChanged)?;
            self.stage = FailureStage::Send;
            self.last_delivery = Delivery::Unknown;
            // Persist possible contact ownership before the send, even if an embedding host wrongly drops us.
            self.ex.core_input_unknown = true;
            let out = self.ex.shell.gesture_at(intent, self.frozen, &command, SHELL.min(cx.remaining())).await;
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
        let sources = self.ex.images.stability_sources();
        if self.scoped_pixels && sources.is_empty() { vec![EvidenceSource::Screenshot] } else { sources }
    }
    fn stability_probe<'a>(
        &'a mut self,
        source: EvidenceSource,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<Option<StabilityEvidence>, ExecutionError>> {
        Box::pin(async move {
            let p = match cx.run(async { self.ex.images.stability_pixels().await.map_err(|_| unavailable()) }).await? {
                Some(p) => p,
                None if self.scoped_pixels && source == EvidenceSource::Screenshot => {
                    let bytes = cx
                        .run(async {
                            self.ex.shell.exec("screencap -p", cx.remaining()).await.map_err(|_| unavailable())
                        })
                        .await?;
                    let bitmap =
                        cx.run(async { self.ex.images.decode(bytes).await.map_err(|_| unavailable()) }).await?;
                    let (width, height) = self.ex.images.size(&bitmap);
                    let rgba = self.ex.images.rgba(&bitmap).ok_or(ExecutionError::NoCheapEvidence)?;
                    self.capture_sequence += 1;
                    crate::PixelEvidence {
                        width,
                        height,
                        rgba,
                        sequence: self.capture_sequence,
                        source_epoch: 0,
                        age: Duration::ZERO,
                        geometry: None,
                        source,
                    }
                }
                None => return Ok(None),
            };
            if p.source != source || p.age > cx.now() {
                return Ok(None);
            }
            let geometry = p.geometry.map(|d| (d.width.to_bits(), d.height.to_bits(), d.orientation, p.source_epoch));
            if self.pixel_geometry != geometry {
                self.pixel_generation += 1;
                self.pixel_geometry = geometry;
            }
            let raw = settle::pixel_fingerprint(p.width, p.height, &p.rgba).ok_or_else(unavailable)?;
            let thumb = phone_use_perception::imaging::thumbnail_rgba(p.width, p.height, &p.rgba);
            let dimensions = (p.width, p.height);
            let fingerprint = match &self.visual_anchor {
                Some((size, anchor, hash))
                    if self.scoped_pixels
                        && *size == dimensions
                        && phone_use_perception::imaging::thumb_diff(anchor, &thumb)
                            < phone_use_perception::settle::VISUAL_STILL =>
                {
                    *hash
                }
                _ => {
                    self.visual_anchor = Some((dimensions, thumb, raw));
                    raw
                }
            };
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
    fn landing_budget(&self) -> Duration {
        Duration::from_secs(10)
    }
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
            // The traversal immediately confirms landing with two full trees.
            // A cheap 400ms probe here adds no evidence used by the traversal.
            Ok(())
        })
    }
}
fn error(ex: &mut impl TraceOwner, code: ErrorCode, delivery: Delivery, stage: FailureStage) -> Response {
    let error = phone_use_protocol::ExecutionError::new(code, delivery, stage, ex.trace());
    let message = if code == ErrorCode::ContextChanged {
        phone_use_l10n::tr!(
            "屏幕方向、窗口或目标已变化，请重新观察",
            "The screen turned or the window/target changed; refresh before input"
        )
    } else {
        phone_use_l10n::tr!(
            "动作未完成，请观察屏幕后再操作；不会自动重发",
            "Action did not complete; inspect the screen before continuing. Input is not retried"
        )
    };
    Response::Error {
        message: message.into(),
        retry_as_gesture: false,
        failure: Some(phone_use_protocol::ActionFailure { delivery, stage }),
        error: Some(Box::new(error)),
    }
}
trait TraceOwner {
    fn trace(&mut self) -> phone_use_protocol::TraceContext;
}
impl<S, I> TraceOwner for AndroidExecutor<S, I> {
    fn trace(&mut self) -> phone_use_protocol::TraceContext {
        self.core_trace.take().map(|t| *t).unwrap_or_else(|| {
            let id = format!("{:016x}", core::next_device_epoch());
            phone_use_protocol::TraceContext {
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
        // The default follow-up must fit two slow ADB reads, including an initial multi-window probe.
        // Custom limits and unscoped automatic settle retain their existing bounds.
        let req = match req {
            Request::Settle { max_ms: 1500, automatic: true, scope: Some(scope) } => {
                Request::Settle { max_ms: 10000, automatic: true, scope: Some(scope) }
            }
            req => req,
        };
        let budget = match &req {
            Request::Settle { max_ms, scope: Some(_), .. } => Duration::from_millis((*max_ms).clamp(1, 30000)),
            Request::Settle { max_ms, automatic: true, .. } => Duration::from_millis((*max_ms).clamp(1, 400)),
            Request::Settle { max_ms, .. } => Duration::from_millis((*max_ms).clamp(1, 30000)),
            // Search may return to an earlier partial match: reserve both forward and return strokes.
            Request::TapElement { scroll: Some(s), .. } => Duration::from_secs(u64::from(s.max) * 28 + 12),
            Request::ScrollCollect(s) => Duration::from_secs(u64::from(s.max_scrolls) * 14 + 12),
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
                Request::Settle { max_ms, automatic, scope } => {
                    b.scoped_pixels = scope == Some(SettleScope::Pixels);
                    let cached = b.ex.core_settle_cache.take().filter(|(at, _)| at.elapsed() <= Duration::from_secs(1));
                    let out = if max_ms > 0
                        && scope != Some(SettleScope::Pixels)
                        && b.ex.core_stopped.as_ref().is_some_and(|(at, _)| at.elapsed() <= Duration::from_secs(1))
                    {
                        SettleOutcome {
                            status: SettleStatus::Stable,
                            reason: None,
                            scope: Some(SettleScope::Tree),
                            samples: 2,
                        }
                    } else if max_ms > 0
                        && automatic
                        && cached.is_some_and(|(_, out)| scope.is_none() || out.scope == scope)
                    {
                        cached.unwrap().1
                    } else if max_ms > 0 && scope == Some(SettleScope::Tree) {
                        b.settle_tree(automatic, &cx).await?
                    } else {
                        b.settle(max_ms, automatic, &cx).await?
                    };
                    let msg = if out.status == SettleStatus::Stable {
                        phone_use_l10n::tr!(
                            "画面已稳定（仅限已核验的证据范围）",
                            "Screen stable within the evidence scope"
                        )
                    } else {
                        phone_use_l10n::tr!("尚未确认画面稳定", "Screen stability unverified")
                    };
                    Ok(Response::text_with(msg, Outcome { settle: Some(out), ..Default::default() }))
                }
                Request::Tap { x, y, count } => {
                    let view = b.coordinates(&cx).await?;
                    let (nx, ny) = to_native(&view, x, y).map_err(|_| ExecutionError::ContextChanged)?;
                    for _ in 0..count {
                        b.input(AtomicGesture::Tap { at: (nx as f64, ny as f64) }, &cx).await?;
                    }
                    Ok(Response::text_with(
                        phone_use_l10n::trf!("已点击 ({x:.0}, {y:.0})", "Tapped ({x:.0}, {y:.0})"),
                        Outcome { delivery: Some(b.delivery.finish()), ..Default::default() },
                    ))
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
                    Ok(text(phone_use_l10n::trf!("已依次点击 {} 个点", "Tapped {} points in turn", points.len())))
                }
                Request::LongPress { x, y, seconds } => {
                    let view = b.coordinates(&cx).await?;
                    let p = to_native(&view, x, y).map_err(|_| ExecutionError::ContextChanged)?;
                    let p = (p.0 as f64, p.1 as f64);
                    b.input(AtomicGesture::Stroke { from: p, to: p, duration: Duration::from_secs_f64(seconds) }, &cx)
                        .await?;
                    Ok(text(phone_use_l10n::trf!("已长按 ({x:.0}, {y:.0})", "Long-pressed ({x:.0}, {y:.0})")))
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
                        phone_use_l10n::trf!(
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
                        b.ex.core_stopped = Some((phone_use_runtime::Instant::now(), r.page.xml.clone()));
                    }
                    if let Some((i, fallback)) = r.page.candidate(&wanted, &selector, index) {
                        let n = &r.page.nodes[i];
                        let (x, y) = center(n);
                        let e = element(&r.page.view, n);
                        let (vx, vy) = e.center();
                        b.input(AtomicGesture::Tap { at: (x as f64, y as f64) }, &cx).await?;
                        let note = contains_note(fallback);
                        let message = phone_use_l10n::trf!(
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
                            phone_use_l10n::trf!(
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
                        b.ex.core_stopped = Some((phone_use_runtime::Instant::now(), r.page.xml.clone()));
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
                                Box::new(phone_use_protocol::ScrollMatch {
                                    element: element(&r.page.view, n),
                                    point: element(&r.page.view, n).center(),
                                })
                            })
                    } else {
                        None
                    };
                    Ok(Response::Text {
                        text: phone_use_l10n::trf!(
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
                if !unknown
                    && b.delivery.finish() == Delivery::Sent
                    && let Response::Error { error: Some(error), .. } = &mut response
                {
                    // Every issued primitive has a completed release receipt, including search swipes.
                    error.reason = Some(phone_use_execution::control::CONTACT_RELEASED.into());
                }
                response
            }
        }
    }
}
