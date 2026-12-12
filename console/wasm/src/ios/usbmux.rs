//! usbmux spoken directly over the iPhone's USB bulk pipe (the device side of what usbmuxd does on a Mac).
//!
//! This is a synchronous state machine shared behind `Arc<Mutex<_>>`: the USB pump (`usb.rs`) feeds it the
//! bytes from bulk-IN transfers ([`Mux::feed`]) and drains the next bulk-OUT packet ([`Mux::poll_frame`]);
//! connections ([`MuxStream`]) implement tokio's `AsyncRead`/`AsyncWrite` and so idevice's `ReadWrite`.
//! It is target independent, so the window/ACK logic is unit tested natively.
//!
//! Everything a TCP-ish peer needs is answered here, locally: ACKs, window updates and resets never leave
//! the browser (v1 relayed each of them over the WAN). Protocol behaviour follows libimobiledevice's
//! usbmuxd `src/device.c` (behaviour reference only):
//! - version handshake with an 8-byte header, then (version ≥ 2) a setup packet and 16-byte headers
//!   carrying the `0xfeedface` magic and tx/rx sequence numbers;
//! - per-connection 20-byte TCP headers; windows are in units of 256 bytes in both directions;
//! - a local close is a RST (usbmuxd never sends FIN).

use std::collections::{HashMap, VecDeque};
use std::future::poll_fn;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

pub const PROTO_VERSION: u32 = 0;
pub const PROTO_CONTROL: u32 = 1;
pub const PROTO_SETUP: u32 = 2;
pub const PROTO_TCP: u32 = 6;
const MAGIC: u32 = 0xfeed_face;

pub const TH_FIN: u8 = 0x01;
pub const TH_SYN: u8 = 0x02;
pub const TH_RST: u8 = 0x04;
pub const TH_PSH: u8 = 0x08;
pub const TH_ACK: u8 = 0x10;

/// Largest usbmux packet accepted from the phone (usbmuxd's USB_MRU).
pub const MAX_INCOMING_PACKET: usize = 65536;
/// Largest usbmux packet sent to the phone (usbmuxd's USB_MTU).
pub const MAX_OUTGOING_PACKET: usize = 3 * 16384;
const TCP_HEADER: usize = 20;
/// Payload of one outgoing TCP segment: packet limit minus the v2 mux header and the TCP header.
pub const MAX_SEGMENT: usize = MAX_OUTGOING_PACKET - 16 - TCP_HEADER;
/// Bytes the phone may send on one connection before the page reads them. ACKs are local, so this only
/// has to cover USB latency; usbmuxd's (and v1's) 128 KiB, which the phone is known to take. Advertised in
/// 256-byte units.
pub const RECEIVE_WINDOW: usize = 128 * 1024;
/// Bytes a writer may queue per connection before `poll_write` waits for the phone's window.
pub const WRITE_BUFFER: usize = 512 * 1024;
/// Connections per USB session.
pub const MAX_STREAMS: usize = 128;
const FIRST_SPORT: u16 = 49152;

fn seq_le(a: u32, b: u32) -> bool {
    b.wrapping_sub(a) < 0x8000_0000
}

/// A parsed usbmux TCP header plus payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub sport: u16,
    pub dport: u16,
    pub seq: u32,
    pub ack: u32,
    pub flags: u8,
    /// Window in bytes (the wire field × 256).
    pub window: usize,
    pub payload: Vec<u8>,
}

impl Segment {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < TCP_HEADER {
            return Err("short usbmux TCP header".into());
        }
        let offset = usize::from(bytes[12] >> 4) * 4;
        if offset < TCP_HEADER || offset > bytes.len() {
            return Err("invalid usbmux TCP header length".into());
        }
        let u16_at = |i: usize| u16::from_be_bytes([bytes[i], bytes[i + 1]]);
        let u32_at = |i: usize| u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap());
        Ok(Self {
            sport: u16_at(0),
            dport: u16_at(2),
            seq: u32_at(4),
            ack: u32_at(8),
            flags: bytes[13],
            window: usize::from(u16_at(14)) * 256,
            payload: bytes[offset..].to_vec(),
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(TCP_HEADER + self.payload.len());
        out.extend_from_slice(&self.sport.to_be_bytes());
        out.extend_from_slice(&self.dport.to_be_bytes());
        out.extend_from_slice(&self.seq.to_be_bytes());
        out.extend_from_slice(&self.ack.to_be_bytes());
        out.push(0x50);
        out.push(self.flags);
        out.extend_from_slice(&((self.window / 256).min(usize::from(u16::MAX)) as u16).to_be_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&self.payload);
        out
    }
}

/// One usbmux packet: protocol, (v2) sequence numbers and payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub protocol: u32,
    pub tx_seq: u16,
    pub rx_seq: u16,
    pub payload: Vec<u8>,
}

/// Encode a usbmux packet with the header for `version` (< 2: 8 bytes, otherwise 16).
pub fn encode_packet(version: u32, protocol: u32, tx_seq: u16, rx_seq: u16, payload: &[u8]) -> Vec<u8> {
    let header = if version >= 2 { 16 } else { 8 };
    let mut out = Vec::with_capacity(header + payload.len());
    out.extend_from_slice(&protocol.to_be_bytes());
    out.extend_from_slice(&((header + payload.len()) as u32).to_be_bytes());
    if version >= 2 {
        out.extend_from_slice(&MAGIC.to_be_bytes());
        out.extend_from_slice(&tx_seq.to_be_bytes());
        out.extend_from_slice(&rx_seq.to_be_bytes());
    }
    out.extend_from_slice(payload);
    out
}

