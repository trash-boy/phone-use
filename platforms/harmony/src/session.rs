//! One HDC session over USB or TCP: handshake + RSA authentication, then shell channels.
//!
//! Transport-agnostic and single-threaded (`Rc`, no `Send`): the caller owns the connection, writes the transfers
//! this session hands to [`Transport::write`], and feeds incoming bytes to [`HdcDevice::feed`] from its own read
//! loop. Timeouts and cancellation go through [`Host::sleep`] and [`Abort`], so no async runtime is assumed.

use crate::proto::{
    AUTH_FAIL, AUTH_NONE, AUTH_OK, AUTH_PUBLICKEY, AUTH_SIGNATURE, AuthVerifyType, CMD_HEARTBEAT_MSG,
    CMD_KERNEL_CHANNEL_CLOSE, CMD_KERNEL_ECHO, CMD_KERNEL_ECHO_RAW, CMD_KERNEL_HANDSHAKE, CMD_UNITY_EXECUTE,
    HANDSHAKE_FAILED, HANDSHAKE_MESSAGE, HDC_HOST_VERSION, HdcKeypair, HdcMessage, SessionHandShake, TAG_AUTH_TYPE,
    TAG_DAEMON_AUTHSTATUS, TAG_DEVNAME, TAG_EMGMSG, USB_OPTION_RESET, UsbStreamDecoder, encode_usb_head,
    encode_usb_message, parse_tlv,
};
use anyhow::{Context, Result, anyhow, bail};
use futures_channel::{mpsc, oneshot};
use futures_util::{FutureExt, lock::Mutex as AsyncMutex, pin_mut, select_biased};
use rsa::rand_core::{OsRng, RngCore};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    future::Future,
    pin::Pin,
    rc::Rc,
    task::{Context as TaskContext, Poll, Waker},
};

const MAX_SHELL_OUTPUT: usize = 12 * 1024 * 1024;
const MAX_OPEN_CHANNELS: usize = 32;
/// Shown while the phone asks "Allow USB debugging?" (contains the key the page turns into its progress text).
pub const UNAUTHORIZED_STATUS: &str = "请在鸿蒙手机上点击「允许 USB 调试」（建议勾选始终允许），允许后会自动连接…";

/// hdcd's answer while it shows "Allow USB debugging?" for our key. It then blocks until the user taps, and on
/// "Allow" continues on this very session with an `AUTH_SIGNATURE` challenge (with "allow once" our key isn't even
/// stored, so no other session would work); any other `DAEMON_UNAUTH` (refused, E000003…) is final.
const ASKING_USER: &str = "[E000002]";

/// Writes one USB bulk transfer or complete TCP frame. The session serializes writes.
pub trait Transport {
    const TCP: bool = false;
    fn write(&self, transfer: Vec<u8>) -> impl Future<Output = Result<()>>;
}

/// A source rectangle in native screen pixels.
pub use phone_use_protocol::screen::Rect;

/// What the executor needs from its environment besides USB.
pub trait Host {
    fn sleep(&self, ms: u64) -> impl Future<Output = ()>;
    /// Monotonic milliseconds.
    fn now_ms(&self) -> f64;
    /// Crop `source` out of the device's JPEG and scale it to `width`x`height`, encoded as JPEG small enough for the
    /// gateway relay (the browser uses createImageBitmap + OffscreenCanvas).
    fn render_jpeg(
        &self,
        jpeg: Vec<u8>,
        source: Rect,
        width: u32,
        height: u32,
    ) -> impl Future<Output = Result<Vec<u8>>>;
    /// Progress for the page ("tap Allow on the phone…"). Optional.
    fn status(&self, _message: &str) {}
    /// A diagnostic line for the connection log (no secrets). Optional.
    fn trace(&self, _message: &str) {}
}

