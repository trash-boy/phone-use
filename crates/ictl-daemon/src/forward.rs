//! `wda-bridge` through the daemon (docs/dev/multi-instance-plan.md 4.5): each connection to WDA's port is relayed by
//! the instance that controls the device ([`crate::protocol::Request::WdaForward`]), never opened by the CLI itself.
//!
//! A forward is refused while a task is active (a task's scope and its pause can't be kept by a bridge), and opening
//! a task ends every forward first and waits for them to close ([`Forwards::end_all`]); both under the selection
//! latch, so neither comes in between the other's check and its start. A forward holds an admission pass: switching
//! devices ends it.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use crate::core::Daemon;
use crate::protocol::Response;

/// How long opening a task waits for the forwards to close
const END_WAIT: Duration = Duration::from_secs(5);

/// The forwards open now
#[derive(Debug)]
pub(crate) struct Forwards {
    open: AtomicUsize,
    closed: tokio::sync::Notify,
    /// Moved on to end them all
    end: tokio::sync::watch::Sender<u64>,
}

impl Default for Forwards {
    fn default() -> Self {
        Self { open: AtomicUsize::new(0), closed: tokio::sync::Notify::new(), end: tokio::sync::watch::channel(0).0 }
    }
}

/// One open forward, counted until dropped
struct Open(Arc<Forwards>, u64);

impl Drop for Open {
    fn drop(&mut self) {
        self.0.open.fetch_sub(1, Ordering::SeqCst);
        self.0.closed.notify_waiters();
    }
}

impl Forwards {
    fn open(self: &Arc<Self>) -> Open {
        self.open.fetch_add(1, Ordering::SeqCst);
        Open(self.clone(), *self.end.borrow())
    }

    /// Ends every forward and waits (a bounded time) for them to close. With the selection latch held. `false`: some
    /// are still open (a task isn't opened then)
    pub(crate) async fn end_all(&self) -> bool {
        self.end.send_modify(|e| *e += 1);
        let deadline = tokio::time::Instant::now() + END_WAIT;
        loop {
            let closed = self.closed.notified();
            tokio::pin!(closed);
            closed.as_mut().enable();
            if self.open.load(Ordering::SeqCst) == 0 {
                return true;
            }
            if tokio::time::timeout_at(deadline, closed).await.is_err() {
                return self.open.load(Ordering::SeqCst) == 0;
            }
        }
    }

    async fn ended(&self, from: u64) {
        let _ = self.end.subscribe().wait_for(|e| *e != from).await;
    }
}

/// Writes one answer line to a streaming request's client. `false`: the client is gone
pub(crate) async fn answer(w: &mut (impl AsyncWrite + Unpin), r: Response) -> bool {
    let mut line = serde_json::to_string(&r).unwrap_or_default();
    line.push('\n');
    w.write_all(line.as_bytes()).await.is_ok()
}

/// What [`relay`] does with what the client sends after its request
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Upstream {
    /// Passed on to the phone (`wda-bridge`: WDA's HTTP both ways)
    Forward,
    /// Read and dropped (the MJPEG picture: the client sends nothing more, and end of input from it means it went
    /// away, which a still screen would otherwise never show, nothing being written)
    Discard,
}

/// Passes the phone's bytes to the client, and the client's on as `upstream` says, until either side is done or
/// `until` (the daemon switched devices, the pass was revoked, a task ended the forwards)
pub(crate) async fn relay(
    phone: impl AsyncRead + AsyncWrite + Unpin,
    mut client_r: impl AsyncRead + Unpin,
    mut client_w: impl AsyncWrite + Unpin,
    upstream: Upstream,
    until: impl std::future::Future<Output = ()>,
) -> bool {
    let wrote = std::sync::atomic::AtomicBool::new(false);
    let (mut from_phone, mut to_phone) = tokio::io::split(phone);
    tokio::select! {
        () = until => {}
        _ = tokio::io::copy(&mut from_phone, &mut client_w) => {}
        _ = async {
            let mut b = [0u8; 16 * 1024];
            while let Ok(n) = client_r.read(&mut b).await {
                if n == 0 { break; }
                if upstream == Upstream::Forward {
                    if ictl_execution_core::control::input_boundary().is_err() { break; }
                    wrote.store(true, Ordering::Relaxed);
                    if to_phone.write_all(&b[..n]).await.is_err() { break; }
                }
            }
        } => {}
    }
    wrote.load(Ordering::Relaxed)
}

