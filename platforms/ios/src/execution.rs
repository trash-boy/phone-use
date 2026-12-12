//! iOS mechanism adapters retain Tree hit protection; traversal, wait and evidence budgets belong to core.
use crate::{
    abort::InputContext,
    error::{Error, Result},
    search,
};
use phone_use_execution::{
    context::{ExecutionContext, ExecutionError, LocalFuture, RuntimeClock, TraceContext},
    model::{
        DeviceBackend, Knowledge, NodeKey, ObservationStamp, Rect, SensitiveValue, Snapshot, SnapshotQuality, UiNode,
    },
    scroll::{self, ScrollBackend, ScrollPage, ViewportFingerprint},
    settle::{self, SettlePolicy},
    wait,
};
use phone_use_perception::observe;
use phone_use_protocol::{Data, ElementSelector, FailureStage, ScrollCollect, ScrollSearch, ScrollStop};
use phone_use_ui::{Element, TapPoint, Tree};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

pub type SearchPoints = ((f64, f64), (f64, f64));

/// Shared low-inertia search geometry; end probes travel one quarter as far.
pub fn search_points(
    size: phone_use_ios_device::ScreenSize,
    down: bool,
    x: Option<f64>,
    small: bool,
) -> std::result::Result<SearchPoints, ExecutionError> {
    if x.is_some_and(|x| !x.is_finite() || x < 0. || x > size.width) {
        return Err(ExecutionError::Backend("x outside screen".into()));
    }
    let (mut from, mut to) = search::search_stroke(size.width, size.height, down);
    if small {
        to.1 = from.1 + (to.1 - from.1) * 0.25;
    }
    if let Some(x) = x {
        from.0 = x;
        to.0 = x;
    }
    Ok((from, to))
}

/// A prepared, authorized atomic WDA gesture. Both hosts await its bounded receipt through cancellation.
/// Callers do readiness/settings and recheck scope before this send; no session recovery or replay is allowed.
pub async fn wda_gesture<T: phone_use_ios_wda::http::Transport>(
    client: &mut phone_use_ios_wda::WdaClient<T>,
    input: &InputContext,
    state: &mut CoreState,
    steps: &[phone_use_ios_wda::client::PointerStep],
    cx: &ExecutionContext<'_>,
) -> std::result::Result<(), ExecutionError> {
    cx.checkpoint()?;
    let generation = client
        .prepared_session_generation()
        .ok_or_else(|| ExecutionError::Backend("Gesture session not prepared".into()))?;
    input.before_send().map_err(|e| ExecutionError::Backend(e.to_string()))?;
    let budget = cx.remaining().min(Duration::from_millis(2500));
    let result = phone_use_runtime::time::timeout(budget, client.actions_once(steps, generation, budget)).await;
    match result {
        Ok(Ok(())) => {
            input.sent();
            cx.checkpoint()
        }
        Ok(Err(phone_use_ios_wda::WdaError::BeforeInput(_) | phone_use_ios_wda::WdaError::Unavailable(_))) => {
            input.not_sent();
            Err(ExecutionError::BeforeSend(Box::new(ExecutionError::ContextChanged)))
        }
        _ => {
            input.unknown();
            state.release_unknown = true;
            Err(ExecutionError::Backend(
                phone_use_l10n::tr!(
                    "WDA 手势释放状态未知；请重连并核对屏幕",
                    "WDA gesture release unknown; reconnect and inspect the screen"
                )
                .into(),
            ))
        }
    }
}

/// Native hosts retain discovery/process caches; both routes project the same AX sample here.
pub fn native_page(
    state: &mut CoreState,
    source: &phone_use_ui::Source,
    size: phone_use_ios_device::ScreenSize,
    sample: &phone_use_ios_device::ax::AxScreen,
    cover: Knowledge<bool>,
) -> Page {
    let mut tree = Tree::of(source, size);
    crate::device::apply_completeness(&mut tree, sample);
    tree.app_pid = Some(sample.app_pid);
    let mut page = state.page(tree, cover, Some(format!("pid:{}", sample.app_pid)));
    page.observation = Tree::of_structural(source, size);
    crate::device::apply_completeness(&mut page.observation, sample);
    page.tree = page.observation.clone();
    page
}