/// Split a byte stream from bulk-IN transfers into usbmux packets. USB transfer boundaries are not packet
/// boundaries: a transfer may hold part of a packet or several.
#[derive(Debug, Default)]
pub struct Reassembler {
    bytes: Vec<u8>,
}

impl Reassembler {
    pub fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
    }

    pub fn next(&mut self, version: u32) -> Result<Option<Packet>, String> {
        let header = if version >= 2 { 16 } else { 8 };
        if self.bytes.len() < 8 {
            return Ok(None);
        }
        let length = u32::from_be_bytes(self.bytes[4..8].try_into().unwrap()) as usize;
        if length < header || length > MAX_INCOMING_PACKET {
            return Err(format!("invalid usbmux packet length {length}"));
        }
        if self.bytes.len() < length {
            return Ok(None);
        }
        let protocol = u32::from_be_bytes(self.bytes[0..4].try_into().unwrap());
        let (tx_seq, rx_seq) = if version >= 2 {
            (u16::from_be_bytes([self.bytes[12], self.bytes[13]]), u16::from_be_bytes([self.bytes[14], self.bytes[15]]))
        } else {
            (0, 0)
        };
        let payload = self.bytes[header..length].to_vec();
        self.bytes.drain(..length);
        Ok(Some(Packet { protocol, tx_seq, rx_seq, payload }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Registered; the SYN goes out once the version handshake is done.
    SynPending,
    SynSent,
    Open,
    /// Reset by the phone, failed, or closed with the mux.
    Closed,
}

#[derive(Debug)]
struct Stream {
    dport: u16,
    phase: Phase,
    /// Next sequence number we send.
    seq: u32,
    /// Next sequence number we expect from the phone.
    ack: u32,
    /// Highest acknowledgement from the phone and its window from there, in bytes.
    peer_ack: u32,
    peer_window: usize,
    rx: VecDeque<u8>,
    /// The phone sent FIN: reads return EOF once `rx` is drained.
    eof: bool,
    error: Option<(io::ErrorKind, String)>,
    tx: VecDeque<u8>,
    ack_pending: bool,
    /// Receive window put in the last packet sent.
    advertised: usize,
    /// The local side is gone (dropped/shut down): queued data is sent, then a RST.
    local_closed: bool,
    /// Send a RST for a connection that failed locally.
    reset_pending: bool,
    read_waker: Option<Waker>,
    write_waker: Option<Waker>,
    open_waker: Option<Waker>,
}

impl Stream {
    fn new(dport: u16) -> Self {
        Self {
            dport,
            phase: Phase::SynPending,
            seq: 0,
            ack: 0,
            peer_ack: 0,
            peer_window: 0,
            rx: VecDeque::new(),
            eof: false,
            error: None,
            tx: VecDeque::new(),
            ack_pending: false,
            advertised: 0,
            local_closed: false,
            reset_pending: false,
            read_waker: None,
            write_waker: None,
            open_waker: None,
        }
    }

    fn receive_window(&self) -> usize {
        RECEIVE_WINDOW.saturating_sub(self.rx.len())
    }

    fn send_space(&self) -> usize {
        let in_flight = self.seq.wrapping_sub(self.peer_ack) as usize;
        self.peer_window.saturating_sub(in_flight)
    }

    fn wake_all(&mut self) {
        for w in [self.read_waker.take(), self.write_waker.take(), self.open_waker.take()].into_iter().flatten() {
            w.wake();
        }
    }

    fn fail(&mut self, kind: io::ErrorKind, message: impl Into<String>) {
        if self.error.is_none() {
            self.error = Some((kind, message.into()));
        }
        self.phase = Phase::Closed;
        self.wake_all();
    }

    fn io_error(&self) -> Option<io::Error> {
        self.error.as_ref().map(|(k, m)| io::Error::new(*k, m.clone()))
    }
}

#[derive(Debug, Default)]
struct Inner {
    /// Negotiated usbmux version, once the phone answered the version request.
    version: Option<u32>,
    tx_seq: u16,
    rx_seq: u16,
    reassembler: Reassembler,
    /// Packets that bypass the per-stream scheduler (version, setup, resets for unknown connections).
    control: VecDeque<(u32, Vec<u8>)>,
    streams: HashMap<u16, Stream>,
    next_sport: u16,
    /// Last stream served by the scheduler (round robin).
    last_served: u16,
    out_waker: Option<Waker>,
    ready_wakers: Vec<Waker>,
    closed: Option<String>,
    /// The last text the phone sent on the control channel (its usbmux errors), for error messages
    phone_said: Option<String>,
}

impl Inner {
    fn said(&self) -> String {
        self.phone_said.as_ref().map(|t| format!(" (phone: {t})")).unwrap_or_default()
    }

    fn wake_out(&mut self) {
        wake(&mut self.out_waker);
    }

    fn frame(&mut self, protocol: u32, payload: &[u8]) -> Vec<u8> {
        let version = self.version.unwrap_or(0);
        let tx = self.tx_seq;
        if version >= 2 {
            self.tx_seq = self.tx_seq.wrapping_add(1);
        }
        encode_packet(version, protocol, tx, self.rx_seq, payload)
    }

    fn segment(&mut self, sport: u16, flags: u8, payload: Vec<u8>) -> Vec<u8> {
        let st = self.streams.get_mut(&sport).expect("stream");
        st.advertised = st.receive_window();
        st.ack_pending = false;
        let seg = Segment { sport, dport: st.dport, seq: st.seq, ack: st.ack, flags, window: st.advertised, payload };
        let bytes = seg.encode();
        self.frame(PROTO_TCP, &bytes)
    }

    fn close(&mut self, reason: &str) {
        if self.closed.is_some() {
            return;
        }
        let said = self.said();
        self.closed = Some(reason.to_owned());
        for st in self.streams.values_mut() {
            st.fail(io::ErrorKind::BrokenPipe, format!("usbmux closed: {reason}{said}"));
        }
        for w in self.ready_wakers.drain(..) {
            w.wake();
        }
        self.wake_out();
    }

    /// The next packet for the bulk-OUT endpoint, if any is due.
    fn next_frame(&mut self) -> Option<Vec<u8>> {
        if let Some((protocol, payload)) = self.control.pop_front() {
            return Some(self.frame(protocol, &payload));
        }
        self.version?;
        let mut ports: Vec<u16> = self.streams.keys().copied().collect();
        ports.sort_unstable();
        // Round robin: start after the stream served last.
        let start = ports.iter().position(|p| *p > self.last_served).unwrap_or(0);
        ports.rotate_left(start);
        for sport in ports {
            if let Some(frame) = self.stream_frame(sport) {
                self.last_served = sport;
                return Some(frame);
            }
        }
        None
    }

    fn stream_frame(&mut self, sport: u16) -> Option<Vec<u8>> {
        let st = self.streams.get_mut(&sport)?;
        match st.phase {
            Phase::SynPending if st.local_closed => {
                self.streams.remove(&sport);
                None
            }
            Phase::SynPending => {
                st.phase = Phase::SynSent;
                Some(self.segment(sport, TH_SYN, Vec::new()))
            }
            Phase::SynSent if st.local_closed => {
                let frame = self.segment(sport, TH_RST | TH_ACK, Vec::new());
                self.streams.remove(&sport);
                Some(frame)
            }
            Phase::SynSent => None,
            Phase::Open => {
                let space = st.send_space();
                if !st.tx.is_empty() && space > 0 {
                    let n = st.tx.len().min(space).min(MAX_SEGMENT);
                    let payload: Vec<u8> = st.tx.drain(..n).collect();
                    // ACK only, as usbmuxd and v1 send data: the phone resets a connection whose segments carry PSH
                    let frame = self.segment(sport, TH_ACK, payload);
                    let st = self.streams.get_mut(&sport).unwrap();
                    st.seq = st.seq.wrapping_add(n as u32);
                    if let Some(w) = st.write_waker.take() {
                        w.wake();
                    }
                    return Some(frame);
                }
                if st.local_closed && st.tx.is_empty() {
                    let frame = self.segment(sport, TH_RST | TH_ACK, Vec::new());
                    self.streams.remove(&sport);
                    return Some(frame);
                }
                if st.ack_pending {
                    return Some(self.segment(sport, TH_ACK, Vec::new()));
                }
                None
            }
            Phase::Closed => {
                let reset = std::mem::take(&mut st.reset_pending);
                let frame = reset.then(|| self.segment(sport, TH_RST | TH_ACK, Vec::new()));
                if self.streams.get(&sport).is_some_and(|st| st.local_closed) {
                    self.streams.remove(&sport);
                }
                frame
            }
        }
    }

    fn feed(&mut self, chunk: &[u8]) -> Result<(), String> {
        self.reassembler.push(chunk);
        loop {
            let version = self.version.unwrap_or(0);
            let Some(packet) = self.reassembler.next(version)? else { return Ok(()) };
            if self.version.is_none() {
                // Before the handshake only the version reply (8-byte header) means anything.
                if packet.protocol == PROTO_VERSION {
                    let major = packet
                        .payload
                        .get(0..4)
                        .map(|b| u32::from_be_bytes(b.try_into().unwrap()))
                        .ok_or("short usbmux version reply")?;
                    if major == 0 || major > 2 {
                        return Err(format!("unsupported usbmux version {major}"));
                    }
                    self.version = Some(major);
                    if major >= 2 {
                        self.control.push_back((PROTO_SETUP, vec![0x07]));
                    }
                    for w in self.ready_wakers.drain(..) {
                        w.wake();
                    }
                    self.wake_out();
                }
                continue;
            }
            if version >= 2 {
                self.rx_seq = packet.rx_seq;
            }
            // PROTO_CONTROL carries the phone's log/error text (type 3 error, 5 / 7 info): kept for error messages
            if packet.protocol == PROTO_CONTROL && packet.payload.len() > 1 {
                let text = String::from_utf8_lossy(&packet.payload[1..]).trim_end_matches('\0').trim().to_owned();
                if !text.is_empty() {
                    web_log(&format!("usbmux control {}: {text}", packet.payload[0]));
                    self.phone_said =
                        Some(format!("{}: {}", packet.payload[0], text.chars().take(200).collect::<String>()));
                }
            }
            if packet.protocol == PROTO_TCP {
                self.tcp_input(Segment::parse(&packet.payload)?);
            }
        }
    }

    fn tcp_input(&mut self, seg: Segment) {
        let known = self.streams.get(&seg.dport).is_some_and(|st| st.dport == seg.sport && st.phase != Phase::Closed);
        if !known {
            // A late SYN-ACK or data for a connection we already dropped: reset it so the phone does not keep it.
            if seg.flags & TH_RST == 0 {
                let has_ack = seg.flags & TH_ACK != 0;
                let syn_fin = u32::from(seg.flags & (TH_SYN | TH_FIN) != 0);
                let reset = Segment {
                    sport: seg.dport,
                    dport: seg.sport,
                    seq: if has_ack { seg.ack } else { 0 },
                    ack: seg.seq.wrapping_add(seg.payload.len() as u32).wrapping_add(syn_fin),
                    flags: if has_ack { TH_RST } else { TH_RST | TH_ACK },
                    window: 0,
                    payload: Vec::new(),
                };
                self.control.push_back((PROTO_TCP, reset.encode()));
                self.wake_out();
            }
            return;
        }
        let said = self.said();
        let st = self.streams.get_mut(&seg.dport).unwrap();
        if seg.flags & TH_RST != 0 {
            if st.phase == Phase::SynSent {
                st.fail(io::ErrorKind::ConnectionRefused, format!("the phone refused port {}{said}", st.dport));
            } else {
                st.fail(io::ErrorKind::ConnectionReset, format!("the phone reset port {}{said}", st.dport));
            }
            if st.local_closed {
                self.streams.remove(&seg.dport);
            }
            return;
        }
        match st.phase {
            Phase::SynSent => {
                if seg.flags & (TH_SYN | TH_ACK) == TH_SYN | TH_ACK {
                    st.seq = st.seq.wrapping_add(1);
                    st.ack = seg.seq.wrapping_add(1);
                    st.peer_ack = seg.ack;
                    st.peer_window = seg.window;
                    st.phase = Phase::Open;
                    st.ack_pending = true;
                    if let Some(w) = st.open_waker.take() {
                        w.wake();
                    }
                    self.wake_out();
                }
            }
            Phase::Open => {
                if seg.flags & TH_ACK != 0 && seq_le(st.peer_ack, seg.ack) && seq_le(seg.ack, st.seq) {
                    st.peer_ack = seg.ack;
                    st.peer_window = seg.window;
                    if st.send_space() > 0 && !st.tx.is_empty() {
                        wake(&mut self.out_waker);
                    }
                }
                if seg.payload.is_empty() && seg.flags & TH_FIN == 0 {
                    // Pure ACK / window update; answer a keep-alive probe (seq = RCV.NXT - 1).
                    if seg.seq == st.ack.wrapping_sub(1) {
                        st.ack_pending = true;
                        self.wake_out();
                    }
                    return;
                }
                if !seq_le(seg.seq, st.ack) {
                    // A gap: usbmux over USB is reliable and in order, so this only re-states what we have.
                    st.ack_pending = true;
                    self.wake_out();
                    return;
                }
                let skip = (st.ack.wrapping_sub(seg.seq) as usize).min(seg.payload.len());
                let data = &seg.payload[skip..];
                if st.rx.len() + data.len() > RECEIVE_WINDOW {
                    st.fail(io::ErrorKind::InvalidData, "the phone overran the usbmux receive window");
                    st.reset_pending = true;
                    self.wake_out();
                    return;
                }
                if !data.is_empty() {
                    st.rx.extend(data);
                    st.ack = st.ack.wrapping_add(data.len() as u32);
                    if let Some(w) = st.read_waker.take() {
                        w.wake();
                    }
                }
                let fin_seq = seg.seq.wrapping_add(seg.payload.len() as u32);
                if seg.flags & TH_FIN != 0 && fin_seq == st.ack && !st.eof {
                    st.ack = st.ack.wrapping_add(1);
                    st.eof = true;
                    st.wake_all();
                }
                st.ack_pending = true;
                self.wake_out();
            }
            Phase::SynPending | Phase::Closed => {}
        }
    }
}

/// Where this session's source ports start: random in the browser (a new page must not reuse the ports of one
/// the phone still has connections for), fixed natively for the tests
fn first_sport() -> u16 {
    #[cfg(target_arch = "wasm32")]
    {
        FIRST_SPORT + (js_sys::Math::random() * 12_000.0) as u16
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        FIRST_SPORT
    }
}

/// The browser console (and stderr natively): usbmux events worth seeing when a connection fails
fn web_log(text: &str) {
    #[cfg(target_arch = "wasm32")]
    web_sys_log(text);
    #[cfg(not(target_arch = "wasm32"))]
    eprintln!("{text}");
}

#[cfg(target_arch = "wasm32")]
fn web_sys_log(text: &str) {
    let console = js_sys::Reflect::get(&js_sys::global(), &"console".into()).unwrap_or_default();
    if let Ok(log) = js_sys::Reflect::get(&console, &"warn".into())
        && let Some(f) = wasm_bindgen::JsCast::dyn_ref::<js_sys::Function>(&log)
    {
        let _ = f.call1(&console, &text.into());
    }
}

fn wake(waker: &mut Option<Waker>) {
    if let Some(w) = waker.take() {
        w.wake();
    }
}

/// A usbmux session over one claimed USB interface. Cheap to clone; all clones share the session.
#[derive(Clone, Debug)]
pub struct Mux {
    inner: Arc<Mutex<Inner>>,
}

impl Default for Mux {
    fn default() -> Self {
        Self::new()
    }
}

impl Mux {
    /// A new session; the version request is the first packet [`Mux::poll_frame`] returns.
    pub fn new() -> Self {
        let mut inner = Inner { next_sport: first_sport(), ..Default::default() };
        // major 2, minor 0, padding
        let mut request = Vec::with_capacity(12);
        request.extend_from_slice(&2u32.to_be_bytes());
        request.extend_from_slice(&0u32.to_be_bytes());
        request.extend_from_slice(&0u32.to_be_bytes());
        inner.control.push_back((PROTO_VERSION, request));
        inner.rx_seq = 0xffff;
        Self { inner: Arc::new(Mutex::new(inner)) }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Bytes from a bulk-IN transfer. A protocol error closes the session and is returned.
    pub fn feed(&self, chunk: &[u8]) -> Result<(), String> {
        let mut inner = self.lock();
        if let Some(reason) = &inner.closed {
            return Err(reason.clone());
        }
        let result = inner.feed(chunk);
        if let Err(e) = &result {
            inner.close(e);
        }
        result
    }

    /// The next packet to write to the bulk-OUT endpoint; `Ready(None)` once the session is closed.
    pub fn poll_frame(&self, cx: &mut Context<'_>) -> Poll<Option<Vec<u8>>> {
        let mut inner = self.lock();
        if inner.closed.is_some() {
            return Poll::Ready(None);
        }
        match inner.next_frame() {
            Some(frame) => Poll::Ready(Some(frame)),
            None => {
                inner.out_waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }

    pub async fn next_frame(&self) -> Option<Vec<u8>> {
        poll_fn(|cx| self.poll_frame(cx)).await
    }

    /// Close the session (USB gone or failed): every connection fails with `reason`.
    pub fn close(&self, reason: &str) {
        self.lock().close(reason);
    }

    pub fn closed(&self) -> Option<String> {
        self.lock().closed.clone()
    }

    pub fn version(&self) -> Option<u32> {
        self.lock().version
    }

    /// Wait for the version handshake.
    pub async fn ready(&self) -> io::Result<u32> {
        poll_fn(|cx| {
            let mut inner = self.lock();
            if let Some(reason) = &inner.closed {
                return Poll::Ready(Err(io::Error::new(io::ErrorKind::BrokenPipe, reason.clone())));
            }
            if let Some(v) = inner.version {
                return Poll::Ready(Ok(v));
            }
            inner.ready_wakers.push(cx.waker().clone());
            Poll::Pending
        })
        .await
    }

    /// Open a connection to `port` on the phone. Dropping the future before it resolves resets the attempt.
    /// Opens a connection to `port`. A refused SYN is tried again on a new source port (twice): the phone keeps
    /// connections of a host that went away without resetting them (a closed tab), and refuses the same port pair
    pub async fn connect(&self, port: u16) -> io::Result<MuxStream> {
        let mut attempt = 0;
        loop {
            let stream = self.open(port)?;
            match poll_fn(|cx| stream.poll_open(cx)).await {
                Ok(()) => return Ok(stream),
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused && attempt < 2 => {
                    web_log(&format!("usbmux: {e}; trying again from another source port"));
                    attempt += 1;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Register a connection and queue its SYN; [`MuxStream::poll_open`] reports the outcome.
    pub fn open(&self, port: u16) -> io::Result<MuxStream> {
        let mut inner = self.lock();
        if let Some(reason) = &inner.closed {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, reason.clone()));
        }
        if inner.streams.len() >= MAX_STREAMS {
            return Err(io::Error::other("too many usbmux connections"));
        }
        let mut sport = inner.next_sport;
        while inner.streams.contains_key(&sport) {
            sport = if sport == u16::MAX { FIRST_SPORT } else { sport + 1 };
        }
        inner.next_sport = if sport == u16::MAX { FIRST_SPORT } else { sport + 1 };
        inner.streams.insert(sport, Stream::new(port));
        inner.wake_out();
        Ok(MuxStream { mux: self.clone(), sport, port })
    }
}

/// One connection to a port on the phone. Implements idevice's `ReadWrite`.
pub struct MuxStream {
    mux: Mux,
    sport: u16,
    port: u16,
}

impl std::fmt::Debug for MuxStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MuxStream").field("sport", &self.sport).field("port", &self.port).finish()
    }
}

impl MuxStream {
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Run `f` on this connection's state (`None` once it is gone) and the session's output waker.
    fn with<R>(&self, f: impl FnOnce(Option<&mut Stream>, &mut Option<Waker>, &Option<String>) -> R) -> R {
        let mut guard = self.mux.lock();
        let Inner { streams, out_waker, closed, .. } = &mut *guard;
        f(streams.get_mut(&self.sport), out_waker, closed)
    }

    pub fn poll_open(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.with(|st, _, closed| {
            let Some(st) = st else {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    closed.clone().unwrap_or_else(|| "usbmux connection is gone".into()),
                )));
            };
            if let Some(e) = st.io_error() {
                return Poll::Ready(Err(e));
            }
            if st.phase == Phase::Open {
                return Poll::Ready(Ok(()));
            }
            st.open_waker = Some(cx.waker().clone());
            Poll::Pending
        })
    }
}

fn gone() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "usbmux connection is closed")
}

