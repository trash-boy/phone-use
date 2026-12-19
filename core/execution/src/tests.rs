use std::time::Duration;

use phone_use_protocol::{ElementSelector, MatchMode};

use crate::{
    context::{CancelHandle, ExecutionContext, ExecutionError, TraceContext},
    model::{Knowledge, SnapshotQuality},
    selector::{MatchPurpose, rank_matches},
    test_support::{FakeBackend, FakeClock, node, snapshot},
    wait::{WaitEvidence, wait_for},
};

#[tokio::test(start_paused = true)]
async fn paired_observation_refreshes_only_the_older_reply_and_fails_closed_on_change() {
    use crate::context::paired_evidence;
    use tokio::time::sleep;
    for (refresh, changed, expected) in [(20, false, true), (20, true, false), (150, false, false)] {
        let (mut first, mut second) = (0, 0);
        let pair = paired_evidence(
            async || {
                first += 1;
                if first > 1 {
                    sleep(Duration::from_millis(refresh)).await;
                }
                Ok::<_, ()>(changed && first > 1)
            },
            async || {
                second += 1;
                sleep(Duration::from_millis(150)).await;
                Ok(42)
            },
        )
        .await
        .unwrap();
        assert_eq!(pair.is_some(), expected);
        assert_eq!((first, second), (2, 1));
    }
    let mut drained = false;
    let failure = paired_evidence(
        async || Err::<(), _>("denied"),
        async || {
            sleep(Duration::from_millis(180)).await;
            drained = true;
            Ok(())
        },
    )
    .await;
    assert_eq!(failure, Err("denied"));
    assert!(drained);
}

#[test]
fn exact_group_index_structure_and_aliases() {
    let mut tree = snapshot(vec![node("Cancel subscription"), node("Cancel"), node("")]);
    tree.nodes[2].raw_type = "android.widget.EditText".into();
    tree.nodes[2].type_aliases = vec!["EditText".into()];
    tree.nodes[2].role = Some("TextField".into());
    tree.nodes[2].identifier = Some("pkg:id/input".into());
    tree.nodes[2].identifier_aliases = vec!["input".into()];
    let matches = rank_matches(&tree, "Cancel", &ElementSelector::default(), MatchPurpose::Wait).unwrap();
    assert_eq!(matches.indices, vec![1]);
    assert_eq!(matches.select_index(1), None, "never fall back from the exact group");
    let selector = ElementSelector { kind: Some("EditText".into()), id: Some("input".into()), mode: MatchMode::Auto };
    assert_eq!(rank_matches(&tree, "", &selector, MatchPurpose::Wait).unwrap().indices, vec![2]);
    let role = ElementSelector { kind: Some("TextField".into()), ..selector.clone() };
    assert_eq!(rank_matches(&tree, "", &role, MatchPurpose::Wait).unwrap().indices, vec![2]);
    assert!(rank_matches(&tree, "", &ElementSelector::default(), MatchPurpose::Wait).is_err());
    let exact = ElementSelector { mode: MatchMode::Exact, ..Default::default() };
    assert_eq!(rank_matches(&tree, "input", &exact, MatchPurpose::Tap).unwrap().indices, vec![2]);
    assert!(rank_matches(&tree, "EditText", &exact, MatchPurpose::Tap).unwrap().indices.is_empty(), "kind is not text");
}

#[test]
fn editable_text_never_becomes_wait_evidence() {
    let mut tree = snapshot(vec![node("Saved"), node("Saved result")]);
    tree.nodes[0].editable = Knowledge::Known(true);
    let found = rank_matches(&tree, "Saved", &ElementSelector::default(), MatchPurpose::Wait).unwrap();
    assert_eq!(found.indices, vec![1]);
    assert!(found.fallback);
}

