//! Opt-in shared policy. Unknown HDC facts are never promoted to capabilities.
use crate::{Abort, HdcDevice, Host, Transport, parse::Layout};
use ictl_execution_core::{
    context::{CancelHandle, Clock, ExecutionContext, ExecutionError, LocalFuture},
    gesture::{self, AtomicGesture, AtomicGestureBackend, CleanupPermit},
    model::{DeviceBackend, Knowledge, NodeKey, ObservationStamp, SensitiveValue, Snapshot, SnapshotQuality, UiNode},
    scroll::{self, ScrollBackend, ScrollPage, ViewportFingerprint},
    selector::{MatchPurpose, rank_matches},
    settle::{self, SettlePolicy},
    text::{self, ClearKey, TextBackend, TextField, Unavailable},
    wait,
};
use ictl_protocol::{
    Delivery, ElementSelector, ErrorCode, FailureStage, Outcome, Request, Response, ScrollCollect, ScrollRow,
    TraceContext,
};
use std::time::Duration;

// Upstream UiOpArgs::longClickHoldMs_ is nominally 1500ms. This is not a device timing guarantee.
const SYSTEM_HOLD_SECONDS: f64 = 1.5;
const SYSTEM_HOLD_TOLERANCE: f64 = 0.25;
fn accepts_system_hold(seconds: f64) -> bool {
    seconds == ictl_protocol::tools::DEFAULT_LONG_PRESS_SECONDS
        || (seconds - SYSTEM_HOLD_SECONDS).abs() <= SYSTEM_HOLD_TOLERANCE
}
fn fixed_hold_response(drag: bool) -> Response {
    let message = if drag {
        ictl_l10n::tr!(
            "已拖动：使用系统固定长按时长，非精确请求 hold；移动时长按速度换算",
            "Dragged using the system-fixed hold duration, not the exact requested hold; movement duration is speed-derived"
        )
    } else {
        ictl_l10n::tr!(
            "已长按：使用系统固定长按时长，非精确请求时长",
            "Long-pressed using the system-fixed hold duration, not the exact requested duration"
        )
    };
    Response::Text {
        text: message.into(),
        outcome: Some(Outcome { system_fixed_hold: true, ..Default::default() }),
        data: None,
    }
}
#[derive(Clone, Copy)]
enum FixedHold {
    LongPress,
    Drag,
}
type Result<T> = std::result::Result<T, ExecutionError>;
fn accepted(out: &str) -> bool {
    let lower = out.to_ascii_lowercase();
    ![
        "error",
        "invalid",
        "missing parameter",
        "too many parameters",
        "please confirm that the coordinate values are correct",
    ]
    .iter()
    .any(|s| lower.contains(s))
}
fn unsupported() -> ExecutionError {
    ExecutionError::Backend(ictl_l10n::tr!("HDC 能力不可用", "HDC capability unavailable").into())
}
pub(crate) fn failure(code: ErrorCode, delivery: Delivery, stage: FailureStage) -> Response {
    Response::execution_error(ictl_protocol::ExecutionError::new(code, delivery, stage, TraceContext::default()))
}
fn parameter_failure(reason: &str) -> Response {
    let mut error = ictl_protocol::ExecutionError::new(
        ErrorCode::UnsupportedParameter,
        Delivery::NotSent,
        FailureStage::Preflight,
        TraceContext::default(),
    );
    error.reason = Some(reason.into());
    Response::execution_error(error)
}
pub(crate) fn handles(r: &Request) -> bool {
    matches!(
        r,
        Request::Tap { .. }
            | Request::TapSequence { .. }
            | Request::TapElement { .. }
            | Request::Swipe { .. }
            | Request::LongPress { .. }
            | Request::WaitFor { .. }
            | Request::WaitForDisappearance { .. }
            | Request::TypeText { .. }
            | Request::ReplaceText { .. }
            | Request::Settle { .. }
            | Request::ScrollCollect(_)
    )
}
pub(crate) fn writes(r: &Request) -> bool {
    !matches!(
        r,
        Request::Daemon
            | Request::Status
            | Request::ListDevices
            | Request::Screenshot { .. }
            | Request::Observe { .. }
            | Request::ListElements { .. }
            | Request::WaitFor { .. }
            | Request::WaitForDisappearance { .. }
            | Request::Settle { .. }
            | Request::AlertCheck
            | Request::ListApps { .. }
    )
}
impl<T: Transport, H: Host> HdcDevice<T, H> {
    /// Hosts retain the input future after signalling cancellation, until the finite CLI receipt settles.
    pub fn prepare_cancellation(&self) -> Option<CancelHandle> {
        let mut state = self.0.state.borrow_mut();
        if !state.execution_core {
            return None;
        }
        let cancel = CancelHandle::default();
        state.core_cancel = Some(cancel.clone());
        Some(cancel)
    }
    /// Call only after human reconciliation, or after confirming destruction of the old injection channel.
    pub fn reconcile_input(&self) {
        let mut state = self.0.state.borrow_mut();
        state.input_unknown = false;
        state.core_cancel = None;
        state.geometry_generation += 1;
    }
    /// Known missing capabilities of the opt-in adapter, independent of transport readiness.
    pub fn execution_core_capabilities(&self) -> ictl_protocol::CapabilitySnapshot {
        use ictl_protocol::{Availability, CapabilitySnapshot, CapabilitySource, CapabilityState, Support};
        let mut snapshot = CapabilitySnapshot { device_epoch: self.session_id() as u64, ..Default::default() };
        for (id, reason) in [
            (
                "gesture.long_press.duration",
                ictl_l10n::tr!(
                    "longClick 无时长参数，使用系统固定长按时长",
                    "longClick has no duration parameter; fixed system hold"
                ),
            ),
            (
                "gesture.variable_hold",
                ictl_l10n::tr!(
                    "仅兼容默认值或名义系统时长 ±250ms，不支持精确可变 hold",
                    "only default-compatible or nominal system hold within 250ms; exact variable hold unsupported"
                ),
            ),
            (
                "gesture.live_touch",
                ictl_l10n::tr!("尚无经验证的 Down/Move/Up 或清理 API", "No verified Down/Move/Up or cleanup API"),
            ),
            (
                "element.native_reference",
                ictl_l10n::tr!("HDC 原生元素 API 未验证", "HDC native element API unverified"),
            ),
            (
                "text.submit_verified",
                ictl_l10n::tr!(
                    "缺少安全属性、值完整性或窗口身份核验证据",
                    "Missing secure/value completeness/window identity evidence"
                ),
            ),
            (
                "settle.cheap_evidence",
                ictl_l10n::tr!("尚无经验证的廉价帧或事件源", "No verified cheap frame/event source"),
            ),
        ] {
            snapshot.entries.insert(
                id.into(),
                CapabilityState {
                    support: Support::Unsupported,
                    availability: Availability::Unavailable,
                    reason: Some(reason.into()),
                    source: CapabilitySource::Backend,
                    ..Default::default()
                },
            );
        }
        for (id, reason) in [
            (
                "gesture.long_press",
                ictl_l10n::tr!(
                    "longClick 使用系统固定长按时长，兼容默认值或名义时长 ±250ms",
                    "longClick system-fixed hold; default-compatible or nominal hold within 250ms"
                ),
            ),
            (
                "gesture.drag",
                ictl_l10n::tr!(
                    "drag 使用系统固定长按时长，兼容默认值或名义时长 ±250ms",
                    "drag system-fixed hold; default-compatible or nominal hold within 250ms"
                ),
            ),
            (
                "gesture.slow_swipe",
                ictl_l10n::tr!(
                    "整数速度 200..40000 px/s，允许 5ms 加半个速度量化步长的时长误差",
                    "integer speed 200..40000 px/s; 5ms plus half a speed-quantization step"
                ),
            ),
            (
                "scroll.traversal",
                ictl_l10n::tr!(
                    "共享落定与终点策略，使用布局和前台证据，不支持实时触摸",
                    "shared landed/endpoint policy; layout+foreground evidence; no live touch"
                ),
            ),
        ] {
            snapshot.entries.insert(
                id.into(),
                CapabilityState {
                    support: Support::Emulated,
                    availability: Availability::Available,
                    reason: Some(reason.into()),
                    source: CapabilitySource::Backend,
                    ..Default::default()
                },
            );
        }
        snapshot
    }
    /// Set before requests start. Disabling never clears an unknown-input quarantine.
    pub fn set_execution_core_enabled(&self, enabled: bool) {
        self.0.state.borrow_mut().execution_core = enabled;
    }
}
struct HostClock<'a, H> {
    host: &'a H,
    abort: &'a Abort,
    cancel: CancelHandle,
}
impl<H: Host> Clock for HostClock<'_, H> {
    fn now(&self) -> Duration {
        Duration::from_secs_f64((self.host.now_ms() / 1000.).max(0.))
    }
    fn sleep(&self, duration: Duration) -> LocalFuture<'_, ()> {
        Box::pin(async move {
            use futures_util::future::{Either, select};
            if matches!(
                select(Box::pin(self.host.sleep(duration.as_millis() as u64)), Box::pin(self.abort.wait())).await,
                Either::Right(_)
            ) {
                self.cancel.cancel();
            }
        })
    }
}
fn node_identity(n: &crate::parse::LayoutNode) -> String {
    format!("{:?}", (&n.kind, &n.ids, if n.editable { "" } else { &n.label }))
}
fn track_node(n: &crate::parse::LayoutNode) -> ictl_execution_core::identity::TrackNode {
    ictl_execution_core::identity::TrackNode {
        identifier: n.ids.first().cloned().unwrap_or_default(),
        key: node_identity(n),
    }
}
#[derive(Clone)]
struct Page {
    layout: Layout,
    snapshot: Snapshot,
    context: String,
    view: crate::View,
}
impl Page {
    fn visible_rows(&self, down: bool) -> Vec<&crate::parse::LayoutNode> {
        let mut rows: Vec<_> = self.layout.nodes.iter().filter(|n| !n.editable && !n.label.is_empty()).collect();
        rows.sort_by(|a, b| (if down { a.y.total_cmp(&b.y) } else { b.y.total_cmp(&a.y) }).then(a.x.total_cmp(&b.x)));
        rows
    }
}
impl Page {
    fn collection_rows<'a>(
        &'a self,
        before: Option<&Self>,
        scan: &ScrollCollect,
    ) -> std::result::Result<Vec<&'a crate::parse::LayoutNode>, ExecutionError> {
        let page = self.visible_rows(scan.down);
        let old = before.map(|p| p.visible_rows(scan.down)).unwrap_or_default();
        let fixed = |a: &&crate::parse::LayoutNode, b: &&crate::parse::LayoutNode| {
            node_identity(a) == node_identity(b)
                && (a.x, a.y, a.width, a.height) == (b.x, b.y, b.width, b.height)
                && old.iter().filter(|n| node_identity(n) == node_identity(a)).count() == 1
                && page.iter().filter(|n| node_identity(n) == node_identity(b)).count() == 1
        };
        let head = old.iter().zip(&page).take_while(|(a, b)| fixed(a, b)).count();
        let tail = old[head..].iter().rev().zip(page[head..].iter().rev()).take_while(|(a, b)| fixed(a, b)).count();
        let old = &old[head..old.len() - tail];
        let moving = &page[head..page.len() - tail];
        // Adjacent sequence overlap preserves distinct equal labels and fixed headers.
        let overlap = ictl_execution_core::identity::overlap(
            &old.iter().map(|n| track_node(n)).collect::<Vec<_>>(),
            &moving.iter().map(|n| track_node(n)).collect::<Vec<_>>(),
        )?;
        Ok(moving[overlap..].to_vec())
    }
}
impl ScrollPage for Page {
    type Row = ScrollRow;
    fn context_identity(&self) -> Option<String> {
        Some(self.context.clone())
    }
    fn fingerprint(&self) -> Option<ViewportFingerprint> {
        if !self.layout.core_complete
            || self.layout.nodes.is_empty()
            || self.layout.overlay.is_some()
            || self.layout.has_web
            || self.layout.nodes.iter().any(|n| {
                n.kind.to_ascii_lowercase().contains("progress") || n.kind.to_ascii_lowercase().contains("loading")
            })
        {
            return None;
        }
        let mut rows = vec![self.context.clone()];
        rows.extend(
            self.layout.nodes.iter().map(|n| format!("{}:{:?}", node_identity(n), (n.x, n.y, n.width, n.height))),
        );
        Some(ViewportFingerprint(rows))
    }
    fn reachable(&self, text: &str, selector: &ElementSelector, index: usize, exact: bool) -> bool {
        let mut selector = selector.clone();
        if exact && selector.mode == ictl_protocol::MatchMode::Auto {
            selector.mode = ictl_protocol::MatchMode::Exact;
        }
        rank_matches(&self.snapshot, text, &selector, MatchPurpose::Tap).is_ok_and(|m| m.select_index(index).is_some())
    }
    fn target_identity(&self, text: &str, selector: &ElementSelector, index: usize) -> Option<String> {
        self.fingerprint()?;
        let i = rank_matches(&self.snapshot, text, selector, MatchPurpose::Tap).ok()?.select_index(index)?;
        let n = &self.layout.nodes[i];
        let key = node_identity(n);
        if !ictl_execution_core::identity::unique_target(
            &self.layout.nodes.iter().map(track_node).collect::<Vec<_>>(),
            i,
        ) {
            return None;
        }
        Some(format!(
            "{}:{key}:{:?}:{:?}:{:?}",
            self.context,
            (n.x, n.y, n.width, n.height),
            i.checked_sub(1).map(|i| node_identity(&self.layout.nodes[i])),
            self.layout.nodes.get(i + 1).map(node_identity)
        ))
    }
    fn rows(&self, before: Option<&Self>, scan: &ScrollCollect) -> Vec<ScrollRow> {
        let moving = self.collection_rows(before, scan).unwrap_or_default();
        moving
            .iter()
            .filter(|n| scan.filter.is_empty() || n.label.to_lowercase().contains(&scan.filter.to_lowercase()))
            .map(|n| ScrollRow {
                kind: n.kind.clone(),
                label: n.label.clone(),
                name: n.ids.first().cloned().unwrap_or_default(),
                value: String::new(),
            })
            .collect()
    }
    fn contains(&self, scan: &ScrollCollect) -> bool {
        !scan.until.is_empty()
            && self
                .layout
                .nodes
                .iter()
                .any(|n| !n.editable && n.label.to_lowercase().contains(&scan.until.to_lowercase()))
    }
    fn identity_frame(&self, at: Duration) -> Option<ictl_execution_core::identity::IdentityFrame> {
        Some(ictl_execution_core::identity::IdentityFrame {
            context: self.context_identity()?,
            revision: self.snapshot.stamp.revision,
            at,
            nodes: self.layout.nodes.iter().map(track_node).collect(),
        })
    }
    fn target_index(&self, text: &str, selector: &ElementSelector, index: usize) -> Option<usize> {
        rank_matches(&self.snapshot, text, selector, MatchPurpose::Tap).ok()?.select_index(index)
    }
    fn validate_collection(&self, before: &Self, scan: &ScrollCollect) -> Result<()> {
        self.collection_rows(Some(before), scan).map(|_| ())
    }
}
/// uitest CLI uses integer native pixels and integer px/s; allow 5ms plus half of one integer-speed step.
fn stroke_command(from: (f64, f64), to: (f64, f64), duration: Duration) -> Result<String> {
    let a = (from.0.round(), from.1.round());
    let b = (to.0.round(), to.1.round());
    let distance = (b.0 - a.0).hypot(b.1 - a.1).floor();
    let seconds = duration.as_secs_f64();
    let speed = (distance / seconds).round();
    if [a.0, a.1, b.0, b.1].iter().any(|v| *v < 0.)
        || seconds <= 0.
        || seconds > ictl_protocol::tools::MAX_GESTURE_SECONDS
        || distance < 1.
        || !(200.0..=40_000.0).contains(&speed)
        || (distance / speed - seconds).abs() > 0.005 + seconds / speed / 2. + f64::EPSILON
    {
        return Err(ExecutionError::Backend(
            ictl_l10n::tr!(
                "HDC 无法用整数速度 200..40000 px/s 表达请求时长（容差 5ms 加半个速度量化步长）",
                "HDC requested duration cannot be represented by integer speed 200..40000 px/s (5ms plus half a speed-quantization step)"
            )
            .into(),
        ));
    }
    Ok(format!("uitest uiInput swipe {:.0} {:.0} {:.0} {:.0} {speed:.0}", a.0, a.1, b.0, b.1))
}
struct Backend<'a, T, H> {
    dev: &'a HdcDevice<T, H>,
    abort: &'a Abort,
    cancel: CancelHandle,
    last: Delivery,
    revision: u64,
    delivery: ictl_execution_core::context::DeliveryTracker,
    context: Option<String>,
    side: ictl_execution_core::context::DeliveryTracker,
    scrolling: bool,
    target: ictl_execution_core::context::DeliveryTracker,
    page: Option<Page>,
    fixed_hold: Option<FixedHold>,
    coordinate_generation: Option<u64>,
}
impl<T: Transport, H: Host> Backend<'_, T, H> {
    /// Coordinate-only actions retain the screenshot mapping without fetching a layout or foreground.
    async fn coordinate_view(&mut self, cx: &ExecutionContext<'_>) -> Result<crate::View> {
        self.check(cx)?;
        let view = cx
            .run(async { self.dev.ensure_view(self.abort).await.map_err(|_| ExecutionError::ContextChanged) })
            .await?;
        self.check(cx)?;
        self.coordinate_generation = Some(self.dev.0.state.borrow().geometry_generation);
        Ok(view)
    }
    async fn long_press(&mut self, x: f64, y: f64, seconds: f64, cx: &ExecutionContext<'_>) -> Result<Response> {
        if !accepts_system_hold(seconds) {
            return Ok(parameter_failure(ictl_l10n::tr!(
                "HDC longClick 使用系统固定长按时长，不能精确实现该 seconds；请省略 seconds（默认 1），或用 1.25–1.75 秒接受系统固定时长",
                "HDC longClick uses a system-fixed hold and cannot match these seconds; omit seconds (default 1), or use 1.25–1.75 to accept the system-fixed hold"
            )));
        }
        let view = self.coordinate_view(cx).await?;
        let at = view.to_native(x, y).ok_or(ExecutionError::ContextChanged)?;

        self.fixed_hold = Some(FixedHold::LongPress);
        let point = (at.0 as f64, at.1 as f64);
        self.gesture(
            AtomicGesture::Stroke { from: point, to: point, duration: Duration::from_secs_f64(SYSTEM_HOLD_SECONDS) },
            cx,
        )
        .await?;
        Ok(fixed_hold_response(false))
    }

    async fn swipe(
        &mut self,
        from: (f64, f64),
        to: (f64, f64),
        seconds: f64,
        hold: f64,
        cx: &ExecutionContext<'_>,
    ) -> Result<Response> {
        if hold > 0. && !accepts_system_hold(hold) {
            return Ok(parameter_failure(ictl_l10n::tr!(
                "HDC drag 使用系统固定长按时长，不能精确实现该 hold；请用 hold=1 或 1.25–1.75 接受固定时长，或省略 hold 做普通滑动",
                "HDC drag uses a system-fixed hold; use hold=1 or 1.25–1.75 to accept it, or omit hold for a plain swipe"
            )));
        }
        if hold > 0. && seconds + SYSTEM_HOLD_SECONDS > ictl_protocol::tools::MAX_GESTURE_SECONDS {
            return Ok(parameter_failure(ictl_l10n::tr!(
                "系统固定 hold 加移动超过 10 秒；请把 seconds 降至 8.5 或更少",
                "System-fixed hold plus movement exceeds 10 seconds; reduce seconds to 8.5 or less"
            )));
        }
        let view = self.coordinate_view(cx).await?;
        let a = view.to_native(from.0, from.1).ok_or(ExecutionError::ContextChanged)?;
        let z = view.to_native(to.0, to.1).ok_or(ExecutionError::ContextChanged)?;
        let from = (a.0 as f64, a.1 as f64);
        let to = (z.0 as f64, z.1 as f64);
        let duration = Duration::from_secs_f64(seconds);
        if let Err(e) = stroke_command(from, to, duration) {
            return Ok(parameter_failure(&e.to_string()));
        }

        if hold > 0. {
            self.fixed_hold = Some(FixedHold::Drag);
        }
        self.gesture(AtomicGesture::Stroke { from, to, duration }, cx).await?;
        if hold > 0. {
            Ok(fixed_hold_response(true))
        } else {
            Ok(Response::text(ictl_l10n::tr!(
                "已慢滑（按整数速度量化时长）",
                "Swiped (duration quantized to integer speed)"
            )))
        }
    }

    async fn dispatch(&mut self, req: Request, cx: &ExecutionContext<'_>) -> Result<Response> {
        let present = matches!(req, Request::WaitFor { .. });
        let replace = matches!(req, Request::ReplaceText { .. });
        self.check(cx)?;
        match req {
            Request::LongPress { x, y, seconds } => self.long_press(x, y, seconds, cx).await,
            Request::Swipe { from, to, seconds, hold } => self.swipe(from, to, seconds, hold, cx).await,
            Request::Tap { x, y, count } => {
                let view = cx
                    .run(async { self.dev.ensure_view(self.abort).await.map_err(|_| ExecutionError::ContextChanged) })
                    .await?;
                let at = view.to_native(x, y).ok_or(ExecutionError::ContextChanged)?;
                for _ in 0..count {
                    self.tap((at.0 as f64, at.1 as f64), cx).await?;
                }
                Ok(Response::text(ictl_l10n::tr!("已点击", "Tapped")))
            }
            Request::TapSequence { points } => {
                let view = cx
                    .run(async { self.dev.ensure_view(self.abort).await.map_err(|_| ExecutionError::ContextChanged) })
                    .await?;
                let points = points
                    .into_iter()
                    .map(|(x, y)| view.to_native(x, y).ok_or(ExecutionError::ContextChanged))
                    .collect::<Result<Vec<_>>>()?;
                for at in points {
                    self.tap((at.0 as f64, at.1 as f64), cx).await?;
                }
                Ok(Response::text(ictl_l10n::tr!("已完成连续点击", "Tap sequence completed")))
            }
            Request::TapElement { text, index, selector, scroll, .. } => {
                let mut page = cx.run(self.read(cx)).await?;
                if let Some(search) = scroll {
                    page = scroll::find_with_scroll(self, page, &text, &selector, index, search, cx).await?.page;
                }
                let found = rank_matches(&page.snapshot, &text, &selector, MatchPurpose::Tap)?;
                let Some(i) = found.select_index(index) else {
                    return Ok(Response::Text {
                        text: ictl_l10n::tr!("没有匹配元素，什么都没点", "No matching element; nothing tapped").into(),
                        outcome: Some(Outcome { tapped_nothing: true, ..Default::default() }),
                        data: None,
                    });
                };
                // Preserve existing layout hit-testing, including launcher icon and overlay protection.
                let target = page.layout.tap_target(&page.layout.nodes[i]);
                self.tap(target.center(), cx).await?;
                Ok(Response::text(ictl_l10n::tr!(
                    "已点击元素（布局几何命中；无原生元素引用）",
                    "Element tapped (layout geometry hit; no native element reference)"
                )))
            }
            Request::WaitFor { text, selector, .. } | Request::WaitForDisappearance { text, selector, .. } => {
                let r = wait::wait_for(self, &text, present, &selector, cx, &TraceContext::default()).await;
                r.result?;
                Ok(Response::text(if present {
                    ictl_l10n::tr!("元素已出现", "Element appeared")
                } else {
                    ictl_l10n::tr!("元素已消失", "Element disappeared")
                }))
            }
            Request::Settle { max_ms, automatic } => {
                let policy = if automatic && max_ms > 0 {
                    SettlePolicy::automatic()
                } else {
                    SettlePolicy::explicit(Duration::from_millis(max_ms))
                };
                let r = settle::settle(self, policy, cx).await?;
                Ok(Response::Text {
                    text: ictl_l10n::tr!("稳定性未核验", "Stability unverified").into(),
                    outcome: Some(Outcome {
                        settle: Some(ictl_protocol::SettleOutcome {
                            status: ictl_protocol::SettleStatus::Unverified,
                            reason: Some(if max_ms == 0 {
                                ictl_protocol::SettleReason::Disabled
                            } else {
                                ictl_protocol::SettleReason::NoCheapEvidence
                            }),
                            scope: None,
                            samples: r.samples,
                        }),
                        ..Default::default()
                    }),
                    data: None,
                })
            }
            Request::TypeText { text, submit } | Request::ReplaceText { text, submit } => {
                if submit {
                    let mut r = failure(ErrorCode::SubmitNotVerified, Delivery::NotSent, FailureStage::Preflight);
                    if let Response::Error { error: Some(e), .. } = &mut r {
                        e.reason=Some("HDC dumpLayout does not provide reliable password provenance; automatic submit is unavailable".into());
                    }
                    return Ok(r);
                }
                let r = text::type_with_policy(self, &text, submit, replace, replace || text.contains('\n'), cx).await;
                if let Some(code) = r.failure {
                    let mut response = failure(code, r.delivery, r.stage);
                    if let Response::Error { error: Some(error), .. } = &mut response {
                        error.side_effect_delivery = r.side_effect_delivery;
                    }
                    return Ok(response);
                }
                Ok(Response::Text {
                    text: if r.verification == text::Verification::Verified {
                        ictl_l10n::tr!("已输入并核验字段内容", "Text entered and field verified")
                    } else {
                        ictl_l10n::tr!(
                            "已输入；字段未核验，请查看屏幕",
                            "Text entered; field unverified, inspect the screen"
                        )
                    }
                    .into(),
                    outcome: Some(Outcome {
                        delivery: Some(r.delivery),
                        field_verified: Some(r.verification == text::Verification::Verified),
                        ..Default::default()
                    }),
                    data: None,
                })
            }
            Request::ScrollCollect(scan) => {
                let r = scroll::scroll_collect(self, &scan, cx).await?;
                let matched = r
                    .page
                    .layout
                    .nodes
                    .iter()
                    .find(|n| {
                        !scan.until.is_empty()
                            && !n.editable
                            && n.label.to_lowercase().contains(&scan.until.to_lowercase())
                    })
                    .map(|n| {
                        let element = r.page.view.element(
                            &n.kind,
                            &n.label,
                            crate::Rect { x: n.x, y: n.y, width: n.width, height: n.height },
                        );
                        let point = element.center();
                        Box::new(ictl_protocol::ScrollMatch { element, point })
                    });
                Ok(Response::Text {
                    text: ictl_l10n::trf!(
                        "已收集 {} 行（{} 次滚动）",
                        "Collected {} rows ({} scrolls)",
                        r.rows.len(),
                        r.scrolls
                    ),
                    outcome: None,
                    data: Some(ictl_protocol::Data::ScrollCollection {
                        stop_reason: r.reason,
                        scrolls: r.scrolls,
                        rows: r.rows,
                        matched,
                    }),
                })
            }
            _ => Err(unsupported()),
        }
    }

    fn check(&self, cx: &ExecutionContext<'_>) -> Result<()> {
        if self.abort.is_aborted() {
            self.cancel.cancel();
        }
        cx.checkpoint()?;
        if self.dev.is_closed() {
            return Err(unsupported());
        }
        Ok(())
    }
    async fn foreground(&self, cx: &ExecutionContext<'_>) -> Result<String> {
        self.check(cx)?;
        cx.run(async {
            let out = self
                .dev
                .exec_shell_text("aa dump -l", (cx.remaining().as_millis() as u64).min(3000), self.abort)
                .await
                .map_err(|_| unsupported())?;
            crate::parse::parse_foreground_bundle(&out).ok_or_else(unsupported)
        })
        .await
    }
    async fn read(&mut self, cx: &ExecutionContext<'_>) -> Result<Page> {
        self.check(cx)?;
        let foreground = self.foreground(cx).await?;
        let (layout, view) = cx
            .run(async {
                self.dev
                    .layout((cx.remaining().as_millis() as u64).min(10_000), self.abort)
                    .await
                    .map_err(|_| unsupported())
            })
            .await?;
        if self.foreground(cx).await? != foreground {
            return Err(ExecutionError::ContextChanged);
        }
        let generation = self.dev.0.state.borrow().geometry_generation;
        let context = format!(
            "{}:{}:{generation}:{:?}",
            self.dev.session_id(),
            foreground,
            (view.native_width, view.native_height)
        );
        if self.context.as_ref().is_some_and(|old| old != &context) {
            return Err(ExecutionError::ContextChanged);
        }
        self.context = Some(context.clone());
        self.revision += 1;
        let nodes = layout
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| UiNode {
                key: NodeKey(i as u32),
                order: i as u32,
                role: None,
                raw_type: n.kind.clone(),
                type_aliases: vec![],
                label: (!n.editable).then(|| n.label.clone()),
                value: n.editable.then(|| SensitiveValue::new(n.text.clone())),
                description: None,
                identifier: n.ids.first().cloned(),
                identifier_aliases: n.ids.clone(),
                editable: Knowledge::Known(n.editable),
                enabled: n.enabled.map_or(Knowledge::Unknown, Knowledge::Known),
                visible: Knowledge::Known(true),
                covered: if layout.overlay.is_some() && !n.in_overlay {
                    Knowledge::Known(true)
                } else {
                    Knowledge::Unknown
                },
                bounds: crate::Rect { x: n.x, y: n.y, width: n.width, height: n.height },
            })
            .collect();
        let snapshot = Snapshot {
            stamp: ObservationStamp {
                device_epoch: self.dev.session_id() as u64,
                revision: self.revision,
                geometry_generation: generation,
                ..Default::default()
            },
            captured_at: cx.now(),
            nodes,
            raw_node_count: layout.raw_node_count,
            quality: if layout.core_complete { SnapshotQuality::Complete } else { SnapshotQuality::Partial },
            full_screen_cover: if layout.core_complete && layout.overlay.is_none() && layout.core_windows.len() <= 1 {
                Knowledge::Known(false)
            } else {
                Knowledge::Unknown
            },
        };
        let context = format!("{context}:{:?}", layout.core_windows);
        if self.page.as_ref().is_some_and(|old| old.context != context) {
            return Err(ExecutionError::ContextChanged);
        }
        let page = Page { layout, snapshot, context, view };
        self.page = Some(page.clone());
        Ok(page)
    }
    async fn tap(&mut self, at: (f64, f64), cx: &ExecutionContext<'_>) -> Result<()> {
        self.gesture(AtomicGesture::Tap { at }, cx).await
    }
    async fn gesture(&mut self, intent: AtomicGesture, cx: &ExecutionContext<'_>) -> Result<()> {
        let report = gesture::atomic_gesture(self, intent, cx).await;
        if self.scrolling {
            self.side.record(report.delivery);
        } else {
            self.target.record(report.delivery);
        }
        self.delivery.record(report.delivery);
        self.last = self.delivery.finish();
        report.result
    }
    fn classify_reply(&mut self, reply: anyhow::Result<String>) -> Result<String> {
        match reply {
            Ok(out) => Ok(out),
            Err(e) => {
                if matches!(e.downcast_ref::<ExecutionError>(), Some(ExecutionError::BeforeSend(_))) {
                    self.last = Delivery::NotSent;
                    self.dev.0.state.borrow_mut().input_unknown = false;
                }
                Err(unsupported())
            }
        }
    }

    async fn text_input(&mut self, text: &str, cx: &ExecutionContext<'_>) -> Result<Delivery> {
        self.check(cx)?;
        let quoted = crate::parse::shell_quote(text).map_err(|_| unsupported())?;
        self.cli_input(&format!("uitest uiInput text {quoted}"), cx).await
    }
    async fn cli_input(&mut self, command: &str, cx: &ExecutionContext<'_>) -> Result<Delivery> {
        self.check(cx)?;
        self.last = Delivery::Unknown;
        self.dev.0.state.borrow_mut().input_unknown = true;
        // Finite CLI input is awaited through business Abort, never raced/dropped.
        let out =
            self.dev.exec_shell_text(command, (cx.remaining().as_millis() as u64).min(15_000), &Abort::new()).await;
        let out = self.classify_reply(out)?;
        if !accepted(&out) {
            self.last = Delivery::NotSent;
            self.dev.0.state.borrow_mut().input_unknown = false;
            return Err(unsupported());
        }
        self.last = Delivery::Sent;
        self.dev.0.state.borrow_mut().input_unknown = false;
        if self.abort.is_aborted() {
            self.cancel.cancel();
        }
        Ok(self.last)
    }
}
impl<T: Transport, H: Host> DeviceBackend for Backend<'_, T, H> {
    fn snapshot<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Snapshot>> {
        Box::pin(async move { Ok(self.read(cx).await?.snapshot) })
    }
    // No cheap stability source advertised: core returns Unverified without slow dumps.
}
impl<T: Transport, H: Host> ScrollBackend for Backend<'_, T, H> {
    type Page = Page;
    fn page<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Page>> {
        Box::pin(self.read(cx))
    }
    fn scroll<'a>(
        &'a mut self,
        down: bool,
        x: Option<f64>,
        small: bool,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<()>> {
        Box::pin(async move {
            let page = match self.page.clone() {
                Some(page) => page,
                None => self.read(cx).await?,
            };
            if page.fingerprint().is_none() {
                return Err(unsupported());
            }
            let view = page.view;
            let x = match x {
                Some(x) => view.to_native(x, view.height * 0.5).ok_or(ExecutionError::ContextChanged)?.0 as f64,
                None => view.native_width * 0.5,
            };
            let (a, b) = if down { (0.675, 0.325) } else { (0.325, 0.675) };
            let from = (x, view.native_height * a);
            let to = (x, view.native_height * (if small { a + (b - a) * 0.25 } else { b }));
            let distance = (to.1.round() - from.1.round()).abs();
            // Small endpoint probes retain the minimum supported speed, never become fast flings.
            let duration = Duration::from_secs_f64((distance / 200.).min(1.));
            self.scrolling = true;
            let result = self.gesture(AtomicGesture::Stroke { from, to, duration }, cx).await;
            self.scrolling = false;
            result?;
            settle::settle(self, SettlePolicy::automatic(), cx).await?;
            Ok(())
        })
    }
}
impl<T: Transport, H: Host> AtomicGestureBackend for Backend<'_, T, H> {
    fn input_delivery(&self) -> Delivery {
        self.last
    }
    fn execute<'a>(
        &'a mut self,
        intent: AtomicGesture,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Delivery>> {
        Box::pin(async move {
            self.last = Delivery::NotSent;
            self.check(cx)?;
            let command = match (self.fixed_hold.take(), intent) {
                (Some(FixedHold::LongPress), AtomicGesture::Stroke { from, .. }) => {
                    format!("uitest uiInput longClick {:.0} {:.0}", from.0, from.1)
                }
                (Some(FixedHold::Drag), AtomicGesture::Stroke { from, to, duration }) => {
                    stroke_command(from, to, duration)?.replacen("uiInput swipe", "uiInput drag", 1)
                }
                (None, AtomicGesture::Tap { at }) => format!("uitest uiInput click {:.0} {:.0}", at.0, at.1),
                (None, AtomicGesture::Stroke { from, to, duration }) => stroke_command(from, to, duration)?,
                _ => return Err(unsupported()),
            };
            if let Some(expected) = self.context.clone() {
                let foreground = self.foreground(cx).await?;
                let view = self.dev.view().ok_or(ExecutionError::ContextChanged)?;
                let generation = self.dev.0.state.borrow().geometry_generation;
                let current = format!(
                    "{}:{}:{generation}:{:?}",
                    self.dev.session_id(),
                    foreground,
                    (view.native_width, view.native_height)
                );
                if expected != current {
                    return Err(ExecutionError::ContextChanged);
                }
            }
            self.dev.ensure_view(self.abort).await.map_err(|_| ExecutionError::ContextChanged)?;
            if self
                .coordinate_generation
                .is_some_and(|generation| generation != self.dev.0.state.borrow().geometry_generation)
            {
                return Err(ExecutionError::ContextChanged);
            }
            self.check(cx)?;
            self.last = Delivery::Unknown;
            self.dev.0.state.borrow_mut().input_unknown = true;
            let out = self
                .dev
                .exec_shell_text(&command, (cx.remaining().as_millis() as u64).min(15_000), &Abort::new())
                .await;
            let out = self.classify_reply(out)?;
            if !accepted(&out) {
                self.last = Delivery::NotSent;
                self.dev.0.state.borrow_mut().input_unknown = false;
                return Err(unsupported());
            }
            self.last = Delivery::Sent;
            self.dev.0.state.borrow_mut().input_unknown = false;
            if self.abort.is_aborted() {
                self.cancel.cancel();
            }
            Ok(Delivery::Sent)
        })
    }
    fn release<'a>(&'a mut self, _: CleanupPermit, _: (f64, f64)) -> LocalFuture<'a, Result<()>> {
        // A successful finite CLI gesture receipt includes its normal Up. No separate HDC Up API is verified.
        Box::pin(async move { if self.last == Delivery::Sent { Ok(()) } else { Err(unsupported()) } })
    }
}
impl<T: Transport, H: Host> TextBackend for Backend<'_, T, H> {
    fn literal_controls(&self) -> bool {
        true
    }
    fn begin_input(&mut self) {
        self.last = Delivery::NotSent;
    }
    fn clear_key<'a>(&'a mut self, key: ClearKey, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Delivery>> {
        Box::pin(async move {
            self.cli_input(
                match key {
                    ClearKey::SelectAll => "uitest uiInput keyEvent 2072 2017",
                    ClearKey::Delete => "uitest uiInput keyEvent 2055",
                },
                cx,
            )
            .await
        })
    }
    fn focus<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Option<TextField>>> {
        Box::pin(async move {
            let page = self.read(cx).await?;
            let mut fields = page.layout.nodes.iter().filter(|n| n.editable && n.focused);
            let Some(field) = fields.next() else {
                return Ok(None);
            };
            if fields.next().is_some()
                || !page.layout.reports_focus
                || page.layout.has_web
                || page.layout.overlay.is_some()
                || !page.layout.core_complete
            {
                return Ok(None);
            }
            // No explicit password/completeness/window identity evidence: never verify/submit/replace.
            Ok(Some(TextField {
                secure: Knowledge::Unknown,
                identity: format!("{:?}", (&field.kind, &field.ids, (field.x, field.y, field.width, field.height))),
                context: page.context.clone(),
                value: field.value_readable.then(|| SensitiveValue::new(field.text.clone())),
                unavailable: Unavailable::Unreadable,
            }))
        })
    }
    fn insert<'a>(&'a mut self, text: &'a str, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Delivery>> {
        Box::pin(self.text_input(text, cx))
    }
    fn cleanup(&mut self) -> LocalFuture<'_, Result<()>> {
        Box::pin(async move { if self.last == Delivery::Unknown { Err(unsupported()) } else { Ok(()) } })
    }
    fn submit<'a>(&'a mut self, _: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Delivery>> {
        Box::pin(async { Err(unsupported()) })
    }
    fn input_delivery(&self) -> Delivery {
        self.last
    }
}