/// One WDA source plus foreground/cover evidence, shared by browser and daemon host adapters.
/// The caller bounds the whole read and owns unlock, cancellation transport and cache publication.
pub async fn read_wda_page<T: phone_use_ios_wda::http::Transport>(
    client: &mut phone_use_ios_wda::WdaClient<T>,
    state: &mut CoreState,
    verify_cover: bool,
) -> std::result::Result<Page, ExecutionError> {
    wda_page(client, state, verify_cover, false).await
}
/// Wait matching uses the Application in this source as an observation identity. Host scope
/// authorization still checks the bundle ID independently; scroll identity retains bundle IDs.
pub async fn read_wda_wait_page<T: phone_use_ios_wda::http::Transport>(
    client: &mut phone_use_ios_wda::WdaClient<T>,
    state: &mut CoreState,
    verify_cover: bool,
) -> std::result::Result<Page, ExecutionError> {
    wda_page(client, state, verify_cover, true).await
}
async fn wda_page<T: phone_use_ios_wda::http::Transport>(
    client: &mut phone_use_ios_wda::WdaClient<T>,
    state: &mut CoreState,
    verify_cover: bool,
    reuse_foreground: bool,
) -> std::result::Result<Page, ExecutionError> {
    let backend_error = |e: phone_use_ios_wda::WdaError| ExecutionError::Backend(e.to_string());
    let (tree, source, view) = client.tree_source().await.map_err(backend_error)?;
    // WDA's Application root identifies the foreground in this very snapshot. It is an
    // observation identity, never a bundle ID for host scope authorization (recheck owns that).
    // Missing/ambiguous roots still require WDA's independent foreground query.
    let mut pending: Vec<_> = source.roots.iter().collect();
    let mut apps = Vec::new();
    while let Some(node) = pending.pop() {
        if node.kind == "Application" {
            apps.push(node);
        }
        pending.extend(&node.children);
    }
    let (foreground, springboard) = if reuse_foreground
        && let [app] = apps.as_slice()
        && !app.name.is_empty()
    {
        (format!("source-app:{}", app.name), app.name == "SpringBoard")
    } else {
        let app = client.active_app().await.map_err(backend_error)?;
        let springboard = app == phone_use_ios_wda::client::SPRINGBOARD;
        (app, springboard)
    };
    let visible_cover = observe::cover(&source, springboard, &tree);
    let cover = match visible_cover {
        observe::Cover::Locked => return Err(ExecutionError::Backend(observe::wait_locked())),
        observe::Cover::Other => Knowledge::Unknown,
        observe::Cover::None if foreground.is_empty() => Knowledge::Unknown,
        observe::Cover::None if verify_cover => {
            // Still ask the lightweight lock endpoint for absence. Reuse this source for
            // stale-WDA/cover reconciliation instead of fetching activeAppInfo + source again.
            match client.wda_reports_locked().await {
                Ok(false) => Knowledge::Known(false),
                Ok(true) => return Err(ExecutionError::Backend(observe::wait_locked())),
                Err(_) => Knowledge::Unknown,
            }
        }
        observe::Cover::None => Knowledge::Known(false),
    };
    let mut observation = Tree::of_structural(&source, view);
    observation.incomplete |= tree.incomplete;
    let mut page =
        state.page(tree, cover, Some(format!("{foreground}:wda-generation:{}", client.session_generation())));
    page.tree = observation.clone();
    page.observation = observation;
    Ok(page)
}

/// These requests own their preparation/readiness budget; global prepare must not run first.
pub(crate) fn owns_budget(req: &phone_use_protocol::Request) -> bool {
    matches!(
        req,
        phone_use_protocol::Request::WaitFor { .. }
            | phone_use_protocol::Request::TypeText { .. }
            | phone_use_protocol::Request::ReplaceText { .. }
            | phone_use_protocol::Request::WaitForDisappearance { .. }
            | phone_use_protocol::Request::Settle { .. }
            | phone_use_protocol::Request::ScrollCollect(_)
            | phone_use_protocol::Request::TapElement { .. }
    )
}

