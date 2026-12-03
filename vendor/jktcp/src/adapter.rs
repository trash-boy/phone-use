//! Core TCP state machine.
//!
//! [`Adapter`] owns the underlying transport and manages all TCP connections.
//! It is the entry point for both usage patterns exposed by this crate:
//!
//! - **Single-task use**:  keep the `Adapter` directly and open streams with
//!   [`crate::stream::AdapterStream::connect`].
//! - **Multi-task use**: call [`Adapter::to_async_handle`] to move the adapter
//!   into a background task and obtain an [`crate::handle::AdapterHandle`] that
//!   can be shared across threads.
//!
//! See the [crate-level documentation](crate) for a full comparison.

use std::{
    collections::{HashMap, VecDeque},
    io::ErrorKind,
    net::IpAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

#[cfg(feature = "pcap")]
use std::path::Path;

use crate::time::Instant;
#[cfg(feature = "pcap")]
use tokio::io::AsyncWriteExt;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tracing::{debug, trace, warn};

use crate::packets::{Ipv4Packet, Ipv6Packet, ProtocolNumber, TcpFlags, TcpPacket, UdpPacket};
use crate::{PcapLog, ReadWrite, packets::IpParseError};

/// A received UDP datagram, addressed from `peer_ip:source_port` to the local
/// `destination_port`. UDP is connectionless, so there is no socket state
/// beyond the set of bound local ports.
#[derive(Debug, Clone)]
pub struct UdpDatagram {
    pub source_port: u16,
    pub destination_port: u16,
    pub data: Vec<u8>,
}

/// Maximum number of retransmission attempts before a connection is killed.
const MAX_RETRIES: u32 = 5;

/// Initial retransmission timeout in milliseconds. Doubles on each retry.
// RFC 6298 section 2.1: WAN relays must not assume a sub-200ms RTT.
const INITIAL_RTO_MS: u64 = 1000;
const MAX_RTO_MS: u64 = 64_000;

const OUR_WSCALE: u8 = 8;

/// Default cap on bytes in flight per connection, in bytes. Overridden via
/// [`Adapter::set_send_window`].
const DEFAULT_SEND_WINDOW: usize = 1 << 20; // 1 MiB

/// Out-of-order segments kept per connection until the gap is filled (local
/// patch). Bounded so a misbehaving peer cannot grow memory without limit.
const MAX_OUT_OF_ORDER_SEGMENTS: usize = 64;
const MAX_OUT_OF_ORDER_BYTES: usize = 1 << 20; // 1 MiB

// ---------------------------------------------------------------------------
// Unacknowledged segment tracking
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct UnackedSegment {
    seq: u32,
    data: Arc<[u8]>,
}

// ---------------------------------------------------------------------------
// Connection state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ConnectionState {
    /// Next sequence number we will send.
    seq: u32,
    /// Next sequence number we expect from the peer (= what we put in ACK field).
    ack: u32,
    host_port: u16,
    peer_port: u16,
    read_buffer: Vec<u8>,
    write_buffer: VecDeque<u8>,
    status: ConnectionStatus,
    /// Segments we have sent but not yet received an ACK for, in send order.
    unacked: VecDeque<UnackedSegment>,
    bytes_in_flight: usize,
    /// One retransmission timer per connection (RFC 6298 section 5). Advancing
    /// ACKs restart it; queued segments do not retain independent stale timers.
    retransmit_started: Option<Instant>,
    rto_ms: u64,
    retries_without_progress: u32,
    peer_window: u32,
    peer_wscale: Option<u8>,
    /// Segments received beyond RCV.NXT, as `(seq, payload)` in arrival
    /// order. Delivered once the gap before them is filled.
    out_of_order: Vec<(u32, Vec<u8>)>,
    out_of_order_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ConnectionStatus {
    WaitingForSyn,
    Connected,
    Error(ErrorKind),
}

impl ConnectionState {
    fn new(host_port: u16, peer_port: u16) -> Self {
        Self {
            seq: rand::random(),
            ack: 0,
            host_port,
            peer_port,
            read_buffer: Vec::new(),
            write_buffer: VecDeque::new(),
            status: ConnectionStatus::WaitingForSyn,
            unacked: VecDeque::new(),
            bytes_in_flight: 0,
            retransmit_started: None,
            rto_ms: INITIAL_RTO_MS,
            retries_without_progress: 0,
            peer_window: 0,
            peer_wscale: None,
            out_of_order: Vec::new(),
            out_of_order_bytes: 0,
        }
    }

    /// Keep a segment that starts beyond RCV.NXT (local patch: upstream drops
    /// it and relies on retransmission, which stalls a stream for a full RTO).
    fn hold_out_of_order(&mut self, seq: u32, payload: &[u8]) {
        if self.out_of_order.iter().any(|(s, p)| *s == seq && p.len() >= payload.len()) {
            return;
        }
        if self.out_of_order.len() >= MAX_OUT_OF_ORDER_SEGMENTS
            || self.out_of_order_bytes + payload.len() > MAX_OUT_OF_ORDER_BYTES
        {
            debug!("out-of-order buffer full hp={}, dropping seq={seq}", self.host_port);
            return;
        }
        self.out_of_order_bytes += payload.len();
        self.out_of_order.push((seq, payload.to_vec()));
    }

    /// Move held segments that are now contiguous with RCV.NXT into the read
    /// buffer, discarding any that the in-order stream has already covered.
    fn drain_out_of_order(&mut self) {
        loop {
            let mut progressed = false;
            let mut i = 0;
            while i < self.out_of_order.len() {
                let (seq, ref payload) = self.out_of_order[i];
                let end = seq.wrapping_add(payload.len() as u32);
                if seq_lte(end, self.ack) {
                    // Entirely duplicate now.
                    let (_, p) = self.out_of_order.swap_remove(i);
                    self.out_of_order_bytes -= p.len();
                    continue;
                }
                if seq_lte(seq, self.ack) {
                    let (_, p) = self.out_of_order.swap_remove(i);
                    self.out_of_order_bytes -= p.len();
                    let skip = self.ack.wrapping_sub(seq) as usize;
                    self.read_buffer.extend_from_slice(&p[skip..]);
                    self.ack = end;
                    progressed = true;
                    continue;
                }
                i += 1;
            }
            if !progressed {
                break;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Sequence number helpers (wrapping arithmetic)
// ---------------------------------------------------------------------------

/// Returns true if `a < b` in TCP sequence-number space.
#[inline]
fn seq_lt(a: u32, b: u32) -> bool {
    (b.wrapping_sub(a) as i32) > 0
}

/// Returns true if `a <= b` in TCP sequence-number space.
#[inline]
fn seq_lte(a: u32, b: u32) -> bool {
    (b.wrapping_sub(a) as i32) >= 0
}

// ---------------------------------------------------------------------------
// Adapter
// ---------------------------------------------------------------------------

/// A userspace TCP stack backed by an arbitrary [`crate::ReadWrite`] transport.
///
/// `Adapter` drives the TCP state machine: it sends and receives raw IPv4/IPv6
/// packets over `peer`, maintains per-connection state, and implements
/// stop-and-wait retransmission.
///
/// # Lifecycle
///
/// 1. Construct with [`Adapter::new`], supplying the framed transport and the
///    local/remote IP addresses.
/// 2. Open connections with [`crate::stream::AdapterStream::connect`] **or** call
///    [`Adapter::to_async_handle`] to get a thread-safe [`crate::handle::AdapterHandle`].
/// 3. Optionally enable PCAP logging with [`Adapter::pcap`].
///
/// See the [crate-level documentation](crate) for a full comparison of both
/// usage patterns.
/// Default MSS: IPv6 min MTU (1280) minus headers.
const DEFAULT_MSS: usize = 1280 - 40 - 20;
// A stalled transport must not turn incoming ACK/control traffic into unbounded output.
const MAX_OUTBOX_PACKETS: usize = 256;

#[derive(Debug)]
pub struct Adapter {
    peer: Box<dyn ReadWrite>,
    host_ip: IpAddr,
    peer_ip: IpAddr,
    states: HashMap<u16, ConnectionState>,
    dropped: Vec<u16>,
    read_buf: [u8; 65536],
    bytes_in_buf: usize,
    pcap: Option<PcapLog>,
    /// Maximum Segment Size for TCP data (payload only, no headers).
    mss: usize,
    /// MSS advertised in our SYN (local patch). `None` advertises `mss`.
    advertised_mss: Option<u16>,
    send_window: usize,
    udp_sockets: HashMap<u16, VecDeque<UdpDatagram>>,
    /// IP packets waiting to be written to `peer`, oldest first. Writes go
    /// through here because the adapter's futures are raced in `select!`s and
    /// may be dropped at any await: a cancelled `write_all` would leave a
    /// partial IP packet on the transport and desync the peer's framing.
    outbox: VecDeque<Vec<u8>>,
    /// How much of `outbox.front()` has already been written.
    outbox_offset: usize,
    /// A cancelled transport flush must still be driven after the outbox empties.
    flush_pending: bool,
    /// The shared handle driver must keep receiving while output is backpressured.
    defer_writes: bool,
    write_blocked_since: Option<Instant>,
    write_blocked_reported: bool,
}

impl Adapter {
    pub fn new(peer: Box<dyn ReadWrite>, host_ip: IpAddr, peer_ip: IpAddr) -> Self {
        Self {
            peer,
            host_ip,
            peer_ip,
            states: HashMap::new(),
            dropped: Vec::new(),
            read_buf: [0u8; 65536],
            bytes_in_buf: 0,
            pcap: None,
            mss: DEFAULT_MSS,
            advertised_mss: None,
            send_window: DEFAULT_SEND_WINDOW,
            udp_sockets: HashMap::new(),
            outbox: VecDeque::new(),
            outbox_offset: 0,
            flush_pending: false,
            defer_writes: false,
            write_blocked_since: None,
            write_blocked_reported: false,
        }
    }

    /// Set the Maximum Segment Size (MSS) for outbound TCP segments.
    ///
    /// This should be `MTU - 40 (IPv6 header) - 20 (TCP header)` for the
    /// tunnel you are using. Defaults to 1220 (based on IPv6 min MTU 1280).
    pub fn set_mss(&mut self, mss: usize) -> &mut Self {
        self.mss = mss;
        self
    }

    /// Set the Maximum Segment Size advertised to the peer in our SYN (the
    /// largest segment *we* accept). Defaults to the outbound [`Self::set_mss`]
    /// value. Without the option the peer falls back to its own small default
    /// (an iPhone sends 1024-byte segments over a 16000-byte-MTU tunnel).
    pub fn set_advertised_mss(&mut self, mss: u16) -> &mut Self {
        self.advertised_mss = Some(mss);
        self
    }

    pub fn set_send_window(&mut self, window: usize) -> &mut Self {
        self.send_window = window;
        self
    }

    /// The local (host) IP address of this tunnel endpoint.
    pub fn host_ip(&self) -> IpAddr {
        self.host_ip
    }

    /// The remote (peer/device) IP address of this tunnel endpoint.
    pub fn peer_ip(&self) -> IpAddr {
        self.peer_ip
    }

    /// Wraps this adapter in a thread-safe handle.
    pub fn to_async_handle(self) -> crate::handle::AdapterHandle {
        crate::handle::AdapterHandle::new(self)
    }

    // -----------------------------------------------------------------------
    // Public API
    // -----------------------------------------------------------------------

    pub(crate) async fn connect(&mut self, port: u16) -> Result<u16, std::io::Error> {
        let host_port = self.start_connect(port).await?;

        // Wait for SYN-ACK, retransmitting the SYN on timeout.
        let start = Instant::now();
        let mut last_syn = Instant::now();
        loop {
            self.process_tcp_packet().await?;

            if let Some(s) = self.states.get(&host_port) {
                match s.status {
                    ConnectionStatus::Connected => break,
                    ConnectionStatus::Error(e) => {
                        self.states.remove(&host_port);
                        return Err(std::io::Error::new(e, "failed to connect"));
                    }
                    ConnectionStatus::WaitingForSyn => {
                        if start.elapsed() > std::time::Duration::from_secs(10) {
                            self.states.remove(&host_port);
                            return Err(std::io::Error::new(ErrorKind::TimedOut, "SYN timed out"));
                        }
                        if last_syn.elapsed() >= std::time::Duration::from_millis(INITIAL_RTO_MS) {
                            debug!("retransmitting SYN for port {host_port}");
                            self.send_syn(host_port).await?;
                            last_syn = Instant::now();
                        }
                    }
                }
            }
        }

        Ok(host_port)
    }

    /// Begin a handshake without waiting, so the handle can keep delivering
    /// packets and processing cancellation for other connections.
    pub(crate) async fn start_connect(&mut self, port: u16) -> Result<u16, std::io::Error> {
        let host_port = loop {
            let p: u16 = rand::random();
            if !self.states.contains_key(&p) {
                break p;
            }
        };
        let state = ConnectionState::new(host_port, port);
        self.states.insert(host_port, state);

        // Send initial SYN.
        if let Err(error) = self.send_syn(host_port).await {
            self.states.remove(&host_port);
            return Err(error);
        }

        Ok(host_port)
    }

    #[cfg(feature = "pcap")]
    pub async fn pcap(&mut self, path: impl AsRef<Path>) -> Result<(), std::io::Error> {
        let mut file = tokio::fs::File::create(path).await?;
        file.write_all(&0xa1b2c3d4_u32.to_le_bytes()).await?;
        file.write_all(&2_u16.to_le_bytes()).await?;
        file.write_all(&4_u16.to_le_bytes()).await?;
        file.write_all(&0_i32.to_le_bytes()).await?;
        file.write_all(&0_u32.to_le_bytes()).await?;
        file.write_all(&(u16::MAX as u32).to_le_bytes()).await?;
        file.write_all(&101_u32.to_le_bytes()).await?;
        self.pcap = Some(std::sync::Arc::new(tokio::sync::Mutex::new(file)));
        Ok(())
    }

    pub(crate) async fn close(&mut self, host_port: u16) -> Result<(), std::io::Error> {
        if let Some(state) = self.states.remove(&host_port) {
            let pending = state.status == ConnectionStatus::WaitingForSyn;
            let tcp = TcpPacket::create(
                self.host_ip,
                self.peer_ip,
                state.host_port,
                state.peer_port,
                state.seq.wrapping_add(u32::from(pending)),
                state.ack,
                TcpFlags { fin: !pending, rst: pending, ack: !pending, ..Default::default() },
                u16::MAX - 1,
                &[],
                &[],
            );
            let ip = self.ip_wrap(&tcp);
            self.log_packet(&ip)?;
            self.send_packet(ip).await?;
            Ok(())
        } else {
            Err(std::io::Error::new(ErrorKind::NotConnected, "not connected"))
        }
    }

    pub(crate) fn connection_drop(&mut self, host_port: u16) {
        self.dropped.push(host_port);
    }

    pub(crate) fn queue_send(&mut self, payload: &[u8], host_port: u16) -> Result<(), std::io::Error> {
        match self.states.get_mut(&host_port) {
            Some(s) => {
                s.write_buffer.extend(payload.iter().copied());
                Ok(())
            }
            None => Err(std::io::Error::new(ErrorKind::NotConnected, "not connected")),
        }
    }

    pub(crate) fn uncache(&mut self, to_copy: usize, host_port: u16) -> Result<Vec<u8>, std::io::Error> {
        match self.states.get_mut(&host_port) {
            Some(s) => {
                let n = to_copy.min(s.read_buffer.len());
                let out = s.read_buffer[..n].to_vec();
                s.read_buffer.drain(..n);
                Ok(out)
            }
            None => Err(std::io::Error::new(ErrorKind::NotConnected, "not connected")),
        }
    }

    pub(crate) fn uncache_all(&mut self, host_port: u16) -> Result<Vec<u8>, std::io::Error> {
        match self.states.get_mut(&host_port) {
            Some(s) => {
                let out = std::mem::take(&mut s.read_buffer);
                Ok(out)
            }
            None => Err(std::io::Error::new(ErrorKind::NotConnected, "not connected")),
        }
    }

    pub(crate) fn cache_read(&mut self, payload: &[u8], host_port: u16) -> Result<(), std::io::Error> {
        match self.states.get_mut(&host_port) {
            Some(s) => {
                s.read_buffer.extend_from_slice(payload);
                Ok(())
            }
            None => Err(std::io::Error::new(ErrorKind::NotConnected, "not connected")),
        }
    }

    pub(crate) fn get_status(&self, host_port: u16) -> Result<ConnectionStatus, std::io::Error> {
        match self.states.get(&host_port) {
            Some(s) => Ok(s.status.clone()),
            None => Err(std::io::Error::new(ErrorKind::NotConnected, "not connected")),
        }
    }

    pub(crate) async fn recv(&mut self, host_port: u16) -> Result<Vec<u8>, std::io::Error> {
        loop {
            if let Some(state) = self.states.get_mut(&host_port) {
                if !state.read_buffer.is_empty() {
                    return Ok(std::mem::take(&mut state.read_buffer));
                }
                if let ConnectionStatus::Error(e) = state.status {
                    return Err(std::io::Error::new(e, "socket io error"));
                }
            } else {
                return Err(std::io::Error::new(ErrorKind::NotConnected, "not connected"));
            }
            self.process_tcp_packet().await?;
        }
    }

    pub(crate) fn defer_transport_writes(&mut self) {
        self.defer_writes = true;
    }

    pub(crate) fn has_queued_output(&self) -> bool {
        !self.outbox.is_empty() || self.flush_pending
    }

    fn reserve_packet(&self) -> Result<(), std::io::Error> {
        if self.outbox.len() >= MAX_OUTBOX_PACKETS {
            return Err(std::io::Error::new(ErrorKind::OutOfMemory, "tunnel output queue exceeded"));
        }
        Ok(())
    }

    /// Shared drivers enqueue control packets; only the I/O poll writes them.
    /// Direct AdapterStream users retain the synchronous flush contract.
    async fn send_packet(&mut self, ip: Vec<u8>) -> Result<(), std::io::Error> {
        self.reserve_packet()?;
        self.outbox.push_back(ip);
        if self.defer_writes { Ok(()) } else { self.flush_outbox().await }
    }

    fn note_write_blocked(&mut self) {
        let since = self.write_blocked_since.get_or_insert_with(Instant::now);
        if !self.write_blocked_reported && since.elapsed() >= std::time::Duration::from_secs(1) {
            self.write_blocked_reported = true;
            warn!(
                event = "tunnel_write_backpressure",
                blocked_ms = since.elapsed().as_millis() as u64,
                queued_packets = self.outbox.len(),
                packet_offset = self.outbox_offset,
                active_connections = self.states.len(),
                "tunnel output remains blocked; receive loop continues"
            );
        }
    }

    fn note_write_recovered(&mut self) {
        if let Some(since) = self.write_blocked_since.take()
            && (self.write_blocked_reported || since.elapsed() >= std::time::Duration::from_secs(1))
        {
            debug!(
                event = "tunnel_write_recovered",
                blocked_ms = since.elapsed().as_millis() as u64,
                active_connections = self.states.len(),
                "tunnel output drained"
            );
        }
        self.write_blocked_reported = false;
    }

    /// Record every accepted byte before returning Pending. Polling again never
    /// reconstructs a partly-written IP frame or repeats application bytes.
    fn poll_outbox(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), std::io::Error>> {
        let mut written = 0;
        while let Some(packet) = self.outbox.front() {
            let n = match Pin::new(&mut self.peer).poll_write(cx, &packet[self.outbox_offset..]) {
                Poll::Pending => {
                    self.note_write_blocked();
                    return Poll::Pending;
                }
                Poll::Ready(result) => result?,
            };
            if n == 0 {
                return Poll::Ready(Err(std::io::Error::new(ErrorKind::WriteZero, "transport accepted no bytes")));
            }
            self.outbox_offset += n;
            written += n;
            self.flush_pending = true;
            if self.outbox_offset == packet.len() {
                self.outbox.pop_front();
                self.outbox_offset = 0;
            }
            // Bound each poll so a continuously writable transport cannot starve reads.
            if written >= 64 * 1024 && !self.outbox.is_empty() {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
        }
        if self.flush_pending {
            match Pin::new(&mut self.peer).poll_flush(cx) {
                Poll::Pending => {
                    self.note_write_blocked();
                    return Poll::Pending;
                }
                Poll::Ready(result) => result?,
            }
            self.flush_pending = false;
        }
        self.note_write_recovered();
        Poll::Ready(Ok(()))
    }

    async fn flush_outbox(&mut self) -> Result<(), std::io::Error> {
        std::future::poll_fn(|cx| self.poll_outbox(cx)).await
    }

    /// False means backpressure, not success or failure: the shared driver will
    /// resume this exact outbox alongside reads, timers and control messages.
    async fn progress_outbox(&mut self) -> Result<bool, std::io::Error> {
        if !self.defer_writes {
            self.flush_outbox().await?;
            return Ok(true);
        }
        std::future::poll_fn(|cx| {
            Poll::Ready(match self.poll_outbox(cx) {
                Poll::Ready(result) => result.map(|()| true),
                Poll::Pending => Ok(false),
            })
        })
        .await
    }

    // -----------------------------------------------------------------------
    // Flush / retransmit
    // -----------------------------------------------------------------------

    /// Returns true if any connection has unacked segments in flight, pending write-buffer bytes,
    /// or connections waiting for SYN-ACK.
    #[inline]
    pub(crate) fn has_pending_work(&self) -> bool {
        !self.dropped.is_empty()
            || !self.outbox.is_empty()
            || self.flush_pending
            || self.states.values().any(|s| {
                !s.unacked.is_empty()
                    || !s.write_buffer.is_empty()
                    || matches!(s.status, ConnectionStatus::WaitingForSyn)
            })
    }

    /// Drain pending write-buffer data into outbound segments, up to the
    /// effective send window (`min(send_window, peer_window)`), then check
    /// for timed-out retransmissions.
    pub(crate) async fn write_buffer_flush(&mut self) -> Result<(), std::io::Error> {
        // Finish writing anything a cancelled flush left behind first.
        let output_ready = self.progress_outbox().await?;
        // Timers still advance while the transport is backpressured. In shared
        // mode retransmissions only enqueue bounded packets; they never wait on
        // the physical write here.
        self.check_retransmissions().await?;
        if !output_ready {
            return Ok(());
        }

        let host_ports: Vec<u16> = self.states.keys().cloned().collect();
        for hp in host_ports {
            // Inner loop: keep peeling off MSS-sized chunks until either the
            // write buffer is empty or the window is full.
            loop {
                let chunk: Arc<[u8]> = {
                    let Some(state) = self.states.get(&hp) else {
                        break;
                    };
                    if state.write_buffer.is_empty() {
                        break;
                    }
                    let cap = self.send_window.min(state.peer_window as usize);
                    if state.bytes_in_flight >= cap {
                        break;
                    }
                    let remaining = cap - state.bytes_in_flight;
                    let n = state.write_buffer.len().min(self.mss).min(remaining);
                    if n == 0 {
                        break;
                    }
                    let v: Vec<u8> = state.write_buffer.iter().take(n).copied().collect();
                    Arc::from(v)
                };

                self.queue_psh(chunk, hp)?;
                if !self.progress_outbox().await? {
                    return Ok(());
                }
            }
        }

        // Reap connections that were dropped while we had the lock.
        let dropped: Vec<u16> = self.dropped.drain(..).collect();
        for hp in dropped {
            if self.states.contains_key(&hp) {
                self.close(hp).await.ok();
            }
        }

        Ok(())
    }

    /// Check every connection for timed-out unacked segments. Retransmit the
    /// oldest in-flight segment with exponential back-off; kill the connection
    /// after MAX_RETRIES. Head-only retransmit suffices because TCP's
    /// cumulative ACK semantics cause the peer to ACK everything they have
    /// once the missing piece arrives.
    async fn check_retransmissions(&mut self) -> Result<(), std::io::Error> {
        let host_ports: Vec<u16> = self.states.keys().cloned().collect();

        for hp in host_ports {
            // Decide what to do before borrowing mutably.
            enum Action {
                Kill,
                Retransmit { seq: u32, data: Arc<[u8]> },
                None,
            }

            let action = match self.states.get(&hp) {
                Some(state) => match state.unacked.front() {
                    Some(seg)
                        if state.retransmit_started.is_some_and(|started| {
                            started.elapsed() >= std::time::Duration::from_millis(state.rto_ms)
                        }) =>
                    {
                        if state.retries_without_progress >= MAX_RETRIES {
                            Action::Kill
                        } else {
                            Action::Retransmit { seq: seg.seq, data: seg.data.clone() }
                        }
                    }
                    _ => Action::None,
                },
                None => Action::None,
            };

            match action {
                Action::Kill => {
                    if let Some(state) = self.states.get(&hp) {
                        warn!(
                            hp,
                            peer_port = state.peer_port,
                            seq = state.seq,
                            ack = state.ack,
                            peer_window = state.peer_window,
                            in_flight = state.bytes_in_flight,
                            pending_write = state.write_buffer.len(),
                            buffered_read = self.bytes_in_buf,
                            pending_packets = self.outbox.len(),
                            "timed out after {MAX_RETRIES} retransmissions; closing"
                        );
                    }
                    if let Some(state) = self.states.get_mut(&hp) {
                        state.status = ConnectionStatus::Error(ErrorKind::TimedOut);
                        // Nothing will be sent on this connection again. Leaving the
                        // segments queued would kill it again on every check and keep
                        // reporting pending work forever.
                        state.unacked.clear();
                        state.retransmit_started = None;
                        state.bytes_in_flight = 0;
                        state.write_buffer.clear();
                    }
                }
                Action::Retransmit { seq, data } => {
                    debug!("retransmitting {} bytes for hp={hp}", data.len());

                    // Commit timer/backoff before cancellable transport I/O.
                    if let Some(state) = self.states.get_mut(&hp) {
                        state.retries_without_progress += 1;
                        state.retransmit_started = Some(Instant::now());
                        state.rto_ms = state.rto_ms.saturating_mul(2).min(MAX_RTO_MS);
                    }

                    let ip = {
                        let Some(state) = self.states.get(&hp) else {
                            continue;
                        };
                        let tcp = TcpPacket::create(
                            self.host_ip,
                            self.peer_ip,
                            state.host_port,
                            state.peer_port,
                            seq,
                            state.ack,
                            TcpFlags { psh: true, ack: true, ..Default::default() },
                            u16::MAX - 1,
                            &[],
                            &data,
                        );
                        self.ip_wrap(&tcp)
                    };

                    self.log_packet(&ip)?;
                    self.send_packet(ip).await?;
                }
                Action::None => {}
            }
        }

        Ok(())
    }

    // -----------------------------------------------------------------------
    // Packet processing
    // -----------------------------------------------------------------------

    pub(crate) async fn process_tcp_packet(&mut self) -> Result<(), std::io::Error> {
        tokio::select! {
            ip_packet = self.read_ip_packet() => {
                let Some((protocol, payload)) = ip_packet? else { return Ok(()); };
                match protocol {
                    p if p == ProtocolNumber::Tcp as u8 => {
                        self.process_tcp_packet_from_payload(&payload).await
                    }
                    p if p == ProtocolNumber::Udp as u8 => {
                        self.process_udp_packet(&payload);
                        Ok(())
                    }
                    _ => Ok(()),
                }
            }
            // Short timeout so retransmissions fire in the AdapterStream case
            // (the AdapterHandle also has a 250ms maintenance tick).
            _ = crate::time::sleep(std::time::Duration::from_millis(500)) => {
                self.check_retransmissions().await
            }
        }
    }

    /// Parse an inbound UDP datagram and queue it if its destination port is
    /// bound
    fn process_udp_packet(&mut self, payload: &[u8]) {
        let udp = match UdpPacket::parse(payload) {
            Ok(u) => u,
            Err(_) => return,
        };
        if let Some(queue) = self.udp_sockets.get_mut(&udp.destination_port) {
            trace!("udp {} bytes -> local port {}", udp.payload.len(), udp.destination_port);
            queue.push_back(UdpDatagram {
                source_port: udp.source_port,
                destination_port: udp.destination_port,
                data: udp.payload,
            });
        }
    }

    /// Bind a local UDP port so inbound datagrams to it are queued
    pub(crate) fn bind_udp(&mut self, port: u16) -> u16 {
        let port = if port == 0 {
            loop {
                let p: u16 = rand::random();
                if p >= 1024 && !self.udp_sockets.contains_key(&p) {
                    break p;
                }
            }
        } else {
            port
        };
        self.udp_sockets.entry(port).or_default();
        port
    }

    pub(crate) fn unbind_udp(&mut self, port: u16) {
        self.udp_sockets.remove(&port);
    }

    /// Send a UDP datagram from `source_port` to the peer's `destination_port`.
    pub(crate) async fn send_udp(
        &mut self,
        source_port: u16,
        destination_port: u16,
        data: &[u8],
    ) -> Result<(), std::io::Error> {
        let udp = UdpPacket::create(self.host_ip, self.peer_ip, source_port, destination_port, data);
        let ip = self.ip_wrap_proto(&udp, ProtocolNumber::Udp);
        self.log_packet(&ip)?;
        self.send_packet(ip).await
    }

    /// Drain all queued inbound UDP datagrams across every bound port.
    pub(crate) fn udp_drain(&mut self) -> Vec<UdpDatagram> {
        let mut out = Vec::new();
        for queue in self.udp_sockets.values_mut() {
            out.extend(queue.drain(..));
        }
        out
    }

    pub(crate) async fn process_tcp_packet_from_payload(&mut self, payload: &[u8]) -> Result<(), std::io::Error> {
        let res = TcpPacket::parse(payload)?;
        trace!(
            hp = res.destination_port,
            peer_port = res.source_port,
            seq = res.sequence_number,
            ack = res.acknowledgment_number,
            window = res.window_size,
            payload_bytes = res.payload.len(),
            syn = res.flags.syn,
            fin = res.flags.fin,
            rst = res.flags.rst,
            "received tunnel TCP packet"
        );
        let mut ack_me = None;

        if let Some(state) = self.states.get_mut(&res.destination_port) {
            // ------------------------------------------------------------------
            // ACK processing: advance the unacked window.
            // The peer's acknowledgment_number is the next seq they expect from us,
            // so any segment with (seg.seq + seg.len) <= ack_num has been received.
            // ------------------------------------------------------------------
            if res.flags.ack {
                let ack_num = res.acknowledgment_number;
                // Only SND.UNA < ACK <= SND.NXT confirms new transmitted bytes.
                // Duplicate, stale and future ACKs must not extend retry lifetime.
                let advances =
                    state.unacked.front().is_some_and(|seg| seq_lt(seg.seq, ack_num) && seq_lte(ack_num, state.seq));
                if advances {
                    while let Some(seg) = state.unacked.front_mut() {
                        let seg_end = seg.seq.wrapping_add(seg.data.len() as u32);
                        if seq_lte(seg_end, ack_num) {
                            let popped = state.unacked.pop_front().unwrap();
                            state.bytes_in_flight = state.bytes_in_flight.saturating_sub(popped.data.len());
                        } else {
                            // A cumulative ACK may advance within an MSS-sized
                            // segment. Retransmit only its unacknowledged suffix.
                            let consumed = ack_num.wrapping_sub(seg.seq) as usize;
                            if consumed > 0 {
                                seg.data = Arc::from(&seg.data[consumed..]);
                                seg.seq = ack_num;
                                state.bytes_in_flight = state.bytes_in_flight.saturating_sub(consumed);
                            }
                            break;
                        }
                    }
                    state.retries_without_progress = 0;
                    state.retransmit_started = (!state.unacked.is_empty()).then(Instant::now);
                    // Retain the current backed-off RTO. No RTT estimator is
                    // used, so retransmission ACKs cannot contaminate an RTT
                    // sample (Karn's rule) or prematurely collapse the backoff.
                }
            }

            // Update peer's advertised receive window
            if !(res.flags.syn) {
                let shift = state.peer_wscale.unwrap_or(0);
                state.peer_window = (res.window_size as u32) << shift;
            }

            // ------------------------------------------------------------------
            // RST: hard close.
            // ------------------------------------------------------------------
            if res.flags.rst {
                warn!("RST on hp={}", res.destination_port);
                state.status = ConnectionStatus::Error(ErrorKind::ConnectionReset);
                return Ok(());
            }

            match state.status {
                ConnectionStatus::WaitingForSyn => {
                    // We expect a SYN-ACK.
                    if res.flags.syn && res.flags.ack {
                        // SYN-ACK: peer's SYN consumes one seq number.
                        state.ack = res.sequence_number.wrapping_add(1);
                        // Our SYN consumed one sequence number on our side.
                        state.seq = state.seq.wrapping_add(1);
                        state.status = ConnectionStatus::Connected;
                        state.peer_wscale = crate::packets::parse_window_scale(&res.options);
                        let shift = state.peer_wscale.unwrap_or(0);
                        state.peer_window = (res.window_size as u32) << shift;
                        ack_me = Some(res.destination_port);
                    }
                    // Anything else while waiting for SYN-ACK is ignored.
                }

                ConnectionStatus::Connected => {
                    // ----------------------------------------------------------
                    // Keep-alive probe: seq == RCV.NXT - 1, no payload.
                    // Just re-ACK without changing state.
                    // ----------------------------------------------------------
                    let is_keepalive =
                        res.payload.is_empty() && !res.flags.fin && res.sequence_number.wrapping_add(1) == state.ack;

                    let seg_end = res.sequence_number.wrapping_add(res.payload.len() as u32);

                    if is_keepalive {
                        debug!("keep-alive on hp={}", res.destination_port);
                        ack_me = Some(res.destination_port);
                    } else if !res.payload.is_empty() {
                        // ------------------------------------------------------
                        // Data segment: enforce in-order delivery.
                        // ------------------------------------------------------
                        if seq_lte(res.sequence_number, state.ack) && seq_lt(state.ack, seg_end) {
                            let skip = state.ack.wrapping_sub(res.sequence_number) as usize;
                            if skip > 0 {
                                debug!(
                                    "overlapping data seq={} expected={} hp={}",
                                    res.sequence_number, state.ack, res.destination_port
                                );
                            }
                            state.read_buffer.extend(&res.payload[skip..]);
                            state.ack = seg_end;
                            state.drain_out_of_order();
                        } else if seq_lt(res.sequence_number, state.ack) {
                            // Duplicate (already received): re-ACK, don't buffer.
                            debug!(
                                "duplicate data seq={} expected={} hp={}",
                                res.sequence_number, state.ack, res.destination_port
                            );
                        } else {
                            debug!(
                                "out-of-order seq={} expected={} hp={}",
                                res.sequence_number, state.ack, res.destination_port
                            );
                            state.hold_out_of_order(res.sequence_number, &res.payload);
                        }
                        ack_me = Some(res.destination_port);
                    }

                    if res.flags.fin {
                        if seg_end == state.ack {
                            state.ack = state.ack.wrapping_add(1);
                            state.status = ConnectionStatus::Error(ErrorKind::UnexpectedEof);
                        }
                        ack_me = Some(res.destination_port);
                    }
                }

                ConnectionStatus::Error(_) => {
                    // Connection is already dead; ignore everything.
                    trace!("packet received on errored connection hp={}", res.destination_port);
                }
            }
        }

        if let Some(hp) = ack_me {
            self.ack(hp).await?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Low-level send helpers
    // -----------------------------------------------------------------------

    pub(crate) async fn send_syn(&mut self, host_port: u16) -> Result<(), std::io::Error> {
        let Some(state) = self.states.get(&host_port) else {
            return Err(std::io::Error::new(ErrorKind::NotConnected, "not connected"));
        };
        // Advertise our MSS (local patch) and window scaling so the peer can
        // send full-size segments and scale its window field.
        let mss = self.advertised_mss.unwrap_or(self.mss.min(u16::MAX as usize) as u16);
        let mut options = crate::packets::mss_option(mss).to_vec();
        options.push(1); // NOP keeps the window scale option aligned
        options.extend_from_slice(&crate::packets::window_scale_option(OUR_WSCALE));
        let tcp = TcpPacket::create(
            self.host_ip,
            self.peer_ip,
            state.host_port,
            state.peer_port,
            state.seq,
            0,
            TcpFlags { syn: true, ..Default::default() },
            u16::MAX - 1,
            &options,
            &[],
        );
        let ip = self.ip_wrap(&tcp);
        self.log_packet(&ip)?;
        self.send_packet(ip).await
    }

    async fn ack(&mut self, host_port: u16) -> Result<(), std::io::Error> {
        let Some(state) = self.states.get(&host_port) else {
            return Err(std::io::Error::new(ErrorKind::NotConnected, "not connected"));
        };
        let tcp = TcpPacket::create(
            self.host_ip,
            self.peer_ip,
            state.host_port,
            state.peer_port,
            state.seq,
            state.ack,
            TcpFlags { ack: true, ..Default::default() },
            u16::MAX - 1,
            &[],
            &[],
        );
        let ip = self.ip_wrap(&tcp);
        let _ = state;
        self.log_packet(&ip)?;
        self.send_packet(ip).await
    }

    /// Commit application bytes, sequence state and the wire packet together.
    /// Local fix: no cancellable I/O may occur between these state changes.
    fn queue_psh(&mut self, data: Arc<[u8]>, host_port: u16) -> Result<(), std::io::Error> {
        self.reserve_packet()?;
        let Some(state) = self.states.get(&host_port) else {
            return Err(std::io::Error::new(ErrorKind::NotConnected, "not connected"));
        };
        if let ConnectionStatus::Error(e) = state.status {
            return Err(std::io::Error::new(e, "socket error"));
        }
        trace!(
            hp = host_port,
            peer_port = state.peer_port,
            seq = state.seq,
            ack = state.ack,
            payload_bytes = data.len(),
            peer_window = state.peer_window,
            in_flight = state.bytes_in_flight,
            "queued tunnel TCP data"
        );
        let seq = state.seq;
        let tcp = TcpPacket::create(
            self.host_ip,
            self.peer_ip,
            state.host_port,
            state.peer_port,
            seq,
            state.ack,
            TcpFlags { psh: true, ack: true, ..Default::default() },
            u16::MAX - 1,
            &[],
            &data,
        );
        let ip = self.ip_wrap(&tcp);
        let _ = state;

        self.log_packet(&ip)?;
        if let Some(state) = self.states.get_mut(&host_port) {
            let len = data.len();
            state.write_buffer.drain(..len);
            state.bytes_in_flight += len;
            if state.unacked.is_empty() {
                state.retransmit_started = Some(Instant::now());
                state.retries_without_progress = 0;
            }
            state.unacked.push_back(UnackedSegment { seq, data });
            state.seq = state.seq.wrapping_add(len as u32);
        }

        self.outbox.push_back(ip);
        Ok(())
    }

    async fn read_ip_packet(&mut self) -> Result<Option<(u8, Vec<u8>)>, std::io::Error> {
        self.write_buffer_flush().await?;
        loop {
            let parsed = match self.host_ip {
                IpAddr::V4(_) => Self::try_parse_v4(&self.read_buf[..self.bytes_in_buf]),
                IpAddr::V6(_) => match Ipv6Packet::parse(&self.read_buf[..self.bytes_in_buf], &self.pcap) {
                    IpParseError::Ok { packet, bytes_consumed } => {
                        IpParseError::Ok { packet: (packet.next_header, packet.payload), bytes_consumed }
                    }
                    IpParseError::NotEnough => IpParseError::NotEnough,
                    IpParseError::Invalid => IpParseError::Invalid,
                },
            };
            match parsed {
                IpParseError::Ok { packet, bytes_consumed } => {
                    if let Some(pcap) = &self.pcap
                        && matches!(self.host_ip, IpAddr::V4(_))
                    {
                        crate::log_packet(pcap, &self.read_buf[..bytes_consumed]);
                    }

                    self.read_buf.copy_within(bytes_consumed..self.bytes_in_buf, 0);
                    self.bytes_in_buf -= bytes_consumed;
                    return Ok(Some(packet));
                }
                IpParseError::NotEnough => {}
                IpParseError::Invalid => {
                    let kind = if matches!(self.host_ip, IpAddr::V4(_)) {
                        "invalid IPv4 packet"
                    } else {
                        "invalid IPv6 packet"
                    };
                    return Err(std::io::Error::new(ErrorKind::InvalidData, kind));
                }
            }
            let read = std::future::poll_fn(|cx| {
                let had_output = self.has_queued_output();
                if self.defer_writes
                    && let Poll::Ready(Err(error)) = self.poll_outbox(cx)
                {
                    return Poll::Ready(Err(error));
                }
                let drained_output = had_output && !self.has_queued_output();
                let mut buffer = ReadBuf::new(&mut self.read_buf[self.bytes_in_buf..]);
                match Pin::new(&mut self.peer).poll_read(cx, &mut buffer) {
                    Poll::Ready(Ok(())) if buffer.filled().is_empty() => {
                        Poll::Ready(Err(std::io::Error::new(ErrorKind::UnexpectedEof, "transport closed")))
                    }
                    Poll::Ready(Ok(())) => Poll::Ready(Ok(Some(buffer.filled().len()))),
                    Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
                    // Wake the owner to settle completed flush requests even if
                    // no inbound packet arrives after output becomes writable.
                    Poll::Pending if drained_output => Poll::Ready(Ok(None)),
                    Poll::Pending => Poll::Pending,
                }
            })
            .await?;
            match read {
                Some(n) => self.bytes_in_buf += n,
                None => return Ok(None),
            }
        }
    }

    /// Inspect the buffer for a complete IPv4 packet. Returns `(protocol,
    /// payload)` and the number of bytes consumed.
    fn try_parse_v4(buf: &[u8]) -> IpParseError<(u8, Vec<u8>)> {
        if buf.len() < 20 {
            return IpParseError::NotEnough;
        }
        if (buf[0] >> 4) != 4 {
            return IpParseError::Invalid;
        }
        let ihl_bytes = ((buf[0] & 0x0F) as usize) * 4;
        let total_length = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        if ihl_bytes < 20 || total_length < ihl_bytes {
            return IpParseError::Invalid;
        }
        if buf.len() < total_length {
            return IpParseError::NotEnough;
        }
        let packet = match Ipv4Packet::parse(&buf[..total_length]) {
            Some(p) => p,
            None => return IpParseError::Invalid,
        };
        IpParseError::Ok { packet: (packet.protocol, packet.payload), bytes_consumed: total_length }
    }

    fn log_packet(&self, packet: &[u8]) -> Result<(), std::io::Error> {
        if let Some(file) = &self.pcap {
            crate::log_packet(file, packet);
        }
        Ok(())
    }

    fn ip_wrap(&self, packet: &[u8]) -> Vec<u8> {
        self.ip_wrap_proto(packet, ProtocolNumber::Tcp)
    }

    fn ip_wrap_proto(&self, packet: &[u8], protocol: ProtocolNumber) -> Vec<u8> {
        match (self.host_ip, self.peer_ip) {
            (IpAddr::V4(src), IpAddr::V4(dst)) => Ipv4Packet::create(src, dst, protocol, 255, packet),
            (IpAddr::V6(src), IpAddr::V6(dst)) => Ipv6Packet::create(src, dst, protocol, 255, packet),
            _ => panic!("host_ip and peer_ip must be the same IP version"),
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packets::{IpParseError, ProtocolNumber, TcpFlags, TcpPacket};
    use std::net::{IpAddr, Ipv6Addr};
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use std::time::Duration;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};

    const HOST_IP: Ipv6Addr = Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1);
    const PEER_IP: Ipv6Addr = Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 2);
    const PEER_PORT: u16 = 80;
    /// Peer's initial sequence number
    const PEER_ISN: u32 = 5000;

    // ------------------------------------------------------------------
    // Test transport
    // ------------------------------------------------------------------

    struct TestTransport(DuplexStream);

    impl std::fmt::Debug for TestTransport {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "TestTransport")
        }
    }

    impl AsyncRead for TestTransport {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.0).poll_read(cx, buf)
        }
    }

    impl AsyncWrite for TestTransport {
        fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
            Pin::new(&mut self.0).poll_write(cx, buf)
        }
        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.0).poll_flush(cx)
        }
        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.0).poll_shutdown(cx)
        }
    }

    // ------------------------------------------------------------------
    // Packet helpers
    // ------------------------------------------------------------------

    /// Build a raw TCP segment (not IP-wrapped) from PEER→adapter.
    fn tcp_seg(dst_port: u16, seq: u32, ack_num: u32, flags: TcpFlags, payload: &[u8]) -> Vec<u8> {
        tcp_seg_with_opts(dst_port, seq, ack_num, flags, &[], payload)
    }

    fn tcp_seg_with_opts(
        dst_port: u16,
        seq: u32,
        ack_num: u32,
        flags: TcpFlags,
        options: &[u8],
        payload: &[u8],
    ) -> Vec<u8> {
        TcpPacket::create(
            IpAddr::V6(PEER_IP),
            IpAddr::V6(HOST_IP),
            PEER_PORT,
            dst_port,
            seq,
            ack_num,
            flags,
            u16::MAX - 1,
            options,
            payload,
        )
    }

    /// Build an IPv6-wrapped TCP packet from PEER→adapter (for injection into transport).
    fn peer_ipv6_pkt(dst_port: u16, seq: u32, ack_num: u32, flags: TcpFlags, payload: &[u8]) -> Vec<u8> {
        let tcp = tcp_seg(dst_port, seq, ack_num, flags, payload);
        crate::packets::Ipv6Packet::create(PEER_IP, HOST_IP, ProtocolNumber::Tcp, 255, &tcp)
    }

    /// Read one complete IPv6 packet the adapter wrote to the transport.
    async fn read_pkt(reader: &mut (impl AsyncRead + Unpin)) -> TcpPacket {
        let mut hdr = [0u8; 40];
        reader.read_exact(&mut hdr).await.unwrap();
        let plen = u16::from_be_bytes([hdr[4], hdr[5]]) as usize;
        let mut rest = vec![0u8; plen];
        reader.read_exact(&mut rest).await.unwrap();
        let mut full = hdr.to_vec();
        full.extend_from_slice(&rest);
        let ip = match crate::packets::Ipv6Packet::parse(&full, &None) {
            IpParseError::Ok { packet, .. } => packet,
            _ => panic!("not a valid IPv6 packet from adapter"),
        };
        TcpPacket::parse(&ip.payload).unwrap()
    }

    // ------------------------------------------------------------------
    // Handshake helper
    // ------------------------------------------------------------------

    /// Drive the adapter's `connect` and the test-peer response concurrently.
    /// Returns the host port the adapter chose.
    async fn handshake(
        adapter: &mut Adapter,
        test_rx: &mut (impl AsyncRead + Unpin),
        test_tx: &mut (impl AsyncWrite + Unpin),
    ) -> u16 {
        let (hp_result, peer_hp) = tokio::join!(adapter.connect(PEER_PORT), async {
            // Read the SYN the adapter sends immediately on connect().
            let syn = read_pkt(test_rx).await;
            assert!(syn.flags.syn, "first packet from adapter should be SYN");
            let hp = syn.source_port;

            // Send SYN-ACK.
            test_tx
                .write_all(&peer_ipv6_pkt(
                    hp,
                    PEER_ISN,
                    syn.sequence_number.wrapping_add(1),
                    TcpFlags { syn: true, ack: true, ..Default::default() },
                    &[],
                ))
                .await
                .unwrap();

            // Consume the ACK the adapter sends to complete the handshake.
            let ack = read_pkt(test_rx).await;
            assert!(ack.flags.ack, "adapter should send ACK to complete handshake");

            hp
        });
        let hp = hp_result.expect("connect failed");
        assert_eq!(hp, peer_hp);
        hp
    }

    // ------------------------------------------------------------------
    // Tests
    // ------------------------------------------------------------------

    #[tokio::test]
    async fn pending_handle_connect_does_not_block_existing_stream_reads() {
        let (client, peer) = tokio::io::duplex(65536);
        let adapter = Adapter::new(Box::new(TestTransport(client)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));
        let mut handle = adapter.to_async_handle();
        let (mut reader, mut writer) = tokio::io::split(peer);
        let (connected, (hp, next_ack)) = tokio::join!(handle.connect(PEER_PORT), async {
            let syn = read_pkt(&mut reader).await;
            let hp = syn.source_port;
            let next_ack = syn.sequence_number.wrapping_add(1);
            writer
                .write_all(&peer_ipv6_pkt(
                    hp,
                    PEER_ISN,
                    next_ack,
                    TcpFlags { syn: true, ack: true, ..Default::default() },
                    &[],
                ))
                .await
                .unwrap();
            let _ = read_pkt(&mut reader).await;
            (hp, next_ack)
        });
        let mut stream = connected.unwrap();
        let mut second_handle = handle.clone();
        let second = tokio::spawn(async move { second_handle.connect(81).await });
        let pending_syn = read_pkt(&mut reader).await;
        assert_eq!(pending_syn.destination_port, 81);
        writer
            .write_all(&peer_ipv6_pkt(
                hp,
                PEER_ISN + 1,
                next_ack,
                TcpFlags { ack: true, ..Default::default() },
                b"live",
            ))
            .await
            .unwrap();
        let mut data = [0; 4];
        let result = tokio::time::timeout(Duration::from_millis(200), stream.read_exact(&mut data)).await;
        second.abort();
        handle.close().await.unwrap();
        result.expect("an unanswered SYN must not stop delivery to an established connection").unwrap();
        assert_eq!(&data, b"live");
    }

    #[tokio::test]
    async fn cancelled_handle_connect_releases_pending_connection_promptly() {
        let (client, peer) = tokio::io::duplex(65536);
        let adapter = Adapter::new(Box::new(TestTransport(client)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));
        let mut handle = adapter.to_async_handle();
        let mut connecting_handle = handle.clone();
        let connect = tokio::spawn(async move { connecting_handle.connect(PEER_PORT).await });
        let (mut reader, _writer) = tokio::io::split(peer);
        let syn = read_pkt(&mut reader).await;
        connect.abort();
        let closed = tokio::time::timeout(Duration::from_millis(600), read_pkt(&mut reader)).await;
        handle.close().await.unwrap();
        let closed = closed.expect("cancelling a connection must release its pending SYN");
        assert_eq!(closed.source_port, syn.source_port);
        assert!(closed.flags.rst, "an unestablished connection must be reset on cancellation");
    }

    /// A cancelled, partially written packet must not be queued again under a new TCP sequence.
    #[tokio::test]
    async fn cancelled_backpressured_flush_never_replays_application_bytes() {
        let (client, peer) = tokio::io::duplex(96);
        let mut adapter = Adapter::new(Box::new(TestTransport(client)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));
        let (mut reader, mut writer) = tokio::io::split(peer);
        let hp = handshake(&mut adapter, &mut reader, &mut writer).await;
        let payload = vec![b'x'; 128];
        adapter.queue_send(&payload, hp).unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(10), adapter.write_buffer_flush()).await.is_err());
        assert!(adapter.outbox_offset > 0, "the cancellation must interrupt a partially written packet");
        let (flushed, (first, extra)) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(adapter.write_buffer_flush(), async {
                let first = read_pkt(&mut reader).await;
                let extra = tokio::time::timeout(Duration::from_millis(20), read_pkt(&mut reader)).await.ok();
                (first, extra)
            })
        })
        .await
        .unwrap();
        flushed.unwrap();
        assert_eq!(first.payload, payload);
        assert!(extra.is_none(), "cancelled flush replayed application data as another TCP segment");
        assert_eq!(adapter.states[&hp].bytes_in_flight, payload.len());
    }

    struct FlushGate {
        inner: TestTransport,
        blocked: std::sync::Arc<std::sync::atomic::AtomicBool>,
        waker: std::sync::Arc<futures::task::AtomicWaker>,
    }
    impl std::fmt::Debug for FlushGate {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("FlushGate")
        }
    }
    impl AsyncRead for FlushGate {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.inner).poll_read(cx, buf)
        }
    }
    impl AsyncWrite for FlushGate {
        fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
            Pin::new(&mut self.inner).poll_write(cx, buf)
        }
        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            self.waker.register(cx.waker());
            if self.blocked.load(std::sync::atomic::Ordering::Acquire) {
                Poll::Pending
            } else {
                Pin::new(&mut self.inner).poll_flush(cx)
            }
        }
        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.inner).poll_shutdown(cx)
        }
    }

    #[tokio::test]
    async fn cancelled_transport_flush_is_resumed_without_replaying_application_bytes() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let (client, peer) = tokio::io::duplex(4096);
        let blocked = Arc::new(AtomicBool::new(false));
        let waker = Arc::new(futures::task::AtomicWaker::new());
        let transport = FlushGate { inner: TestTransport(client), blocked: blocked.clone(), waker: waker.clone() };
        let mut adapter = Adapter::new(Box::new(transport), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));
        let (mut reader, mut writer) = tokio::io::split(peer);
        let hp = handshake(&mut adapter, &mut reader, &mut writer).await;
        let payload = vec![b'y'; 128];
        adapter.queue_send(&payload, hp).unwrap();
        blocked.store(true, Ordering::Release);
        assert!(tokio::time::timeout(Duration::from_millis(10), adapter.write_buffer_flush()).await.is_err());
        assert!(adapter.outbox.is_empty(), "packet bytes were written before transport flush blocked");
        assert!(
            tokio::time::timeout(Duration::from_millis(10), adapter.write_buffer_flush()).await.is_err(),
            "resuming a cancelled flush must still wait for the transport"
        );
        blocked.store(false, Ordering::Release);
        waker.wake();
        adapter.write_buffer_flush().await.unwrap();
        assert_eq!(read_pkt(&mut reader).await.payload, payload);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), read_pkt(&mut reader)).await.is_err(),
            "transport flush cancellation replayed application bytes"
        );
        assert_eq!(adapter.states[&hp].bytes_in_flight, payload.len());
    }

    /// After the RTO elapses without an ACK, the same segment is retransmitted
    /// with the same sequence number.
    #[tokio::test]
    async fn retransmit_fires_after_rto() {
        tokio::time::pause();

        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, mut test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(Box::new(TestTransport(adapter_end)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));

        let hp = handshake(&mut adapter, &mut test_rx, &mut test_tx).await;

        // Queue and flush data; the adapter sends a PSH segment.
        adapter.queue_send(b"hello", hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();

        let psh1 = read_pkt(&mut test_rx).await;
        assert_eq!(psh1.payload, b"hello");
        let original_seq = psh1.sequence_number;

        // Advance past the initial RTO without ACKing.
        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS + 1)).await;
        adapter.write_buffer_flush().await.unwrap();

        // The adapter should retransmit the same segment.
        let psh2 = read_pkt(&mut test_rx).await;
        assert_eq!(psh2.payload, b"hello", "retransmit payload must match original");
        assert_eq!(psh2.sequence_number, original_seq, "retransmit must reuse the original sequence number");
    }

    /// Advancing through all retry intervals marks the connection as
    /// `Error(TimedOut)` once MAX_RETRIES is exhausted.
    #[tokio::test]
    async fn connection_killed_after_max_retries() {
        tokio::time::pause();

        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, mut test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(Box::new(TestTransport(adapter_end)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));

        let hp = handshake(&mut adapter, &mut test_rx, &mut test_tx).await;

        adapter.queue_send(b"data", hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();
        read_pkt(&mut test_rx).await; // initial send

        // Drive through MAX_RETRIES retransmits (each with its doubled RTO),
        // then one more check which should kill the connection.
        for i in 0..=MAX_RETRIES {
            let rto = Duration::from_millis(INITIAL_RTO_MS << i.min(6));
            tokio::time::advance(rto + Duration::from_millis(1)).await;
            adapter.write_buffer_flush().await.unwrap();

            if i < MAX_RETRIES {
                // Drain the retransmit so the duplex buffer doesn't fill up.
                read_pkt(&mut test_rx).await;
            }
            // On the final iteration the connection is killed instead of retransmitting.
        }

        assert_eq!(
            adapter.get_status(hp).unwrap(),
            ConnectionStatus::Error(ErrorKind::TimedOut),
            "connection should be Error(TimedOut) after exhausting retries"
        );
    }

    #[tokio::test]
    async fn ack_clears_unacked_queue() {
        tokio::time::pause();

        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, mut test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(Box::new(TestTransport(adapter_end)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));
        adapter.set_send_window(5);

        let hp = handshake(&mut adapter, &mut test_rx, &mut test_tx).await;

        adapter.queue_send(b"first", hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();
        let psh1 = read_pkt(&mut test_rx).await;
        assert_eq!(psh1.payload, b"first");

        // Queue second chunk; window is full, must be held.
        adapter.queue_send(b"secnd", hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();

        // Nothing should appear on the wire yet.
        let nothing = tokio::time::timeout(Duration::from_millis(10), read_pkt(&mut test_rx)).await;
        assert!(nothing.is_err(), "second chunk must not be sent while window is full");

        // ACK the first chunk (ack = psh1.seq + len).
        let peer_ack_num = psh1.sequence_number.wrapping_add(psh1.payload.len() as u32);
        adapter
            .process_tcp_packet_from_payload(&tcp_seg(
                hp,
                PEER_ISN + 1,
                peer_ack_num,
                TcpFlags { ack: true, ..Default::default() },
                &[],
            ))
            .await
            .unwrap();

        // ACK frees window; second chunk goes out on the next flush.
        adapter.write_buffer_flush().await.unwrap();
        let psh2 = read_pkt(&mut test_rx).await;
        assert_eq!(psh2.payload, b"secnd");
        assert_eq!(psh2.sequence_number, peer_ack_num, "second segment starts where first left off");
    }

    /// With a window larger than `mss`, multiple segments go out back-to-back
    /// before any ACK is received.
    #[tokio::test]
    async fn sliding_window_sends_multiple_segments() {
        tokio::time::pause();

        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, mut test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(Box::new(TestTransport(adapter_end)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));
        adapter.set_mss(10);
        adapter.set_send_window(40); // 4 segments worth.

        let hp = handshake(&mut adapter, &mut test_rx, &mut test_tx).await;

        adapter.queue_send(&[b'x'; 35], hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();

        let mut total = 0;
        for _ in 0..4 {
            let pkt = read_pkt(&mut test_rx).await;
            total += pkt.payload.len();
        }
        assert_eq!(total, 35, "all 35 bytes should be on the wire pre-ACK");
    }

    /// `send_window` caps how much can be in flight; data past the cap waits.
    #[tokio::test]
    async fn send_window_caps_in_flight_bytes() {
        tokio::time::pause();

        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, mut test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(Box::new(TestTransport(adapter_end)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));
        adapter.set_mss(10);
        adapter.set_send_window(20);

        let hp = handshake(&mut adapter, &mut test_rx, &mut test_tx).await;

        adapter.queue_send(&[b'x'; 50], hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();

        // First 20 bytes go out as two 10-byte segments.
        let p1 = read_pkt(&mut test_rx).await;
        let p2 = read_pkt(&mut test_rx).await;
        assert_eq!(p1.payload.len() + p2.payload.len(), 20);

        // The next 30 bytes are blocked behind the window.
        let blocked = tokio::time::timeout(Duration::from_millis(10), read_pkt(&mut test_rx)).await;
        assert!(blocked.is_err(), "must not exceed send_window before ACK");
    }

    /// Our outbound SYN advertises the Window Scale option (RFC 7323).
    #[tokio::test]
    async fn syn_advertises_window_scale() {
        tokio::time::pause();

        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, _test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(Box::new(TestTransport(adapter_end)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));

        // Drive connect() far enough that the SYN hits the wire.
        let connect_fut = adapter.connect(PEER_PORT);
        let (_unused, syn) = tokio::join!(connect_fut, async { read_pkt(&mut test_rx).await });

        assert!(syn.flags.syn, "first packet must be SYN");
        let shift = crate::packets::parse_window_scale(&syn.options).expect("SYN should include WSopt");
        assert_eq!(shift, OUR_WSCALE, "advertised wscale should match constant");
    }

    /// When the peer's SYN-ACK includes a window scale, subsequent window
    /// advertisements are interpreted as `field << peer_wscale`.
    #[tokio::test]
    async fn peer_window_scale_is_honored() {
        tokio::time::pause();

        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, mut test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(Box::new(TestTransport(adapter_end)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));
        adapter.set_mss(10);
        adapter.set_send_window(1 << 20); // effectively unlimited from our side.

        let peer_wscale = 4u8;
        let peer_raw_window = 2u16; // scaled: 2 << 4 = 32 bytes.

        // Drive connect() while we manually act as the peer.
        let (hp_result, peer_hp) = tokio::join!(adapter.connect(PEER_PORT), async {
            let syn = read_pkt(&mut test_rx).await;
            assert!(syn.flags.syn);
            let hp = syn.source_port;

            // SYN-ACK with WSopt and a tiny scaled window.
            let wscale_opt = crate::packets::window_scale_option(peer_wscale);
            let tcp = TcpPacket::create(
                IpAddr::V6(PEER_IP),
                IpAddr::V6(HOST_IP),
                PEER_PORT,
                hp,
                PEER_ISN,
                syn.sequence_number.wrapping_add(1),
                TcpFlags { syn: true, ack: true, ..Default::default() },
                peer_raw_window,
                &wscale_opt,
                &[],
            );
            let ip = crate::packets::Ipv6Packet::create(PEER_IP, HOST_IP, ProtocolNumber::Tcp, 255, &tcp);
            test_tx.write_all(&ip).await.unwrap();

            // Consume the adapter's ACK.
            let _ack = read_pkt(&mut test_rx).await;
            hp
        });
        let hp = hp_result.expect("connect failed");
        assert_eq!(hp, peer_hp);

        // Try to send 100 bytes. With peer_window=32 and mss=10, we expect
        // 3 full segments (30 bytes) plus one short segment (2 bytes) = 32
        // bytes on the wire; the remaining 68 bytes must be held.
        adapter.queue_send(&[b'a'; 100], hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();

        let mut sent = 0;
        while sent < 32 {
            let p = read_pkt(&mut test_rx).await;
            sent += p.payload.len();
            assert!(sent <= 32, "must never exceed peer_window={}", 32);
        }
        assert_eq!(sent, 32);

        let blocked = tokio::time::timeout(Duration::from_millis(10), read_pkt(&mut test_rx)).await;
        assert!(blocked.is_err(), "must not exceed peer's scaled window");
    }

    /// Local patch: a segment beyond RCV.NXT is held (and duplicate-ACKed so
    /// the peer learns about the gap) and delivered once the gap is filled.
    #[tokio::test]
    async fn out_of_order_segment_is_held_until_the_gap_fills() {
        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, mut test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(Box::new(TestTransport(adapter_end)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));

        let hp = handshake(&mut adapter, &mut test_rx, &mut test_tx).await;
        let flags = TcpFlags { psh: true, ack: true, ..Default::default() };

        // Expected next: PEER_ISN + 1. Deliver the third and second chunks first.
        for (seq, data) in [(PEER_ISN + 7, &b"ghi"[..]), (PEER_ISN + 4, &b"def"[..])] {
            adapter.process_tcp_packet_from_payload(&tcp_seg(hp, seq, 0, flags, data)).await.unwrap();
            assert!(adapter.uncache_all(hp).unwrap().is_empty(), "a segment after a gap is not readable yet");
            let dup_ack = read_pkt(&mut test_rx).await;
            assert_eq!(dup_ack.acknowledgment_number, PEER_ISN + 1, "a gap is answered with a duplicate ACK");
        }

        // A retransmitted copy of a held segment is not held twice.
        adapter.process_tcp_packet_from_payload(&tcp_seg(hp, PEER_ISN + 4, 0, flags, b"def")).await.unwrap();
        read_pkt(&mut test_rx).await;

        // Filling the gap releases everything contiguous behind it, in order.
        adapter.process_tcp_packet_from_payload(&tcp_seg(hp, PEER_ISN + 1, 0, flags, b"abc")).await.unwrap();
        assert_eq!(adapter.uncache_all(hp).unwrap(), b"abcdefghi");
        let ack = read_pkt(&mut test_rx).await;
        assert_eq!(ack.acknowledgment_number, PEER_ISN + 10, "the ACK covers the held segments");
    }

    /// Held segments partly overlapping delivered data contribute only their
    /// new suffix, and segments wholly covered are discarded.
    #[tokio::test]
    async fn overlapping_out_of_order_segments_are_trimmed() {
        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, mut test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(Box::new(TestTransport(adapter_end)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));

        let hp = handshake(&mut adapter, &mut test_rx, &mut test_tx).await;
        let flags = TcpFlags { psh: true, ack: true, ..Default::default() };

        adapter.process_tcp_packet_from_payload(&tcp_seg(hp, PEER_ISN + 3, 0, flags, b"cd")).await.unwrap();
        adapter.process_tcp_packet_from_payload(&tcp_seg(hp, PEER_ISN + 4, 0, flags, b"defg")).await.unwrap();
        // In-order segment overlapping both held ones.
        adapter.process_tcp_packet_from_payload(&tcp_seg(hp, PEER_ISN + 1, 0, flags, b"abcde")).await.unwrap();
        assert_eq!(adapter.uncache_all(hp).unwrap(), b"abcdefg");
        for _ in 0..3 {
            read_pkt(&mut test_rx).await;
        }
    }

    /// Local patch: the SYN carries an MSS option (the advertised value when
    /// set, otherwise the outbound MSS) ahead of the window scale option.
    #[tokio::test]
    async fn syn_advertises_mss() {
        tokio::time::pause();
        for (advertised, expected) in [(None, 1500 - 60), (Some(15940), 15940)] {
            let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
            let (mut test_rx, _test_tx) = tokio::io::split(test_end);
            let mut adapter =
                Adapter::new(Box::new(TestTransport(adapter_end)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));
            adapter.set_mss(1500 - 60);
            if let Some(mss) = advertised {
                adapter.set_advertised_mss(mss);
            }
            let (_unused, syn) = tokio::join!(adapter.connect(PEER_PORT), read_pkt(&mut test_rx));
            assert!(syn.flags.syn);
            assert_eq!(crate::packets::parse_mss(&syn.options), Some(expected));
            assert_eq!(crate::packets::parse_window_scale(&syn.options), Some(OUR_WSCALE));
            assert_eq!(syn.options.len() % 4, 0);
        }
    }

    /// A duplicate segment (seq < expected, already received) is re-ACKed but
    /// its payload is not buffered a second time.
    #[tokio::test]
    async fn duplicate_packet_reacked_not_buffered() {
        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, mut test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(Box::new(TestTransport(adapter_end)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));

        let hp = handshake(&mut adapter, &mut test_rx, &mut test_tx).await;

        // Inject the expected data packet.
        let data_seq = PEER_ISN + 1;
        adapter
            .process_tcp_packet_from_payload(&tcp_seg(
                hp,
                data_seq,
                0,
                TcpFlags { psh: true, ack: true, ..Default::default() },
                b"hi",
            ))
            .await
            .unwrap();

        // Consume the ACK for the first delivery.
        let ack1 = read_pkt(&mut test_rx).await;
        assert!(ack1.flags.ack);
        assert_eq!(ack1.acknowledgment_number, data_seq.wrapping_add(2), "ACK should cover both bytes");

        // Drain the read buffer so we can check it is not doubled.
        let first_read = adapter.uncache_all(hp).unwrap();
        assert_eq!(first_read, b"hi");

        // Re-inject the same segment (peer retransmit / duplicate).
        adapter
            .process_tcp_packet_from_payload(&tcp_seg(
                hp,
                data_seq,
                0,
                TcpFlags { psh: true, ack: true, ..Default::default() },
                b"hi",
            ))
            .await
            .unwrap();

        // Should get a re-ACK with the same acknowledgment number.
        let ack2 = read_pkt(&mut test_rx).await;
        assert!(ack2.flags.ack);
        assert_eq!(
            ack2.acknowledgment_number, ack1.acknowledgment_number,
            "re-ACK must use same ack number as original"
        );

        // Data must NOT have been buffered again.
        let second_read = adapter.uncache_all(hp).unwrap();
        assert!(second_read.is_empty(), "duplicate payload must not be re-buffered");
    }
    // WAN regression tests: ACK progress drives a connection timer, not each
    // segment's original send age. Paused time keeps the 63s failure budget fast.
    const RTO_TEST_HP: u16 = 4444;
    async fn rto_test_adapter(seq: u32, data: &[u8], mss: usize) -> (Adapter, DuplexStream) {
        let (client, mut wire) = tokio::io::duplex(65536);
        let mut adapter = Adapter::new(Box::new(TestTransport(client)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));
        adapter.set_mss(mss);
        let mut state = ConnectionState::new(RTO_TEST_HP, PEER_PORT);
        state.status = ConnectionStatus::Connected;
        state.seq = seq;
        state.ack = PEER_ISN;
        state.peer_window = 65535;
        adapter.states.insert(RTO_TEST_HP, state);
        adapter.queue_send(data, RTO_TEST_HP).unwrap();
        adapter.write_buffer_flush().await.unwrap();
        for _ in data.chunks(mss) {
            rto_test_read(&mut wire).await;
        }
        (adapter, wire)
    }
    async fn rto_test_ack(adapter: &mut Adapter, ack: u32) {
        adapter
            .process_tcp_packet_from_payload(&tcp_seg(
                RTO_TEST_HP,
                PEER_ISN,
                ack,
                TcpFlags { ack: true, ..Default::default() },
                &[],
            ))
            .await
            .unwrap();
    }
    async fn rto_test_read(wire: &mut DuplexStream) -> TcpPacket {
        tokio::time::timeout(Duration::from_millis(10), read_pkt(wire))
            .await
            .expect("expected retransmission did not reach the transport")
    }
    fn rto_test_wire_empty(wire: &mut DuplexStream) {
        use futures::FutureExt;
        assert!(
            wire.read(&mut [0u8; 1]).now_or_never().is_none(),
            "unexpected retransmission on an advancing-ACK connection"
        );
    }

    #[tokio::test]
    async fn wan_initial_rto_is_at_least_one_second() {
        tokio::time::pause();
        let (mut adapter, mut wire) = rto_test_adapter(100, b"ABCD", 4).await;
        tokio::time::advance(Duration::from_millis(999)).await;
        adapter.check_retransmissions().await.unwrap();
        rto_test_wire_empty(&mut wire);
        tokio::time::advance(Duration::from_millis(2)).await;
        adapter.check_retransmissions().await.unwrap();
        let packet = rto_test_read(&mut wire).await;
        assert_eq!(packet.sequence_number, 100);
        assert_eq!(packet.payload, b"ABCD");
    }

    #[tokio::test]
    async fn wan_new_ack_restarts_timer_for_the_remaining_segment() {
        tokio::time::pause();
        let (mut adapter, mut wire) = rto_test_adapter(100, b"ABCDEFGH", 4).await;
        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS * 4 / 5)).await;
        rto_test_ack(&mut adapter, 104).await;
        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS / 5 + 1)).await;
        adapter.check_retransmissions().await.unwrap();
        rto_test_wire_empty(&mut wire);
        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS * 4 / 5)).await;
        adapter.check_retransmissions().await.unwrap();
        let packet = rto_test_read(&mut wire).await;
        assert_eq!(packet.sequence_number, 104);
        assert_eq!(packet.payload, b"EFGH");
    }

    /// VPS trace: a batch of advancing 48-byte ACKs used to trigger a burst
    /// of retransmissions because every newly exposed head was already old.
    #[tokio::test]
    async fn wan_batched_ack_progress_does_not_retransmit_each_old_head() {
        tokio::time::pause();
        let data = vec![b'x'; 20 * 48];
        let (mut adapter, mut wire) = rto_test_adapter(100, &data, 48).await;
        tokio::time::advance(Duration::from_millis(1500)).await;
        for delivered in 1..20 {
            rto_test_ack(&mut adapter, 100 + delivered * 48).await;
            // Match AdapterHandle: each received ACK immediately drives flush.
            adapter.write_buffer_flush().await.unwrap();
            rto_test_wire_empty(&mut wire);
        }
        // The last unacknowledged segment still retries if progress stops.
        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS + 1)).await;
        adapter.write_buffer_flush().await.unwrap();
        let packet = rto_test_read(&mut wire).await;
        assert_eq!(packet.sequence_number, 100 + 19 * 48);
        assert_eq!(packet.payload, vec![b'x'; 48]);
        rto_test_ack(&mut adapter, 100 + data.len() as u32).await;
        tokio::time::advance(Duration::from_secs(120)).await;
        adapter.write_buffer_flush().await.unwrap();
        rto_test_wire_empty(&mut wire);
        assert!(!adapter.has_pending_work());
    }

    #[tokio::test]
    async fn wan_partial_ack_trims_confirmed_bytes_and_restarts_timer() {
        tokio::time::pause();
        let (mut adapter, mut wire) = rto_test_adapter(100, b"ABCDEFGH", 8).await;
        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS * 4 / 5)).await;
        rto_test_ack(&mut adapter, 103).await;
        assert_eq!(adapter.states[&RTO_TEST_HP].bytes_in_flight, 5);
        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS / 5 + 1)).await;
        adapter.check_retransmissions().await.unwrap();
        rto_test_wire_empty(&mut wire);
        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS * 4 / 5)).await;
        adapter.check_retransmissions().await.unwrap();
        let packet = rto_test_read(&mut wire).await;
        assert_eq!(packet.sequence_number, 103);
        assert_eq!(packet.payload, b"DEFGH");
    }

    #[tokio::test]
    async fn wan_duplicate_old_and_future_acks_cannot_extend_retry_lifetime() {
        tokio::time::pause();
        let (mut adapter, mut wire) = rto_test_adapter(100, b"ABCD", 4).await;
        for retry in 0..=MAX_RETRIES {
            let interval = INITIAL_RTO_MS << retry.min(6);
            tokio::time::advance(Duration::from_millis(interval * 4 / 5)).await;
            for ack in [100, 99, 105] {
                rto_test_ack(&mut adapter, ack).await;
            }
            assert_eq!(adapter.states[&RTO_TEST_HP].bytes_in_flight, 4, "invalid ACK cleared pending data");
            tokio::time::advance(Duration::from_millis(interval / 5 + 1)).await;
            adapter.check_retransmissions().await.unwrap();
            if retry < MAX_RETRIES {
                let packet = rto_test_read(&mut wire).await;
                assert_eq!(packet.sequence_number, 100);
                assert_eq!(packet.payload, b"ABCD");
            }
        }
        assert_eq!(adapter.get_status(RTO_TEST_HP).unwrap(), ConnectionStatus::Error(ErrorKind::TimedOut));
        assert!(adapter.states[&RTO_TEST_HP].unacked.is_empty());
        assert!(!adapter.has_pending_work());
    }

    #[tokio::test]
    async fn wan_forward_ack_preserves_backoff_but_renews_no_progress_budget() {
        tokio::time::pause();
        let (mut adapter, mut wire) = rto_test_adapter(100, b"ABCDEFGH", 4).await;
        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS + 1)).await;
        adapter.check_retransmissions().await.unwrap();
        assert_eq!(rto_test_read(&mut wire).await.sequence_number, 100);
        rto_test_ack(&mut adapter, 104).await;
        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS + 1)).await;
        adapter.check_retransmissions().await.unwrap();
        rto_test_wire_empty(&mut wire);
        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS)).await;
        adapter.check_retransmissions().await.unwrap();
        assert_eq!(rto_test_read(&mut wire).await.sequence_number, 104);
        // One retransmission occurred after the advancing ACK. Four more retries
        // must remain, even though the previous head had already been retried.
        for retry in 2..=MAX_RETRIES {
            tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS << retry.min(6))).await;
            adapter.check_retransmissions().await.unwrap();
            assert_eq!(rto_test_read(&mut wire).await.sequence_number, 104);
            assert_eq!(adapter.get_status(RTO_TEST_HP).unwrap(), ConnectionStatus::Connected);
        }
        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS << 6)).await;
        adapter.check_retransmissions().await.unwrap();
        assert_eq!(adapter.get_status(RTO_TEST_HP).unwrap(), ConnectionStatus::Error(ErrorKind::TimedOut));
    }

    #[tokio::test]
    async fn wan_partial_ack_validation_handles_sequence_wrap() {
        tokio::time::pause();
        let start = u32::MAX - 3;
        let (mut adapter, mut wire) = rto_test_adapter(start, b"ABCDEFGH", 8).await;
        // Send end wraps to 4; ACK 5 claims an unsent byte and must be ignored.
        rto_test_ack(&mut adapter, 5).await;
        assert_eq!(adapter.states[&RTO_TEST_HP].bytes_in_flight, 8);
        rto_test_ack(&mut adapter, 1).await;
        assert_eq!(adapter.states[&RTO_TEST_HP].bytes_in_flight, 3);
        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS + 1)).await;
        adapter.check_retransmissions().await.unwrap();
        let packet = rto_test_read(&mut wire).await;
        assert_eq!(packet.sequence_number, 1);
        assert_eq!(packet.payload, b"FGH");
        rto_test_ack(&mut adapter, 4).await;
        assert_eq!(adapter.states[&RTO_TEST_HP].bytes_in_flight, 0);
        tokio::time::advance(Duration::from_secs(120)).await;
        adapter.check_retransmissions().await.unwrap();
        rto_test_wire_empty(&mut wire);
        assert_eq!(adapter.get_status(RTO_TEST_HP).unwrap(), ConnectionStatus::Connected);
    }
    #[tokio::test]
    async fn backpressured_handle_keeps_same_connection_readable() {
        let (client, peer) = tokio::io::duplex(128);
        let adapter = Adapter::new(Box::new(TestTransport(client)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));
        let mut handle = adapter.to_async_handle();
        let (mut reader, mut writer) = tokio::io::split(peer);
        let (connected, (hp, next_ack)) = tokio::join!(handle.connect(PEER_PORT), async {
            let syn = read_pkt(&mut reader).await;
            let hp = syn.source_port;
            let next_ack = syn.sequence_number.wrapping_add(1);
            writer
                .write_all(&peer_ipv6_pkt(
                    hp,
                    PEER_ISN,
                    next_ack,
                    TcpFlags { syn: true, ack: true, ..Default::default() },
                    &[],
                ))
                .await
                .unwrap();
            let _ = read_pkt(&mut reader).await;
            (hp, next_ack)
        });
        let mut stream = connected.unwrap();
        stream.write_all(&vec![b'x'; 4096]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        // The transport's outbound direction is now full. Its inbound direction is independent.
        writer
            .write_all(&peer_ipv6_pkt(
                hp,
                PEER_ISN + 1,
                next_ack,
                TcpFlags { ack: true, ..Default::default() },
                b"live",
            ))
            .await
            .unwrap();
        let mut data = [0; 4];
        let result = tokio::time::timeout(Duration::from_millis(200), stream.read_exact(&mut data)).await;
        assert!(result.is_ok(), "outbound backpressure blocked inbound TCP delivery despite ready input");
        assert_eq!(&data, b"live");
    }
    #[tokio::test]
    async fn drained_handle_control_receives_input() {
        let (client, peer) = tokio::io::duplex(128);
        let adapter = Adapter::new(Box::new(TestTransport(client)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));
        let mut handle = adapter.to_async_handle();
        let (mut reader, mut writer) = tokio::io::split(peer);
        let (connected, (hp, next_ack)) = tokio::join!(handle.connect(PEER_PORT), async {
            let syn = read_pkt(&mut reader).await;
            let hp = syn.source_port;
            let next_ack = syn.sequence_number.wrapping_add(1);
            writer
                .write_all(&peer_ipv6_pkt(
                    hp,
                    PEER_ISN,
                    next_ack,
                    TcpFlags { syn: true, ack: true, ..Default::default() },
                    &[],
                ))
                .await
                .unwrap();
            let _ = read_pkt(&mut reader).await;
            (hp, next_ack)
        });
        let mut stream = connected.unwrap();
        let drain = tokio::spawn(async move {
            loop {
                let _ = read_pkt(&mut reader).await;
            }
        });
        stream.write_all(&vec![b'x'; 4096]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        // The transport's outbound direction is now full. Its inbound direction is independent.
        writer
            .write_all(&peer_ipv6_pkt(
                hp,
                PEER_ISN + 1,
                next_ack,
                TcpFlags { ack: true, ..Default::default() },
                b"live",
            ))
            .await
            .unwrap();
        let mut data = [0; 4];
        let result = tokio::time::timeout(Duration::from_millis(200), stream.read_exact(&mut data)).await;
        assert!(result.is_ok(), "outbound backpressure blocked inbound TCP delivery despite ready input");
        assert_eq!(&data, b"live");
        drain.abort();
    }
    async fn handle_handshake(
        handle: &mut crate::handle::AdapterHandle,
        reader: &mut (impl AsyncRead + Unpin),
        writer: &mut (impl AsyncWrite + Unpin),
        port: u16,
    ) -> (crate::handle::StreamHandle, u16, u32) {
        let (connected, (hp, next_ack)) = tokio::join!(handle.connect(port), async {
            let syn = read_pkt(reader).await;
            let next_ack = syn.sequence_number.wrapping_add(1);
            writer
                .write_all(&peer_ipv6_pkt(
                    syn.source_port,
                    PEER_ISN,
                    next_ack,
                    TcpFlags { syn: true, ack: true, ..Default::default() },
                    &[],
                ))
                .await
                .unwrap();
            let _ = read_pkt(reader).await;
            (syn.source_port, next_ack)
        });
        (connected.unwrap(), hp, next_ack)
    }

    #[tokio::test]
    async fn backpressured_handle_delivers_other_connection_and_processes_close() {
        let (client, peer) = tokio::io::duplex(128);
        let adapter = Adapter::new(Box::new(TestTransport(client)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));
        let mut handle = adapter.to_async_handle();
        let (mut reader, mut writer) = tokio::io::split(peer);
        let (mut first, _, _) = handle_handshake(&mut handle, &mut reader, &mut writer, 80).await;
        let (mut second, hp, ack) = handle_handshake(&mut handle, &mut reader, &mut writer, 81).await;
        first.write_all(&vec![b'x'; 4096]).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(20), first.flush()).await.is_err());
        writer
            .write_all(&peer_ipv6_pkt(hp, PEER_ISN + 1, ack, TcpFlags { ack: true, ..Default::default() }, b"live"))
            .await
            .unwrap();
        let mut data = [0; 4];
        tokio::time::timeout(Duration::from_millis(200), second.read_exact(&mut data))
            .await
            .expect("another established connection must remain readable")
            .unwrap();
        assert_eq!(&data, b"live");
        first.close();
        let closed = tokio::time::timeout(Duration::from_millis(200), first.read(&mut data))
            .await
            .expect("Close must be processed while transport writes are Pending");
        assert!(closed.is_err());
        assert!(
            tokio::time::timeout(Duration::from_millis(200), first.flush()).await.unwrap().is_err(),
            "closing a stream must fail its pending flush promptly"
        );
        handle.close().await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(200), second.read(&mut data)).await.unwrap().is_err(),
            "Die must still terminate the adapter while transport writes are Pending"
        );
    }

    #[tokio::test]
    async fn backpressured_handle_flush_resumes_partial_packet_without_replay() {
        let (client, peer) = tokio::io::duplex(128);
        let adapter = Adapter::new(Box::new(TestTransport(client)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));
        let mut handle = adapter.to_async_handle();
        let (mut reader, mut writer) = tokio::io::split(peer);
        let (mut stream, _, ack) = handle_handshake(&mut handle, &mut reader, &mut writer, 80).await;
        let payload: Vec<u8> = (0..4096).map(|n| (n % 251) as u8).collect();
        stream.write_all(&payload).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), stream.flush()).await.is_err(),
            "flush must not report success before queued transport output is accepted"
        );
        let (flushed, received) = tokio::time::timeout(Duration::from_secs(1), async {
            tokio::join!(stream.flush(), async {
                let mut received = Vec::new();
                while received.len() < payload.len() {
                    let packet = read_pkt(&mut reader).await;
                    assert_eq!(packet.sequence_number, ack.wrapping_add(received.len() as u32));
                    received.extend_from_slice(&packet.payload);
                }
                received
            })
        })
        .await
        .expect("output wakeup must resume the driver even with no incoming packets");
        flushed.unwrap();
        assert_eq!(received, payload);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), read_pkt(&mut reader)).await.is_err(),
            "partially-written application bytes were replayed"
        );
        handle.close().await.unwrap();
    }

    #[derive(Debug)]
    struct WriteFailure {
        stream: DuplexStream,
        fail: Arc<std::sync::atomic::AtomicBool>,
    }
    impl AsyncRead for WriteFailure {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.stream).poll_read(cx, buf)
        }
    }
    impl AsyncWrite for WriteFailure {
        fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                Poll::Ready(Err(std::io::Error::new(ErrorKind::BrokenPipe, "injected write failure")))
            } else {
                Pin::new(&mut self.stream).poll_write(cx, buf)
            }
        }
        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.stream).poll_flush(cx)
        }
        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.stream).poll_shutdown(cx)
        }
    }

    #[tokio::test]
    async fn fatal_transport_write_failure_reaches_flush_and_all_readers() {
        let (client, peer) = tokio::io::duplex(128);
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let adapter = Adapter::new(
            Box::new(WriteFailure { stream: client, fail: fail.clone() }),
            IpAddr::V6(HOST_IP),
            IpAddr::V6(PEER_IP),
        );
        let mut handle = adapter.to_async_handle();
        let (mut reader, mut writer) = tokio::io::split(peer);
        let (mut first, _, _) = handle_handshake(&mut handle, &mut reader, &mut writer, 80).await;
        let (mut second, _, _) = handle_handshake(&mut handle, &mut reader, &mut writer, 81).await;
        fail.store(true, std::sync::atomic::Ordering::SeqCst);
        first.write_all(b"fail").await.unwrap();
        let flushed = tokio::time::timeout(Duration::from_millis(200), first.flush()).await.unwrap();
        assert_eq!(flushed.unwrap_err().kind(), ErrorKind::BrokenPipe);
        for stream in [&mut first, &mut second] {
            let read = tokio::time::timeout(Duration::from_millis(200), stream.read(&mut [0; 1])).await.unwrap();
            assert_eq!(read.unwrap_err().kind(), ErrorKind::BrokenPipe);
        }
    }

    #[tokio::test]
    async fn deferred_control_packets_have_a_bounded_queue() {
        let (client, _peer) = tokio::io::duplex(128);
        let mut adapter = Adapter::new(Box::new(TestTransport(client)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));
        adapter.defer_transport_writes();
        for _ in 0..MAX_OUTBOX_PACKETS {
            adapter.send_packet(vec![0; 60]).await.unwrap();
        }
        assert_eq!(adapter.send_packet(vec![0; 60]).await.unwrap_err().kind(), ErrorKind::OutOfMemory);
        assert_eq!(adapter.outbox.len(), MAX_OUTBOX_PACKETS);
    }
    #[tokio::test]
    async fn backpressured_output_keeps_retransmission_deadline() {
        tokio::time::pause();
        let (client, _peer) = tokio::io::duplex(128);
        let mut adapter = Adapter::new(Box::new(TestTransport(client)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));
        adapter.defer_transport_writes();
        let mut state = ConnectionState::new(RTO_TEST_HP, PEER_PORT);
        state.status = ConnectionStatus::Connected;
        state.seq = 100;
        state.ack = PEER_ISN;
        state.peer_window = 65535;
        adapter.states.insert(RTO_TEST_HP, state);
        adapter.queue_send(&vec![b'x'; 4096], RTO_TEST_HP).unwrap();
        adapter.write_buffer_flush().await.unwrap();
        assert!(adapter.has_queued_output());
        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS + 1)).await;
        adapter.write_buffer_flush().await.unwrap();
        assert_eq!(
            adapter.states[&RTO_TEST_HP].retries_without_progress, 1,
            "transport backpressure must not disable TCP failure deadlines"
        );
        for retry in 1..=MAX_RETRIES {
            tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS << retry)).await;
            adapter.write_buffer_flush().await.unwrap();
        }
        assert_eq!(adapter.get_status(RTO_TEST_HP).unwrap(), ConnectionStatus::Error(ErrorKind::TimedOut));
        assert!(adapter.outbox.len() <= MAX_OUTBOX_PACKETS);
    }
    #[tokio::test(start_paused = true)]
    async fn long_backpressure_recovery_is_logged_without_an_intermediate_poll() {
        #[derive(Clone)]
        struct Events(std::sync::Arc<std::sync::Mutex<String>>);
        impl tracing::Subscriber for Events {
            fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
                true
            }
            fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
                tracing::span::Id::from_u64(1)
            }
            fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
            fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
            fn enter(&self, _: &tracing::span::Id) {}
            fn exit(&self, _: &tracing::span::Id) {}
            fn event(&self, event: &tracing::Event<'_>) {
                struct Fields(String);
                impl tracing::field::Visit for Fields {
                    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                        self.0.push_str(&format!("{}={value:?} ", field.name()));
                    }
                }
                let mut fields = Fields(String::new());
                event.record(&mut fields);
                self.0.lock().unwrap().push_str(&fields.0);
            }
        }
        let (wire, _peer) = tokio::io::duplex(128);
        let mut adapter = Adapter::new(Box::new(TestTransport(wire)), IpAddr::V6(HOST_IP), IpAddr::V6(PEER_IP));
        adapter.note_write_blocked();
        tokio::time::advance(Duration::from_secs(5)).await;
        let events = Events(Default::default());
        tracing::subscriber::with_default(events.clone(), || adapter.note_write_recovered());
        let text = events.0.lock().unwrap();
        assert!(text.contains("tunnel_write_recovered"), "missing recovery event: {text}");
        assert!(text.contains("blocked_ms=5000"), "missing elapsed time: {text}");
    }
}
