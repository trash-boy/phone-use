//! Cancellation is checked at input boundaries; an input already sent cannot be undone.
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, Ordering},
};

use crate::error::{Error, Result};
use ictl_protocol::{Delivery, FailureStage, Response};

#[derive(Clone, Default)]
pub struct Abort(Arc<AtomicBool>);

impl Abort {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Clone, Default)]
pub(crate) struct InputContext {
    abort: Arc<std::sync::Mutex<Abort>>,
    // 0: no input, 1: acknowledged, 2: an input is in flight or its reply was lost.
    delivery: Arc<AtomicU8>,
}

impl InputContext {
    pub fn reset(&self, abort: Abort) {
        *self.abort.lock().unwrap() = abort;
        self.delivery.store(0, Ordering::SeqCst);
    }
    pub fn cancelled(&self) -> bool {
        self.abort.lock().unwrap().cancelled()
    }
    pub fn check(&self) -> Result<()> {
        if self.cancelled() { Err(self.error()) } else { Ok(()) }
    }
    pub fn before_send(&self) -> Result<()> {
        self.check()?;
        self.delivery.store(2, Ordering::SeqCst);
        Ok(())
    }
    pub fn sent(&self) {
        self.delivery.store(1, Ordering::SeqCst);
    }
    fn error(&self) -> Error {
        let delivery = match self.delivery.load(Ordering::SeqCst) {
            0 => Delivery::NotSent,
            1 => Delivery::Sent,
            _ => Delivery::Unknown,
        };
        Error::action(
            delivery,
            if delivery == Delivery::NotSent { FailureStage::Preflight } else { FailureStage::Reply },
            ictl_l10n::tr!(
                "操作已取消，未再发送后续输入；已发出的动作无法撤销，请先观察屏幕",
                "Operation cancelled; no further input was sent. Sent actions cannot be undone; inspect the screen"
            ),
        )
    }
    pub fn finish(&self, response: Response) -> Response {
        if self.cancelled() { self.error().response() } else { response }
    }
}

/// All WDA input calls, including repairs and fallback buttons, pass this boundary.
#[derive(Clone)]
pub(crate) struct CancellableTransport<T> {
    pub transport: T,
    pub input: InputContext,
}

impl<T: ictl_wda::http::Transport> ictl_wda::http::Transport for CancellableTransport<T> {
    async fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<Vec<u8>>,
        timeout: std::time::Duration,
    ) -> std::io::Result<(u16, Vec<u8>)> {
        let route = path.strip_prefix("/session/").and_then(|p| p.find('/').map(|i| &p[i..])).unwrap_or(path);
        let input = method == "POST"
            && route != "/session"
            && route != "/appium/settings"
            && ictl_wda::client::acts(method, route);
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
    async fn screenshot_jpeg(&self) -> std::io::Result<Option<Vec<u8>>> {
        self.transport.screenshot_jpeg().await
    }
}
