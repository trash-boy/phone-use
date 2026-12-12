use crate::{
    context::{CancelHandle, ExecutionContext},
    control::{ContactRelease, ControlFence, ControlPhase, Owner},
    identity::{IdentityFrame, TrackNode, associate},
    test_support::FakeClock,
};
use phone_use_protocol::Delivery;
use std::time::Duration;

#[test]
fn x1_shared_identity_fixture() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!("../tests/fixtures/x1.json")).unwrap();
    for case in fixture["identity"].as_array().unwrap() {
        let nodes = |name: &str| {
            case[name]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| TrackNode { identifier: row[0].as_str().unwrap().into(), key: row.to_string() })
                .collect::<Vec<_>>()
        };
        let old = nodes("before");
        let new = nodes("after");
        let result = crate::identity::overlap(&old, &new);
        assert_eq!(result.is_err(), case["ambiguous"] == true, "{}", case["name"]);
        if case["ambiguous"] == true {
            assert_eq!(result, Err(crate::context::ExecutionError::AmbiguousIdentity));
        }
        if let Some(expected) = case["overlap"].as_u64() {
            assert_eq!(result.unwrap(), expected as usize, "{}", case["name"]);
        }
    }
}

/// Native HID policy seam; both native hosts call this same search_drag implementation.
#[tokio::test]
async fn x1_shared_native_contact_cancellation_and_late_receipts() {
    use crate::{
        context::{Clock, ExecutionError, LocalFuture},
        gesture::{CleanupPermit, ContactBackend, search_drag},
    };
    struct Native<'a> {
        fault: &'a str,
        cancel: CancelHandle,
        events: Vec<&'static str>,
        clock: &'a FakeClock,
        fence: ControlFence,
        handoff: bool,
    }
    impl ContactBackend for Native<'_> {
        fn contact<'a>(
            &'a mut self,
            initial: bool,
            _: (f64, f64),
            _: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
            Box::pin(async move {
                assert!(initial, "cancelled/unknown samples must never replay");
                self.events.push("down-write");
                self.clock.sleep(Duration::from_millis(20)).await;
                self.events.push("down-stopped");
                if self.handoff {
                    self.fence.request_takeover().unwrap();
                }
                self.cancel.cancel();
                if self.fault == "duplicate" {
                    self.cancel.cancel();
                }
                if matches!(self.fault, "lost" | "late") {
                    return Err(ExecutionError::Backend("lost reply".into()));
                }
                Ok(Delivery::Sent)
            })
        }
        fn release<'a>(
            &'a mut self,
            permit: CleanupPermit,
            point: (f64, f64),
        ) -> LocalFuture<'a, Result<(), ExecutionError>> {
            Box::pin(async move {
                assert_eq!(self.events.last(), Some(&"down-stopped"), "Up must not overtake the in-flight write");
                assert_eq!(permit.point(), point);
                assert_eq!(permit.sequence(), 1);
                assert!(permit.gesture() > 0);
                assert_eq!(permit.generation(), Some(0), "cleanup retains the old owner's generation");
                if self.handoff {
                    assert!(self.fence.lease(Owner::Human).is_err(), "no handoff before release");
                }
                self.events.push("up-write");
                if matches!(self.fault, "timeout" | "late") {
                    std::future::pending::<()>().await;
                }
                self.events.push("up-stopped");
                Ok(())
            })
        }
    }
    let fixture: serde_json::Value = serde_json::from_str(include_str!("../tests/fixtures/x1.json")).unwrap();
    for case in fixture["cancellation"].as_array().unwrap() {
        for event in fixture["lifecycle"].as_array().unwrap() {
            let clock = FakeClock::default();
            let cancel = CancelHandle::default();
            let fault = case["fault"].as_str().unwrap();
            if fault == "before" {
                cancel.cancel();
            }
            let cx = ExecutionContext::new(&clock, cancel.clone(), Duration::from_secs(2));
            let fence = ControlFence::default();
            let mut backend = Native {
                fault,
                cancel,
                events: vec![],
                clock: &clock,
                fence: fence.clone(),
                handoff: event == "owner_fence_revoke",
            };
            let old = fence.lease(Owner::Actor).unwrap();
            let flight = fence.start(&old).unwrap();
            let report = crate::control::InputScope::local(old.clone())
                .run(search_drag(&mut backend, (10., 10.), (10., 100.), &cx))
                .await;
            assert_eq!(serde_json::to_value(report.delivery).unwrap(), case["delivery"], "{case}");
            assert_eq!(
                backend.events.iter().filter(|&&s| s == "down-write").count() as u64,
                case["writes"].as_u64().unwrap()
            );
            if fault != "before" {
                assert!(backend.events.contains(&"up-write"));
            }
            flight.finish(report.delivery, report.release);
            assert_eq!(fence.snapshot().phase == ControlPhase::NeedsReconciliation, case["blocked"] == true, "{case}");
            if matches!(fault, "timeout" | "late") {
                assert!(!fence.observation().observed());
                assert!(fence.start(&old).is_err());
                assert_eq!(clock.0.get(), Duration::from_millis(520));
            }
        }
    }
}