pub struct CoreState {
    pub release_unknown: bool,
    stamp: ObservationStamp,
    geometry: Option<(u64, u64)>,
    pub settle: Option<phone_use_protocol::SettleOutcome>,
    pub stopped: Option<(phone_use_runtime::Instant, Tree, phone_use_protocol::SettleOutcome)>,
    pub text_readback: Option<(phone_use_runtime::Instant, Tree)>,
    probe_sequence: u64,
    probe_dimensions: Option<(u32, u32)>,
}
impl Default for CoreState {
    fn default() -> Self {
        static EPOCH: AtomicU64 = AtomicU64::new(1);
        Self {
            release_unknown: false,
            stamp: ObservationStamp { device_epoch: EPOCH.fetch_add(1, Ordering::Relaxed), ..Default::default() },
            geometry: None,
            settle: None,
            stopped: None,
            text_readback: None,
            probe_sequence: 0,
            probe_dimensions: None,
        }
    }
}
impl CoreState {
    /// Human reconciliation or confirmed teardown of the old injection channel, never a mere observation.
    pub fn reconcile_input(&mut self) {
        self.release_unknown = false;
        self.settle = None;
        self.invalidate();
    }
    pub fn text_epoch(&self) -> u64 {
        self.stamp.device_epoch
    }
    pub fn invalidate(&mut self) {
        self.stamp.device_epoch += 1;
        self.geometry = None;
        self.stopped = None;
        self.text_readback = None;
    }
    pub fn page(&mut self, tree: Tree, cover: Knowledge<bool>, foreground: Option<String>) -> Page {
        let geometry = tree.screen.map(|s| (s.width.to_bits(), s.height.to_bits()));
        if self.geometry != geometry {
            self.stamp.geometry_generation += 1;
            self.geometry = geometry;
        }
        self.stamp.revision += 1;
        Page { observation: tree.clone(), tree, cover, foreground, stamp: self.stamp }
    }
}
#[derive(Clone)]
pub struct Page {
    pub tree: Tree,
    pub observation: Tree,
    pub cover: Knowledge<bool>,
    pub foreground: Option<String>,
    pub stamp: ObservationStamp,
}
fn key(e: &Element) -> String {
    format!("{:?}", (&e.kind, &e.name, &e.label, &e.value))
}
fn track_node(e: &Element) -> phone_use_execution::identity::TrackNode {
    phone_use_execution::identity::TrackNode {
        // AX and WDA can synthesize name from label. That is not identifier evidence.
        identifier: if e.name == e.label { String::new() } else { e.name.clone() },
        key: key(e),
    }
}
impl ScrollPage for Page {
    type Row = Element;
    fn context_identity(&self) -> Option<String> {
        Some(format!(
            "{}:{}:{}:{}:{:?}",
            self.foreground.as_ref()?,
            self.stamp.device_epoch,
            self.stamp.control_generation,
            self.stamp.geometry_generation,
            self.tree.screen?
        ))
    }
    fn fingerprint(&self) -> Option<ViewportFingerprint> {
        if self.tree.incomplete
            || self.tree.loading
            || self.tree.elements.is_empty()
            || self.cover != Knowledge::Known(false)
        {
            return None;
        }
        let foreground = self.foreground.as_ref()?;
        let screen = self.tree.screen?;
        let mut rows = vec![format!(
            "{foreground}:{}:{}:{}:{screen:?}",
            self.stamp.device_epoch, self.stamp.control_generation, self.stamp.geometry_generation
        )];
        rows.extend(
            crate::scroll::visible_page(&self.tree, true)
                .into_iter()
                .map(|e| format!("{}:{:?}:{:?}:{:?}", key(e), e.center, e.size, e.visible)),
        );
        Some(ViewportFingerprint(rows))
    }
    fn reachable(&self, text: &str, selector: &ElementSelector, index: usize, exact: bool) -> bool {
        let mut selector = selector.clone();
        if exact && selector.mode == phone_use_protocol::MatchMode::Auto {
            selector.mode = phone_use_protocol::MatchMode::Exact;
        }
        ranked_elements(&self.tree, text, &selector).is_ok_and(|v| v.get(index).is_some())
    }
    fn target_identity(&self, text: &str, selector: &ElementSelector, index: usize) -> Option<String> {
        self.fingerprint()?;
        let candidates = ranked_elements(&self.tree, text, selector).ok()?;
        let e = *candidates.get(index)?;
        let identity = key(e);
        let at = self.tree.elements.iter().position(|other| std::ptr::eq(e, other))?;
        if !phone_use_execution::identity::unique_target(
            &self.tree.elements.iter().map(track_node).collect::<Vec<_>>(),
            at,
        ) {
            return None;
        }
        Some(format!(
            "{:?}:{identity}:{:?}:{:?}:{:?}",
            self.foreground,
            e.visible,
            at.checked_sub(1).map(|i| key(&self.tree.elements[i])),
            self.tree.elements.get(at + 1).map(key)
        ))
    }
    fn target_geometry(&self, text: &str, selector: &ElementSelector, index: usize) -> Option<[i64; 4]> {
        let candidates = ranked_elements(&self.tree, text, selector).ok()?;
        let e = candidates.get(index)?;
        Some([e.center.0, e.center.1, e.size.0, e.size.1])
    }
    fn rows(&self, before: Option<&Self>, scan: &ScrollCollect) -> Vec<Element> {
        let before = before.map(|p| crate::scroll::collection_page(&p.tree, scan.down)).unwrap_or_default();
        crate::scroll::new_rows_core(&before, &crate::scroll::collection_page(&self.tree, scan.down))
            .unwrap_or_default()
            .into_iter()
            .filter(|e| e.matches_filter(&scan.filter.to_lowercase()))
            .cloned()
            .collect()
    }
    fn contains(&self, scan: &ScrollCollect) -> bool {
        crate::scroll::visible_match(&crate::scroll::collection_page(&self.tree, scan.down), &scan.until.to_lowercase())
            .is_some()
    }
    fn identity_frame(&self, at: Duration) -> Option<phone_use_execution::identity::IdentityFrame> {
        Some(phone_use_execution::identity::IdentityFrame {
            context: self.context_identity()?,
            revision: self.stamp.revision,
            at,
            nodes: self.tree.elements.iter().map(track_node).collect(),
        })
    }
    fn target_index(&self, text: &str, selector: &ElementSelector, index: usize) -> Option<usize> {
        let e = *ranked_elements(&self.tree, text, selector).ok()?.get(index)?;
        self.tree.elements.iter().position(|other| std::ptr::eq(e, other))
    }
}