impl AsyncRead for MuxStream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        self.with(|st, out, _| {
            let Some(st) = st else { return Poll::Ready(Err(gone())) };
            if !st.rx.is_empty() {
                let n = st.rx.len().min(buf.remaining());
                let (a, b) = st.rx.as_slices();
                let first = a.len().min(n);
                buf.put_slice(&a[..first]);
                buf.put_slice(&b[..n - first]);
                st.rx.drain(..n);
                // Window update when the phone was stalled or a quarter of the window opened up.
                let window = st.receive_window();
                if st.phase == Phase::Open
                    && (st.advertised < MAX_SEGMENT || window >= st.advertised + RECEIVE_WINDOW / 4)
                {
                    st.ack_pending = true;
                    wake(out);
                }
                return Poll::Ready(Ok(()));
            }
            if st.eof {
                return Poll::Ready(Ok(()));
            }
            if let Some(e) = st.io_error() {
                return Poll::Ready(Err(e));
            }
            st.read_waker = Some(cx.waker().clone());
            Poll::Pending
        })
    }
}

impl AsyncWrite for MuxStream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        self.with(|st, out, _| {
            let Some(st) = st else { return Poll::Ready(Err(gone())) };
            if let Some(e) = st.io_error() {
                return Poll::Ready(Err(e));
            }
            if st.local_closed || st.phase != Phase::Open {
                return Poll::Ready(Err(gone()));
            }
            if buf.is_empty() {
                return Poll::Ready(Ok(0));
            }
            let space = WRITE_BUFFER.saturating_sub(st.tx.len());
            if space == 0 {
                st.write_waker = Some(cx.waker().clone());
                return Poll::Pending;
            }
            let n = space.min(buf.len());
            st.tx.extend(&buf[..n]);
            wake(out);
            Poll::Ready(Ok(n))
        })
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.with(|st, _, _| {
            let Some(st) = st else { return Poll::Ready(Err(gone())) };
            if let Some(e) = st.io_error() {
                return Poll::Ready(Err(e));
            }
            if st.tx.is_empty() {
                return Poll::Ready(Ok(()));
            }
            st.write_waker = Some(cx.waker().clone());
            Poll::Pending
        })
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.as_mut().poll_flush(cx) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(_)) => return Poll::Ready(Ok(())),
            Poll::Pending => return Poll::Pending,
        }
        self.with(|st, out, _| {
            if let Some(st) = st {
                st.local_closed = true;
                wake(out);
            }
        });
        Poll::Ready(Ok(()))
    }
}

