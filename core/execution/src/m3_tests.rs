use crate::{
    context::{CancelHandle, Clock, ExecutionContext, ExecutionError, LocalFuture},
    gesture::{CleanupPermit, ContactBackend, ContactRelease, search_drag},
    model::{DeviceBackend, Knowledge, ObservationStamp, Snapshot},
    settle::{self, EvidenceSource, SettlePolicy, SettleStatus, StabilityEvidence},
    test_support::{FakeBackend, FakeClock},
};
use phone_use_protocol::Delivery;
use std::{collections::VecDeque, time::Duration};

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}
fn sample(seq: u64, at: u64, hash: u64) -> StabilityEvidence {
    StabilityEvidence {
        sequence: seq,
        captured_at: ms(at),
        stamp: ObservationStamp::default(),
        foreground: Knowledge::Known("app".into()),
        fingerprint: hash,
        reliable: true,
        loading: Knowledge::Known(false),
    }
}

#[tokio::test]
async fn automatic_settle_has_no_tree_fallback_without_measured_cheap_source() {
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(5000));
    let mut b = FakeBackend::new(vec![]);
    let report = settle::settle(&mut b, SettlePolicy::automatic(), &cx).await.unwrap();
    assert_eq!(report.status, SettleStatus::Unverified(settle::Unverified::NoCheapEvidence));
    assert_eq!(clock.now(), Duration::ZERO);
    assert_eq!(b.reads.get(), 0);
}

#[tokio::test]
async fn cheap_screenshot_pair_is_visually_stable_without_tree_reads() {
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(1000));
    let mut b = FakeBackend::new(vec![]);
    b.screenshot_evidence = true;
    let r = settle::settle(&mut b, SettlePolicy::automatic(), &cx).await.unwrap();
    assert_eq!(r.status, SettleStatus::Stable);
    assert_eq!(r.source, Some(EvidenceSource::Screenshot));
    assert_eq!(r.samples, 2);
    assert_eq!(b.captures.get(), 2);
    assert_eq!(b.reads.get(), 0);
    assert_eq!(clock.now(), ms(250));
}
#[tokio::test]
async fn changing_or_slow_screenshots_exhaust_budget_without_tree_fallback() {
    for slow in [false, true] {
        let clock = FakeClock::default();
        let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(1000));
        let mut b = FakeBackend::new(vec![]);
        b.screenshot_evidence = true;
        b.capture_hangs = slow;
        b.pixels = [vec![0, 0, 0, 255], vec![1, 0, 0, 255]].into();
        let r = settle::settle(&mut b, SettlePolicy::automatic(), &cx).await.unwrap();
        assert_eq!(r.status, SettleStatus::Unverified(settle::Unverified::BudgetExceeded));
        assert_eq!(b.reads.get(), 0);
        assert_eq!(clock.now(), ms(400));
    }
}

struct EvidenceBackend {
    samples: VecDeque<StabilityEvidence>,
    calls: Vec<EvidenceSource>,
}
impl DeviceBackend for EvidenceBackend {
    fn snapshot<'a>(&'a mut self, _: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Snapshot, ExecutionError>> {
        panic!("settle must not dump the tree when frames are available")
    }
    fn stability_sources(&self) -> Vec<EvidenceSource> {
        vec![EvidenceSource::Tree, EvidenceSource::Frame]
    }
    fn stability_probe<'a>(
        &'a mut self,
        source: EvidenceSource,
        _: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Option<StabilityEvidence>, ExecutionError>> {
        Box::pin(async move {
            self.calls.push(source);
            Ok(self.samples.pop_front())
        })
    }
}

#[tokio::test]
async fn frames_precede_tree_and_snap_pause_does_not_end_observation_window() {
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(5000));
    let mut b = EvidenceBackend {
        samples: [sample(1, 0, 1), sample(2, 100, 1), sample(3, 200, 2), sample(4, 300, 2)].into(),
        calls: vec![],
    };
    let r = settle::settle(&mut b, SettlePolicy::automatic(), &cx).await.unwrap();
    assert_eq!(r.status, SettleStatus::Unverified(settle::Unverified::BudgetExceeded));
    assert_eq!(clock.now(), ms(400));
    assert!(b.calls.iter().all(|s| *s == EvidenceSource::Frame));
}

