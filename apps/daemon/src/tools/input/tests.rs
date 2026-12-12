use super::super::*;
use super::search::*;
#[test]
fn target_context_drift_detects_foreground_orientation_and_bounds() {
    let portrait = Some(ScreenSize { width: 430.0, height: 932.0 });
    assert_eq!(target_context_drift(portrait, (215.0, 466.0), Some(false), Some(100), Some(100)), None);
    // unknown live probes don't block taps
    assert_eq!(target_context_drift(portrait, (215.0, 466.0), None, Some(100), None), None);
    // foreground app switched between tree read and tap
    assert_eq!(
        target_context_drift(portrait, (215.0, 466.0), Some(false), Some(100), Some(200)),
        Some(TargetDrift::ForegroundChanged)
    );
    // phone rotated from portrait to landscape before tap
    assert_eq!(
        target_context_drift(portrait, (215.0, 466.0), Some(true), Some(100), Some(100)),
        Some(TargetDrift::OrientationChanged)
    );
    // point outside screen bounds
    assert_eq!(
        target_context_drift(portrait, (500.0, 100.0), Some(false), Some(100), Some(100)),
        Some(TargetDrift::OutOfBounds)
    );
    assert_eq!(
        target_context_drift(portrait, (f64::NAN, 100.0), Some(false), Some(100), Some(100)),
        Some(TargetDrift::OutOfBounds)
    );
}
#[tokio::test]
async fn p0a_touch_up_without_contact_is_preflight_not_sent() {
    let (d, dir) = crate::core::tests::test_daemon("empty-up");
    let mut g = d.inner.lock().await;
    let req = crate::protocol::Request::Touch { phase: crate::protocol::TouchPhase::Up, x: 1., y: 2. };
    let error = d.send_touch(&mut g, crate::protocol::TouchPhase::Up, 1., 2.).await.unwrap_err();
    assert_eq!(error.delivery(&req), crate::protocol::Delivery::NotSent);
    assert_eq!(error.failure_stage(), Some(crate::protocol::FailureStage::Preflight));
    std::fs::remove_dir_all(dir).unwrap();
}
