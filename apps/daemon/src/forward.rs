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
        self.invalidate();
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

    pub(crate) fn invalidate(&self) {
        self.end.send_modify(|e| *e += 1);
    }

    pub(crate) fn generation(&self) -> u64 {
        *self.end.borrow()
    }

    pub(crate) async fn ended(&self, from: u64) {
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

/// Incremental HTTP/1 request framing. Incomplete, ambiguous or opaque bytes are conservative input.
#[derive(Default)]
struct HttpWrites {
    header: Vec<u8>,
    body: usize,
    unsafe_input: bool,
}
impl HttpWrites {
    fn feed(&mut self, bytes: &[u8]) {
        for byte in bytes {
            if self.unsafe_input {
                return;
            }
            if self.body > 0 {
                self.body -= 1;
                continue;
            }
            self.header.push(*byte);
            if self.header.len() > 64 * 1024 {
                self.unsafe_input = true;
                return;
            }
            if !self.header.ends_with(b"\r\n\r\n") {
                continue;
            }
            let parsed = (|| {
                let text = std::str::from_utf8(&self.header).ok()?;
                let mut lines = text.split("\r\n");
                let mut words = lines.next()?.split(' ');
                if !matches!(words.next()?, "GET" | "HEAD")
                    || words.next()?.is_empty()
                    || !matches!(words.next()?, "HTTP/1.0" | "HTTP/1.1")
                    || words.next().is_some()
                {
                    return None;
                }
                let mut length = None;
                for line in lines.filter(|line| !line.is_empty()) {
                    let (name, value) = line.split_once(':')?;
                    if name.eq_ignore_ascii_case("transfer-encoding") || name.eq_ignore_ascii_case("upgrade") {
                        return None;
                    }
                    if name.eq_ignore_ascii_case("content-length") {
                        if length.is_some() {
                            return None;
                        }
                        length = Some(value.trim().parse::<usize>().ok()?);
                    }
                }
                Some(length.unwrap_or(0))
            })();
            match parsed {
                Some(body) => {
                    self.body = body;
                    self.header.clear();
                }
                None => self.unsafe_input = true,
            }
        }
    }
    fn possible_input(&self) -> bool {
        self.unsafe_input || !self.header.is_empty() || self.body != 0
    }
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
    let writes = std::sync::Mutex::new(HttpWrites::default());
    let (mut from_phone, mut to_phone) = tokio::io::split(phone);
    tokio::select! {
        () = until => {}
        _ = tokio::io::copy(&mut from_phone, &mut client_w) => {}
        _ = async {
            let mut b = [0u8; 16 * 1024];
            while let Ok(n) = client_r.read(&mut b).await {
                if n == 0 { break; }
                if upstream == Upstream::Forward {
                    if phone_use_execution::control::input_boundary().is_err() { break; }
                    writes.lock().unwrap().feed(&b[..n]);
                    if to_phone.write_all(&b[..n]).await.is_err() { break; }
                }
            }
        } => {}
    }
    writes.lock().unwrap().possible_input()
}

impl Daemon {
    /// Serves one [`crate::protocol::Request::WdaForward`] connection until either side closes it
    pub(crate) async fn wda_forward(&self, reader: BufReader<OwnedReadHalf>, mut w: OwnedWriteHalf, udid: &str) {
        use crate::platform::{Capability, Platform};
        let platform = match self.controlled_udid().as_deref().map_or(Platform::Ios, Platform::of_id) {
            Platform::Ios => Platform::of_id(udid),
            platform @ (Platform::Android | Platform::Harmony) => platform,
        };
        if let Err(e) = platform.require(Capability::PortForward) {
            answer(&mut w, e.response()).await;
            return;
        }
        use phone_use_execution::control::{ContactRelease, InputScope, Owner};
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
                flight.finish(phone_use_protocol::Delivery::NotSent, ContactRelease::Released);
                answer(&mut w, Response::error(e)).await;
                return;
            }
        };
        if !answer(&mut w, Response::text("streaming")).await {
            flight.finish(phone_use_protocol::Delivery::NotSent, ContactRelease::Released);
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
            if wrote { phone_use_protocol::Delivery::Unknown } else { phone_use_protocol::Delivery::NotSent },
            if wrote { ContactRelease::Unknown } else { ContactRelease::NotNeeded },
        );
        drop(open);
    }

    async fn open_forward(
        &self,
        udid: &str,
    ) -> Result<(impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin, crate::admission::Pass, Open), String> {
        let _latch = self.select_latch.lock().await;
        if self.tasks.active().is_some() {
            return Err(phone_use_l10n::tr!(
                "有任务进行中，不开 WDA 桥接（任务的范围、暂停和接管管不到桥接上的操作）；任务结束后再试",
                "A task is active, so no WDA bridge is opened (the task's scope, pause and takeover can't reach what goes through a bridge); try again once it ends"
            )
            .into());
        }
        let (device, pass, open) = {
            let g = self.inner.lock().await;
            let device = g
                .ios
                .device
                .clone()
                .filter(|d| d.udid.eq_ignore_ascii_case(udid) && g.lease.as_ref().is_some_and(|l| l.is_for(udid)))
                .ok_or_else(|| {
                    phone_use_l10n::trf!("这个实例没有在控制 {udid}", "This instance isn't controlling {udid}")
                })?;
            (device, self.gate.admit(None)?, self.forwards.open())
        };
        let phone = tokio::select! {
            biased;
            () = self.forwards.ended(open.1) => return Err(phone_use_l10n::tr!("设备连接已改变，请重试", "Device connection changed, retry").into()),
            result = device.connect_port(phone_use_ios_wda::runner::WDA_PORT) => result.map_err(|e| e.to_string())?,
        };
        Ok((phone, pass, open))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unsupported_bridge_uses_the_published_device_or_named_target() {
        use crate::platform::{Capability, Platform, unsupported_on};
        let (d, dir) = crate::core::tests::test_daemon("bridge-capability");
        for (platform, id) in [(Platform::Android, "android:SERIAL"), (Platform::Harmony, "harmony:MATE")] {
            for named in [false, true] {
                // The bridge has always checked the published identity without taking the device lock.
                if !named {
                    d.fake_controlled(id);
                }
                let (mut client, server) = tokio::net::UnixStream::pair().unwrap();
                let (reader, writer) = server.into_split();
                phone_use_l10n::scope(
                    phone_use_l10n::Lang::En,
                    d.wda_forward(BufReader::new(reader), writer, if named { id } else { "ios-id" }),
                )
                .await;
                let mut bytes = Vec::new();
                client.read_to_end(&mut bytes).await.unwrap();
                let response: Response = serde_json::from_slice(&bytes).unwrap();
                let expected = phone_use_l10n::scope(phone_use_l10n::Lang::En, async {
                    unsupported_on(platform, Capability::PortForward).response()
                })
                .await;
                assert_eq!(serde_json::to_value(response).unwrap(), serde_json::to_value(expected).unwrap());
                d.fake_controlled("ios-id");
            }
        }
        drop(d);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn wifi_handoff_invalidates_only_old_forwards_even_before_relay_starts() {
        let forwards = Arc::new(Forwards::default());
        let old = forwards.open();
        forwards.invalidate();
        let current = forwards.open();
        tokio::time::timeout(Duration::from_secs(1), forwards.ended(old.1)).await.unwrap();
        assert_ne!(current.1, old.1);
        assert_eq!(current.1, *forwards.end.borrow());
        drop((old, current));
        assert!(forwards.end_all().await);
    }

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
        use phone_use_execution::control::{ControlFence, InputScope, Owner};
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

#[cfg(test)]
mod p0a_http_tests {
    use super::*;
    #[tokio::test]
    async fn p0a_read_only_http_bridge_does_not_report_possible_input() {
        for (request, unsafe_input) in [
            (b"GET /status HTTP/1.1\r\n\r\nHEAD /source HTTP/1.1\r\n\r\n".as_slice(), false),
            (b"GET /status HTTP/1.1\r\n\r\nPOST /actions HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}", true),
            (b"garbage", true),
            (b"GET /incomplete", true),
            (b"GET /status HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n", true),
        ] {
            let (phone, mut peer) = tokio::io::duplex(65536);
            let (client, mut page) = tokio::io::duplex(65536);
            let (r, w) = tokio::io::split(client);
            let call = tokio::spawn(relay(phone, r, w, Upstream::Forward, std::future::pending()));
            for byte in request {
                page.write_all(&[*byte]).await.unwrap();
                tokio::task::yield_now().await;
            }
            let mut got = vec![0; request.len()];
            peer.read_exact(&mut got).await.unwrap();
            page.shutdown().await.unwrap();
            let possible_input = call.await.unwrap();
            assert_eq!(possible_input, unsafe_input, "{request:?}");
            let fence = phone_use_execution::control::ControlFence::default();
            let lease = fence.lease(phone_use_execution::control::Owner::Actor).unwrap();
            fence.start_exclusive(&lease).unwrap().finish(
                if possible_input {
                    phone_use_protocol::Delivery::Unknown
                } else {
                    phone_use_protocol::Delivery::NotSent
                },
                if possible_input {
                    phone_use_execution::control::ContactRelease::Unknown
                } else {
                    phone_use_execution::control::ContactRelease::NotNeeded
                },
            );
            assert_eq!(
                fence.snapshot().phase,
                if possible_input {
                    phone_use_execution::control::ControlPhase::NeedsReconciliation
                } else {
                    phone_use_execution::control::ControlPhase::ActorOwned
                }
            );
            assert_eq!(fence.contact_held(), possible_input);
        }
    }
}