#[tokio::test]
async fn duplicate_sequences_and_old_or_changed_context_are_not_stable() {
    for samples in [
        vec![sample(1, 0, 1), sample(1, 100, 1), sample(1, 200, 1), sample(1, 300, 1)],
        vec![sample(1, 0, 1), sample(2, 100, 1), sample(3, 200, 1), {
            let mut s = sample(4, 300, 1);
            s.stamp.geometry_generation = 1;
            s
        }],
        vec![sample(1, 0, 1), sample(2, 100, 1), sample(3, 200, 1), {
            let mut s = sample(4, 300, 1);
            s.foreground = Knowledge::Unknown;
            s
        }],
    ] {
        let clock = FakeClock::default();
        let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(5000));
        let mut b = EvidenceBackend { samples: samples.into(), calls: vec![] };
        assert_ne!(settle::settle(&mut b, SettlePolicy::automatic(), &cx).await.unwrap().status, SettleStatus::Stable);
    }
}

#[tokio::test]
async fn distinct_reliable_samples_across_window_can_be_stable() {
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(5000));
    let mut b = EvidenceBackend {
        samples: [sample(1, 0, 1), sample(2, 100, 1), sample(3, 200, 1), sample(4, 300, 1)].into(),
        calls: vec![],
    };
    assert_eq!(settle::settle(&mut b, SettlePolicy::automatic(), &cx).await.unwrap().status, SettleStatus::Stable);
    assert_eq!(clock.now(), ms(300));
}

#[tokio::test]
async fn hanging_probe_is_capped_at_200ms_and_total_settle_at_400ms() {
    struct Hanging {
        calls: u32,
    }
    impl DeviceBackend for Hanging {
        fn snapshot<'a>(
            &'a mut self,
            _: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, Result<Snapshot, ExecutionError>> {
            panic!("no tree")
        }
        fn stability_sources(&self) -> Vec<EvidenceSource> {
            vec![EvidenceSource::Frame]
        }
        fn stability_probe<'a>(
            &'a mut self,
            _: EvidenceSource,
            _: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, Result<Option<StabilityEvidence>, ExecutionError>> {
            Box::pin(async move {
                self.calls += 1;
                std::future::pending().await
            })
        }
    }
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(5000));
    let mut b = Hanging { calls: 0 };
    assert_eq!(
        settle::settle(&mut b, SettlePolicy::automatic(), &cx).await.unwrap().status,
        SettleStatus::Unverified(settle::Unverified::BudgetExceeded)
    );
    assert_eq!(clock.now(), ms(400));
    assert_eq!(b.calls, 2);
}

struct ContactFake {
    cancel: CancelHandle,
    events: Vec<&'static str>,
    unknown: bool,
    release_fails: bool,
    cancel_at: usize,
    release_hangs: bool,
}
impl ContactBackend for ContactFake {
    fn contact<'a>(
        &'a mut self,
        down: bool,
        _: (f64, f64),
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
        Box::pin(async move {
            cx.checkpoint()?;
            self.events.push(if down { "down" } else { "move" });
            if self.events.len() == self.cancel_at {
                self.cancel.cancel();
            }
            Ok(if self.unknown { Delivery::Unknown } else { Delivery::Sent })
        })
    }
    fn release<'a>(&'a mut self, _: CleanupPermit, _: (f64, f64)) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move {
            self.events.push("up");
            if self.release_hangs {
                std::future::pending::<()>().await;
            }
            if self.release_fails { Err(ExecutionError::Backend("offline".into())) } else { Ok(()) }
        })
    }
}

