use crate::wda_supervisor::{Phase, Supervisor};
use ictl_rt::time::Instant;
use std::time::Duration;

#[test]
fn bounded_restarts_do_not_reset_on_a_brief_ready_and_require_manual_retry() {
    let mut s = Supervisor::default();
    let t = Instant::now();
    assert!(s.begin_launch(t));
    s.ready();
    let revision = s.revision();
    for seconds in [1, 2, 4] {
        s.lost(t, "runner exited");
        assert_eq!(s.phase(), Phase::Recovering);
        assert!(!s.begin_launch(t + Duration::from_secs(seconds) - Duration::from_millis(1)));
        assert!(s.begin_launch(t + Duration::from_secs(seconds)));
        assert!(!s.begin_launch(t + Duration::from_secs(30)), "one worker per generation");
        s.ready();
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
    s.ready();
    let ready = s.health(7);
    s.lost(t, "WDA exited");
    let recovering = s.health(7);
    assert!(recovering.revision > ready.revision);
    assert_eq!(
        recovering.capabilities.entries["coordinate_input"].availability,
        ictl_protocol::Availability::Unavailable
    );
    assert_eq!(recovering.capabilities.entries["screenshot"].availability, ictl_protocol::Availability::Unavailable);
    s.stop();
    assert!(!s.begin_launch(t + Duration::from_secs(99)));
    assert!(!s.retry());
}

#[test]
fn runner_loss_retires_old_grants_and_observations_without_changing_holder() {
    use crate::control::{ContactRelease, ControlFence, Owner};
    use ictl_protocol::Delivery;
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