#[tokio::test(flavor = "current_thread")]
async fn disappearance_requires_complete_nonempty_uncovered_tree() {
    let empty = snapshot(vec![]);
    let mut partial = snapshot(vec![node("Other")]);
    partial.quality = SnapshotQuality::Partial;
    let mut covered = snapshot(vec![node("Other")]);
    covered.full_screen_cover = Knowledge::Unknown;
    let mut unavailable = snapshot(vec![node("Other")]);
    unavailable.quality = SnapshotQuality::Unavailable;
    for tree in [empty, partial, covered, unavailable] {
        let clock = FakeClock::default();
        let cx = ExecutionContext::new(&clock, CancelHandle::default(), Duration::from_millis(10));
        let mut backend = FakeBackend::new(vec![tree]);
        let report =
            wait_for(&mut backend, "Missing", false, &ElementSelector::default(), &cx, &TraceContext::default()).await;
        assert_eq!(report.result.unwrap_err(), ExecutionError::BudgetExhausted);
        assert_eq!(report.evidence, WaitEvidence::InsufficientEvidence);
        assert_eq!(backend.reads.get(), 1);
    }
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), Duration::from_secs(1));
    let mut backend = FakeBackend::new(vec![snapshot(vec![node("Other")])]);
    let report =
        wait_for(&mut backend, "Missing", false, &ElementSelector::default(), &cx, &TraceContext::default()).await;
    assert!(report.result.is_ok());
    assert_eq!(report.evidence, WaitEvidence::Disappeared);
    assert_eq!(report.delivery, phone_use_protocol::Delivery::NotSent);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn in_flight_read_is_bounded_and_cancel_wakes_without_more_io() {
    use crate::{
        context::{LocalFuture, RuntimeClock},
        model::{DeviceBackend, Snapshot},
    };
    struct Stalled(std::rc::Rc<std::cell::Cell<u32>>);
    impl DeviceBackend for Stalled {
        fn snapshot<'a>(
            &'a mut self,
            _cx: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, Result<Snapshot, ExecutionError>> {
            Box::pin(async move {
                self.0.set(self.0.get() + 1);
                std::future::pending().await
            })
        }
    }
    for cancellation in [false, true] {
        let clock = RuntimeClock::default();
        let cancel = CancelHandle::default();
        let cx = ExecutionContext::new(&clock, cancel.clone(), Duration::from_millis(100));
        let mut backend = Stalled(Default::default());
        let selector = ElementSelector::default();
        let trace = TraceContext::default();
        let task = wait_for(&mut backend, "Target", true, &selector, &cx, &trace);
        let control = async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            if cancellation {
                cancel.cancel();
            }
        };
        let (report, ()) = tokio::join!(task, control);
        assert_eq!(
            report.result.unwrap_err(),
            if cancellation { ExecutionError::Cancelled } else { ExecutionError::BudgetExhausted }
        );
        assert_eq!(backend.0.get(), 1);
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn cancellation_during_poll_sleep_preserves_trace_and_stops_reads() {
    use crate::context::RuntimeClock;
    let clock = RuntimeClock::default();
    let cancel = CancelHandle::default();
    let cx = ExecutionContext::new(&clock, cancel.clone(), Duration::from_secs(1));
    let selector = ElementSelector::default();
    let trace =
        TraceContext { trace_id: "a1".into(), span_id: "b1".into(), operation_id: "c1".into(), ..Default::default() };
    let mut backend = FakeBackend::new(vec![snapshot(vec![node("Other")])]);
    let task = wait_for(&mut backend, "Target", true, &selector, &cx, &trace);
    let control = async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        cancel.cancel();
    };
    let (report, ()) = tokio::join!(task, control);
    assert_eq!(report.result.unwrap_err(), ExecutionError::Cancelled);
    assert_eq!(report.trace, trace);
    assert_eq!(backend.reads.get(), 1);
}

#[test]
fn identity_and_delivery_are_not_authority_or_replay() {
    use crate::context::{DeliveryTracker, ExecutionBinding, InputPermit};
    use crate::model::ObservationStamp;
    let binding = ExecutionBinding { operation_id: "same-correlation".into(), expected: ObservationStamp::default() };
    let permit = InputPermit::checked(&binding, binding.expected).unwrap();
    assert_eq!(permit.stamp(), binding.expected);
    for stamp in [
        ObservationStamp { device_epoch: 1, ..binding.expected },
        ObservationStamp { control_generation: 1, ..binding.expected },
        ObservationStamp { geometry_generation: 1, ..binding.expected },
        ObservationStamp { revision: 1, ..binding.expected },
    ] {
        assert!(matches!(InputPermit::checked(&binding, stamp), Err(ExecutionError::ContextChanged)));
    }
    let mut tracker = DeliveryTracker::default();
    tracker.record(phone_use_protocol::Delivery::Unknown);
    tracker.record(phone_use_protocol::Delivery::Sent);
    assert_eq!(tracker.finish(), phone_use_protocol::Delivery::Unknown);
    // Snapshot-local identity is never carried into the next snapshot, even for repeated text.
    let tree = snapshot(vec![node("Same"), node("Same")]);
    assert_ne!(tree.nodes[0].key, tree.nodes[1].key);
}

#[tokio::test(flavor = "current_thread")]
async fn budget_and_cancel_stop_io() {
    for cancel_first in [false, true] {
        let clock = FakeClock::default();
        let cancel = CancelHandle::default();
        if cancel_first {
            cancel.cancel();
        }
        let cx = ExecutionContext::new(&clock, cancel, Duration::ZERO);
        let mut backend = FakeBackend::new(vec![snapshot(vec![node("Target")])]);
        let report =
            wait_for(&mut backend, "Target", true, &ElementSelector::default(), &cx, &TraceContext::default()).await;
        assert_eq!(
            report.result.unwrap_err(),
            if cancel_first { ExecutionError::Cancelled } else { ExecutionError::BudgetExhausted }
        );
        assert_eq!(backend.reads.get(), 0);
    }
    let clock = FakeClock::default();
    let cancel = CancelHandle::default();
    let cx = ExecutionContext::new(&clock, cancel.clone(), Duration::from_secs(1));
    let mut backend = FakeBackend::new(vec![snapshot(vec![node("Other")])]);
    backend.cancel_on_read = Some(cancel);
    let report =
        wait_for(&mut backend, "Target", true, &ElementSelector::default(), &cx, &TraceContext::default()).await;
    assert_eq!(report.result.unwrap_err(), ExecutionError::Cancelled);
    assert_eq!(backend.reads.get(), 1);
}