/// Cancellation shared between the page (an `AbortSignal`) and a running command.
#[derive(Clone, Default)]
pub struct Abort(Rc<AbortInner>);
#[derive(Default)]
struct AbortInner {
    aborted: Cell<bool>,
    wakers: RefCell<Vec<Waker>>,
}
impl Abort {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn abort(&self) {
        self.0.aborted.set(true);
        for w in self.0.wakers.borrow_mut().drain(..) {
            w.wake();
        }
    }
    pub fn is_aborted(&self) -> bool {
        self.0.aborted.get()
    }
    pub fn check(&self) -> Result<()> {
        if self.is_aborted() {
            Err(anyhow!("HarmonyOS 操作已取消，已发出的操作不会重试"))
        } else {
            Ok(())
        }
    }
    /// Resolves once [`Abort::abort`] is called.
    pub fn wait(&self) -> AbortWait {
        AbortWait(self.clone())
    }
}
pub struct AbortWait(Abort);
impl Future for AbortWait {
    type Output = ();
    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        if self.0.is_aborted() {
            return Poll::Ready(());
        }
        let mut wakers = self.0.0.wakers.borrow_mut();
        if !wakers.iter().any(|w| w.will_wake(cx.waker())) {
            wakers.push(cx.waker().clone());
        }
        Poll::Pending
    }
}

pub(crate) enum Raced<T> {
    Done(T),
    TimedOut,
    Aborted,
}

/// `fut`, unless `abort` fires or `ms` pass first.
pub(crate) async fn race<T>(host: &impl Host, ms: u64, abort: &Abort, fut: impl Future<Output = T>) -> Raced<T> {
    let fut = fut.fuse();
    let sleep = host.sleep(ms).fuse();
    let aborted = abort.wait().fuse();
    pin_mut!(fut, sleep, aborted);
    select_biased! {
        _ = aborted => Raced::Aborted,
        v = fut => Raced::Done(v),
        _ = sleep => Raced::TimedOut,
    }
}

struct PendingChannel {
    buf: Vec<u8>,
    done: Option<oneshot::Sender<Result<Vec<u8>, String>>>,
    /// A streaming command (see [`HdcDevice::open_shell_stream`]): output goes here as it comes, unbuffered;
    /// dropping the sender (channel closed, session failed) ends the stream
    stream: Option<mpsc::UnboundedSender<Vec<u8>>>,
}

#[derive(Default)]
pub(crate) struct State {
    decoder: UsbStreamDecoder,
    verify_type: Option<AuthVerifyType>,
    pub(crate) dev_name: String,
    pub(crate) daemon_version: String,
    pub(crate) status_message: String,
    pub(crate) failed: Option<String>,
    ready: bool,
    closed: bool,
    unauthorized: bool,
    /// the user (or the phone's policy) refused our key: final
    refused: bool,
    /// `snapshot_display` takes `-w`/`-h` (scales on the phone); `None` until a live frame tried it
    pub(crate) live_scaled: Option<bool>,
    ready_tx: Option<oneshot::Sender<Result<(), String>>>,
    channels: HashMap<u32, PendingChannel>,
    next_channel: u32,
    pub(crate) abilities: HashMap<String, (String, Option<String>)>,
    pub(crate) view: Option<phone_use_protocol::screen::View>,
    /// The screen turned since the view's screenshot (seen in a layout dump): coordinates from it are refused
    pub(crate) turned: bool,
    pub(crate) geometry_generation: u64,
    pub(crate) input_unknown: bool,
    pub(crate) core_cancel: Option<phone_use_execution::context::CancelHandle>,
}

pub(crate) struct Inner<T, H> {
    pub(crate) transport: T,
    pub(crate) host: H,
    device_id: String,
    serial_id: std::cell::OnceCell<String>,
    pub(crate) connect_key: String,
    session_id: u32,
    max_packet_size: usize,
    keypair: HdcKeypair,
    send_lock: AsyncMutex<()>,
    pub(crate) execution_lock: AsyncMutex<()>,
    pub(crate) state: RefCell<State>,
}

