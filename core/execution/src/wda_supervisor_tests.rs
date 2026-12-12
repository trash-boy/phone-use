use crate::wda_supervisor::{Phase, Supervisor};
use phone_use_runtime::time::Instant;
use std::time::Duration;

#[test]
fn bounded_restarts_do_not_reset_on_a_brief_ready_and_require_manual_retry() {
    let mut s = Supervisor::default();
    let t = Instant::now();
    assert!(s.begin_launch(t));
    s.ready(t);
    let revision = s.revision();
    for seconds in [1, 2, 4] {
        s.lost(t, "runner exited");
        assert_eq!(s.phase(), Phase::Recovering);
        assert!(!s.begin_launch(t + Duration::from_secs(seconds) - Duration::from_millis(1)));
        assert!(s.begin_launch(t + Duration::from_secs(seconds)));
        assert!(!s.begin_launch(t + Duration::from_secs(30)), "one worker per generation");
        s.ready(t);
    }
    s.lost(t, "runner exited again");
    assert_eq!(s.phase(), Phase::Failed);
    assert!(!s.begin_launch(t + Duration::from_secs(3600)));
    assert!(s.revision() > revision);
    assert!(s.retry());
    assert!(s.begin_launch(t));
    assert!(!s.retry(), "cannot replace an active worker");
}

#[test]
fn health_is_a_full_revisioned_snapshot_and_stop_cannot_restart() {
    let mut s = Supervisor::default();
    let t = Instant::now();
    s.begin_launch(t);
    s.ready(t);
    let ready = s.health(7);
    s.lost(t, "WDA exited");
    let recovering = s.health(7);
    assert!(recovering.revision > ready.revision);
    assert_eq!(
        recovering.capabilities.entries["coordinate_input"].availability,
        phone_use_protocol::Availability::Unavailable
    );
    assert_eq!(
        recovering.capabilities.entries["screenshot"].availability,
        phone_use_protocol::Availability::Unavailable
    );
    s.stop();
    assert!(!s.begin_launch(t + Duration::from_secs(99)));
    assert!(!s.retry());
}

#[test]
fn runner_loss_retires_old_grants_and_observations_without_changing_holder() {
    use crate::control::{ContactRelease, ControlFence, Owner};
    use phone_use_protocol::Delivery;
    let f = ControlFence::default();
    let old = f.lease(Owner::Actor).unwrap();
    let observation = f.observation();
    let flight = f.start(&old).unwrap();
    f.backend_lost();
    assert!(old.current());
    assert!(old.check().is_err());
    assert!(!observation.observed());
    assert!(!f.observation().observed(), "executor has not returned");
    flight.finish(Delivery::Unknown, ContactRelease::NotNeeded);
    assert!(f.observation().observed());
    assert!(old.check().is_err());
    assert!(f.lease(Owner::Actor).is_ok());
}

#[test]
fn p0a_ready_heartbeat_does_not_increment_business_revision() {
    let mut s = Supervisor::default();
    let t = Instant::now();
    s.begin_launch(t);
    s.ready(t);
    let revision = s.revision();
    s.ready(t);
    assert_eq!(s.revision(), revision);
}

#[test]
fn p0a_sixty_seconds_ready_resets_crash_budget_on_loss() {
    let mut s = Supervisor::default();
    let t = Instant::now();
    s.begin_launch(t);
    s.ready(t);
    s.lost(t, "crash");
    s.begin_launch(t + Duration::from_secs(1));
    s.ready(t);
    assert_eq!(s.attempts(), 1);
    s.lost(t + Duration::from_secs(61), "new episode");
    assert_eq!(s.attempts(), 0);
    assert_eq!(s.phase(), Phase::Recovering);
}

#[test]
fn preparation_failures_back_off_without_spending_crash_budget_then_become_ready() {
    let mut s = Supervisor::default();
    let mut now = Instant::now();
    for seconds in [5, 10, 20, 40, 60, 60, 60, 60, 60, 60] {
        assert!(s.begin_launch(now));
        assert!(s.prerequisite_failed(now, "开发者镜像：device socket io failed"));
        assert_eq!(s.attempts(), 0);
        assert_eq!(s.phase(), Phase::NeedsHuman);
        let due = s.due().unwrap();
        assert_eq!(due.duration_since(now), Duration::from_secs(seconds));
        assert!(!s.prerequisite_failed(now, "duplicate result"));
        assert_eq!(s.due(), Some(due));
        assert!(!s.begin_launch(due - Duration::from_millis(1)));
        let wda = &s.health(7).capabilities.entries["wda"];
        assert_eq!(wda.availability, phone_use_protocol::Availability::Unavailable);
        assert!(wda.reason.as_ref().unwrap().contains("开发者镜像"));
        now = due;
    }
    assert!(s.begin_launch(now));
    s.ready(now);
    assert_eq!(s.phase(), Phase::Ready);
    assert_eq!(s.attempts(), 0);
    assert!(s.due().is_none());
    assert!(s.reason().is_none());
    let revision = s.revision();
    assert!(!s.prerequisite_failed(now, "late preparation failure"));
    assert_eq!(s.revision(), revision);
    assert_eq!(s.phase(), Phase::Ready);
}

#[test]
fn preparation_during_crash_recovery_refunds_only_the_pending_launch() {
    let mut s = Supervisor::default();
    let mut now = Instant::now();
    assert!(s.begin_launch(now));
    s.ready(now);
    for attempts in 0..3 {
        s.lost(now, "runner exited");
        now = s.due().unwrap();
        // Each crash still gets exactly one restart, however many DDI queries fail first.
        for seconds in [5, 10, 20, 40, 60, 60, 60, 60, 60, 60] {
            assert!(s.begin_launch(now));
            assert_eq!(s.attempts(), attempts + 1);
            assert!(s.prerequisite_failed(now, "Developer disk image unavailable"));
            assert_eq!(s.attempts(), attempts);
            assert_eq!(s.due().unwrap().duration_since(now), Duration::from_secs(seconds));
            now = s.due().unwrap();
        }
        assert!(s.begin_launch(now));
        s.ready(now);
        assert_eq!(s.attempts(), attempts + 1);
    }
    s.lost(now, "runner exited again");
    assert_eq!(s.phase(), Phase::Failed);
    assert!(!s.prerequisite_failed(now, "must not reset an exhausted crash budget"));
    assert!(!s.begin_launch(now + Duration::from_secs(3600)));
}

#[test]
fn unlock_during_crash_recovery_does_not_spend_attempts() {
    let mut s = Supervisor::default();
    let mut now = Instant::now();
    s.ready(now);
    s.lost(now, "runner exited");
    now = s.due().unwrap();
    for _ in 0..10 {
        assert!(s.begin_launch(now));
        s.prompt(now, "Unlock the phone");
        assert_eq!(s.attempts(), 0);
        now = s.due().unwrap();
    }
    assert!(s.begin_launch(now));
    s.ready(now);
    assert_eq!(s.attempts(), 1);
}