impl Daemon {
    /// Serves one [`crate::protocol::Request::WdaForward`] connection until either side closes it
    pub(crate) async fn wda_forward(&self, reader: BufReader<OwnedReadHalf>, mut w: OwnedWriteHalf, udid: &str) {
        if udid.contains(':') || self.controlled_udid().is_some_and(|id| id.contains(':')) {
            answer(&mut w, crate::foreign::iphone_only()).await;
            return;
        }
        use ictl_execution_core::control::{ContactRelease, InputScope, Owner};
        let Ok(lease) = self.tasks.fence.lease(Owner::Actor) else {
            answer(&mut w, Response::error("Control fence blocks the WDA bridge")).await;
            return;
        };
        let Ok(flight) = self.tasks.fence.start_exclusive(&lease) else {
            answer(&mut w, Response::error("Device input is busy; bridge not opened")).await;
            return;
        };
        let (phone, pass, open) = match self.open_forward(udid).await {
            Ok(o) => o,
            Err(e) => {
                flight.finish(ictl_protocol::Delivery::NotSent, ContactRelease::Released);
                answer(&mut w, Response::error(e)).await;
                return;
            }
        };
        if !answer(&mut w, Response::text("streaming")).await {
            flight.finish(ictl_protocol::Delivery::NotSent, ContactRelease::Released);
            return;
        }
        let forwards = self.forwards.clone();
        let until = async {
            tokio::select! {
                () = pass.revoked() => {}
                () = forwards.ended(open.1) => {}
            }
        };
        let wrote = InputScope::local(lease).run(relay(phone, reader, w, Upstream::Forward, until)).await;
        flight.finish(
            if wrote { ictl_protocol::Delivery::Unknown } else { ictl_protocol::Delivery::NotSent },
            if wrote { ContactRelease::Unknown } else { ContactRelease::Released },
        );
        drop(open);
    }

    async fn open_forward(
        &self,
        udid: &str,
    ) -> Result<(impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin, crate::admission::Pass, Open), String> {
        let _latch = self.select_latch.lock().await;
        if self.tasks.active().is_some() {
            return Err(ictl_l10n::tr!(
                "有任务进行中，不开 WDA 桥接（任务的范围、暂停和接管管不到桥接上的操作）；任务结束后再试",
                "A task is active, so no WDA bridge is opened (the task's scope, pause and takeover can't reach what goes through a bridge); try again once it ends"
            )
            .into());
        }
        let (device, pass) = {
            let g = self.inner.lock().await;
            let device = g
                .device
                .clone()
                .filter(|d| d.udid.eq_ignore_ascii_case(udid) && g.lease.as_ref().is_some_and(|l| l.is_for(udid)))
                .ok_or_else(|| {
                    ictl_l10n::trf!("这个实例没有在控制 {udid}", "This instance isn't controlling {udid}")
                })?;
            (device, self.gate.admit(None)?)
        };
        let open = self.forwards.open();
        let phone = device.connect_port(ictl_wda::runner::WDA_PORT).await.map_err(|e| e.to_string())?;
        Ok((phone, pass, open))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A forward passes bytes both ways, and ends when the client goes
    #[tokio::test]
    async fn a_forward_passes_bytes_both_ways() {
        let (mut phone, phone_end) = tokio::io::duplex(1024);
        let (client, mut page) = tokio::io::duplex(1024);
        let (client_r, client_w) = tokio::io::split(client);
        let relayed = tokio::spawn(relay(phone_end, client_r, client_w, Upstream::Forward, std::future::pending()));
        let ask = b"GET /status HTTP/1.1\r\n\r\n";
        page.write_all(ask).await.unwrap();
        let mut got = vec![0u8; ask.len()];
        phone.read_exact(&mut got).await.unwrap();
        assert_eq!(got, ask);
        let answer = b"HTTP/1.1 200 OK\r\n\r\n";
        phone.write_all(answer).await.unwrap();
        let mut got = vec![0u8; answer.len()];
        page.read_exact(&mut got).await.unwrap();
        assert_eq!(got, answer);
        drop(page);
        tokio::time::timeout(Duration::from_secs(2), relayed).await.expect("ends with the client").unwrap();
        assert_eq!(phone.read(&mut [0]).await.unwrap(), 0, "the phone's side is closed");
    }
    #[tokio::test]
    async fn m6a_revoked_bridge_writes_no_upstream_bytes() {
        use ictl_execution_core::control::{ControlFence, InputScope, Owner};
        let fence = ControlFence::default();
        let scope = InputScope::local(fence.lease(Owner::Actor).unwrap());
        fence.request_takeover().unwrap();
        let (mut phone, phone_end) = tokio::io::duplex(1024);
        let (client, mut page) = tokio::io::duplex(1024);
        let (client_r, client_w) = tokio::io::split(client);
        page.write_all(b"POST /actions HTTP/1.1\r\n\r\n").await.unwrap();
        assert!(!scope.run(relay(phone_end, client_r, client_w, Upstream::Forward, std::future::pending())).await);
        assert_eq!(phone.read(&mut [0]).await.unwrap(), 0);
    }
}