#[tokio::test]
async fn cancelled_or_unknown_down_is_never_repeated_and_always_awaits_up() {
    for unknown in [false, true] {
        let clock = FakeClock::default();
        let cancel = CancelHandle::default();
        let cx = ExecutionContext::new(&clock, cancel.clone(), ms(5000));
        let mut b =
            ContactFake { cancel, events: vec![], unknown, release_fails: false, cancel_at: 1, release_hangs: false };
        let report = search_drag(&mut b, (1., 2.), (1., 100.), &cx).await;
        assert_eq!(b.events, ["down", "up"]);
        assert_eq!(report.release, ContactRelease::Released);
        assert!(report.result.is_err());
        assert_eq!(report.delivery, if unknown { Delivery::Unknown } else { Delivery::Sent });
    }
}

#[tokio::test]
async fn cleanup_failure_is_release_unknown_not_stopped() {
    let clock = FakeClock::default();
    let cancel = CancelHandle::default();
    let cx = ExecutionContext::new(&clock, cancel.clone(), ms(5000));
    let mut b =
        ContactFake { cancel, events: vec![], unknown: false, release_fails: true, cancel_at: 1, release_hangs: false };
    assert_eq!(search_drag(&mut b, (1., 2.), (1., 100.), &cx).await.release, ContactRelease::Unknown);
    assert_eq!(b.events, ["down", "up"]);
}

#[tokio::test]
async fn cancel_at_each_search_contact_boundary_finishes_only_with_up() {
    for cancel_at in [1, 2, 25, 51] {
        let clock = FakeClock::default();
        let cancel = CancelHandle::default();
        let cx = ExecutionContext::new(&clock, cancel.clone(), ms(5000));
        let mut b = ContactFake {
            cancel,
            events: vec![],
            unknown: false,
            release_fails: false,
            cancel_at,
            release_hangs: false,
        };
        let r = search_drag(&mut b, (1., 2.), (1., 100.), &cx).await;
        assert_eq!(r.result, Err(ExecutionError::Cancelled));
        assert_eq!(b.events.len(), cancel_at + 1);
        assert_eq!(b.events.last(), Some(&"up"));
        assert_eq!(r.delivery, Delivery::Sent);
    }
}
#[tokio::test]
async fn cleanup_has_its_own_500ms_budget_after_cancel() {
    let clock = FakeClock::default();
    let cancel = CancelHandle::default();
    let cx = ExecutionContext::new(&clock, cancel.clone(), ms(10));
    let mut b =
        ContactFake { cancel, events: vec![], unknown: false, release_fails: false, cancel_at: 1, release_hangs: true };
    let r = search_drag(&mut b, (1., 2.), (1., 100.), &cx).await;
    assert_eq!(r.release, ContactRelease::Unknown);
    assert_eq!(clock.now(), ms(500));
    assert_eq!(b.events, ["down", "up"]);
}

