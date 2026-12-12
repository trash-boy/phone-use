use super::ax::*;
use super::unlock::*;
use super::*;

/// Only a time-out in the tunnel itself drops it; the accessibility daemon's is restarted instead
#[test]
fn a_stuck_tunnel_is_dropped_not_the_accessibility_daemon() {
    use phone_use_ios_device::DeviceError;
    assert!(tunnel_timed_out::<()>(&Err(DeviceError::Timeout("connect".into()))));
    assert!(!tunnel_timed_out::<()>(&Err(DeviceError::AxUnanswered("request".into()))));
    assert!(!tunnel_timed_out::<()>(&Err(DeviceError::InvalidInput("x".into()))));
    assert!(!tunnel_timed_out(&Ok(())));
}

#[test]
fn apply_ax_completeness_records_app_and_overlay_cutoffs() {
    let make = |app_cutoff: Option<phone_use_ios_ax::WalkCutoff>,
                overlays_cutoff: Option<phone_use_ios_ax::WalkCutoff>| {
        phone_use_ios_device::ax::AxScreen {
            app: Vec::new(),
            app_complete: app_cutoff.is_none(),
            app_cutoff,
            overlays: Vec::new(),
            overlays_complete: overlays_cutoff.is_none(),
            overlays_cutoff,
            app_pid: 1,
            springboard_front: false,
            at: Instant::now(),
        }
    };
    let mut tree = Tree::default();
    apply_ax_completeness(&mut tree, &make(None, None));
    assert!(!tree.incomplete);
    assert_eq!(tree.incomplete_reason, None);

    let mut tree = Tree::default();
    apply_ax_completeness(
        &mut tree,
        &make(Some(phone_use_ios_ax::WalkCutoff::ElementLimit), Some(phone_use_ios_ax::WalkCutoff::Timeout)),
    );
    assert!(tree.incomplete);
    assert_eq!(tree.incomplete_reason, Some(elements::IncompleteReason::ElementLimit));

    let mut tree = Tree::default();
    apply_ax_completeness(&mut tree, &make(None, Some(phone_use_ios_ax::WalkCutoff::Unreadable)));
    assert!(tree.incomplete);
    assert_eq!(tree.incomplete_reason, Some(elements::IncompleteReason::OverlaysIncomplete));
}

/// The HID session isn't closed right after a touch (the phone takes the touch back): the rest of
/// `TOUCH_LANDS` is waited out first, and nothing when no touch was sent or it was long enough ago
#[test]
fn the_hid_session_stays_open_until_the_last_touch_has_landed() {
    let ms = Duration::from_millis;
    assert_eq!(touch_lands_in(Some(ms(0))), Some(TOUCH_LANDS));
    assert_eq!(touch_lands_in(Some(ms(100))), Some(TOUCH_LANDS - ms(100)));
    assert_eq!(touch_lands_in(Some(TOUCH_LANDS)), None);
    assert_eq!(touch_lands_in(Some(ms(5000))), None);
    assert_eq!(touch_lands_in(None), None);
}

fn info(version: &str) -> DeviceInfo {
    DeviceInfo {
        udid: "u".into(),
        name: "n".into(),
        product_type: "iPhone16,2".into(),
        product_version: version.into(),
    }
}

#[test]
fn ios_27_and_later_are_native_unless_wda_is_asked_for() {
    assert!(native_for(IosBackend::Auto, Some(&info("27.2.1"))));
    assert!(native_for(IosBackend::Native, Some(&info("28.0"))));
    assert!(!native_for(IosBackend::Wda, Some(&info("27.2.1"))));
    // no HID below 27
    assert!(!native_for(IosBackend::Native, Some(&info("26.7.3"))));
    assert!(!native_for(IosBackend::Auto, None));
}
