use super::*;
use phone_use_protocol::Delivery;

#[test]
fn fresh_observation_reconciles_returned_unknown_without_reviving_queued_grants() {
    let fence = ControlFence::default();
    let old = fence.lease(Owner::Actor).unwrap();
    let generation = old.generation();
    let input = fence.start(&old).unwrap();
    let stale_observation = fence.observation();
    assert!(!fence.observed(generation));
    // Legacy finite executor did not report contact state: preserve its observation-only recovery.
    input.finish(Delivery::Unknown, ContactRelease::Unreported);
    assert!(!stale_observation.observed());
    assert!(old.current(), "the holder identity survives its own uncertain action");
    assert!(fence.start(&old).is_err());
    assert!(!fence.observed(generation + 1));
    assert!(fence.observation().observed());
    assert_eq!(fence.snapshot().generation, generation);
    assert!(old.check().is_err());
    assert!(fence.start(&old).is_err(), "a late pre-recovery input cannot send");
    fence.start(&fence.lease(Owner::Actor).unwrap()).unwrap().finish(Delivery::Sent, ContactRelease::Released);
}

#[test]
fn observation_does_not_prove_contact_release_or_complete_a_pending_handoff() {
    for takeover in [false, true] {
        let fence = ControlFence::default();
        let lease = fence.lease(Owner::Actor).unwrap();
        fence.start(&lease).unwrap().finish(Delivery::Sent, ContactRelease::Held);
        let input = fence.start_continuation(&lease, true).unwrap();
        if takeover {
            fence.request_takeover().unwrap();
        }
        input.finish(Delivery::Unknown, ContactRelease::Unknown);
        assert!(!fence.observed(fence.snapshot().generation));
        assert!(fence.lease(Owner::Actor).is_err());
        assert!(fence.lease(Owner::Human).is_err());
    }
}

#[test]
fn late_generation_is_rejected_before_the_send_closure() {
    let fence = ControlFence::default();
    let old = fence.lease(Owner::Actor).unwrap();
    fence.request_takeover().unwrap();
    let mut sends = 0;
    if let Ok(input) = fence.start(&old) {
        sends += 1;
        input.finish(Delivery::Sent, ContactRelease::Released);
    }
    assert_eq!(sends, 0);
    assert_eq!(fence.snapshot().phase, ControlPhase::HumanOwned);
}

#[test]
fn handoff_waits_for_stopped_and_contact_released() {
    let fence = ControlFence::default();
    let input = fence.start(&fence.lease(Owner::Actor).unwrap()).unwrap();
    fence.request_takeover().unwrap();
    assert_eq!(fence.snapshot().phase, ControlPhase::Quiescing);
    assert!(fence.lease(Owner::Human).is_err());
    input.finish(Delivery::Sent, ContactRelease::Unknown);
    assert_eq!(fence.snapshot().phase, ControlPhase::NeedsReconciliation);
    assert!(fence.return_control().is_err());
}

#[test]
fn unknown_cannot_be_cleared_by_observation_or_dropping_a_waiter() {
    let fence = ControlFence::default();
    let input = fence.start(&fence.lease(Owner::Actor).unwrap()).unwrap();
    drop(input);
    let generation = fence.snapshot().generation;
    assert!(!fence.observed(generation));
    assert!(fence.lease(Owner::Actor).is_err());
    assert!(fence.reconcile(generation.wrapping_add(1)).is_err());
    fence.reconcile(generation).unwrap();
    assert!(fence.lease(Owner::Actor).is_err());
    assert!(!fence.observed(generation));
    assert!(fence.observed(fence.snapshot().generation));
    assert!(fence.lease(Owner::Actor).is_ok());
}

#[test]
fn reobserve_is_bound_to_generation_and_return_waits_for_human_input() {
    let fence = ControlFence::default();
    let old = fence.snapshot().generation;
    fence.request_takeover().unwrap();
    let human = fence.lease(Owner::Human).unwrap();
    let input = fence.start(&human).unwrap();
    assert!(fence.return_control().is_err());
    input.finish(Delivery::Sent, ContactRelease::Released);
    fence.return_control().unwrap();
    assert!(fence.start(&human).is_err());
    assert!(!fence.observed(old));
    assert!(fence.observed(fence.snapshot().generation));
}

#[test]
fn held_contact_excludes_other_primitives_and_handoff_requires_release_receipt() {
    let fence = ControlFence::default();
    let lease = fence.lease(Owner::Actor).unwrap();
    fence.start(&lease).unwrap().finish(Delivery::Sent, ContactRelease::Held);
    assert!(fence.start(&lease).is_err(), "a key/text/tap cannot interleave with the contact");
    fence.request_takeover().unwrap();
    assert_eq!(fence.snapshot().phase, ControlPhase::Quiescing);
    let up = fence.cleanup_contact().unwrap();
    assert!(fence.lease(Owner::Human).is_err(), "cleanup started is not ContactReleased");
    up.finish(Delivery::NotSent, ContactRelease::Released);
    assert_eq!(fence.snapshot().phase, ControlPhase::HumanOwned);
}