use crate::scroll::{self, ScrollBackend, ScrollPage, ViewportFingerprint};
use phone_use_protocol::{ElementSelector, ScrollCollect, ScrollStop};
#[derive(Clone)]
struct Page {
    content: &'static str,
    reliable: bool,
}
impl ScrollPage for Page {
    type Row = &'static str;
    fn context_identity(&self) -> Option<String> {
        Some("fake device/app/geometry".into())
    }
    fn fingerprint(&self) -> Option<ViewportFingerprint> {
        self.reliable.then(|| ViewportFingerprint(vec![self.content.into()]))
    }
    fn reachable(&self, text: &str, _: &ElementSelector, _: usize, exact: bool) -> bool {
        if exact { self.content == text } else { self.content.contains(text) }
    }
    fn target_identity(&self, _: &str, _: &ElementSelector, _: usize) -> Option<String> {
        Some(self.content.into())
    }
    fn rows(&self, before: Option<&Self>, _: &ScrollCollect) -> Vec<Self::Row> {
        if before.is_some_and(|p| p.content == self.content) { vec![] } else { vec![self.content] }
    }
    fn contains(&self, _: &ScrollCollect) -> bool {
        false
    }
}
struct ScrollFake {
    pages: VecDeque<Page>,
    strokes: Vec<bool>,
    reads: u32,
}
impl ScrollBackend for ScrollFake {
    type Page = Page;
    fn page<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Page, ExecutionError>> {
        Box::pin(async move {
            cx.checkpoint()?;
            self.reads += 1;
            Ok(if self.pages.len() > 1 { self.pages.pop_front().unwrap() } else { self.pages.front().unwrap().clone() })
        })
    }
    fn scroll<'a>(
        &'a mut self,
        _: bool,
        _: Option<f64>,
        small: bool,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move {
            cx.checkpoint()?;
            self.strokes.push(small);
            Ok(())
        })
    }
}
fn scroll_fake(pages: &[&'static str]) -> ScrollFake {
    ScrollFake {
        pages: pages.iter().map(|&content| Page { content, reliable: true }).collect(),
        strokes: vec![],
        reads: 0,
    }
}
fn scan(max: u32) -> ScrollCollect {
    ScrollCollect { down: true, max_scrolls: max, limit: 100, filter: String::new(), until: String::new(), x: None }
}

#[tokio::test]
async fn ax_failure_does_not_disable_independent_capture() {
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(1000));
    let mut b = FakeBackend::new(vec![]);
    b.snapshot_failure = Some("AX unavailable".into());
    assert!(b.snapshot(&cx).await.is_err());
    assert_eq!(b.screenshot(&cx).await.unwrap().width, 1);
    assert_eq!(b.captures.get(), 1);
    assert_eq!(b.reads.get(), 1);
}

#[tokio::test]
async fn end_requires_landed_content_and_two_small_probes_within_scroll_limit() {
    for max in [1, 2, 3] {
        let clock = FakeClock::default();
        let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(30000));
        let mut b = scroll_fake(&["origin"]);
        let r = scroll::scroll_collect(&mut b, &scan(max), &cx).await.unwrap();
        assert_eq!(r.reason, if max < 3 { ScrollStop::MaxScrolls } else { ScrollStop::End });
        assert_eq!(r.rows, ["origin"]);
        assert_eq!(b.strokes, [false, true, true][..max as usize]);
    }
}
#[tokio::test]
async fn snap_and_rebound_transients_are_neither_new_rows_nor_end() {
    // The first post-input sample pauses/overshoots; it is replaced before the settled page is collected.
    for transient in ["snap pause", "overshoot"] {
        let clock = FakeClock::default();
        let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(30000));
        let mut b = scroll_fake(&["origin", transient, "landed", "landed"]);
        let r = scroll::scroll_collect(&mut b, &scan(1), &cx).await.unwrap();
        assert_eq!(r.rows, ["origin", "landed"]);
        assert_eq!(r.reason, ScrollStop::MaxScrolls);
        assert_eq!(clock.now(), ms(500));
    }
}
#[tokio::test]
async fn rebound_to_origin_requires_repeated_probes_and_new_content_resets_end() {
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(30000));
    let mut b = scroll_fake(&["origin", "overshoot", "origin", "origin", "origin", "new row", "new row"]);
    let r = scroll::scroll_collect(&mut b, &scan(2), &cx).await.unwrap();
    assert_eq!(r.rows, ["origin", "new row"]);
    assert_eq!(r.reason, ScrollStop::MaxScrolls);
    assert_eq!(b.strokes, [false, true]);
}
#[tokio::test]
async fn incomplete_or_loading_viewports_cannot_prove_end() {
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(30000));
    let mut b = scroll_fake(&["partial"]);
    b.pages[0].reliable = false;
    assert!(matches!(scroll::scroll_collect(&mut b, &scan(5), &cx).await, Err(ExecutionError::BudgetExhausted)));
    assert_eq!(b.strokes, [false]);
}