#[test]
fn x1_release_unknown_requires_explicit_reconciliation_even_on_first_input() {
    let fence = ControlFence::default();
    let lease = fence.lease(Owner::Actor).unwrap();
    fence.start(&lease).unwrap().finish(Delivery::Sent, ContactRelease::Unknown);
    assert!(!fence.observation().observed(), "pixels cannot prove the finger was released");
    assert_eq!(fence.snapshot().phase, ControlPhase::NeedsReconciliation);
    assert!(fence.lease(Owner::Actor).is_err());
    assert!(fence.lease(Owner::Human).is_err());
    fence.reconcile(fence.snapshot().generation).unwrap();
    assert!(fence.observation().observed());
    assert!(lease.check().is_err(), "old input must never replay");
}

#[test]
fn x1_wire_release_fact_survives_side_effects_and_preserves_legacy_recovery() {
    use crate::control::{release_unknown_response, response_facts};
    use phone_use_protocol::{ErrorCode, ExecutionError, FailureStage, Request, Response, TraceContext};
    let req = Request::Tap { x: 1., y: 1., count: 1 };
    let legacy = Response::error("lost reply").with_failure(Delivery::Unknown, FailureStage::Reply);
    let strict = release_unknown_response(legacy.clone());
    let sent_error = Response::error("readback failed").with_failure(Delivery::Sent, FailureStage::Readback);
    for (r, blocks_observation) in [(legacy, false), (strict, true), (sent_error, false)] {
        let fence = ControlFence::default();
        let input = fence.start(&fence.lease(Owner::Actor).unwrap()).unwrap();
        let (delivery, release) = response_facts(&req, &r);
        input.finish(delivery, release);
        assert!(fence.lease(Owner::Actor).is_err(), "uncertain finite errors still require fresh observation");
        assert_eq!(!fence.observation().observed(), blocks_observation);
    }
    let mut error =
        ExecutionError::new(ErrorCode::Cancelled, Delivery::NotSent, FailureStage::Readback, TraceContext::default());
    error.side_effect_delivery = Some(Delivery::Unknown);
    let r = release_unknown_response(Response::execution_error(error));
    assert_eq!(r.delivery(&req), Delivery::NotSent, "target tap never occurred");
    assert_eq!(response_facts(&req, &r), (Delivery::Unknown, ContactRelease::Unknown));
}

fn frame(keys: &[(&str, &str)], revision: u64, ms: u64) -> IdentityFrame {
    IdentityFrame {
        context: "device:1:owner:2:geometry:3:app:window".into(),
        revision,
        at: Duration::from_millis(ms),
        nodes: keys.iter().map(|(id, key)| TrackNode { identifier: (*id).into(), key: (*key).into() }).collect(),
    }
}

#[test]
fn x1_track_identity_rejects_one_to_many_reuse_and_context_or_time_changes() {
    let a = frame(&[("a", "Button:A"), ("b", "Button:B")], 1, 0);
    let b = frame(&[("b", "Button:B"), ("c", "Button:C")], 2, 250);
    let tracks = associate(&a, &b).unwrap();
    assert_eq!(tracks[0].before, 1);
    assert_eq!(tracks[0].after, 0);
    let mut other_before = a.clone();
    let mut other_after = b.clone();
    other_before.context = "another-device".into();
    other_after.context = "another-device".into();
    assert_ne!(tracks[0].track, associate(&other_before, &other_after).unwrap()[0].track);
    for bad in [
        frame(&[("b", "Button:B"), ("b", "Button:B")], 2, 250),
        frame(&[("b", "Button:B"), ("b", "Button:different")], 2, 250),
        IdentityFrame { context: "new epoch".into(), ..b.clone() },
        IdentityFrame { at: Duration::from_secs(6), ..b.clone() },
        IdentityFrame { revision: 1, ..b.clone() },
        IdentityFrame { revision: 34, ..b.clone() },
    ] {
        assert!(associate(&a, &bad).is_err());
    }
    let anonymous = frame(&[("", "same"), ("", "same")], 2, 250);
    assert!(associate(&frame(&[("", "same"), ("", "same")], 1, 0), &anonymous).is_err());
}

