//! When the HID session closes by itself. It carries the phone's screen video (CoreDevice HID won't take input
//! without it), 2–6 Mbit/s that nobody needs once the actions stop and no live view is watching; opening it again
//! costs about half a second, so it stays open while actions keep coming.

use std::time::Duration;

use phone_use_runtime::Instant;

/// How long the HID session stays open after the last input when no live viewer watches
pub const DEFAULT_HID_IDLE: Duration = Duration::from_secs(2);

/// What [`hid_close_due`] says
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// Nothing to close, or it stays open (a viewer watches, a finger is down)
    Never,
    /// Close it now
    Now,
    /// Look again at this time
    At(Instant),
}

/// The idle rule: an open session with no finger down and no live viewer closes `idle` after it was last used
pub fn hid_close_due(
    open: bool,
    finger_down: bool,
    viewers: usize,
    last_used: Option<Instant>,
    idle: Duration,
    now: Instant,
) -> Due {
    if !open || finger_down || viewers > 0 {
        return Due::Never;
    }
    let Some(last) = last_used else { return Due::Now };
    let at = last + idle;
    if now >= at { Due::Now } else { Due::At(at) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_closes_after_the_idle_time_unless_watched_or_held() {
        let t0 = Instant::now();
        let idle = Duration::from_secs(2);
        let at = |ms| t0 + Duration::from_millis(ms);
        assert_eq!(hid_close_due(false, false, 0, Some(t0), idle, at(5000)), Due::Never, "nothing open");
        assert_eq!(hid_close_due(true, false, 0, Some(t0), idle, at(500)), Due::At(at(2000)));
        assert_eq!(hid_close_due(true, false, 0, Some(t0), idle, at(2000)), Due::Now);
        assert_eq!(hid_close_due(true, false, 1, Some(t0), idle, at(60_000)), Due::Never, "a live viewer");
        assert_eq!(hid_close_due(true, true, 0, Some(t0), idle, at(60_000)), Due::Never, "a finger is down");
        assert_eq!(hid_close_due(true, false, 0, None, idle, t0), Due::Now, "opened and never used");
        // a longer idle is a parameter
        assert_eq!(hid_close_due(true, false, 0, Some(t0), Duration::from_secs(30), at(2000)), Due::At(at(30_000)));
    }
}