#[tokio::test(start_paused = true)]
async fn finite_atomic_gesture_awaits_receipt_then_cleanup_without_replay() {
    use crate::gesture::{AtomicGesture, AtomicGestureBackend, atomic_gesture};
    struct Atomic {
        cancel: CancelHandle,
        mode: &'static str,
        events: Vec<&'static str>,
        delivery: Delivery,
    }
    impl AtomicGestureBackend for Atomic {
        fn execute<'a>(
            &'a mut self,
            _: AtomicGesture,
            _: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
            Box::pin(async move {
                self.events.push("send");
                self.cancel.cancel();
                tokio::task::yield_now().await;
                self.events.push("receipt");
                self.delivery = if self.mode == "unknown" { Delivery::Unknown } else { Delivery::Sent };
                Ok(self.delivery)
            })
        }
        fn input_delivery(&self) -> Delivery {
            self.delivery
        }
        fn release<'a>(&'a mut self, _: CleanupPermit, _: (f64, f64)) -> LocalFuture<'a, Result<(), ExecutionError>> {
            Box::pin(async move {
                self.events.push("up");
                if self.mode == "hang" {
                    std::future::pending::<()>().await;
                }
                tokio::task::yield_now().await;
                self.events.push("released");
                Ok(())
            })
        }
    }
    for mode in ["cancel", "unknown", "hang"] {
        let clock = crate::context::RuntimeClock::default();
        let cancel = CancelHandle::default();
        let cx = ExecutionContext::new(&clock, cancel.clone(), ms(2000));
        let mut b = Atomic { cancel, mode, events: vec![], delivery: Delivery::NotSent };
        let r = atomic_gesture(&mut b, AtomicGesture::Stroke { from: (1., 1.), to: (1., 1.), duration: ms(1000) }, &cx)
            .await;
        assert!(r.result.is_err());
        assert_eq!(r.delivery, if mode == "cancel" { Delivery::Sent } else { Delivery::Unknown });
        assert_eq!(r.release, if mode == "hang" { ContactRelease::Unknown } else { ContactRelease::Released });
        assert_eq!(
            b.events,
            if mode == "hang" { vec!["send", "receipt", "up"] } else { vec!["send", "receipt", "up", "released"] }
        );
        if mode == "hang" {
            assert_eq!(clock.now(), ms(500));
        }
    }
}