pub(crate) async fn execute<T: Transport, H: Host>(dev: &HdcDevice<T, H>, req: Request, abort: &Abort) -> Response {
    let cancel = dev.0.state.borrow_mut().core_cancel.take().unwrap_or_default();
    if abort.is_aborted() {
        cancel.cancel();
    }
    let clock = HostClock { host: &dev.0.host, abort, cancel: cancel.clone() };
    let budget = match &req {
        Request::WaitFor { timeout_ms, .. } | Request::WaitForDisappearance { timeout_ms, .. } => *timeout_ms,
        Request::Swipe { seconds, hold, .. } => {
            8_000 + ((*seconds + if *hold > 0. { SYSTEM_HOLD_SECONDS } else { 0. }) * 1000.) as u64
        }
        Request::TapElement { scroll: Some(_), .. } | Request::ScrollCollect(_) => 60_000,
        _ => 8_000,
    };
    let cx = ExecutionContext::new(&clock, cancel.clone(), Duration::from_millis(budget));
    let mut b = Backend {
        dev,
        abort,
        cancel,
        last: Delivery::NotSent,
        revision: 0,
        delivery: Default::default(),
        context: None,
        side: Default::default(),
        scrolling: false,
        target: Default::default(),
        page: None,
        fixed_hold: None,
        coordinate_generation: None,
    };
    let target_operation = matches!(req, Request::TapElement { .. } | Request::ScrollCollect(_));
    let result = b.dispatch(req, &cx).await;
    let side = b.side.finish();
    let primary = if target_operation { b.target.finish() } else { b.last };
    let response = match result {
        Ok(mut r) => {
            if let Response::Text { outcome, .. } = &mut r {
                let facts = outcome.get_or_insert_with(Outcome::default);
                if facts.delivery.is_none() {
                    facts.delivery = Some(primary);
                }
                if side != Delivery::NotSent {
                    facts.side_effect_delivery = Some(side);
                }
            }
            r
        }
        Err(e) => {
            let mut r = failure(
                match e {
                    ExecutionError::Cancelled => ErrorCode::Cancelled,
                    ExecutionError::BudgetExhausted => ErrorCode::DeadlineExceeded,
                    ExecutionError::ContextChanged | ExecutionError::AmbiguousIdentity => ErrorCode::ContextChanged,
                    ExecutionError::InvalidSelector => ErrorCode::InvalidArgument,
                    _ => ErrorCode::UnsupportedCapability,
                },
                primary,
                if b.last == Delivery::NotSent { FailureStage::Preflight } else { FailureStage::Readback },
            );
            if let Response::Error { error: Some(error), .. } = &mut r
                && side != Delivery::NotSent
            {
                error.side_effect_delivery = Some(side);
            }
            r
        }
    };
    if dev.0.state.borrow().input_unknown {
        ictl_execution_core::control::release_unknown_response(response)
    } else {
        response
    }
}