#[tokio::test]
async fn revoke_during_connection_preparation_blocks_the_actual_raw_write() {
    let fence = ControlFence::default();
    let scope = InputScope::local(fence.lease(Owner::Actor).unwrap());
    let mut writes = 0;
    scope
        .run(async {
            assert!(input_boundary().is_ok());
            tokio::task::yield_now().await;
            fence.request_takeover().unwrap();
            if input_boundary().is_ok() {
                writes += 1;
            }
        })
        .await;
    assert_eq!(writes, 0);
}

#[tokio::test]
async fn observation_cannot_borrow_the_human_lease_for_implicit_unlock() {
    let fence = ControlFence::default();
    fence.request_takeover().unwrap();
    InputScope::read_only()
        .run(async {
            assert!(input_boundary().is_err());
        })
        .await;
    assert_eq!(fence.snapshot().phase, ControlPhase::HumanOwned);
}

#[test]
fn input_permit_rechecks_its_original_fence_and_rejects_foreign_sources() {
    use crate::{
        context::{ExecutionBinding, InputPermit},
        model::ObservationStamp,
    };
    let fence = ControlFence::default();
    let lease = fence.lease(Owner::Actor).unwrap();
    assert!(ControlFence::default().start(&lease).is_err());
    let stamp = ObservationStamp { control_generation: lease.generation(), ..Default::default() };
    let binding = ExecutionBinding { operation_id: "permit".into(), expected: stamp };
    let permit = InputPermit::fenced(&binding, stamp, lease).unwrap();
    fence.request_takeover().unwrap();
    assert!(permit.recheck().is_err());
}

#[test]
fn opaque_bridge_is_exclusive_and_sent_bytes_require_explicit_reconciliation() {
    let fence = ControlFence::default();
    let lease = fence.lease(Owner::Actor).unwrap();
    let bridge = fence.start_exclusive(&lease).unwrap();
    assert!(fence.start(&lease).is_err());
    assert!(fence.start_exclusive(&lease).is_err());
    bridge.finish(Delivery::Unknown, ContactRelease::Unknown);
    assert_eq!(fence.snapshot().phase, ControlPhase::NeedsReconciliation);
}

#[test]
fn revoke_requires_observation_without_stealing_human_control() {
    let f = ControlFence::default();
    f.revoke();
    assert_eq!(f.snapshot().phase, ControlPhase::Reobserving);
    assert!(f.observation().observed());
    f.request_takeover().unwrap();
    f.revoke();
    assert_eq!(f.snapshot().phase, ControlPhase::HumanOwned);
    assert!(!f.observation().observed());
}

#[test]
fn reconciliation_preserves_pending_human_handoff() {
    let f = ControlFence::default();
    let flight = f.start(&f.lease(Owner::Actor).unwrap()).unwrap();
    f.request_takeover().unwrap();
    f.revoke();
    assert_eq!(f.snapshot().phase, ControlPhase::Quiescing);
    flight.finish(Delivery::Unknown, ContactRelease::Released);
    f.reconcile(f.snapshot().generation).unwrap();
    assert_eq!(f.snapshot().phase, ControlPhase::HumanOwned);
    assert!(!f.observation().observed());
    f.return_control().unwrap();
    assert!(f.observation().observed());
}

#[test]
fn completed_scroll_readback_failure_keeps_control_but_unknown_release_blocks() {
    use phone_use_protocol::{FailureStage, Request, Response, ScrollCollect};
    let req = Request::ScrollCollect(ScrollCollect {
        down: true,
        max_scrolls: 8,
        limit: 150,
        filter: String::new(),
        until: String::new(),
        x: None,
    });
    for unknown in [false, true] {
        let fence = ControlFence::default();
        let lease = fence.lease(Owner::Actor).unwrap();
        let flight = fence.start(&lease).unwrap();
        let response =
            Response::error("post-scroll analysis failed").with_failure(Delivery::Sent, FailureStage::Readback);
        let response = if unknown { release_unknown_response(response) } else { released_response(response) };
        let (delivery, release) = response_facts(&req, &response);
        assert_eq!(delivery, Delivery::Sent);
        assert_eq!(release, if unknown { ContactRelease::Unknown } else { ContactRelease::Released });
        flight.finish(delivery, release);
        assert_eq!(
            fence.snapshot().phase,
            if unknown { ControlPhase::NeedsReconciliation } else { ControlPhase::ActorOwned }
        );
    }
}

#[tokio::test]
async fn frame_guard_runs_at_first_write_only_and_never_overrides_revocation() {
    let valid = std::rc::Rc::new(std::cell::Cell::new(true));
    let cancel = CancelHandle::default();
    for first in [false, true] {
        let current = valid.clone();
        let grant = InputScope::remote(cancel.clone(), true);
        grant
            .run(with_input_preflight(move || current.get(), async {
                valid.set(first);
                assert_eq!(input_boundary().is_ok(), first);
                valid.set(!first);
                assert_eq!(input_boundary().is_ok(), first, "do not rearm or interrupt an accepted gesture");
                if first {
                    cancel.cancel();
                    assert!(input_boundary().is_err());
                }
            }))
            .await;
    }
    InputScope::read_only().run(with_input_preflight(|| true, async { assert!(input_boundary().is_err()) })).await;
}