#[tokio::test]
async fn p1a_search_reserves_return_strokes_and_refreshes_once() {
    for max in [1, 3] {
        let clock = FakeClock::default();
        let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(30000));
        let mut pages = vec!["other"; max as usize * 2];
        pages.extend(["wanted partial", "wanted partial", "wanted partial"]);
        let mut b = scroll_fake(&pages);
        let r = scroll::find_with_scroll(
            &mut b,
            Page { content: "wanted partial", reliable: true },
            "wanted",
            &ElementSelector::default(),
            0,
            phone_use_protocol::ScrollSearch { down: true, max },
            &cx,
        )
        .await
        .unwrap();
        assert_eq!(r.back, 1);
        assert_eq!(r.page.content, "wanted partial");
        assert_eq!(b.reads, (r.scrolls + r.back) * 2 + 1);
    }
}
#[tokio::test]
async fn p1a_search_single_refresh_after_landing() {
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(30000));
    let mut b = scroll_fake(&["wanted"]);
    scroll::find_with_scroll(
        &mut b,
        Page { content: "other", reliable: true },
        "wanted",
        &ElementSelector::default(),
        0,
        phone_use_protocol::ScrollSearch { down: true, max: 1 },
        &cx,
    )
    .await
    .unwrap();
    assert_eq!(b.reads, 3);
    assert_eq!(clock.now(), ms(250));
}
#[tokio::test]
async fn p1a_completed_receipt_at_deadline_is_preserved() {
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(500));
    assert_eq!(
        cx.run(async {
            clock.0.set(ms(500));
            Ok(7)
        })
        .await,
        Ok(7)
    );
}
#[tokio::test]
async fn p1a_explicit_settle_keeps_long_budget() {
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(5000));
    let mut b = EvidenceBackend { samples: (0..30).map(|i| sample(i + 1, i * 100, i)).collect(), calls: vec![] };
    assert_eq!(
        settle::settle(&mut b, SettlePolicy::explicit(ms(2500)), &cx).await.unwrap().status,
        SettleStatus::TimedOut
    );
    assert_eq!(clock.now(), ms(2500));
}
#[tokio::test]
async fn p1a_missing_probe_resets_stability_anchor() {
    struct Gaps(&'static str);
    impl DeviceBackend for Gaps {
        fn snapshot<'a>(
            &'a mut self,
            _: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, Result<Snapshot, ExecutionError>> {
            panic!("no tree")
        }
        fn stability_sources(&self) -> Vec<EvidenceSource> {
            vec![EvidenceSource::Frame]
        }
        fn stability_probe<'a>(
            &'a mut self,
            _: EvidenceSource,
            cx: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, Result<Option<StabilityEvidence>, ExecutionError>> {
            Box::pin(async move {
                let at = cx.now().as_millis() as u64;
                if at == 100 {
                    match self.0 {
                        "error" => return Err(ExecutionError::Backend("probe failed".into())),
                        "timeout" => return std::future::pending().await,
                        _ => {}
                    }
                }
                let rebound = if self.0 == "timeout" { 400 } else { 300 };
                Ok((at == 0 || at == rebound).then(|| sample(at + 1, at, 1)))
            })
        }
    }
    for mode in ["none", "error", "timeout"] {
        let clock = FakeClock::default();
        let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(5000));
        let r = settle::settle(&mut Gaps(mode), SettlePolicy::explicit(ms(700)), &cx).await.unwrap();
        assert_ne!(r.status, SettleStatus::Stable, "{mode}");
    }
}
#[tokio::test]
async fn p1a_old_frame_does_not_starve_fresh_source_or_count_as_sample() {
    struct OldFrame;
    impl DeviceBackend for OldFrame {
        fn snapshot<'a>(
            &'a mut self,
            _: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, Result<Snapshot, ExecutionError>> {
            panic!("no tree")
        }
        fn stability_sources(&self) -> Vec<EvidenceSource> {
            vec![EvidenceSource::Frame, EvidenceSource::Screenshot]
        }
        fn stability_probe<'a>(
            &'a mut self,
            source: EvidenceSource,
            cx: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, Result<Option<StabilityEvidence>, ExecutionError>> {
            Box::pin(async move {
                let at = if source == EvidenceSource::Frame { 0 } else { cx.now().as_millis() as u64 };
                Ok(Some(sample(at + 1, at, 1)))
            })
        }
    }
    let clock = FakeClock::default();
    clock.0.set(ms(1000));
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(5000));
    let r = settle::settle(&mut OldFrame, SettlePolicy::automatic(), &cx).await.unwrap();
    assert_eq!(r.status, SettleStatus::Stable);
    assert_eq!(r.samples, 2);
}
#[tokio::test]
async fn p1a_unsent_down_does_not_release_or_poison_delivery() {
    struct Unsent;
    impl ContactBackend for Unsent {
        fn contact<'a>(
            &'a mut self,
            _: bool,
            _: (f64, f64),
            _: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
            Box::pin(async { Ok(Delivery::NotSent) })
        }
        fn release<'a>(&'a mut self, _: CleanupPermit, _: (f64, f64)) -> LocalFuture<'a, Result<(), ExecutionError>> {
            Box::pin(async { panic!("unsent Down owns no contact") })
        }
    }
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(5000));
    let r = search_drag(&mut Unsent, (1., 1.), (1., 100.), &cx).await;
    assert_eq!(r.delivery, Delivery::NotSent);
    assert_eq!(r.release, ContactRelease::NotNeeded);
}

