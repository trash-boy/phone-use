//! Cancellation is checked at input boundaries; an input already sent cannot be undone.
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, Ordering},
};

use crate::error::{Error, Result};
use phone_use_protocol::{Delivery, FailureStage, Response};

#[derive(Clone, Default)]
pub struct Abort(phone_use_execution::context::CancelHandle);

impl Abort {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.cancel();
    }
    pub fn core_cancel(&self) -> phone_use_execution::context::CancelHandle {
        self.0.clone()
    }
    pub fn cancelled(&self) -> bool {
        self.0.is_cancelled()
    }
}

#[derive(Clone, Default)]
pub struct InputContext {
    abort: Arc<std::sync::Mutex<Abort>>,
    // 0: no input, 1: acknowledged, 2: an input is in flight or its reply was lost.
    delivery: Arc<AtomicU8>,
    unknown: Arc<AtomicBool>,
    bound: Arc<std::sync::Mutex<Option<phone_use_runtime::time::Instant>>>,
}

impl InputContext {
    pub fn reset(&self, abort: Abort) {
        *self.abort.lock().unwrap() = abort;
        self.delivery.store(0, Ordering::SeqCst);
        self.unknown.store(false, Ordering::SeqCst);
        *self.bound.lock().unwrap() = None;
    }
    pub fn core_cancel(&self) -> phone_use_execution::context::CancelHandle {
        self.abort.lock().unwrap().0.clone()
    }
    pub fn bound(&self, budget: std::time::Duration) {
        *self.bound.lock().unwrap() = Some(phone_use_runtime::time::Instant::now() + budget);
    }
    pub fn unbound(&self) {
        *self.bound.lock().unwrap() = None;
    }
    pub fn unknown(&self) {
        self.unknown.store(true, Ordering::SeqCst);
    }
    pub fn delivery(&self) -> Delivery {
        if self.unknown.load(Ordering::SeqCst) {
            return Delivery::Unknown;
        }
        match self.delivery.load(Ordering::SeqCst) {
            0 => Delivery::NotSent,
            1 => Delivery::Sent,
            _ => Delivery::Unknown,
        }
    }
    pub fn cancelled(&self) -> bool {
        self.abort.lock().unwrap().cancelled()
    }
    pub fn check(&self) -> Result<()> {
        if self.cancelled() { Err(self.error()) } else { Ok(()) }
    }
    pub fn before_send(&self) -> Result<()> {
        self.check()?;
        phone_use_execution::control::input_boundary().map_err(|_| self.error())?;
        self.delivery.store(2, Ordering::SeqCst);
        Ok(())
    }
    pub(crate) fn before_cleanup(&self) {
        self.delivery.store(2, Ordering::SeqCst);
    }
    pub fn not_sent(&self) {
        self.delivery.store(0, Ordering::SeqCst);
    }
    pub fn sent(&self) {
        self.delivery.store(1, Ordering::SeqCst);
    }
    fn error(&self) -> Error {
        let delivery = self.delivery();
        Error::action(
            delivery,
            if delivery == Delivery::NotSent { FailureStage::Preflight } else { FailureStage::Reply },
            phone_use_l10n::tr!(
                "操作已取消，未再发送后续输入；已发出的动作无法撤销，请先观察屏幕",
                "Operation cancelled; no further input was sent. Sent actions cannot be undone; inspect the screen"
            ),
        )
    }
    pub fn finish(&self, response: Response) -> Response {
        if matches!(&response, Response::Error { error: Some(_), .. }) {
            return response;
        }
        if self.cancelled() { self.error().response() } else { response }
    }
}

/// All WDA input calls, including repairs and fallback buttons, pass this boundary.
#[derive(Clone)]
pub struct CancellableTransport<T> {
    pub transport: T,
    pub input: InputContext,
}

impl<T: phone_use_ios_wda::http::Transport> phone_use_ios_wda::http::Transport for CancellableTransport<T> {
    fn has_cheap_capture(&self) -> bool {
        self.transport.has_cheap_capture()
    }
    async fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<Vec<u8>>,
        timeout: std::time::Duration,
    ) -> std::io::Result<(u16, Vec<u8>)> {
        let timeout = if let Some(deadline) = *self.input.bound.lock().unwrap() {
            self.input.check().map_err(|e| std::io::Error::new(std::io::ErrorKind::Interrupted, e.message))?;
            let left = deadline.saturating_duration_since(phone_use_runtime::time::Instant::now());
            if left.is_zero() {
                return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "Execution budget exhausted"));
            }
            timeout.min(left)
        } else {
            timeout
        };
        let route = path.strip_prefix("/session/").and_then(|p| p.find('/').map(|i| &p[i..])).unwrap_or(path);
        let input = method == "POST"
            && route != "/session"
            && route != "/appium/settings"
            && phone_use_ios_wda::client::acts(method, route);
        if input {
            self.input.before_send().map_err(|e| std::io::Error::new(std::io::ErrorKind::NotConnected, e.message))?;
        }
        let result = self.transport.send(method, path, body, timeout).await;
        if input && result.as_ref().is_ok_and(|(status, _)| (200..300).contains(status)) {
            self.input.sent();
        }
        result
    }
    async fn health(&self) -> std::io::Result<(u16, Vec<u8>)> {
        self.transport.health().await
    }
    async fn open_mjpeg(&self) -> std::io::Result<Option<Box<dyn phone_use_ios_wda::mjpeg::FrameStream>>> {
        self.transport.open_mjpeg().await
    }
    async fn screenshot_jpeg(&self) -> std::io::Result<Option<Vec<u8>>> {
        self.transport.screenshot_jpeg().await
    }
}