impl Drop for MuxStream {
    fn drop(&mut self) {
        let mut inner = self.mux.lock();
        if let Some(st) = inner.streams.get_mut(&self.sport) {
            st.local_closed = true;
            st.wake_all();
            // a reset still to send keeps the stream until the pump sends it
            if st.phase == Phase::Closed && !st.reset_pending {
                inner.streams.remove(&self.sport);
            }
        }
        inner.wake_out();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::task::Waker;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const PEER_ISN: u32 = 1000;

    fn poll_now(mux: &Mux) -> Option<Vec<u8>> {
        let mut cx = Context::from_waker(Waker::noop());
        match mux.poll_frame(&mut cx) {
            Poll::Ready(f) => f,
            Poll::Pending => None,
        }
    }

    fn drain(mux: &Mux) -> Vec<Packet> {
        let mut out = Vec::new();
        while let Some(frame) = poll_now(mux) {
            let mut r = Reassembler::default();
            r.push(&frame);
            out.push(r.next(mux.version().unwrap_or(0)).unwrap().unwrap());
        }
        out
    }

    fn segments(mux: &Mux) -> Vec<Segment> {
        drain(mux).into_iter().map(|p| Segment::parse(&p.payload).unwrap()).collect()
    }

    fn device(seg: Segment) -> Vec<u8> {
        encode_packet(2, PROTO_TCP, 7, 0, &seg.encode())
    }

    fn reply(to: &Segment, seq: u32, ack: u32, flags: u8, window: usize, payload: &[u8]) -> Vec<u8> {
        device(Segment { sport: to.dport, dport: to.sport, seq, ack, flags, window, payload: payload.to_vec() })
    }

    /// A mux past the version handshake (v2), with the setup packet drained.
    fn ready_mux() -> Mux {
        let mux = Mux::new();
        let first = poll_now(&mux).unwrap();
        assert_eq!(&first[..8], &[0, 0, 0, 0, 0, 0, 0, 20], "version request uses the 8-byte header");
        assert_eq!(&first[8..12], &2u32.to_be_bytes());
        let mut answer = encode_packet(1, PROTO_VERSION, 0, 0, &[0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0]);
        // Split across two USB transfers.
        let tail = answer.split_off(5);
        mux.feed(&answer).unwrap();
        assert_eq!(mux.version(), None);
        mux.feed(&tail).unwrap();
        assert_eq!(mux.version(), Some(2));
        let setup = drain(&mux);
        assert_eq!(setup.len(), 1);
        assert_eq!((setup[0].protocol, setup[0].payload.as_slice()), (PROTO_SETUP, &[7u8][..]));
        mux
    }

    /// Open a connection: returns the stream and the SYN it sent.
    fn open(mux: &Mux, port: u16, window: usize) -> (MuxStream, Segment) {
        let stream = mux.open(port).unwrap();
        let syn = segments(mux).pop().unwrap();
        assert_eq!((syn.dport, syn.flags, syn.seq, syn.ack), (port, TH_SYN, 0, 0));
        mux.feed(&reply(&syn, PEER_ISN, 1, TH_SYN | TH_ACK, window, &[])).unwrap();
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(stream.poll_open(&mut cx), Poll::Ready(Ok(()))));
        let ack = segments(mux);
        assert_eq!(ack.len(), 1);
        assert_eq!((ack[0].flags, ack[0].seq, ack[0].ack), (TH_ACK, 1, PEER_ISN + 1));
        assert_eq!(ack[0].window, RECEIVE_WINDOW);
        (stream, syn)
    }