/// A HarmonyOS NEXT device reached over HDC. Cheap to clone (shared handle).
pub struct HdcDevice<T, H>(pub(crate) Rc<Inner<T, H>>);
impl<T, H> Clone for HdcDevice<T, H> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Transport, H: Host> HdcDevice<T, H> {
    /// `device_id` is the gateway identity (`harmony:<serial>`); the serial is the HDC connect key.
    pub fn new(device_id: String, max_packet_size: usize, keypair: HdcKeypair, transport: T, host: H) -> Self {
        let connect_key = device_id.strip_prefix("harmony:").unwrap_or(&device_id).to_owned();
        let session_id = OsRng.next_u32() | 1;
        Self(Rc::new(Inner {
            transport,
            host,
            device_id,
            serial_id: Default::default(),
            connect_key,
            session_id,
            max_packet_size: max_packet_size.clamp(64, 16384),
            keypair,
            send_lock: AsyncMutex::new(()),
            execution_lock: AsyncMutex::new(()),
            state: RefCell::new(State {
                decoder: UsbStreamDecoder::for_session(session_id),
                status_message: "正在与鸿蒙设备进行 HDC 握手…".into(),
                next_channel: 1,
                ..Default::default()
            }),
        }))
    }

    pub fn device_id(&self) -> &str {
        self.0.serial_id.get().unwrap_or(&self.0.device_id)
    }