pub(crate) fn snapshot(page: &Page, at: Duration) -> Snapshot {
    Snapshot {
        stamp: page.stamp,
        captured_at: at,
        raw_node_count: page.observation.raw_node_count,
        quality: if page.tree.incomplete { SnapshotQuality::Partial } else { SnapshotQuality::Complete },
        full_screen_cover: page.cover,
        nodes: page
            .observation
            .elements
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let editable = matches!(e.kind.as_str(), "TextField" | "SecureTextField" | "TextView" | "SearchField");
                UiNode {
                    key: NodeKey(i as u32),
                    order: i as u32,
                    role: None,
                    raw_type: format!("XCUIElementType{}", e.kind),
                    type_aliases: vec![e.kind.clone()],
                    label: Some(e.label.clone()),
                    value: (!e.value.is_empty()).then(|| SensitiveValue::new(e.value.clone())),
                    description: None,
                    identifier: (!e.name.is_empty()).then(|| e.name.clone()),
                    identifier_aliases: vec![],
                    editable: Knowledge::Known(editable),
                    enabled: Knowledge::Unknown,
                    visible: Knowledge::Known(true),
                    covered: if matches!(page.observation.tap_point(e), TapPoint::Covered { .. }) {
                        Knowledge::Known(true)
                    } else {
                        Knowledge::Unknown
                    },
                    bounds: Rect { x: e.visible.x, y: e.visible.y, width: e.visible.w, height: e.visible.h },
                }
            })
            .collect(),
    }
}
/// Mechanism and host services injected into the same iOS backend in browser and daemon.
/// Futures stay local. Discovery, connection ownership and cache publication belong to the host.
/// The default hooks preserve the browser's manual-unlock behavior in its mechanism adapter.
pub trait Host {
    fn cheap_stability_sources(&self) -> Vec<settle::EvidenceSource> {
        vec![]
    }
    fn probe_cheap_image<'a>(
        &'a mut self,
        _cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<crate::Bitmap, ExecutionError>> {
        Box::pin(async { Err(ExecutionError::NoCheapEvidence) })
    }
    fn open_cheap_stream<'a>(
        &'a mut self,
    ) -> LocalFuture<'a, std::result::Result<Option<Box<dyn phone_use_ios_wda::mjpeg::FrameStream>>, ExecutionError>>
    {
        Box::pin(async { Ok(None) })
    }
    fn decode_cheap_frame<'a>(
        &'a mut self,
        _jpeg: &'a [u8],
    ) -> LocalFuture<'a, std::result::Result<crate::Bitmap, ExecutionError>> {
        Box::pin(async { Err(ExecutionError::NoCheapEvidence) })
    }
    fn stability_sources(&self) -> Vec<settle::EvidenceSource> {
        vec![settle::EvidenceSource::Screenshot]
    }

    fn ensure_unlocked<'a>(
        &'a mut self,
        _cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<(), ExecutionError>> {
        Box::pin(async { Ok(()) })
    }
    /// Revalidate scope/lease after preparation and before the next mechanism operation.
    fn recheck<'a>(
        &'a mut self,
        _cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<(), ExecutionError>> {
        Box::pin(async { Ok(()) })
    }

    fn input(&self) -> &InputContext;
    fn state(&mut self) -> &mut CoreState;
    fn read_page<'a>(
        &'a mut self,
        verify_cover: bool,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<Page, ExecutionError>>;
    fn read_wait_page<'a>(
        &'a mut self,
        verify_cover: bool,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<Page, ExecutionError>> {
        self.read_page(verify_cover, cx)
    }
    fn search_input<'a>(
        &'a mut self,
        down: bool,
        x: Option<f64>,
        small: bool,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<(), ExecutionError>>;
    fn capture<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<crate::Bitmap, ExecutionError>>;
    fn probe_image<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<crate::Bitmap, ExecutionError>>;
    fn keep_stopped(&mut self, tree: Tree, proof: phone_use_protocol::SettleOutcome);
}
pub struct Backend<'a, H> {
    host: &'a mut H,
    verify_cover: bool,
    last: Option<Page>,
    cheap_only: bool,
    waiting: bool,
    visual_anchor: Option<((u32, u32), Vec<u8>, u64)>,
    stream_attempted: bool,
    stream: Option<Box<dyn phone_use_ios_wda::mjpeg::FrameStream>>,
}
impl<'a, H> Backend<'a, H> {
    pub fn new(host: &'a mut H, verify_cover: bool) -> Self {
        Self {
            host,
            verify_cover,
            last: None,
            cheap_only: false,
            waiting: false,
            visual_anchor: None,
            stream_attempted: false,
            stream: None,
        }
    }
}
impl<H: Host> Backend<'_, H> {
    async fn authorize(&mut self, cx: &ExecutionContext<'_>) -> std::result::Result<(), ExecutionError> {
        cx.checkpoint()?;
        self.host.recheck(cx).await?;
        self.host.ensure_unlocked(cx).await?;
        self.host.recheck(cx).await?;
        cx.checkpoint()
    }
}
impl<H: Host> DeviceBackend for Backend<'_, H> {
    fn snapshot<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<Snapshot, ExecutionError>> {
        Box::pin(async move {
            let p = self.page(cx).await?;
            let s = snapshot(&p, cx.now());
            self.last = Some(p);
            Ok(s)
        })
    }
    fn screenshot<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<phone_use_execution::model::CapturedImage, ExecutionError>> {
        Box::pin(async move {
            self.authorize(cx).await?;
            let b = self.host.capture(cx).await?;
            Ok(phone_use_execution::model::CapturedImage {
                rgba: b.rgba,
                width: b.width,
                height: b.height,
                stamp: self.host.state().stamp,
                captured_at: cx.now(),
            })
        })
    }
    fn stability_poll_interval(&self, source: settle::EvidenceSource) -> Duration {
        // Continuous MJPEG reads provide their own cadence. Do not let queued frames age
        // in the socket, or stamp a buffered frame as a fresh observation after a sleep.
        if source == settle::EvidenceSource::Frame && self.stream.is_some() {
            Duration::ZERO
        } else {
            Duration::from_millis(100)
        }
    }
    fn stability_sources(&self) -> Vec<settle::EvidenceSource> {
        if self.cheap_only { self.host.cheap_stability_sources() } else { self.host.stability_sources() }
    }
    fn stability_probe<'a>(
        &'a mut self,
        source: settle::EvidenceSource,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<Option<settle::StabilityEvidence>, ExecutionError>> {
        Box::pin(async move {
            self.authorize(cx).await?;
            let (image, frame_metadata) = if source == settle::EvidenceSource::Frame {
                if !self.stream_attempted {
                    self.stream_attempted = true;
                    self.stream = self.host.open_cheap_stream().await?;
                }
                // Take ownership before awaiting: a timed-out partial multipart read must
                // close the stream, never resume mid-frame or reconnect in this settle.
                if let Some(mut stream) = self.stream.take() {
                    let frame = stream.next().await.map_err(|_| ExecutionError::NoCheapEvidence)?;
                    self.stream = Some(stream);
                    let image = self.host.decode_cheap_frame(&frame.jpeg).await?;
                    (image, Some((frame.sequence, frame.arrived_at)))
                } else {
                    (self.host.probe_cheap_image(cx).await?, None)
                }
            } else {
                (self.host.probe_image(cx).await?, None)
            };
            let captured_at = match frame_metadata {
                Some((_, at)) => {
                    let Some(at) = cx.now().checked_sub(at.elapsed()) else { return Ok(None) };
                    at
                }
                None => cx.now(),
            };
            let raw = settle::pixel_fingerprint(image.width, image.height, &image.rgba)
                .ok_or_else(|| ExecutionError::Backend("Invalid screenshot dimensions".into()))?;
            let thumb = phone_use_perception::imaging::thumbnail_rgba(image.width, image.height, &image.rgba);
            let dimensions = (image.width, image.height);
            // Compare against the window's anchor, not the preceding frame: slow accumulated
            // movement must not pass. Small caret/clock/status animations may remain in motion.
            let fingerprint = match &self.visual_anchor {
                Some((size, previous, hash))
                    if *size == dimensions
                        && phone_use_perception::imaging::thumb_diff(previous, &thumb)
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
            let state = self.host.state();
            let dimensions = (image.width, image.height);
            if state.probe_dimensions.is_some_and(|old| old != dimensions) {
                state.stamp.geometry_generation += 1;
                state.stopped = None;
            }
            state.probe_dimensions = Some(dimensions);
            state.probe_sequence += 1;
            Ok(Some(settle::StabilityEvidence {
                sequence: frame_metadata.map_or(state.probe_sequence, |(sequence, _)| sequence),
                captured_at,
                stamp: state.stamp,
                foreground: Knowledge::Unknown,
                fingerprint,
                reliable: true,
                loading: Knowledge::Unknown,
            }))
        })
    }
}
impl<H: Host> ScrollBackend for Backend<'_, H> {
    type Page = Page;
    fn page<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<Page, ExecutionError>> {
        Box::pin(async move {
            self.authorize(cx).await?;
            let page = if self.waiting {
                self.host.read_wait_page(self.verify_cover, cx).await?
            } else {
                self.host.read_page(self.verify_cover, cx).await?
            };
            self.host.recheck(cx).await?;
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
            self.authorize(cx).await?;
            self.host.search_input(down, x, small, cx).await
        })
    }
}
pub(crate) fn failure(host: &impl Host, error: ExecutionError) -> Error {
    Error::action(host.input().delivery(), FailureStage::Readback, error)
}
pub async fn wait<H: Host>(
    host: &mut H,
    text: &str,
    selector: &ElementSelector,
    timeout: Duration,
    disappeared: bool,
) -> Result<String> {
    let clock = RuntimeClock::default();
    let cx = ExecutionContext::new(&clock, host.input().core_cancel(), timeout);
    static OPERATION: AtomicU64 = AtomicU64::new(1);
    let id = format!("{:016x}-{:016x}", host.state().stamp.device_epoch, OPERATION.fetch_add(1, Ordering::Relaxed));
    let trace = TraceContext { trace_id: id.clone(), span_id: id.clone(), operation_id: id, ..Default::default() };
    let mut backend = Backend::new(host, disappeared);
    backend.waiting = true;
    let r = wait::wait_for(&mut backend, text, !disappeared, selector, &cx, &trace).await;
    let last = backend.last.take();
    match r.result {
        Ok(found) => {
            let desc = observe::describe_selector(text, selector);
            if disappeared {
                Ok(phone_use_l10n::trf!(
                    "已消失「{desc}」({:.1} 秒)",
                    "Disappeared: \"{desc}\" ({:.1} s)",
                    cx.now().as_secs_f64()
                ))
            } else {
                let description = last
                    .as_ref()
                    .and_then(|p| p.observation.elements.get(found.index.expect("appeared has a match")))
                    .map(Element::describe)
                    .unwrap_or_default();
                Ok(phone_use_l10n::trf!(
                    "已出现 {}({:.1} 秒)",
                    "Appeared: {} ({:.1} s)",
                    description,
                    cx.now().as_secs_f64()
                ))
            }
        }
        Err(ExecutionError::BudgetExhausted) => {
            let desc = observe::describe_selector(text, selector);
            let why = if r.evidence == wait::WaitEvidence::InsufficientEvidence {
                observe::Waited::Unread
            } else if disappeared {
                observe::Waited::Present
            } else {
                observe::Waited::NotAppeared
            };
            Err(failure(
                host,
                ExecutionError::Backend(observe::wait_timeout(&desc, !selector.is_empty(), timeout, why)),
            ))
        }
        Err(e) => Err(failure(host, e)),
    }
}
pub async fn settle<H: Host>(host: &mut H, max: Duration) -> Result<String> {
    let status = settle_policy(host, max, SettlePolicy::explicit(max), false).await?;
    Ok(settle_text(status))
}
pub async fn settle_automatic<H: Host>(host: &mut H, max: Duration) -> Result<String> {
    let budget = max.min(Duration::from_millis(400));
    let policy = if budget.is_zero() { SettlePolicy::explicit(budget) } else { SettlePolicy::automatic() };
    Ok(settle_text(settle_policy(host, budget, policy, true).await?))
}
/// Element follow-ups need two complete, stable trees, independent of visual animations.
/// Tree reads use the caller's budget (WDA /source commonly takes over 200ms).
pub async fn settle_elements<H: Host>(host: &mut H, max: Duration, automatic: bool) -> Result<String> {
    if max.is_zero() {
        return settle_automatic(host, max).await;
    }
    let clock = RuntimeClock::default();
    let cx = ExecutionContext::new(&clock, host.input().core_cancel(), max);
    let mut backend = Backend::new(host, false);
    let mut samples = 0;
    let mut previous: Option<Page> = None;
    let result = async {
        loop {
            let page = cx.run(backend.page(&cx)).await?;
            samples += 1;
            if let Some(old) = &previous
                && old.context_identity() == page.context_identity()
                && page.fingerprint().is_some()
                && old.fingerprint() == page.fingerprint()
            {
                break Ok::<_, ExecutionError>(page);
            }
            previous = Some(page);
            cx.sleep(Duration::from_millis(250)).await?;
        }
    }
    .await;
    let proof = match result {
        Ok(page) => {
            let proof = phone_use_protocol::SettleOutcome {
                status: phone_use_protocol::SettleStatus::Stable,
                scope: Some(phone_use_protocol::SettleScope::Tree),
                reason: None,
                samples,
            };
            host.keep_stopped(page.tree, proof);
            proof
        }
        Err(ExecutionError::BudgetExhausted) => phone_use_protocol::SettleOutcome {
            status: if automatic {
                phone_use_protocol::SettleStatus::Unverified
            } else {
                phone_use_protocol::SettleStatus::TimedOut
            },
            scope: Some(phone_use_protocol::SettleScope::Tree),
            reason: Some(phone_use_protocol::SettleReason::BudgetExceeded),
            samples,
        },
        Err(e) => return Err(failure(host, e)),
    };
    host.state().settle = Some(proof);
    Ok(settle_text(proof))
}
fn settle_text(proof: phone_use_protocol::SettleOutcome) -> String {
    use phone_use_protocol::{SettleScope, SettleStatus};
    match (proof.status, proof.scope) {
        (SettleStatus::Stable, Some(SettleScope::Pixels)) => {
            phone_use_l10n::tr!("画面已停止变化", "The picture has stopped changing").into()
        }
        (SettleStatus::Stable, Some(SettleScope::Tree)) => phone_use_l10n::tr!(
            "元素树已稳定（画面可能仍在播放或变化）",
            "The element tree is stable (the picture may still be moving)"
        )
        .into(),
        (_, Some(SettleScope::Tree)) => phone_use_l10n::tr!(
            "未能在等待预算内确认元素树稳定",
            "Could not confirm a stable element tree within the wait budget"
        )
        .into(),
        _ => phone_use_l10n::tr!(
            "未能在等待预算内确认画面稳定",
            "Could not confirm a stable picture within the wait budget"
        )
        .into(),
    }
}
fn outcome(report: &settle::SettleReport) -> phone_use_protocol::SettleOutcome {
    use phone_use_protocol::{SettleOutcome, SettleReason, SettleScope, SettleStatus};
    let (status, reason) = match report.status {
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
    SettleOutcome {
        status,
        reason,
        scope: report.source.map(|source| match source {
            settle::EvidenceSource::Screenshot | settle::EvidenceSource::Frame => SettleScope::Pixels,
            settle::EvidenceSource::AxSnapshot | settle::EvidenceSource::Tree => SettleScope::Tree,
        }),
        samples: report.samples,
    }
}
async fn settle_policy<H: Host>(
    host: &mut H,
    max: Duration,
    policy: SettlePolicy,
    automatic: bool,
) -> Result<phone_use_protocol::SettleOutcome> {
    let clock = RuntimeClock::default();
    let cx = ExecutionContext::new(&clock, host.input().core_cancel(), max.max(Duration::from_millis(1)));
    if !max.is_zero() {
        Backend::new(host, false).authorize(&cx).await.map_err(|e| failure(host, e))?;
    }
    if !max.is_zero()
        && let Some((at, _, proof)) = &host.state().stopped
        && at.elapsed() < phone_use_perception::settle::SWIPED_TREE_FRESH
    {
        let proof = *proof;
        host.state().settle = Some(proof);
        return Ok(proof);
    }
    let mut backend = Backend::new(host, false);
    backend.cheap_only = automatic;
    let r = settle::settle(&mut backend, policy, &cx).await.map_err(|e| failure(host, e))?;
    let proof = outcome(&r);
    host.state().settle = Some(proof);
    Ok(proof)
}

/// Automatic pixels have a 400ms incremental budget. Preserve the old stopped-list guarantee/cache,
/// using one fresh tree after visual confirmation or bounded target-at-rest checks otherwise.
pub async fn settle_after_scroll<H: Host>(host: &mut H) -> Result<String> {
    let status = settle_policy(host, Duration::from_millis(400), SettlePolicy::automatic(), true).await?;
    let clock = RuntimeClock::default();
    let cx = ExecutionContext::new(&clock, host.input().core_cancel(), Duration::from_millis(2500));
    if status.status == phone_use_protocol::SettleStatus::Stable {
        // Keep the confirmed list read available to then/observe.
        if let Ok(page) = host.read_page(false, &cx).await {
            let proof = host.state().settle.expect("settle recorded its evidence");
            host.keep_stopped(page.tree, proof);
        }
        return Ok(String::new());
    }
    match scroll::landed(&mut Backend::new(host, false), &cx).await {
        Ok(page) => {
            let proof = phone_use_protocol::SettleOutcome {
                status: phone_use_protocol::SettleStatus::Stable,
                scope: Some(phone_use_protocol::SettleScope::Tree),
                reason: None,
                samples: 2,
            };
            host.state().settle = Some(proof);
            host.keep_stopped(page.tree, proof);
            Ok(String::new())
        }
        Err(ExecutionError::Cancelled) => Err(failure(host, ExecutionError::Cancelled)),
        Err(_) => Ok(unconfirmed_scroll_note()),
    }
}
pub fn unconfirmed_scroll_note() -> String {
    phone_use_l10n::tr!(
        "\n尚未确认列表停止，请观察画面后再操作",
        "\nThe list has not been confirmed at rest; inspect the picture before acting again"
    )
    .into()
}
/// One structural projection and the shared selector ranking for both traversal and the final hit.
pub fn ranked_elements<'a>(
    tree: &'a Tree,
    text: &str,
    selector: &ElementSelector,
) -> std::result::Result<Vec<&'a Element>, ExecutionError> {
    let page = Page {
        tree: tree.clone(),
        observation: tree.clone(),
        cover: Knowledge::Known(false),
        foreground: None,
        stamp: Default::default(),
    };
    let found = phone_use_execution::selector::rank_matches(
        &snapshot(&page, Duration::ZERO),
        text,
        selector,
        phone_use_execution::selector::MatchPurpose::Tap,
    )?;
    Ok(found.indices.iter().map(|i| &tree.elements[*i]).collect())
}
pub async fn target_tree<H: Host>(host: &mut H) -> Result<Tree> {
    let clock = RuntimeClock::default();
    let cx = ExecutionContext::new(&clock, host.input().core_cancel(), Duration::from_secs(8));
    Backend::new(host, true).page(&cx).await.map(|p| p.observation).map_err(|e| failure(host, e))
}
pub async fn find<H: Host>(
    host: &mut H,
    text: &str,
    selector: &ElementSelector,
    index: usize,
    search: ScrollSearch,
) -> Result<scroll::SearchReport<Page>> {
    let clock = RuntimeClock::default();
    let cx = ExecutionContext::new(
        &clock,
        host.input().core_cancel(),
        Duration::from_secs(u64::from(search.max).saturating_mul(8).saturating_add(5)),
    );
    // Refresh instead of carrying an unstamped cached page into a scroll search.
    let first = Backend::new(host, true).page(&cx).await.map_err(|e| failure(host, e))?;
    scroll::find_with_scroll(&mut Backend::new(host, true), first, text, selector, index, search, &cx)
        .await
        .map_err(|e| failure(host, e))
}
pub async fn collect<H: Host>(host: &mut H, scan: &ScrollCollect) -> Result<(String, Data)> {
    let clock = RuntimeClock::default();
    let cx = ExecutionContext::new(
        &clock,
        host.input().core_cancel(),
        Duration::from_secs(u64::from(scan.max_scrolls).saturating_mul(8).saturating_add(5)),
    );
    let r = scroll::scroll_collect(&mut Backend::new(host, true), scan, &cx).await.map_err(|e| failure(host, e))?;
    Ok(collection(r, scan))
}
fn collection(r: scroll::CollectionReport<Page>, scan: &ScrollCollect) -> (String, Data) {
    let tree = r.page.tree;
    let why = match r.reason {
        ScrollStop::Found => phone_use_l10n::tr!("找到目标", "found the target"),
        ScrollStop::Limit => phone_use_l10n::tr!("已达到行数上限", "row limit reached"),
        ScrollStop::End => {
            phone_use_l10n::tr!("滚动后可见内容没有变化", "visible content stayed the same after scrolling")
        }
        ScrollStop::MaxScrolls => phone_use_l10n::tr!("已达到滚动次数上限", "scroll limit reached"),
        ScrollStop::Interrupted => phone_use_l10n::tr!("滚动已中断", "collection interrupted"),
    };
    let mut text = phone_use_l10n::trf!(
        "滑动 {} 次，收集 {} 行，{why}",
        "Scrolled {} times, collected {} rows, {why}",
        r.scrolls,
        r.rows.len()
    );
    let matched =
        crate::scroll::visible_match(&crate::scroll::collection_page(&tree, scan.down), &scan.until.to_lowercase())
            .and_then(|e| {
                let point = match tree.tap_point(e) {
                    TapPoint::Center(p) | TapPoint::Moved { at: p, .. } => p,
                    TapPoint::Covered { .. } => return None,
                };
                text += &format!("\n{} @({},{})", e.describe_text(), point.0, point.1);
                Some(Box::new(phone_use_protocol::ScrollMatch {
                    element: phone_use_protocol::ElementData {
                        x: e.visible.x,
                        y: e.visible.y,
                        width: e.visible.w,
                        height: e.visible.h,
                        ..observe::element_data(e)
                    },
                    point,
                }))
            });
    let rows = r
        .rows
        .into_iter()
        .map(|e| {
            text.push('\n');
            text += &e.describe_text();
            phone_use_protocol::ScrollRow { kind: e.kind, label: e.label, name: e.name, value: e.value }
        })
        .collect();
    text += &observe::snapshot_note(None, &tree);
    (text, Data::ScrollCollection { stop_reason: r.reason, scrolls: r.scrolls, rows, matched })
}