#[tokio::test]
async fn x1_release_timeout_is_unknown_and_preserves_possible_delivery() {
    use crate::context::{ExecutionError, LocalFuture};
    use crate::gesture::{CleanupPermit, ContactBackend, search_drag};
    struct Contact;
    impl ContactBackend for Contact {
        fn contact<'a>(
            &'a mut self,
            _: bool,
            _: (f64, f64),
            _: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
            Box::pin(async { Ok(Delivery::Sent) })
        }
        fn release<'a>(&'a mut self, _: CleanupPermit, _: (f64, f64)) -> LocalFuture<'a, Result<(), ExecutionError>> {
            Box::pin(std::future::pending())
        }
    }
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, CancelHandle::default(), Duration::from_secs(2));
    let r = search_drag(&mut Contact, (10., 10.), (10., 100.), &cx).await;
    assert_eq!(r.release, ContactRelease::Unknown);
    assert_eq!(r.delivery, Delivery::Unknown);
    assert!(r.result.is_err(), "a release timeout cannot be a successful gesture");
    assert_eq!(clock.0.get(), Duration::from_millis(1500));
}

#[test]
fn p1a_target_identity_ignores_unrelated_duplicates_and_allows_settle_samples() {
    let a = frame(&[("target", "Wanted"), ("", "Close"), ("", "Close")], 1, 0);
    let b = IdentityFrame { revision: 5, at: Duration::from_millis(750), ..a.clone() };
    let tracks = associate(&a, &b).unwrap();
    assert!(tracks.iter().any(|t| t.before == 0 && t.after == 0));
}
#[test]
fn p1a_unique_anonymous_single_row_overlap() {
    assert_eq!(
        crate::identity::overlap(
            &frame(&[("", "A"), ("", "B")], 1, 0).nodes,
            &frame(&[("", "B"), ("", "C")], 2, 250).nodes
        ),
        Ok(1)
    );
}

#[test]
fn p1a_target_ambiguity_is_local_and_neighbours_must_be_unique() {
    use crate::identity::associate_target;
    let before = frame(&[("", "A"), ("", "Same"), ("", "B"), ("", "Same"), ("", "C")], 1, 0);
    let after = IdentityFrame { revision: 4, at: Duration::from_millis(500), ..before.clone() };
    assert!(associate_target(&before, &after, 1, 1).is_ok());
    assert!(associate_target(&before, &after, 1, 3).is_err());
    let ambiguous = frame(&[("", "Same"), ("", "Same")], 1, 0);
    let new = IdentityFrame { revision: 2, ..ambiguous.clone() };
    assert!(matches!(associate_target(&ambiguous, &new, 0, 0), Err(crate::context::ExecutionError::AmbiguousIdentity)));
    let ids = frame(&[("one", "Same"), ("two", "Same")], 1, 0);
    let new = IdentityFrame { revision: 3, ..ids.clone() };
    assert!(associate_target(&ids, &new, 0, 0).is_ok());
    assert!(associate_target(&ids, &new, 0, 1).is_err());
}

#[test]
fn p1a_repeated_rows_with_ordered_unique_neighbours_have_a_cut() {
    let a = frame(&[("", "Same"), ("", "A"), ("", "Same"), ("", "B")], 1, 0);
    let b = frame(&[("", "Same"), ("", "B"), ("", "C")], 2, 250);
    assert_eq!(crate::identity::overlap(&a.nodes, &b.nodes), Ok(2));
}

#[test]
fn p1a_conflicting_unique_neighbours_do_not_grant_target_identity() {
    let before = frame(&[("", "A"), ("", "Same"), ("", "X"), ("", "Y"), ("", "Same"), ("", "B")], 1, 0);
    let after = frame(&[("", "A"), ("", "Same"), ("", "B")], 2, 250);
    assert!(matches!(
        crate::identity::associate_target(&before, &after, 1, 1),
        Err(crate::context::ExecutionError::AmbiguousIdentity)
    ));
}