#[tokio::test]
async fn p1a_cleanup_permit_cannot_bypass_foreign_read_only_scope() {
    struct WrongScope;
    impl ContactBackend for WrongScope {
        fn contact<'a>(
            &'a mut self,
            _: bool,
            _: (f64, f64),
            _: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
            Box::pin(async { Ok(Delivery::Unknown) })
        }
        fn release<'a>(
            &'a mut self,
            permit: CleanupPermit,
            _: (f64, f64),
        ) -> LocalFuture<'a, Result<(), ExecutionError>> {
            Box::pin(async move {
                crate::control::InputScope::read_only()
                    .run(crate::control::cleanup_scope(permit, async {
                        assert!(
                            crate::control::input_boundary().is_err(),
                            "foreign cleanup scope cannot authorize raw input"
                        );
                    }))
                    .await
                    .unwrap_err();
                Ok(())
            })
        }
    }
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(5000));
    search_drag(&mut WrongScope, (1., 1.), (1., 100.), &cx).await;
}

#[tokio::test]
async fn p1a_cleanup_cannot_authorize_ordinary_input() {
    struct Cleanup;
    impl ContactBackend for Cleanup {
        fn contact<'a>(
            &'a mut self,
            _: bool,
            _: (f64, f64),
            _: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
            Box::pin(async { Ok(Delivery::Unknown) })
        }
        fn release<'a>(
            &'a mut self,
            permit: CleanupPermit,
            _: (f64, f64),
        ) -> LocalFuture<'a, Result<(), ExecutionError>> {
            Box::pin(async move {
                crate::control::cleanup_scope(permit, async {
                    assert!(crate::control::input_boundary().is_err(), "Up permit cannot authorize Down/text");
                })
                .await
                .unwrap();
                Ok(())
            })
        }
    }
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(5000));
    search_drag(&mut Cleanup, (1., 1.), (1., 100.), &cx).await;
}

#[tokio::test]
async fn p1a_return_uses_overlap_allowance_and_prefers_exact() {
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(30000));
    let mut b = scroll_fake(&["other", "other", "other", "other", "wanted", "wanted", "wanted"]);
    let r = scroll::find_with_scroll(
        &mut b,
        Page { content: "wanted partial", reliable: true },
        "wanted",
        &ElementSelector::default(),
        0,
        phone_use_protocol::ScrollSearch { down: true, max: 1 },
        &cx,
    )
    .await
    .unwrap();
    assert_eq!((r.scrolls, r.back), (1, 2));
    assert_eq!(r.page.content, "wanted");
}

#[tokio::test]
async fn p1a_missing_refresh_target_fails_without_another_landing_loop() {
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(30000));
    let mut b = scroll_fake(&["wanted", "wanted", "other"]);
    assert!(
        scroll::find_with_scroll(
            &mut b,
            Page { content: "origin", reliable: true },
            "wanted",
            &ElementSelector::default(),
            0,
            phone_use_protocol::ScrollSearch { down: true, max: 1 },
            &cx
        )
        .await
        .is_err()
    );
    assert_eq!(b.reads, 3);
}

#[tokio::test]
async fn p1a_cancel_after_forward_stroke_never_rolls_back() {
    struct CancelScroll {
        inner: ScrollFake,
        cancel: CancelHandle,
    }
    impl ScrollBackend for CancelScroll {
        type Page = Page;
        fn page<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Page, ExecutionError>> {
            self.inner.page(cx)
        }
        fn scroll<'a>(
            &'a mut self,
            down: bool,
            x: Option<f64>,
            small: bool,
            cx: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, Result<(), ExecutionError>> {
            Box::pin(async move {
                self.inner.scroll(down, x, small, cx).await?;
                self.cancel.cancel();
                Ok(())
            })
        }
    }
    let clock = FakeClock::default();
    let cancel = CancelHandle::default();
    let cx = ExecutionContext::new(&clock, cancel.clone(), ms(30000));
    let mut b = CancelScroll { inner: scroll_fake(&["other"]), cancel };
    let result = scroll::find_with_scroll(
        &mut b,
        Page { content: "wanted partial", reliable: true },
        "wanted",
        &ElementSelector::default(),
        0,
        phone_use_protocol::ScrollSearch { down: true, max: 1 },
        &cx,
    )
    .await;
    assert!(matches!(result, Err(ExecutionError::Cancelled)));
    assert_eq!(b.inner.strokes.len(), 1);
}

