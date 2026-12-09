//! A single owned search contact. Callers await this future through cancellation, never race/drop it.
use crate::context::{DeliveryTracker, ExecutionContext, ExecutionError, LocalFuture};
use ictl_protocol::Delivery;
use std::time::Duration;

/// Constructible only by ContactGuard, never from a request or an ordinary input permit.
pub struct CleanupPermit {
    _private: (),
}
struct ContactGuard;
impl ContactGuard {
    fn cleanup(self) -> CleanupPermit {
        CleanupPermit { _private: () }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContactRelease {
    NotNeeded,
    Released,
    Unknown,
}
pub struct GestureReport {
    pub result: Result<(), ExecutionError>,
    pub delivery: Delivery,
    pub release: ContactRelease,
}
pub trait ContactBackend {
    fn contact<'a>(
        &'a mut self,
        initial: bool,
        point: (f64, f64),
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Delivery, ExecutionError>>;
    fn release<'a>(
        &'a mut self,
        permit: CleanupPermit,
        point: (f64, f64),
    ) -> LocalFuture<'a, Result<(), ExecutionError>>;
}
pub async fn search_drag<B: ContactBackend>(
    backend: &mut B,
    from: (f64, f64),
    to: (f64, f64),
    cx: &ExecutionContext<'_>,
) -> GestureReport {
    if let Err(e) = cx.checkpoint() {
        return GestureReport { result: Err(e), delivery: Delivery::NotSent, release: ContactRelease::NotNeeded };
    }
    let mut guard = None;
    let mut delivery = DeliveryTracker::default();
    let mut last = from;
    let started = cx.now();
    let result = async {
        for i in 0..=50 {
            cx.checkpoint()?;
            let t = if i == 50 { 1. } else { cx.now().saturating_sub(started).as_secs_f64().min(1.) };
            last = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
            // Backend bounds each send. Await its receipt before checking cancellation so an acknowledged
            // Down is not reclassified as Unknown just because cancellation arrived with the reply.
            guard = Some(ContactGuard);
            let sent = backend.contact(i == 0, last, cx).await;
            match sent {
                Ok(d) => {
                    delivery.record(d);
                    if d != Delivery::Sent {
                        return Err(ExecutionError::Backend("Contact delivery unknown; inspect the screen".into()));
                    }
                }
                Err(e) => {
                    delivery.record(Delivery::Unknown);
                    return Err(e);
                }
            }
            if t >= 1. {
                break;
            }
            if i < 50 {
                // Transport time is part of the one-second stroke, rather than added 51 times to it.
                let scheduled = Duration::from_millis((i + 1) * 20);
                cx.sleep(scheduled.saturating_sub(cx.now().saturating_sub(started))).await?;
            }
        }
        cx.checkpoint()
    }
    .await;
    // Independent time/cancellation budget, only Up. No async Drop and no business input retry.
    let release = match guard {
        Some(guard) => {
            let cleanup = cx.cleanup();
            if cleanup.run(backend.release(guard.cleanup(), last)).await.is_ok() {
                ContactRelease::Released
            } else {
                ContactRelease::Unknown
            }
        }
        None => ContactRelease::NotNeeded,
    };
    GestureReport { result: result.and_then(|()| cx.checkpoint()), delivery: delivery.finish(), release }
}