    #[test]
    fn v2_headers_carry_magic_and_sequence_numbers() {
        let mux = ready_mux();
        let _stream = mux.open(62078).unwrap();
        let frame = poll_now(&mux).unwrap();
        assert_eq!(&frame[8..12], &MAGIC.to_be_bytes());
        // setup was tx 0; the SYN is tx 1. rx echoes the last v2 packet from the phone: none yet (0xffff).
        assert_eq!(&frame[12..16], &[0, 1, 0xff, 0xff]);
        let syn = Segment::parse(&frame[16..]).unwrap();
        mux.feed(&encode_packet(2, PROTO_TCP, 0, 1, &Segment { flags: TH_RST, ..syn }.encode())).unwrap();
        let _again = mux.open(62078).unwrap();
        let frame = poll_now(&mux).unwrap();
        assert_eq!(&frame[12..16], &[0, 2, 0, 1]);
    }

    #[test]
    fn version_one_skips_setup() {
        let mux = Mux::new();
        poll_now(&mux).unwrap();
        mux.feed(&encode_packet(1, PROTO_VERSION, 0, 0, &[0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0])).unwrap();
        assert!(drain(&mux).is_empty());
        let _s = mux.open(1).unwrap();
        let frame = poll_now(&mux).unwrap();
        assert_eq!(u32::from_be_bytes(frame[4..8].try_into().unwrap()) as usize, 8 + 20);
    }

