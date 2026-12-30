//! HID owns DisplayService. Its deadline is independent of device discovery and WDA health checks.

use std::sync::Arc;
use std::time::Duration;

use phone_use_ios::{DEFAULT_HID_IDLE, Due, hid_close_due};
use phone_use_ios_device::Tunnel;
use tokio::sync::{MutexGuard, oneshot};
use tokio::time::{Instant, sleep_until};

use crate::core::{Daemon, Inner, close_hid};
use crate::platform::ios::IosState;

impl IosState {
    pub(crate) fn hid_open(&self) -> bool {
        self.tunnel.as_ref().is_some_and(Tunnel::hid_open)
    }

    pub(crate) fn hid_due(&self, open: bool, idle: Duration) -> Due {
        hid_close_due(
            open,
            self.dev.touch_rotation.is_some(),
            self.screen_viewers,
            self.hid_used,
            idle,
            Instant::now().into_std(),
        )
    }
}

impl Daemon {
    /// Return with the device lock held. A timer never authorizes a close on its own: another
    /// input, viewer or even a different device may have taken its place while we slept.
    async fn idle_hid(&self, is_open: fn(&IosState) -> bool) -> MutexGuard<'_, Inner> {
        loop {
            let g = self.inner.lock().await;
            let due = match g.ios.hid_due(is_open(&g.ios), DEFAULT_HID_IDLE) {
                Due::Now => return g,
                Due::Never => None,
                Due::At(at) => Some(at),
            };
            drop(g);
            // notify_one stores a permit even if the transition happens before this await.
            // Further input can only extend an armed deadline, so recheck it when it fires.
            if let Some(at) = due {
                sleep_until(at.into()).await;
            } else {
                self.hid_wake.notified().await;
            }
        }
    }

    pub(crate) async fn supervise_hid(self: Arc<Self>, mut stop: oneshot::Receiver<()>) {
        loop {
            let mut g = tokio::select! {
                biased;
                _ = &mut stop => return,
                g = self.idle_hid(IosState::hid_open) => g,
            };
            // Never cancel stopAll halfway through shutdown: the tunnel takes the session out
            // before awaiting the phone, so a second close wouldn't finish the first one.
            close_hid(&mut g).await;
            tracing::info!(
                "{}",
                phone_use_l10n::log_tr!(
                    "HID 会话空闲，已关闭（停止屏幕媒体流）",
                    "HID session idle, closed it (screen media stream stopped)"
                )
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::tests::test_daemon;
    use phone_use_ios_device::Rotation;
    use tokio::time::timeout;

    #[tokio::test(start_paused = true)]
    async fn hid_deadline_rechecks_activity_under_the_lock_without_a_tick() {
        let (d, dir) = test_daemon("hid-deadline");
        let start = Instant::now();
        d.inner.lock().await.ios.hid_used = Some(start.into_std());
        let idle = d.idle_hid(|_| true);
        tokio::pin!(idle);
        assert!(timeout(Duration::from_millis(1500), &mut idle).await.is_err());
        let mut held = d.inner.lock().await;
        // A gesture spans the original deadline and records its last report before unlocking.
        assert!(timeout(Duration::from_millis(600), &mut idle).await.is_err());
        let last = Instant::now();
        held.ios.hid_used = Some(last.into_std());
        drop(held);
        let mut g = timeout(Duration::from_secs(3), idle).await.expect("independent HID timer");
        assert!((2000..=2002).contains(&last.elapsed().as_millis()));
        assert!(start.elapsed() < crate::core::TICK);
        close_hid(&mut g).await;
        assert!(g.ios.hid_used.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn hid_timer_parks_on_closed_viewed_and_held_sessions_until_notified() {
        let (d, dir) = test_daemon("hid-parked");
        // Stand in for the transport with a marker, so no USB connection is needed.
        let idle = d.idle_hid(|ios| ios.hid_marker.is_some());
        tokio::pin!(idle);
        let long = Duration::from_secs(12);
        assert!(timeout(long, &mut idle).await.is_err());
        {
            let mut g = d.inner.lock().await;
            g.ios.hid_marker = Some(dir.join("session"));
            g.ios.screen_viewers = 1;
            d.hid_wake.notify_one();
        }
        assert!(timeout(long, &mut idle).await.is_err());
        {
            let mut g = d.inner.lock().await;
            g.ios.screen_viewers = 0;
            g.ios.dev.touch_rotation = Some(Rotation::Portrait);
            d.hid_wake.notify_one();
        }
        assert!(timeout(long, &mut idle).await.is_err());
        d.inner.lock().await.ios.dev.touch_rotation = None;
        d.hid_wake.notify_one();
        let now = Instant::now();
        let g = timeout(Duration::from_millis(10), idle).await.expect("never used, immediately due");
        assert_eq!(now.elapsed(), Duration::ZERO);
        assert!(g.ios.hid_marker.is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn hid_old_deadline_cannot_close_a_watched_or_replaced_session() {
        let (d, dir) = test_daemon("hid-reopen");
        {
            let mut g = d.inner.lock().await;
            g.ios.hid_marker = Some(dir.join("old"));
            g.ios.hid_used = Some(Instant::now().into_std());
        }
        let idle = d.idle_hid(|ios| ios.hid_marker.is_some());
        tokio::pin!(idle);
        assert!(timeout(Duration::from_secs(1), &mut idle).await.is_err());
        d.inner.lock().await.ios.screen_viewers = 1;
        assert!(timeout(Duration::from_secs(2), &mut idle).await.is_err());
        let reopened = Instant::now();
        {
            let mut g = d.inner.lock().await;
            close_hid(&mut g).await;
            g.ios.screen_viewers = 0;
            g.ios.hid_marker = Some(dir.join("new"));
            g.ios.hid_used = Some(reopened.into_std());
            d.hid_wake.notify_one();
        }
        let g = timeout(Duration::from_secs(3), idle).await.expect("new session has its own deadline");
        assert_eq!(g.ios.hid_marker, Some(dir.join("new")));
        assert!((2000..=2002).contains(&reopened.elapsed().as_millis()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn hid_shutdown_interrupts_a_wait_for_the_device_lock() {
        let (d, dir) = test_daemon("hid-stop");
        let held = d.inner.lock().await;
        let (stop, stopping) = oneshot::channel();
        let worker = d.clone().supervise_hid(stopping);
        tokio::pin!(worker);
        assert!(timeout(Duration::from_secs(1), &mut worker).await.is_err());
        stop.send(()).unwrap();
        timeout(Duration::from_millis(10), worker).await.unwrap();
        drop(held);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