#[cfg(test)]
mod tests {
    use super::*;
    use phone_use_execution::selector::{MatchPurpose, rank_matches};
    use phone_use_ios_device::ScreenSize;
    fn page(source: &phone_use_ui::Source) -> Page {
        let screen = ScreenSize { width: 430., height: 932. };
        let mut p = CoreState::default().page(Tree::of(source, screen), Knowledge::Known(false), Some("app".into()));
        p.observation = Tree::of_structural(source, screen);
        p
    }
    include!("../tests/fixtures/m3-native.rs");
    #[test]
    fn collection_preserves_ambiguous_content_without_aborting() {
        let source = phone_use_ui::Source::from_xml(
            r#"<App><Button label="Repeat" x="10" y="100" width="200" height="40"/><Button label="Repeat" x="10" y="160" width="200" height="40"/></App>"#,
        );
        let p = page(&source);
        let scan = ScrollCollect {
            down: true,
            max_scrolls: 1,
            limit: 50,
            filter: String::new(),
            until: String::new(),
            x: None,
        };
        assert_eq!(p.rows(Some(&p), &scan).len(), 2);
    }
    #[test]
    fn x1_shared_ios_identity_fixture() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../core/execution/tests/fixtures/x1.json")).unwrap();
        for c in fixture["identity"].as_array().unwrap() {
            let make = |name: &str| {
                let rows: String = c[name]
                    .as_array()
                    .unwrap()
                    .iter()
                    .enumerate()
                    .map(|(i, row)| {
                        format!(
                            r#"<Button name="{}" label="{}" x="10" y="{}" width="200" height="40"/>"#,
                            row[0].as_str().unwrap(),
                            row[1].as_str().unwrap(),
                            100 + 60 * i
                        )
                    })
                    .collect();
                page(&phone_use_ui::Source::from_xml(&format!("<App>{rows}</App>")))
            };
            let old = make("before");
            let new = make("after");
            let scan = ScrollCollect {
                down: true,
                max_scrolls: 1,
                limit: 50,
                filter: String::new(),
                until: String::new(),
                x: None,
            };
            assert!(new.validate_collection(&old, &scan).is_ok(), "{c}");
            if let Some(overlap) = c["overlap"].as_u64() {
                assert_eq!(
                    new.rows(Some(&old), &scan).len(),
                    c["after"].as_array().unwrap().len() - overlap as usize,
                    "{c}"
                );
            }
        }
    }
    #[test]
    fn scripted_native_ax_keeps_snapshot_local_identity() {
        let sample = ax_sample(&["Wi-Fi", "Wi-Fi"]);
        let source = phone_use_ios_ax::node::to_node(&sample.app, &[], 430., 932., &Default::default(), false);
        let p = native_page(
            &mut CoreState::default(),
            &source,
            phone_use_ios_device::ScreenSize { width: 430., height: 932. },
            &sample,
            Knowledge::Known(false),
        );
        let snapshot = snapshot(&p, Duration::ZERO);
        let selector = ElementSelector::default();
        let ranked = rank_matches(&snapshot, "Wi-Fi", &selector, MatchPurpose::Wait).unwrap();
        assert_eq!(ranked.indices.len(), 2);
        assert_ne!(snapshot.nodes[ranked.indices[0]].key, snapshot.nodes[ranked.indices[1]].key);
        assert_eq!(snapshot.nodes[ranked.indices[0]].raw_type, "XCUIElementTypeButton");
        assert_eq!(
            snapshot.nodes[ranked.indices[0]].enabled,
            Knowledge::Unknown,
            "the common tree does not carry enabled"
        );
    }
    #[test]
    fn structural_empty_field_is_retained_and_its_value_is_not_text_wait_evidence() {
        let source = phone_use_ui::Source::from_xml(
            r#"<App><TextField x="10" y="100" width="200" height="40"/><TextField value="Needle" x="10" y="160" width="200" height="40"/></App>"#,
        );
        let p = page(&source);
        let snapshot = snapshot(&p, Duration::ZERO);
        let selector = ElementSelector { kind: Some("XCUIElementTypeTextField".into()), ..Default::default() };
        assert_eq!(rank_matches(&snapshot, "", &selector, MatchPurpose::Wait).unwrap().indices.len(), 2);
        assert!(
            rank_matches(&snapshot, "Needle", &ElementSelector::default(), MatchPurpose::Wait)
                .unwrap()
                .indices
                .is_empty()
        );
        assert_eq!(snapshot.raw_node_count, 3);
    }
    #[test]
    fn reused_label_is_ambiguous_and_front_or_geometry_change_invalidates_fingerprint() {
        let source = phone_use_ui::Source::from_xml(
            r#"<App><Button label="Repeat" x="10" y="100" width="200" height="40"/><Button label="Repeat" x="10" y="160" width="200" height="40"/></App>"#,
        );
        let p = page(&source);
        assert!(p.target_identity("Repeat", &ElementSelector::default(), 0).is_none());
        let mut next = p.clone();
        next.foreground = Some("another app".into());
        assert_ne!(p.context_identity(), next.context_identity());
        assert_ne!(p.fingerprint(), next.fingerprint());
        next = p.clone();
        next.stamp.geometry_generation += 1;
        assert_ne!(p.fingerprint(), next.fingerprint());
    }
}
