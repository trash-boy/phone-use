//! The few runtime pieces the device crates need, the same on a native tokio runtime and in a browser tab
//! (wasm32-unknown-unknown, where tokio's timer and `spawn` don't exist and `std::time::Instant::now` panics).
//!
//! Native: `tokio::time` and `tokio::spawn`. Browser: `wasmtimer` (setTimeout-backed, tokio-compatible API) and
//! `wasm_bindgen_futures::spawn_local`; tasks are not `Send` there, so [`spawn`] takes `'static` futures without
//! the bound on wasm and with it natively.

#[cfg(not(target_arch = "wasm32"))]
pub mod mdns;

pub mod time {
    #[cfg(not(target_arch = "wasm32"))]
    pub use tokio::time::{
        Instant, Interval, MissedTickBehavior, Sleep, Timeout, interval, sleep, sleep_until, timeout, timeout_at,
    };
    #[cfg(not(target_arch = "wasm32"))]
    pub mod error {
        pub use tokio::time::error::Elapsed;
    }

    #[cfg(target_arch = "wasm32")]
    pub use wasmtimer::std::Instant;
    #[cfg(target_arch = "wasm32")]
    pub use wasmtimer::tokio::{
        Interval, MissedTickBehavior, Sleep, Timeout, interval, sleep, sleep_until, timeout, timeout_at,
    };
    #[cfg(target_arch = "wasm32")]
    pub mod error {
        pub use wasmtimer::tokio::error::Elapsed;
    }
}

/// A point in time for measuring and comparing: `std::time::Instant` natively, a `Date.now()`/`performance.now()`
/// backed one in the browser (where std's panics). Deadlines for [`time::timeout_at`] use [`time::Instant`]
#[cfg(not(target_arch = "wasm32"))]
pub use std::time::Instant;
#[cfg(target_arch = "wasm32")]
pub use wasmtimer::std::Instant;

/// A spawned task: abort it, or await its output (`Err` if it panicked or was aborted)
#[cfg(not(target_arch = "wasm32"))]
pub type JoinHandle<T> = tokio::task::JoinHandle<T>;

#[cfg(not(target_arch = "wasm32"))]
pub fn spawn<F>(f: F) -> JoinHandle<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    tokio::spawn(f)
}

#[cfg(target_arch = "wasm32")]
pub use wasm::{JoinError, JoinHandle, spawn};

#[cfg(target_arch = "wasm32")]
mod wasm {
    use futures_channel::oneshot;
    use std::{
        cell::Cell,
        future::Future,
        pin::Pin,
        rc::Rc,
        task::{Context, Poll},
    };

    #[derive(Debug)]
    pub struct JoinError;
    impl std::fmt::Display for JoinError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("task aborted")
        }
    }
    impl std::error::Error for JoinError {}

    /// [`spawn`]'s handle: like tokio's, aborting stops the task at its next poll
    pub struct JoinHandle<T> {
        rx: oneshot::Receiver<T>,
        aborted: Rc<Cell<bool>>,
    }

    impl<T> JoinHandle<T> {
        pub fn abort(&self) {
            self.aborted.set(true);
        }
        pub fn is_finished(&self) -> bool {
            self.aborted.get()
        }
    }

    impl<T> Future for JoinHandle<T> {
        type Output = Result<T, JoinError>;
        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            Pin::new(&mut self.rx).poll(cx).map(|r| r.map_err(|_| JoinError))
        }
    }

    struct Abortable<F> {
        inner: Pin<Box<F>>,
        aborted: Rc<Cell<bool>>,
    }
    impl<F: Future> Future for Abortable<F> {
        type Output = Option<F::Output>;
        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            if self.aborted.get() {
                return Poll::Ready(None);
            }
            self.inner.as_mut().poll(cx).map(Some)
        }
    }

    pub fn spawn<F>(f: F) -> JoinHandle<F::Output>
    where
        F: Future + 'static,
        F::Output: 'static,
    {
        let (tx, rx) = oneshot::channel();
        let aborted = Rc::new(Cell::new(false));
        let task = Abortable { inner: Box::pin(f), aborted: aborted.clone() };
        wasm_bindgen_futures::spawn_local(async move {
            if let Some(out) = task.await {
                let _ = tx.send(out);
            }
        });
        JoinHandle { rx, aborted }
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test(start_paused = true)]
    async fn timers_and_spawn_work_natively() {
        let t0 = super::time::Instant::now();
        let h = super::spawn(async { 7 });
        assert_eq!(h.await.unwrap(), 7);
        assert!(
            super::time::timeout(std::time::Duration::from_millis(10), std::future::pending::<()>()).await.is_err()
        );
        assert!(t0.elapsed() >= std::time::Duration::from_millis(10));
    }
}