    // TCP connect keys may just echo the address. Never merge devices by product name.
    pub(crate) fn note_serial(&self, serial: &str) {
        let serial = serial.trim();
        if T::TCP && !serial.is_empty() && serial.len() <= 128
            && serial.parse::<std::net::IpAddr>().is_err()
            && !["any", "unknown", "localhost", "null", "fail", "error"].iter().any(|s| serial.eq_ignore_ascii_case(s))
            && !serial.bytes().all(|b| b == b'0')
            && serial.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            let _ = self.0.serial_id.set(format!("harmony:{serial}"));
        }
    }
    pub fn session_id(&self) -> u32 {
        self.0.session_id
    }
    pub fn host(&self) -> &H {
        &self.0.host
    }
    pub fn is_ready(&self) -> bool {
        let st = self.0.state.borrow();
        st.ready && !st.closed
    }
    pub fn is_closed(&self) -> bool {
        self.0.state.borrow().closed
    }
    pub fn device_name(&self) -> String {
        self.0.state.borrow().dev_name.clone()
    }
    pub fn status_message(&self) -> String {
        let st = self.0.state.borrow();
        st.failed.clone().unwrap_or_else(|| st.status_message.clone())
    }

    fn set_status(&self, message: &str) {
        self.0.state.borrow_mut().status_message = message.to_owned();
        self.0.host.status(message);
    }

    async fn send_raw(&self, bytes: Vec<u8>) -> Result<()> {
        let _guard = self.0.send_lock.lock().await;
        self.0.transport.write(bytes).await
    }

    async fn send_hdc(&self, channel_id: u32, command: u32, payload: &[u8]) -> Result<()> {
        if self.is_closed() {
            bail!("HarmonyOS session closed");
        }
        let transfers = if T::TCP {
            vec![crate::proto::encode_tcp_message(channel_id, command, payload)]
        } else {
            encode_usb_message(self.0.session_id, channel_id, command, payload, self.0.max_packet_size)
        };
        let _guard = self.0.send_lock.lock().await;
        if command == CMD_UNITY_EXECUTE {
            let text = String::from_utf8_lossy(payload);
            if phone_use_execution::control::shell_changes_device(&text) {
                phone_use_execution::control::shell_input_boundary(&text).map_err(|_| {
                    phone_use_execution::context::ExecutionError::BeforeSend(Box::new(
                        phone_use_execution::context::ExecutionError::ContextChanged,
                    ))
                })?;
            }
        }
        for chunk in transfers {
            self.0.transport.write(chunk).await?;
        }
        Ok(())
    }

    /// USB soft reset + HDC handshake, then wait (up to `timeout_ms`) until the daemon accepts our key. A daemon
    /// that doesn't know our key yet answers `[E000002] DAEMON_UNAUTH`, shows "Allow USB debugging?" and finishes
    /// the authentication on this session once the user allows it, so we keep waiting here
    /// ([`Self::was_unauthorized`] tells the caller the phone asked, should the USB link break meanwhile). The
    /// caller's read loop must already be feeding [`Self::feed`].
    pub async fn connect(&self, timeout_ms: u64, abort: &Abort) -> Result<()> {
        self.set_status("正在与鸿蒙设备进行 HDC 握手…");
        match race(&self.0.host, timeout_ms, abort, self.handshake_once()).await {
            Raced::Done(Ok(())) => Ok(()),
            Raced::Done(Err(e)) => Err(e),
            Raced::TimedOut => {
                self.fail("等待鸿蒙设备 HDC 握手与 USB 调试授权超时，请在手机弹窗点击允许后重试");
                Err(anyhow!(self.status_message()))
            }
            Raced::Aborted => {
                self.fail("连接已取消");
                Err(anyhow!("连接已取消"))
            }
        }
    }

    /// The phone answered that it doesn't trust our key yet (it is asking the user).
    pub fn was_unauthorized(&self) -> bool {
        self.0.state.borrow().unauthorized
    }

    /// The phone refused our key (the user tapped "deny"): retrying won't help.
    pub fn was_refused(&self) -> bool {
        self.0.state.borrow().refused
    }

    /// One handshake: reset the pipe's daemon session, say hello, wait for the daemon's verdict.
    async fn handshake_once(&self) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.0.state.borrow_mut().ready_tx = Some(tx);
        let hs = SessionHandShake {
            banner: HANDSHAKE_MESSAGE.into(),
            auth_type: AUTH_NONE,
            session_id: self.0.session_id,
            connect_key: self.0.connect_key.clone(),
            buf: String::new(),
            version: HDC_HOST_VERSION.into(),
        };
        if !T::TCP {
            // Clear any stale daemon session on this USB pipe first.
            self.0.host.trace("HDC sending USB reset + handshake");
            self.send_raw(encode_usb_head(self.0.session_id, USB_OPTION_RESET, 0).to_vec())
                .await
                .map_err(|e| e.context("HDC USB reset write"))?;
        }
        self.send_hdc(0, CMD_KERNEL_HANDSHAKE, &hs.encode()).await.map_err(|e| e.context("HDC handshake write"))?;
        match rx.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(anyhow!(e)),
            Err(_) => Err(anyhow!("HarmonyOS session closed during handshake")),
        }
    }

    /// Feed a USB transfer or TCP chunk (any fragmentation). Errors are fatal for the session: the caller should stop
    /// reading and call [`Self::fail`].
    pub async fn feed(&self, chunk: &[u8]) -> Result<()> {
        let messages = {
            let mut st = self.0.state.borrow_mut();
            if T::TCP {
                st.decoder.payloads.push(chunk)?;
            } else {
                st.decoder.push(chunk)?;
            }
            let mut out = Vec::new();
            while let Some(m) = st.decoder.pop() {
                out.push(m);
            }
            out
        };
        for msg in messages {
            self.dispatch(msg).await?;
        }
        Ok(())
    }

    async fn dispatch(&self, msg: HdcMessage) -> Result<()> {
        match msg.command {
            CMD_KERNEL_HANDSHAKE => self.handle_handshake(&msg.payload).await?,
            CMD_HEARTBEAT_MSG => {
                let _ = self.send_hdc(msg.channel_id, CMD_HEARTBEAT_MSG, &msg.payload).await;
            }
            CMD_KERNEL_ECHO | CMD_KERNEL_ECHO_RAW => {
                // ECHO starts with the message's level byte; ECHO_RAW is the output as is
                let data = match msg.command {
                    CMD_KERNEL_ECHO => msg.payload.get(1..).unwrap_or_default(),
                    _ => &msg.payload[..],
                };
                let overflowed = {
                    let mut st = self.0.state.borrow_mut();
                    match st.channels.get_mut(&msg.channel_id) {
                        Some(PendingChannel { stream: Some(tx), .. }) => {
                            let _ = tx.unbounded_send(data.to_vec());
                            false
                        }
                        Some(ch) if ch.buf.len().saturating_add(data.len()) > MAX_SHELL_OUTPUT => {
                            if let Some(tx) = ch.done.take() {
                                let _ = tx.send(Err("HarmonyOS command output exceeded limit".into()));
                            }
                            st.channels.remove(&msg.channel_id);
                            true
                        }
                        Some(ch) => {
                            ch.buf.extend_from_slice(data);
                            false
                        }
                        None => false,
                    }
                };
                // the command still runs on the phone: close its channel so it stops streaming
                if overflowed {
                    let _ = self.send_hdc(msg.channel_id, CMD_KERNEL_CHANNEL_CLOSE, &[0]).await;
                }
            }
            CMD_KERNEL_CHANNEL_CLOSE => {
                let done = self.0.state.borrow_mut().channels.remove(&msg.channel_id);
                if let Some(mut ch) = done
                    && let Some(tx) = ch.done.take()
                {
                    let _ = tx.send(Ok(ch.buf));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn handshake_failed(&self, msg: String) -> Result<()> {
        self.fail(&msg);
        Err(anyhow!(msg))
    }

    async fn handle_handshake(&self, payload: &[u8]) -> Result<()> {
        let hs = SessionHandShake::decode(payload).context("decode HDC SessionHandShake")?;
        // what the phone answered: auth type, its version, and its message (TLV / challenge / error text)
        let shown: String = hs.buf.chars().map(|c| if c.is_control() { ' ' } else { c }).take(240).collect();
        self.0.host.trace(&format!(
            "HDC handshake reply banner={:?} auth_type={} version={:?} buf={shown:?}",
            hs.banner, hs.auth_type, hs.version
        ));
        if hs.banner == HANDSHAKE_FAILED {
            return self.handshake_failed(format!("HarmonyOS HDC handshake rejected: {}", hs.buf));
        }
        if hs.banner != HANDSHAKE_MESSAGE {
            return self.handshake_failed(format!("Unexpected HDC banner '{}'", hs.banner));
        }
        let reply = |auth_type: u8, buf: String| SessionHandShake {
            banner: HANDSHAKE_MESSAGE.into(),
            auth_type,
            session_id: self.0.session_id,
            connect_key: self.0.connect_key.clone(),
            buf,
            version: HDC_HOST_VERSION.into(),
        };
        match hs.auth_type {
            AUTH_PUBLICKEY => {
                let verify_type = match parse_tlv(&hs.buf) {
                    Some(map) if map.get(TAG_AUTH_TYPE).map(String::as_str) == Some("1") => {
                        AuthVerifyType::Rsa3072Sha512
                    }
                    _ => AuthVerifyType::RsaEncrypt,
                };
                self.0.state.borrow_mut().verify_type = Some(verify_type);
                self.set_status("请在鸿蒙手机上点击「允许 USB 调试」完成授权…");
                let pem = self.0.keypair.public_key_pem()?;
                self.send_hdc(0, CMD_KERNEL_HANDSHAKE, &reply(AUTH_PUBLICKEY, format!("phone-use\x0C{pem}")).encode())
                    .await?;
            }
            AUTH_SIGNATURE => {
                let verify_type = self.0.state.borrow().verify_type.unwrap_or(AuthVerifyType::Rsa3072Sha512);
                let sig = self.0.keypair.sign_base64(hs.buf.as_bytes(), verify_type)?;
                self.send_hdc(0, CMD_KERNEL_HANDSHAKE, &reply(AUTH_SIGNATURE, sig).encode()).await?;
            }
            AUTH_OK => {
                let tags = parse_tlv(&hs.buf);
                let (dev_name, emg_msg, auth_status) = match &tags {
                    Some(map) => (
                        map.get(TAG_DEVNAME).cloned().unwrap_or_default(),
                        map.get(TAG_EMGMSG).cloned().unwrap_or_default(),
                        map.get(TAG_DAEMON_AUTHSTATUS).cloned().unwrap_or_default(),
                    ),
                    None => (hs.buf.clone(), String::new(), "SUCCESS".into()),
                };
                if auth_status == "DAEMON_UNAUTH" {
                    if emg_msg.contains(ASKING_USER) {
                        // the phone shows its dialog: the challenge follows on this session once the user allows
                        self.0.state.borrow_mut().unauthorized = true;
                        self.set_status(UNAUTHORIZED_STATUS);
                        return Ok(());
                    }
                    // refused (or not allowed at all): final, no point asking again
                    {
                        let mut st = self.0.state.borrow_mut();
                        st.unauthorized = false;
                        st.refused = true;
                    }
                    let msg = emg_msg.split_whitespace().collect::<Vec<_>>().join(" ");
                    return self.handshake_failed(if msg.is_empty() {
                        "鸿蒙手机拒绝了 USB 调试授权".to_owned()
                    } else {
                        format!("鸿蒙手机拒绝了 USB 调试授权：{msg}")
                    });
                }
                if let Some(tags) = tags {
                    for tag in ["serialno", "serial", "sn", "deviceid"] {
                        if let Some(value) = tags.get(tag) {
                            self.note_serial(value);
                        }
                    }
                }
                self.note_serial(&hs.connect_key);
                let tx = {
                    let mut st = self.0.state.borrow_mut();
                    st.dev_name = dev_name;
                    st.daemon_version = hs.version.clone();
                    st.ready = true;
                    st.ready_tx.take()
                };
                self.set_status("HarmonyOS NEXT HDC 已就绪");
                if let Some(tx) = tx {
                    let _ = tx.send(Ok(()));
                }
            }
            AUTH_FAIL => {
                self.0.state.borrow_mut().refused = true;
                return self.handshake_failed(format!("鸿蒙 USB 调试授权被拒绝：{}", hs.buf));
            }
            other => return self.handshake_failed(format!("Unsupported HDC auth_type {other}")),
        }
        Ok(())
    }

    /// Mark the session dead (USB gone, protocol error, page closed): wakes the handshake and every command.
    pub fn fail(&self, message: &str) {
        let (ready_tx, channels) = {
            let mut st = self.0.state.borrow_mut();
            if st.failed.is_none() && !st.closed {
                st.failed = Some(message.to_owned());
            }
            st.closed = true;
            st.ready = false;
            (st.ready_tx.take(), std::mem::take(&mut st.channels))
        };
        if let Some(tx) = ready_tx {
            let _ = tx.send(Err(message.to_owned()));
        }
        for (_, mut ch) in channels {
            if let Some(tx) = ch.done.take() {
                let _ = tx.send(Err(message.to_owned()));
            }
        }
    }

    pub fn close(&self) {
        self.fail("HarmonyOS session closed");
    }

    /// hdcd may restart before closing the channel. The caller confirms by authenticating over TCP.
    #[cfg(all(feature = "native", not(target_arch = "wasm32")))]
    pub(crate) async fn switch_port(&self, port: u16) -> Result<()> {
        let channel = {
            let mut st = self.0.state.borrow_mut();
            let channel = st.next_channel;
            st.next_channel = channel.checked_add(1).unwrap_or(1);
            channel
        };
        self.send_hdc(channel, crate::proto::CMD_UNITY_RUNMODE, format!("port {port}\0").as_bytes()).await
    }

    /// Run a non-interactive shell command (`CMD_UNITY_EXECUTE`) and collect its output.
    pub async fn exec_shell(&self, cmd: &str, timeout_ms: u64, abort: &Abort) -> Result<Vec<u8>> {
        abort.check().map_err(|_| {
            phone_use_execution::context::ExecutionError::BeforeSend(Box::new(
                phone_use_execution::context::ExecutionError::Cancelled,
            ))
        })?;
        let (channel_id, rx) = {
            let mut st = self.0.state.borrow_mut();
            if st.closed {
                return Err(phone_use_execution::context::ExecutionError::BeforeSend(Box::new(
                    phone_use_execution::context::ExecutionError::ContextChanged,
                ))
                .into());
            }
            if !st.ready {
                return Err(phone_use_execution::context::ExecutionError::BeforeSend(Box::new(
                    phone_use_execution::context::ExecutionError::ContextChanged,
                ))
                .into());
            }
            if st.channels.len() >= MAX_OPEN_CHANNELS {
                return Err(phone_use_execution::context::ExecutionError::BeforeSend(Box::new(
                    phone_use_execution::context::ExecutionError::ContextChanged,
                ))
                .into());
            }
            let id = st.next_channel;
            st.next_channel = st.next_channel.checked_add(1).filter(|n| *n != 0).unwrap_or(1);
            let (tx, rx) = oneshot::channel();
            st.channels.insert(id, PendingChannel { buf: Vec::new(), done: Some(tx), stream: None });
            (id, rx)
        };
        let mut payload = cmd.as_bytes().to_vec();
        payload.push(0);
        // the write is inside the timeout and the cancel too: a USB write that never completes holds the send
        // lock, and with it every later command, so it fails the session
        let sent = std::cell::Cell::new(false);
        let run = async {
            self.send_hdc(channel_id, CMD_UNITY_EXECUTE, &payload).await?;
            sent.set(true);
            match rx.await {
                Ok(Ok(bytes)) => Ok(bytes),
                Ok(Err(e)) => Err(anyhow!(e)),
                Err(_) => Err(anyhow!("HarmonyOS command interrupted")),
            }
        };
        let raced = race(&self.0.host, timeout_ms, abort, run).await;
        let stuck = !sent.get() && matches!(raced, Raced::TimedOut);
        let result = match raced {
            Raced::Done(result) => result,
            Raced::TimedOut => Err(anyhow!("HarmonyOS command timed out; sent actions are not retried")),
            Raced::Aborted => Err(anyhow!("HarmonyOS 操作已取消，已发出的操作不会重试")),
        };
        if stuck {
            self.fail("鸿蒙设备不再接收 USB 数据，请重新连接");
            return result;
        }
        if result.is_err() && self.0.state.borrow_mut().channels.remove(&channel_id).is_some() && sent.get() {
            let _ = self.send_hdc(channel_id, CMD_KERNEL_CHANNEL_CLOSE, &[0]).await;
        }
        result
    }

    /// Start a long-running shell command whose output is read as it comes (the live screen's frames). The
    /// receiver ends when the command exits or the session fails; [`Self::close_shell_stream`] stops it early.
    pub async fn open_shell_stream(&self, cmd: &str) -> Result<(u32, mpsc::UnboundedReceiver<Vec<u8>>)> {
        let (channel_id, rx) = {
            let mut st = self.0.state.borrow_mut();
            if st.closed {
                bail!("{}", st.failed.clone().unwrap_or_else(|| "HarmonyOS session closed".into()));
            }
            if !st.ready {
                bail!("HarmonyOS HDC handshake is not ready yet");
            }
            if st.channels.len() >= MAX_OPEN_CHANNELS {
                bail!("HarmonyOS command queue full");
            }
            let id = st.next_channel;
            st.next_channel = st.next_channel.checked_add(1).filter(|n| *n != 0).unwrap_or(1);
            let (tx, rx) = mpsc::unbounded();
            st.channels.insert(id, PendingChannel { buf: Vec::new(), done: None, stream: Some(tx) });
            (id, rx)
        };
        let mut payload = cmd.as_bytes().to_vec();
        payload.push(0);
        if let Err(e) = self.send_hdc(channel_id, CMD_UNITY_EXECUTE, &payload).await {
            self.0.state.borrow_mut().channels.remove(&channel_id);
            return Err(e);
        }
        Ok((channel_id, rx))
    }

    /// Stop a streaming command: the phone closes its shell (whose next write then ends it).
    pub async fn close_shell_stream(&self, channel_id: u32) {
        if self.0.state.borrow_mut().channels.remove(&channel_id).is_some() && !self.is_closed() {
            let _ = self.send_hdc(channel_id, CMD_KERNEL_CHANNEL_CLOSE, &[0]).await;
        }
    }

    pub async fn exec_shell_text(&self, cmd: &str, timeout_ms: u64, abort: &Abort) -> Result<String> {
        let bytes = self.exec_shell(cmd, timeout_ms, abort).await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}