    #[test]
    fn syn_waits_for_the_version_handshake() {
        let mux = Mux::new();
        let _s = mux.open(62078).unwrap();
        assert!(poll_now(&mux).is_some(), "version request");
        assert!(poll_now(&mux).is_none(), "no SYN before the phone answered");
    }

    #[test]
    fn refused_port_fails_connect() {
        let mux = ready_mux();
        let stream = mux.open(1234).unwrap();
        let syn = segments(&mux).pop().unwrap();
        mux.feed(&reply(&syn, 0, 1, TH_RST | TH_ACK, 0, &[])).unwrap();
        let mut cx = Context::from_waker(Waker::noop());
        match stream.poll_open(&mut cx) {
            Poll::Ready(Err(e)) => assert_eq!(e.kind(), io::ErrorKind::ConnectionRefused),
            other => panic!("{other:?}"),
        }
        drop(stream);
        assert!(segments(&mux).is_empty(), "a refused connection is not reset again");
        assert!(mux.lock().streams.is_empty());
    }

    #[tokio::test]
    async fn data_is_delivered_in_order_and_acked_locally() {
        let mux = ready_mux();
        let (mut stream, syn) = open(&mux, 62078, 65536);
        mux.feed(&reply(&syn, PEER_ISN + 1, 1, TH_ACK | TH_PSH, 65536, b"hello ")).unwrap();
        // A retransmission overlapping what we have contributes only its new suffix.
        mux.feed(&reply(&syn, PEER_ISN + 4, 1, TH_ACK | TH_PSH, 65536, b"lo world")).unwrap();
        let acks = segments(&mux);
        assert_eq!(acks.len(), 1, "ACKs are coalesced until the next USB write");
        assert_eq!(acks[0].ack, PEER_ISN + 1 + 11);
        assert_eq!(acks[0].window, (RECEIVE_WINDOW - 11) / 256 * 256, "windows are in 256-byte units");
        let mut buf = [0u8; 11];
        stream.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"hello world");
    }

    #[tokio::test]
    async fn receive_window_shrinks_and_reopens() {
        let mux = ready_mux();
        let (mut stream, syn) = open(&mux, 62078, 65536);
        let chunk = vec![7u8; MAX_SEGMENT];
        let mut seq = PEER_ISN + 1;
        let mut sent = 0;
        while sent + chunk.len() <= RECEIVE_WINDOW {
            mux.feed(&reply(&syn, seq, 1, TH_ACK, 65536, &chunk)).unwrap();
            seq = seq.wrapping_add(chunk.len() as u32);
            sent += chunk.len();
        }
        let ack = segments(&mux).pop().unwrap();
        assert_eq!(ack.window, (RECEIVE_WINDOW - sent) / 256 * 256);
        // Reading most of it advertises the reopened window without new data arriving.
        let mut buf = vec![0u8; sent];
        stream.read_exact(&mut buf).await.unwrap();
        let update = segments(&mux);
        assert_eq!(update.len(), 1, "window update after the reader caught up");
        assert_eq!(update[0].window, RECEIVE_WINDOW);
        assert_eq!(update[0].ack, seq);
    }

    #[test]
    fn overrunning_the_window_resets_the_connection() {
        let mux = ready_mux();
        let (stream, syn) = open(&mux, 62078, 65536);
        let mut seq = PEER_ISN + 1;
        let chunk = vec![0u8; 60000];
        for _ in 0..=(RECEIVE_WINDOW / chunk.len()) {
            mux.feed(&reply(&syn, seq, 1, TH_ACK, 65536, &chunk)).unwrap();
            seq = seq.wrapping_add(chunk.len() as u32);
        }
        let out = segments(&mux);
        assert!(out.iter().any(|s| s.flags & TH_RST != 0));
        drop(stream);
    }

    #[tokio::test]
    async fn writes_respect_the_phone_window() {
        let mux = ready_mux();
        let (mut stream, syn) = open(&mux, 62078, 1024);
        stream.write_all(&[1u8; 3000]).await.unwrap();
        let out = segments(&mux);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].seq, out[0].payload.len()), (1, 1024));
        assert!(segments(&mux).is_empty(), "window exhausted");
        // The phone acknowledges and opens a large window: the rest goes out.
        mux.feed(&reply(&syn, PEER_ISN + 1, 1025, TH_ACK, 1 << 20, &[])).unwrap();
        let out = segments(&mux);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].seq, out[0].payload.len()), (1025, 1976));
        // flush completes once everything is handed to USB.
        stream.flush().await.unwrap();
        // A stale ACK does not move the window backwards.
        mux.feed(&reply(&syn, PEER_ISN + 1, 1, TH_ACK, 0, &[])).unwrap();
        assert_eq!(mux.lock().streams.values().next().unwrap().peer_ack, 1025);
    }

    #[tokio::test]
    async fn large_writes_are_split_into_segments() {
        let mux = ready_mux();
        let (mut stream, _syn) = open(&mux, 62078, 4 << 20);
        let data: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
        stream.write_all(&data).await.unwrap();
        let out = segments(&mux);
        assert!(out.iter().all(|s| s.payload.len() <= MAX_SEGMENT));
        let joined: Vec<u8> = out.iter().flat_map(|s| s.payload.clone()).collect();
        assert_eq!(joined, data);
        assert_eq!(out.last().unwrap().seq + out.last().unwrap().payload.len() as u32, 1 + 200_000);
    }

    #[tokio::test]
    async fn fin_is_eof_and_drop_resets() {
        let mux = ready_mux();
        let (mut stream, syn) = open(&mux, 62078, 65536);
        mux.feed(&reply(&syn, PEER_ISN + 1, 1, TH_ACK | TH_FIN, 65536, b"bye")).unwrap();
        let ack = segments(&mux).pop().unwrap();
        assert_eq!(ack.ack, PEER_ISN + 1 + 3 + 1, "FIN consumes a sequence number");
        let mut all = Vec::new();
        stream.read_to_end(&mut all).await.unwrap();
        assert_eq!(all, b"bye");
        drop(stream);
        let rst = segments(&mux);
        assert_eq!(rst.len(), 1);
        assert_eq!(rst[0].flags, TH_RST | TH_ACK);
        assert!(mux.lock().streams.is_empty());
    }

    #[test]
    fn unknown_connections_are_reset() {
        let mux = ready_mux();
        let stray =
            Segment { sport: 62078, dport: 50000, seq: 77, ack: 5, flags: TH_SYN | TH_ACK, window: 0, payload: vec![] };
        mux.feed(&device(stray)).unwrap();
        let out = segments(&mux);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].sport, out[0].dport, out[0].seq, out[0].flags), (50000, 62078, 5, TH_RST));
        // ... but a RST is never answered.
        mux.feed(&device(Segment { flags: TH_RST, ..out[0].clone() })).unwrap();
        assert!(segments(&mux).is_empty());
    }

    #[test]
    fn coalesced_packets_and_bad_lengths() {
        let mux = ready_mux();
        let (_a, syn_a) = open(&mux, 1, 65536);
        let (_b, syn_b) = open(&mux, 2, 65536);
        let mut both = reply(&syn_a, PEER_ISN + 1, 1, TH_ACK, 65536, b"a");
        both.extend(reply(&syn_b, PEER_ISN + 1, 1, TH_ACK, 65536, b"b"));
        mux.feed(&both).unwrap();
        assert_eq!(segments(&mux).len(), 2, "one ACK per connection");
        assert!(mux.feed(&encode_packet(2, PROTO_TCP, 0, 0, &[0; 4])).is_err());
        assert!(mux.closed().is_some());
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(mux.poll_frame(&mut cx), Poll::Ready(None)));
    }

    #[tokio::test]
    async fn closing_the_session_fails_readers() {
        let mux = ready_mux();
        let (mut stream, _syn) = open(&mux, 62078, 65536);
        let reader = tokio::spawn(async move {
            let mut b = [0u8; 1];
            stream.read(&mut b).await
        });
        tokio::task::yield_now().await;
        mux.close("USB device disconnected");
        let err = reader.await.unwrap().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }

    #[tokio::test]
    async fn connect_resolves_through_the_pump() {
        let mux = ready_mux();
        let pump = mux.clone();
        let device = tokio::spawn(async move {
            let frame = pump.next_frame().await.unwrap();
            let mut r = Reassembler::default();
            r.push(&frame);
            let syn = Segment::parse(&r.next(2).unwrap().unwrap().payload).unwrap();
            pump.feed(&reply(&syn, PEER_ISN, 1, TH_SYN | TH_ACK, 65536, &[])).unwrap();
        });
        let stream = mux.connect(62078).await.unwrap();
        device.await.unwrap();
        assert_eq!(stream.port(), 62078);
        fn assert_read_write<T: AsyncRead + AsyncWrite + Unpin + Send + Sync + std::fmt::Debug>(_: &T) {}
        assert_read_write(&stream);
    }
}