#[tokio::test]
async fn p1a_unsent_move_releases_last_possible_contact_point() {
    struct Move {
        calls: u32,
    }
    impl ContactBackend for Move {
        fn contact<'a>(
            &'a mut self,
            _: bool,
            _: (f64, f64),
            _: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
            Box::pin(async move {
                self.calls += 1;
                if self.calls == 1 {
                    Ok(Delivery::Sent)
                } else {
                    Err(ExecutionError::BeforeSend(Box::new(ExecutionError::ContextChanged)))
                }
            })
        }
        fn release<'a>(
            &'a mut self,
            permit: CleanupPermit,
            point: (f64, f64),
        ) -> LocalFuture<'a, Result<(), ExecutionError>> {
            Box::pin(async move {
                assert_eq!(point, permit.point());
                assert_eq!(point, (10., 10.));
                Ok(())
            })
        }
    }
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(5000));
    let r = search_drag(&mut Move { calls: 0 }, (10., 10.), (10., 100.), &cx).await;
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(r.release, ContactRelease::Released);
}

#[tokio::test]
async fn p1a_invalid_cleanup_permit_never_polls_work() {
    struct ForeignCleanup;
    impl ContactBackend for ForeignCleanup {
        fn contact<'a>(
            &'a mut self,
            _: bool,
            _: (f64, f64),
            _: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
            Box::pin(async { Ok(Delivery::Unknown) })
        }
        fn release<'a>(
            &'a mut self,
            permit: CleanupPermit,
            _: (f64, f64),
        ) -> LocalFuture<'a, Result<(), ExecutionError>> {
            Box::pin(async move {
                let polled = std::cell::Cell::new(false);
                crate::control::InputScope::read_only()
                    .run(crate::control::cleanup_scope(permit, async {
                        polled.set(true);
                    }))
                    .await
                    .unwrap_err();
                assert!(!polled.get(), "invalid cleanup permit must reject before polling transport work");
                Ok(())
            })
        }
    }
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(5000));
    search_drag(&mut ForeignCleanup, (10., 10.), (10., 100.), &cx).await;
}

#[tokio::test]
async fn slow_scroll_landing_uses_backend_window_and_outer_deadline() {
    struct Slow {
        budget: Duration,
        reads: u32,
    }
    impl ScrollBackend for Slow {
        type Page = Page;
        fn landing_budget(&self) -> Duration {
            self.budget
        }
        fn page<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Page, ExecutionError>> {
            Box::pin(async move {
                self.reads += 1;
                cx.sleep(Duration::from_millis(2500)).await?;
                Ok(Page { content: "stable", reliable: true })
            })
        }
        fn scroll<'a>(
            &'a mut self,
            _: bool,
            _: Option<f64>,
            _: bool,
            _: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, Result<(), ExecutionError>> {
            Box::pin(async { Ok(()) })
        }
    }
    for (window, outer, success) in [(2500, 20000, false), (10000, 20000, true), (10000, 3000, false)] {
        let clock = FakeClock::default();
        let cx = ExecutionContext::new(&clock, CancelHandle::default(), ms(outer));
        let mut b = Slow { budget: ms(window), reads: 0 };
        let result = scroll::landed(&mut b, &cx).await;
        assert_eq!(result.is_ok(), success);
        if success {
            assert_eq!(b.reads, 2);
            assert_eq!(clock.now(), ms(5250));
        } else {
            assert!(matches!(result, Err(ExecutionError::BudgetExhausted)));
            assert!(clock.now() <= ms(window.min(outer)));
        }
    }
}
