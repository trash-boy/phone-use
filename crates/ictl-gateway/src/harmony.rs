//! HarmonyOS NEXT controller over browser-bridged WebUSB HDC.
//!
//! The browser only relays raw USB bulk IN/OUT transfers (`Frame` 18/19/20) for the
//! device's HDC interface (`class=0xff, subclass=0x50, protocol=0x01`). All HDC framing,
//! RSA-3072 authentication, key persistence, shell multiplexing, screenshot capture,
//! layout parsing, and `uitest` input mapping run on the gateway in pure Rust.

use crate::{
    hdc_proto::{
        AUTH_FAIL, AUTH_NONE, AUTH_OK, AUTH_PUBLICKEY, AUTH_SIGNATURE, AuthVerifyType, CMD_HEARTBEAT_MSG,
        CMD_KERNEL_CHANNEL_CLOSE, CMD_KERNEL_ECHO, CMD_KERNEL_ECHO_RAW, CMD_KERNEL_HANDSHAKE, CMD_UNITY_EXECUTE,
        HANDSHAKE_FAILED, HANDSHAKE_MESSAGE, HDC_HOST_VERSION, HdcKeypair, HdcMessage, SessionHandShake, TAG_AUTH_TYPE,
        TAG_DAEMON_AUTHSTATUS, TAG_DEVNAME, TAG_EMGMSG, USB_OPTION_RESET, UsbStreamDecoder, encode_usb_head,
        encode_usb_message, parse_tlv,
    },
    relay::{Frame, MAX_PAYLOAD},
};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use ictl_protocol::{Data, ElementData, ImageGeometry, ImageRegion, MatchMode, Outcome, Request, Response};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::Cursor,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// Raw USB OUT bytes (gateway -> browser `transferOut`).
pub const FRAME_USB_OUT: u8 = 18;
/// Raw USB IN bytes (browser `transferIn` -> gateway).
pub const FRAME_USB_IN: u8 = 19;
/// JSON status notification (gateway -> browser) once HDC handshake completes or prompts.
pub const FRAME_USB_STATUS: u8 = 20;

const MAX_SHELL_OUTPUT: usize = 12 * 1024 * 1024;
const SWIPE_SPEED_MIN: f64 = 200.0;
const SWIPE_SPEED_MAX: f64 = 40_000.0;

#[derive(Clone)]
pub struct HarmonyController(Arc<Inner>);

struct PendingChannel {
    buf: Vec<u8>,
    done: Option<oneshot::Sender<Result<Vec<u8>>>>,
}

#[derive(Default)]
struct HandshakeState {
    verify_type: Option<AuthVerifyType>,
    dev_name: String,
    daemon_version: String,
    status_message: String,
    failed: Option<String>,
    screen_size: Option<(u32, u32)>,
}

struct Inner {
    device_id: String,
    connect_key: String,
    session_id: u32,
    max_packet_size: usize,
    data_dir: PathBuf,
    outbound: mpsc::Sender<Frame>,
    cancel: CancellationToken,
    ready: AtomicBool,
    next_channel: AtomicU32,
    keypair: Mutex<Option<Arc<HdcKeypair>>>,
    decoder: Mutex<UsbStreamDecoder>,
    handshake: Mutex<HandshakeState>,
    channels: Mutex<HashMap<u32, PendingChannel>>,
    abilities: Mutex<HashMap<String, (String, Option<String>)>>,
}

impl HarmonyController {
    pub fn new(
        device_id: String,
        max_packet_size: usize,
        data_dir: PathBuf,
        outbound: mpsc::Sender<Frame>,
        cancel: CancellationToken,
    ) -> Self {
        let connect_key = device_id.strip_prefix("harmony:").unwrap_or(&device_id).to_owned();
        let session_id = (uuid::Uuid::new_v4().as_u128() as u32) | 1;
        Self(Arc::new(Inner {
            device_id,
            connect_key,
            session_id,
            max_packet_size: max_packet_size.clamp(64, 16384),
            data_dir,
            outbound,
            cancel,
            ready: AtomicBool::new(false),
            next_channel: AtomicU32::new(1),
            keypair: Mutex::new(None),
            decoder: Mutex::new(UsbStreamDecoder::default()),
            handshake: Mutex::new(HandshakeState {
                status_message: "正在初始化 HarmonyOS HDC 连接与 RSA 密钥…".into(),
                ..Default::default()
            }),
            channels: Mutex::new(HashMap::new()),
            abilities: Mutex::new(HashMap::new()),
        }))
    }

    #[cfg(test)]
    pub(crate) fn with_keypair(self, kp: HdcKeypair) -> Self {
        *self.0.keypair.try_lock().unwrap() = Some(Arc::new(kp));
        self
    }

    /// Load/generate the persisted RSA-3072 key and initiate the HDC USB handshake.
    pub async fn start(&self) -> Result<()> {
        self.ensure_keypair().await?;
        // Send USB soft reset first so any stale daemon session on this USB pipe is cleared.
        let reset = encode_usb_head(self.0.session_id, USB_OPTION_RESET, 0).to_vec();
        self.send_usb_raw(reset).await?;
        let hs = SessionHandShake {
            banner: HANDSHAKE_MESSAGE.into(),
            auth_type: AUTH_NONE,
            session_id: self.0.session_id,
            connect_key: self.0.connect_key.clone(),
            buf: String::new(),
            version: HDC_HOST_VERSION.into(),
        };
        {
            let mut st = self.0.handshake.lock().await;
            st.status_message = "正在与鸿蒙设备进行 HDC 握手…".into();
        }
        self.send_hdc(0, CMD_KERNEL_HANDSHAKE, &hs.encode()).await?;
        Ok(())
    }

    async fn ensure_keypair(&self) -> Result<Arc<HdcKeypair>> {
        if let Some(kp) = self.0.keypair.lock().await.clone() {
            return Ok(kp);
        }
        let path = self.0.data_dir.join("hdckey.pem");
        let kp = tokio::task::spawn_blocking(move || HdcKeypair::load_or_create(&path))
            .await
            .context("join HDC keygen task")??;
        let arc = Arc::new(kp);
        *self.0.keypair.lock().await = Some(arc.clone());
        Ok(arc)
    }

    async fn send_usb_raw(&self, bytes: Vec<u8>) -> Result<()> {
        if self.0.cancel.is_cancelled() {
            bail!("HarmonyOS session closed");
        }
        if bytes.len() > MAX_PAYLOAD {
            bail!("HDC USB transfer exceeds relay frame limit");
        }
        self.0
            .outbound
            .send(Frame { kind: FRAME_USB_OUT, request_id: 0, stream_id: 0, payload: bytes })
            .await
            .map_err(|_| anyhow!("HarmonyOS browser relay closed"))
    }

    async fn send_hdc(&self, channel_id: u32, command: u32, payload: &[u8]) -> Result<()> {
        let transfers = encode_usb_message(self.0.session_id, channel_id, command, payload, self.0.max_packet_size);
        for chunk in transfers {
            self.send_usb_raw(chunk).await?;
        }
        Ok(())
    }

    /// Process a `FRAME_USB_IN` raw USB bulk-IN chunk forwarded from Chrome WebUSB.
    pub async fn handle_usb_in(&self, frame: Frame) -> Result<()> {
        if frame.kind != FRAME_USB_IN || frame.stream_id != 0 {
            bail!("Invalid HarmonyOS USB frame");
        }
        let messages = {
            let mut dec = self.0.decoder.lock().await;
            dec.push(&frame.payload)?;
            let mut out = Vec::new();
            while let Some(msg) = dec.pop() {
                out.push(msg);
            }
            out
        };
        for msg in messages {
            self.dispatch_hdc_message(msg).await?;
        }
        Ok(())
    }

    async fn dispatch_hdc_message(&self, msg: HdcMessage) -> Result<()> {
        match msg.command {
            CMD_KERNEL_HANDSHAKE => self.handle_handshake(&msg.payload).await?,
            CMD_HEARTBEAT_MSG => {
                let _ = self.send_hdc(msg.channel_id, CMD_HEARTBEAT_MSG, &msg.payload).await;
            }
            CMD_KERNEL_ECHO | CMD_KERNEL_ECHO_RAW => {
                let mut channels = self.0.channels.lock().await;
                if let Some(ch) = channels.get_mut(&msg.channel_id) {
                    if ch.buf.len().saturating_add(msg.payload.len()) > MAX_SHELL_OUTPUT {
                        if let Some(tx) = ch.done.take() {
                            let _ = tx.send(Err(anyhow!("HarmonyOS command output exceeded limit")));
                        }
                        channels.remove(&msg.channel_id);
                    } else {
                        ch.buf.extend_from_slice(&msg.payload);
                    }
                }
            }
            CMD_KERNEL_CHANNEL_CLOSE => {
                let mut channels = self.0.channels.lock().await;
                if let Some(mut ch) = channels.remove(&msg.channel_id)
                    && let Some(tx) = ch.done.take()
                {
                    let _ = tx.send(Ok(ch.buf));
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn handle_handshake(&self, payload: &[u8]) -> Result<()> {
        let hs = SessionHandShake::decode(payload).context("decode HDC SessionHandShake")?;
        if hs.banner == HANDSHAKE_FAILED {
            let msg = format!("HarmonyOS HDC handshake rejected: {}", hs.buf);
            self.0.handshake.lock().await.failed = Some(msg.clone());
            let _ = self.0.outbound.try_send(Frame::json(FRAME_USB_STATUS, 0, 0, &json!({"ready":false,"error":msg})));
            bail!(msg);
        }
        if hs.banner != HANDSHAKE_MESSAGE {
            bail!("Unexpected HDC banner '{}'", hs.banner);
        }
        match hs.auth_type {
            AUTH_PUBLICKEY => {
                let verify_type = match parse_tlv(&hs.buf) {
                    Some(map) if map.get(TAG_AUTH_TYPE).map(String::as_str) == Some("1") => {
                        AuthVerifyType::Rsa3072Sha512
                    }
                    _ => AuthVerifyType::RsaEncrypt,
                };
                {
                    let mut st = self.0.handshake.lock().await;
                    st.verify_type = Some(verify_type);
                    st.status_message = "请在鸿蒙手机上点击「允许 USB 调试」完成授权…".into();
                }
                let _ = self.0.outbound.try_send(Frame::json(
                    FRAME_USB_STATUS,
                    0,
                    0,
                    &json!({"ready":false,"message":"请在鸿蒙手机上点击「允许 USB 调试」完成授权…"}),
                ));
                let kp = self.ensure_keypair().await?;
                let pubkey_pem = kp.public_key_pem()?;
                let reply = SessionHandShake {
                    banner: HANDSHAKE_MESSAGE.into(),
                    auth_type: AUTH_PUBLICKEY,
                    session_id: self.0.session_id,
                    connect_key: self.0.connect_key.clone(),
                    buf: format!("phone-use\x0C{pubkey_pem}"),
                    version: HDC_HOST_VERSION.into(),
                };
                self.send_hdc(0, CMD_KERNEL_HANDSHAKE, &reply.encode()).await?;
            }
            AUTH_SIGNATURE => {
                let verify_type = self.0.handshake.lock().await.verify_type.unwrap_or(AuthVerifyType::Rsa3072Sha512);
                let kp = self.ensure_keypair().await?;
                let challenge = hs.buf.into_bytes();
                let sig = tokio::task::spawn_blocking(move || kp.sign_base64(&challenge, verify_type))
                    .await
                    .context("join HDC RSA sign")??;
                let reply = SessionHandShake {
                    banner: HANDSHAKE_MESSAGE.into(),
                    auth_type: AUTH_SIGNATURE,
                    session_id: self.0.session_id,
                    connect_key: self.0.connect_key.clone(),
                    buf: sig,
                    version: HDC_HOST_VERSION.into(),
                };
                self.send_hdc(0, CMD_KERNEL_HANDSHAKE, &reply.encode()).await?;
            }
            AUTH_OK => {
                let (dev_name, emg_msg, auth_status) = if let Some(map) = parse_tlv(&hs.buf) {
                    (
                        map.get(TAG_DEVNAME).cloned().unwrap_or_default(),
                        map.get(TAG_EMGMSG).cloned().unwrap_or_default(),
                        map.get(TAG_DAEMON_AUTHSTATUS).cloned().unwrap_or_default(),
                    )
                } else {
                    (hs.buf.clone(), String::new(), "SUCCESS".into())
                };
                if auth_status == "DAEMON_UNAUTH" {
                    let msg = if emg_msg.is_empty() {
                        "鸿蒙设备尚未允许 USB 调试，请在手机弹窗点击允许后重连".to_owned()
                    } else {
                        emg_msg
                    };
                    self.0.handshake.lock().await.failed = Some(msg.clone());
                    let _ = self.0.outbound.try_send(Frame::json(
                        FRAME_USB_STATUS,
                        0,
                        0,
                        &json!({"ready":false,"error":msg}),
                    ));
                    bail!(msg);
                }
                {
                    let mut st = self.0.handshake.lock().await;
                    st.dev_name = dev_name.clone();
                    st.daemon_version = hs.version.clone();
                    st.status_message = "HarmonyOS NEXT WebUSB HDC 已就绪".into();
                }
                self.0.ready.store(true, Ordering::SeqCst);
                let _ = self.0.outbound.try_send(Frame::json(
                    FRAME_USB_STATUS,
                    0,
                    0,
                    &json!({"ready":true,"deviceId":self.0.device_id,"devName":dev_name}),
                ));
            }
            AUTH_FAIL => {
                let msg = format!("鸿蒙 USB 调试授权被拒绝：{}", hs.buf);
                self.0.handshake.lock().await.failed = Some(msg.clone());
                let _ =
                    self.0.outbound.try_send(Frame::json(FRAME_USB_STATUS, 0, 0, &json!({"ready":false,"error":msg})));
                bail!(msg);
            }
            other => bail!("Unsupported HDC auth_type {other}"),
        }
        Ok(())
    }

    /// Run a non-interactive shell command on the HarmonyOS device via `CMD_UNITY_EXECUTE`.
    pub async fn exec_shell(&self, cmd: &str, timeout: Duration, cancel: CancellationToken) -> Result<Vec<u8>> {
        if self.0.cancel.is_cancelled() || cancel.is_cancelled() {
            bail!("HarmonyOS session closed");
        }
        if !self.0.ready.load(Ordering::SeqCst) {
            bail!("HarmonyOS HDC handshake is not ready yet");
        }
        let channel_id = self.0.next_channel.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        {
            let mut channels = self.0.channels.lock().await;
            if channels.len() >= 32 {
                bail!("HarmonyOS command queue full");
            }
            channels.insert(channel_id, PendingChannel { buf: Vec::new(), done: Some(tx) });
        }
        let mut payload = cmd.as_bytes().to_vec();
        payload.push(0);
        if let Err(e) = self.send_hdc(channel_id, CMD_UNITY_EXECUTE, &payload).await {
            self.0.channels.lock().await.remove(&channel_id);
            return Err(e);
        }
        let result = tokio::select! {
            biased;
            _ = self.0.cancel.cancelled() => Err(anyhow!("HarmonyOS session closed")),
            _ = cancel.cancelled() => Err(anyhow!("HarmonyOS command cancelled")),
            r = tokio::time::timeout(timeout, rx) => match r {
                Ok(Ok(inner)) => inner,
                Ok(Err(_)) => Err(anyhow!("HarmonyOS command interrupted")),
                Err(_) => Err(anyhow!("HarmonyOS command timed out")),
            }
        };
        if result.is_err() {
            self.0.channels.lock().await.remove(&channel_id);
            let _ = self.send_hdc(channel_id, CMD_KERNEL_CHANNEL_CLOSE, &[0]).await;
        }
        result
    }

    async fn exec_shell_text(&self, cmd: &str, timeout: Duration, cancel: CancellationToken) -> Result<String> {
        let bytes = self.exec_shell(cmd, timeout, cancel).await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub async fn snapshot(&self) -> Value {
        let ready = self.0.ready.load(Ordering::SeqCst) && !self.0.cancel.is_cancelled();
        let st = self.0.handshake.lock().await;
        let daemon = if self.0.cancel.is_cancelled() {
            "closed"
        } else if st.failed.is_some() {
            "failed"
        } else {
            "harmony-webusb-hdc"
        };
        let setup_state = if ready {
            "complete"
        } else if st.failed.is_some() {
            "failed"
        } else {
            "running"
        };
        let transcript = st.failed.as_deref().unwrap_or(&st.status_message);
        json!({
            "ready": ready,
            "daemon": daemon,
            "setup": {
                "state": setup_state,
                "transcript": transcript,
                "exitCode": if ready { Some(0) } else if st.failed.is_some() { Some(1) } else { None }
            }
        })
    }

    pub async fn close(&self) {
        self.0.ready.store(false, Ordering::SeqCst);
        let mut channels = self.0.channels.lock().await;
        for (_, mut ch) in channels.drain() {
            if let Some(tx) = ch.done.take() {
                let _ = tx.send(Err(anyhow!("HarmonyOS session closed")));
            }
        }
    }

    pub async fn request(&self, request: Value, timeout: Duration, cancel: CancellationToken) -> Result<Value> {
        if request["op"] == "daemon" {
            let ready = self.0.ready.load(Ordering::SeqCst) && !self.0.cancel.is_cancelled();
            let st = self.0.handshake.lock().await;
            let state = if ready { "ready" } else { "connecting" };
            let screen = st.screen_size.map(|(w, h)| json!({"width": w, "height": h})).unwrap_or(Value::Null);
            return Ok(json!({
                "kind": "text",
                "text": json!({
                    "state": {"state": state, "platform": "harmony"},
                    "persisted": {"screen": screen}
                }).to_string()
            }));
        }
        let typed: Request = serde_json::from_value(request).context("decode HarmonyOS request")?;
        let resp = match self.handle_request(typed, timeout, cancel).await {
            Ok(r) => r,
            Err(e) => Response::error(e.to_string()),
        };
        serde_json::to_value(resp).context("encode HarmonyOS response")
    }

    async fn handle_request(&self, req: Request, timeout: Duration, cancel: CancellationToken) -> Result<Response> {
        match req {
            Request::Status => self.op_status(timeout, cancel).await,
            Request::Screenshot { region } => self.op_screenshot(region, timeout, cancel).await,
            Request::Observe { limit, .. } => self.op_observe(limit, timeout, cancel).await,
            Request::ListElements { filter, limit, .. } => self.op_list_elements(&filter, limit, timeout, cancel).await,
            Request::Tap { x, y, count } => self.op_tap(x, y, count, timeout, cancel).await,
            Request::TapSequence { points } => {
                for (x, y) in points {
                    self.run_ui_input(&format!("click {} {}", coord(x)?, coord(y)?), timeout, cancel.clone()).await?;
                }
                Ok(Response::text("已完成连续点击"))
            }
            Request::LongPress { x, y, .. } => {
                self.run_ui_input(&format!("longClick {} {}", coord(x)?, coord(y)?), timeout, cancel).await?;
                Ok(Response::text(format!("已长按 ({:.0}, {:.0})", x, y)))
            }
            Request::Swipe { from, to, seconds, .. } => self.op_swipe(from, to, seconds, timeout, cancel).await,
            Request::TapElement { text, index, scroll, selector, .. } => {
                self.op_tap_element(&text, index, scroll, selector, timeout, cancel).await
            }
            Request::TypeText { text, submit } => self.op_type_text(&text, false, submit, timeout, cancel).await,
            Request::ReplaceText { text, submit } => self.op_type_text(&text, true, submit, timeout, cancel).await,
            Request::PressButton { button } => self.op_press_button(&button, timeout, cancel).await,
            Request::ListApps { .. } => self.op_list_apps(timeout, cancel).await,
            Request::LaunchApp { app } => self.op_launch_app(&app, timeout, cancel).await,
            Request::TerminateApp { app } => self.op_terminate_app(&app, timeout, cancel).await,
            Request::OpenUrl { url } => self.op_open_url(&url, timeout, cancel).await,
            Request::WaitFor { text, timeout_ms, selector } => {
                self.op_wait(&text, true, timeout_ms, selector, cancel).await
            }
            Request::WaitForDisappearance { text, timeout_ms, selector } => {
                self.op_wait(&text, false, timeout_ms, selector, cancel).await
            }
            Request::ListDevices => {
                let st = self.0.handshake.lock().await;
                Ok(Response::text(format!("HarmonyOS NEXT {} ({})", self.0.device_id, st.dev_name)))
            }
            Request::Settle { max_ms } => {
                tokio::time::sleep(Duration::from_millis(max_ms.min(400))).await;
                Ok(Response::text("画面已稳定"))
            }
            Request::AlertCheck => Ok(Response::text("")),
            other => bail!("HarmonyOS does not support operation {:?}", other),
        }
    }

    async fn run_ui_input(&self, subcmd: &str, timeout: Duration, cancel: CancellationToken) -> Result<()> {
        let out = self.exec_shell_text(&format!("uitest uiInput {subcmd}"), timeout, cancel).await?;
        let lower = out.to_ascii_lowercase();
        if lower.contains("invalid parameters")
            || lower.contains("missing parameter")
            || lower.contains("too many parameters")
            || lower.contains("please confirm that the coordinate values are correct")
        {
            bail!("HarmonyOS uitest uiInput failed: {}", out.trim());
        }
        Ok(())
    }

    async fn op_status(&self, timeout: Duration, cancel: CancellationToken) -> Result<Response> {
        let out = self.exec_shell_text("aa dump -l", timeout, cancel).await.unwrap_or_default();
        let fg = parse_foreground_bundle(&out).unwrap_or_else(|| "System Home".into());
        let st = self.0.handshake.lock().await;
        let screen = st.screen_size.map(|(w, h)| format!("{w}x{h} px")).unwrap_or_else(|| "未知（截图后获取）".into());
        let name = if st.dev_name.is_empty() { self.0.connect_key.as_str() } else { st.dev_name.as_str() };
        Ok(Response::text(format!(
            "系统: HarmonyOS NEXT (WebUSB HDC)\n设备: {name} ({})\n前台 App: {fg}\n屏幕: {screen}\n守护进程: 就绪",
            self.0.device_id
        )))
    }

    async fn capture_jpeg(&self, timeout: Duration, cancel: CancellationToken) -> Result<(Vec<u8>, u32, u32)> {
        let cmd = "rm -f /data/local/tmp/ictl_s.jpeg && (snapshot_display -f /data/local/tmp/ictl_s.jpeg >/dev/null 2>&1 || screenshot /data/local/tmp/ictl_s.jpeg >/dev/null 2>&1) && cat /data/local/tmp/ictl_s.jpeg";
        let bytes = self.exec_shell(cmd, timeout, cancel).await?;
        if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] != 0xd8 {
            let preview = String::from_utf8_lossy(&bytes[..bytes.len().min(160)]).trim().to_owned();
            bail!(
                "鸿蒙截图失败（当前可能是支付/密码等隐私保护界面，可调用 phone_request_human_takeover 请用户人工接管）: {preview}"
            );
        }
        let img = image::load_from_memory(&bytes).context("decode HarmonyOS JPEG screenshot")?;
        let (w, h) = (img.width(), img.height());
        self.0.handshake.lock().await.screen_size = Some((w, h));
        Ok((bytes, w, h))
    }

    async fn op_screenshot(
        &self,
        region: Option<(f64, f64, f64, f64)>,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<Response> {
        let (raw, pw, ph) = self.capture_jpeg(timeout, cancel).await?;
        let (final_jpeg, out_w, out_h, reg_out, scale, caption) = if let Some((rx, ry, rw, rh)) = region {
            let img = image::load_from_memory(&raw)?;
            let x = (rx.max(0.0).floor() as u32).min(pw.saturating_sub(1));
            let y = (ry.max(0.0).floor() as u32).min(ph.saturating_sub(1));
            let cw = (rw.max(1.0).ceil() as u32).min(pw.saturating_sub(x)).max(1);
            let ch = (rh.max(1.0).ceil() as u32).min(ph.saturating_sub(y)).max(1);
            let cropped = img.crop_imm(x, y, cw, ch);
            let mut buf = Vec::new();
            cropped.write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Jpeg)?;
            let cap = format!("区域 ({x},{y}) 起 {cw}x{ch} 像素 (HarmonyOS NEXT)");
            (buf, cw, ch, ImageRegion { x: x as f64, y: y as f64, width: cw as f64, height: ch as f64 }, 1.0, cap)
        } else {
            let cap = format!("{pw}x{ph} 像素，图像像素即点击坐标 (HarmonyOS NEXT)");
            (raw, pw, ph, ImageRegion { x: 0.0, y: 0.0, width: pw as f64, height: ph as f64 }, 1.0, cap)
        };
        let jpeg_base64 = base64::engine::general_purpose::STANDARD.encode(final_jpeg);
        Ok(Response::Image {
            jpeg_base64,
            caption,
            geometry: Some(ImageGeometry {
                width: out_w,
                height: out_h,
                point_width: pw as f64,
                point_height: ph as f64,
                region: reg_out,
                coordinate_scale: scale,
            }),
        })
    }

    async fn op_observe(&self, limit: usize, timeout: Duration, cancel: CancellationToken) -> Result<Response> {
        let t0 = Instant::now();
        let (raw, pw, ph) = self.capture_jpeg(timeout, cancel.clone()).await?;
        let shot_ms = t0.elapsed().as_millis() as u64;
        let jpeg_base64 = base64::engine::general_purpose::STANDARD.encode(&raw);
        let (elements_text, elements_err) = if limit > 0 {
            match self.fetch_elements("", limit, Duration::from_secs(4), cancel).await {
                Ok((text, _)) => (text, Value::Null),
                Err(e) => (String::new(), json!(e.to_string())),
            }
        } else {
            (String::new(), Value::Null)
        };
        let obs = json!({
            "imageBase64": jpeg_base64,
            "caption": format!("{pw}x{ph} 像素 (HarmonyOS NEXT)"),
            "coordinateMapping": {"offsetX": 0.0, "offsetY": 0.0, "scaleX": 1.0, "scaleY": 1.0},
            "elementsText": elements_text,
            "elementsError": elements_err,
            "deviceId": self.0.device_id,
            "timings": {"screenshotMs": shot_ms, "sourceBytes": raw.len(), "sourceFormat": "jpeg"}
        });
        Ok(Response::text(obs.to_string()))
    }

    async fn fetch_elements(
        &self,
        filter: &str,
        limit: usize,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<(String, Vec<ElementData>)> {
        let cmd = "rm -f /data/local/tmp/ictl_l.json && uitest dumpLayout -p /data/local/tmp/ictl_l.json >/dev/null 2>&1 && cat /data/local/tmp/ictl_l.json";
        let raw = self.exec_shell_text(cmd, timeout, cancel).await?;
        let json_start = raw.find('{').ok_or_else(|| anyhow!("HarmonyOS dumpLayout returned no JSON"))?;
        let root: Value = serde_json::from_str(&raw[json_start..]).context("parse HarmonyOS layout JSON")?;
        let mut items = Vec::new();
        collect_layout_elements(&root, &mut items);
        let needle = filter.trim().to_ascii_lowercase();
        let filtered: Vec<ElementData> = items
            .into_iter()
            .filter(|e| {
                needle.is_empty()
                    || e.label.to_ascii_lowercase().contains(&needle)
                    || e.kind.to_ascii_lowercase().contains(&needle)
            })
            .collect();
        let capped: Vec<ElementData> = filtered.into_iter().take(limit.max(1)).collect();
        let lines: Vec<String> = capped
            .iter()
            .map(|e| {
                let cx = (e.x + e.width / 2.0).round() as i64;
                let cy = (e.y + e.height / 2.0).round() as i64;
                format!("{} \"{}\" @({cx},{cy}) {:.0}x{:.0}", e.kind, e.label, e.width, e.height)
            })
            .collect();
        Ok((lines.join("\n"), capped))
    }

    async fn op_list_elements(
        &self,
        filter: &str,
        limit: usize,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<Response> {
        let (text, elements) = self.fetch_elements(filter, limit, timeout, cancel).await?;
        let count = elements.len();
        Ok(Response::Text {
            text: if text.is_empty() { "当前界面没有匹配的元素".into() } else { text },
            outcome: None,
            data: Some(Data::Elements {
                elements,
                matched_count: Some(count),
                truncated: Some(false),
                incomplete: None,
                incomplete_reason: None,
            }),
        })
    }

    async fn op_tap(
        &self,
        x: f64,
        y: f64,
        count: u32,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<Response> {
        let (cx, cy) = (coord(x)?, coord(y)?);
        if count == 2 {
            self.run_ui_input(&format!("doubleClick {cx} {cy}"), timeout, cancel).await?;
        } else {
            for _ in 0..count.max(1) {
                self.run_ui_input(&format!("click {cx} {cy}"), timeout, cancel.clone()).await?;
            }
        }
        Ok(Response::text(format!("已点击 ({cx}, {cy})")))
    }

    async fn op_swipe(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        seconds: f64,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<Response> {
        let (x1, y1) = (coord(from.0)?, coord(from.1)?);
        let (x2, y2) = (coord(to.0)?, coord(to.1)?);
        let dist = ((from.0 - to.0).powi(2) + (from.1 - to.1).powi(2)).sqrt();
        let dur = seconds.clamp(0.05, 5.0);
        let speed = (dist / dur).clamp(SWIPE_SPEED_MIN, SWIPE_SPEED_MAX).round() as u32;
        self.run_ui_input(&format!("swipe {x1} {y1} {x2} {y2} {speed}"), timeout, cancel).await?;
        Ok(Response::text(format!("已滑动 ({x1},{y1}) → ({x2},{y2})")))
    }

    async fn op_tap_element(
        &self,
        text: &str,
        index: usize,
        scroll: Option<ictl_protocol::ScrollSearch>,
        selector: ictl_protocol::ElementSelector,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<Response> {
        let max_scrolls = scroll.as_ref().map(|s| s.max).unwrap_or(0);
        let down = scroll.as_ref().is_none_or(|s| s.down);
        for attempt in 0..=max_scrolls {
            let (_, elements) = self.fetch_elements("", 400, timeout, cancel.clone()).await?;
            let matches: Vec<&ElementData> = elements.iter().filter(|e| element_matches(e, text, &selector)).collect();
            if let Some(target) = matches.get(index) {
                let cx = (target.x + target.width / 2.0).round();
                let cy = (target.y + target.height / 2.0).round();
                self.run_ui_input(&format!("click {} {}", coord(cx)?, coord(cy)?), timeout, cancel).await?;
                return Ok(Response::text(format!(
                    "已点击 {} \"{}\" @({:.0},{:.0})",
                    target.kind, target.label, cx, cy
                )));
            }
            if attempt < max_scrolls {
                let (w, h) = self.0.handshake.lock().await.screen_size.unwrap_or((1080, 2340));
                let mid_x = (w as f64) * 0.5;
                let (y1, y2) =
                    if down { ((h as f64) * 0.72, (h as f64) * 0.28) } else { ((h as f64) * 0.28, (h as f64) * 0.72) };
                self.op_swipe((mid_x, y1), (mid_x, y2), 0.35, timeout, cancel.clone()).await?;
                tokio::time::sleep(Duration::from_millis(350)).await;
            }
        }
        Ok(Response::Text {
            text: format!("没找到包含 \"{text}\" 的元素，先用 iphone_list_elements 或截图看看屏幕"),
            outcome: Some(Outcome { tapped_nothing: true, ..Default::default() }),
            data: None,
        })
    }

    async fn op_type_text(
        &self,
        text: &str,
        replace: bool,
        submit: bool,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<Response> {
        if replace {
            // Ctrl+A then Delete (matches Midscene & Open-AutoGLM HarmonyOS clearTextField).
            self.exec_shell_text(
                "uitest uiInput keyEvent 2072 2017; uitest uiInput keyEvent 2055",
                timeout,
                cancel.clone(),
            )
            .await?;
        }
        if !text.is_empty() {
            let lines: Vec<&str> = text.split('\n').collect();
            for (i, line) in lines.iter().enumerate() {
                if !line.is_empty() {
                    let quoted = shell_quote(line)?;
                    self.run_ui_input(&format!("text {quoted}"), timeout, cancel.clone()).await?;
                }
                if i + 1 < lines.len() {
                    self.run_ui_input("keyEvent 2054", timeout, cancel.clone()).await?;
                }
            }
        }
        if submit {
            self.run_ui_input("keyEvent 2054", timeout, cancel).await?;
        }
        let n = text.chars().count();
        let verb = if replace { "已替换输入" } else { "已输入" };
        let enter = if submit { "，并按了回车" } else { "" };
        Ok(Response::text(format!("{verb} {n} 个字符{enter}")))
    }

    async fn op_press_button(&self, button: &str, timeout: Duration, cancel: CancellationToken) -> Result<Response> {
        let key = match button {
            "home" => "Home",
            "back" => "Back",
            "lock" => "Power",
            "volume_up" => "16",
            "volume_down" => "17",
            other => bail!("Unsupported HarmonyOS button '{other}'"),
        };
        self.run_ui_input(&format!("keyEvent {key}"), timeout, cancel).await?;
        Ok(Response::text(format!("已按 {button}")))
    }

    async fn op_list_apps(&self, timeout: Duration, cancel: CancellationToken) -> Result<Response> {
        let out = self.exec_shell_text("bm dump -a", timeout, cancel).await?;
        let bundles: Vec<&str> =
            out.lines().map(str::trim).filter(|l| !l.is_empty() && !l.ends_with(':') && l.contains('.')).collect();
        Ok(Response::text(if bundles.is_empty() { out.trim().to_owned() } else { bundles.join("\n") }))
    }

    async fn resolve_launch_ability(
        &self,
        bundle: &str,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<(String, Option<String>)> {
        if let Some(cached) = self.0.abilities.lock().await.get(bundle).cloned() {
            return Ok(cached);
        }
        let quoted = shell_quote(bundle)?;
        let out = self.exec_shell_text(&format!("bm dump -n {quoted}"), timeout, cancel).await?;
        let target = parse_launch_ability(&out, bundle)?;
        self.0.abilities.lock().await.insert(bundle.to_owned(), target.clone());
        Ok(target)
    }

    async fn op_launch_app(&self, app: &str, timeout: Duration, cancel: CancellationToken) -> Result<Response> {
        let bundle = app.trim();
        let (ability, module) = self.resolve_launch_ability(bundle, timeout, cancel.clone()).await?;
        let mut cmd = format!("aa start -a {} -b {}", shell_quote(&ability)?, shell_quote(bundle)?);
        if let Some(m) = &module {
            cmd.push_str(&format!(" -m {}", shell_quote(m)?));
        }
        let out = self.exec_shell_text(&cmd, timeout, cancel).await?;
        if out.to_ascii_lowercase().contains("error:") {
            bail!("启动 {bundle} 失败: {}", out.trim());
        }
        Ok(Response::text(format!("已启动 {bundle}/{ability}")))
    }

    async fn op_terminate_app(&self, app: &str, timeout: Duration, cancel: CancellationToken) -> Result<Response> {
        let quoted = shell_quote(app.trim())?;
        let out = self.exec_shell_text(&format!("aa force-stop {quoted}"), timeout, cancel).await?;
        if out.to_ascii_lowercase().contains("error:") {
            bail!("结束 {app} 失败: {}", out.trim());
        }
        Ok(Response::text(format!("已结束 {}", app.trim())))
    }

    async fn op_open_url(&self, url: &str, timeout: Duration, cancel: CancellationToken) -> Result<Response> {
        let quoted = shell_quote(url)?;
        let out = self
            .exec_shell_text(&format!("aa start -A ohos.want.action.viewData -U {quoted}"), timeout, cancel)
            .await?;
        if out.to_ascii_lowercase().contains("error:") {
            bail!("打开链接失败: {}", out.trim());
        }
        Ok(Response::text(format!("已打开 {url}")))
    }

    async fn op_wait(
        &self,
        text: &str,
        want_present: bool,
        timeout_ms: u64,
        selector: ictl_protocol::ElementSelector,
        cancel: CancellationToken,
    ) -> Result<Response> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.min(30_000));
        loop {
            let (_, elements) = self.fetch_elements("", 400, Duration::from_secs(5), cancel.clone()).await?;
            let found = elements.iter().find(|e| element_matches(e, text, &selector));
            if want_present && let Some(el) = found {
                let cx = (el.x + el.width / 2.0).round() as i64;
                let cy = (el.y + el.height / 2.0).round() as i64;
                return Ok(Response::text(format!("已出现 {} \"{}\" @({cx},{cy})", el.kind, el.label)));
            }
            if !want_present && found.is_none() {
                return Ok(Response::text(format!("已消失 \"{text}\"")));
            }
            if Instant::now() >= deadline {
                let verb = if want_present { "出现" } else { "消失" };
                bail!("等待 \"{text}\" {verb}超时");
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => bail!("等待已取消"),
                _ = self.0.cancel.cancelled() => bail!("会话已关闭"),
                _ = tokio::time::sleep(Duration::from_millis(400)) => {},
            }
        }
    }
}

// ---------- Helpers & parsers ----------

fn coord(v: f64) -> Result<i64> {
    if !v.is_finite() || v < 0.0 || v > 100_000.0 {
        bail!("Invalid coordinate {v}");
    }
    Ok(v.round() as i64)
}

fn shell_quote(s: &str) -> Result<String> {
    if s.contains('\0') {
        bail!("Invalid NUL character in shell argument");
    }
    Ok(format!("'{}'", s.replace('\'', "'\\''")))
}

fn element_matches(e: &ElementData, text: &str, selector: &ictl_protocol::ElementSelector) -> bool {
    if let Some(kind) = &selector.kind
        && !e.kind.eq_ignore_ascii_case(kind)
    {
        return false;
    }
    if text.is_empty() {
        return true;
    }
    match selector.mode {
        MatchMode::Exact => e.label == text,
        MatchMode::Auto | MatchMode::Contains => e.label.to_ascii_lowercase().contains(&text.to_ascii_lowercase()),
    }
}

/// Parse HarmonyOS `bounds` string `"[x1,y1][x2,y2]"` into `(x, y, width, height)`.
pub fn parse_bounds(bounds: &str) -> Option<(f64, f64, f64, f64)> {
    let inner = bounds.trim().strip_prefix('[')?.strip_suffix(']')?;
    let (p1, p2) = inner.split_once("][")?;
    let (x1, y1) = p1.split_once(',')?;
    let (x2, y2) = p2.split_once(',')?;
    let (x1, y1, x2, y2): (f64, f64, f64, f64) =
        (x1.trim().parse().ok()?, y1.trim().parse().ok()?, x2.trim().parse().ok()?, y2.trim().parse().ok()?);
    let (w, h) = (x2 - x1, y2 - y1);
    (w > 0.0 && h > 0.0).then_some((x1, y1, w, h))
}

/// Recursively extract labeled/interactive nodes from `uitest dumpLayout` JSON.
pub fn collect_layout_elements(node: &Value, out: &mut Vec<ElementData>) {
    if let Some(attrs) = node.get("attributes").and_then(Value::as_object) {
        let text = attrs.get("text").and_then(Value::as_str).unwrap_or("").trim();
        let desc = attrs.get("description").and_then(Value::as_str).unwrap_or("").trim();
        let label = if !text.is_empty() { text } else { desc };
        let visible = attrs.get("visible").and_then(Value::as_str) != Some("false");
        if visible
            && !label.is_empty()
            && let Some(bounds) = attrs.get("bounds").and_then(Value::as_str).and_then(parse_bounds)
        {
            let kind = attrs.get("type").and_then(Value::as_str).unwrap_or("Component").to_owned();
            out.push(ElementData {
                kind,
                label: label.to_owned(),
                x: bounds.0,
                y: bounds.1,
                width: bounds.2,
                height: bounds.3,
            });
        }
    }
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for child in children {
            collect_layout_elements(child, out);
        }
    }
}

/// Parse foreground bundle name from `aa dump -l`.
pub fn parse_foreground_bundle(output: &str) -> Option<String> {
    let mut current: Option<String> = None;
    for line in output.lines() {
        let t = line.trim();
        if t.contains("Mission ID") {
            current = None;
        }
        if let Some(rest) = t.strip_prefix("app name [").or_else(|| t.strip_prefix("bundle name ["))
            && let Some(name) = rest.strip_suffix(']')
            && !name.is_empty()
        {
            current = Some(name.to_owned());
        }
        if (t.contains("state #FOREGROUND") || t.to_ascii_lowercase().contains("state #foreground"))
            && let Some(bundle) = current.clone()
        {
            return Some(bundle);
        }
    }
    None
}

/// Resolve the launcher Ability and optional moduleName from `bm dump -n <bundle>`.
pub fn parse_launch_ability(output: &str, bundle_name: &str) -> Result<(String, Option<String>)> {
    let start = output.find('{').ok_or_else(|| anyhow!("Cannot parse bm dump JSON for {bundle_name}"))?;
    let info: Value = serde_json::from_str(&output[start..]).context("parse bm dump JSON")?;
    let entry_name = info["entryModuleName"].as_str().or_else(|| info["mainEntry"].as_str());
    let modules = info["hapModuleInfos"].as_array().ok_or_else(|| anyhow!("No hapModuleInfos for {bundle_name}"))?;

    let pick_from_module = |m: &Value| -> Option<(String, Option<String>)> {
        let mod_name = m["moduleName"].as_str().or_else(|| m["name"].as_str()).map(str::to_owned);
        let declared = m["mainElementName"].as_str().or_else(|| m["mainAbility"].as_str()).filter(|s| !s.is_empty());
        if let Some(a) = declared {
            return Some((a.to_owned(), mod_name));
        }
        if let Some(abilities) = m["abilityInfos"].as_array() {
            for ab in abilities {
                let is_home = ab["skills"].as_array().is_some_and(|skills| {
                    skills.iter().any(|sk| {
                        let home_ent =
                            sk["entities"].as_array().is_some_and(|e| e.iter().any(|v| v == "entity.system.home"));
                        let home_act = sk["actions"].as_array().is_some_and(|a| {
                            a.iter().any(|v| v == "action.system.home" || v == "ohos.want.action.home")
                        });
                        home_ent && home_act
                    })
                });
                if is_home && let Some(name) = ab["name"].as_str().filter(|s| !s.is_empty()) {
                    return Some((name.to_owned(), mod_name));
                }
            }
            if let Some(name) = abilities.first().and_then(|ab| ab["name"].as_str()).filter(|s| !s.is_empty()) {
                return Some((name.to_owned(), mod_name));
            }
        }
        None
    };

    // 1. Prefer declared entry module; 2. moduleType == 1 / "entry"; 3. any module.
    if let Some(en) = entry_name
        && let Some(found) = modules
            .iter()
            .find(|m| m["moduleName"].as_str() == Some(en) || m["name"].as_str() == Some(en))
            .and_then(pick_from_module)
    {
        return Ok(found);
    }
    if let Some(found) =
        modules.iter().find(|m| m["moduleType"] == 1 || m["moduleType"] == "entry").and_then(pick_from_module)
    {
        return Ok(found);
    }
    modules.iter().find_map(pick_from_module).ok_or_else(|| anyhow!("No launchable ability found for {bundle_name}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hdc_proto::{HdcKeypair, UsbStreamDecoder, encode_usb_message};
    use rsa::{RsaPublicKey, pkcs8::DecodePublicKey, pss::VerifyingKey, sha2::Sha512, signature::Verifier};
    use tempfile::TempDir;

    #[test]
    fn parsers_handle_bounds_layout_foreground_and_bm_dump() {
        assert_eq!(parse_bounds("[10,20][110,70]"), Some((10.0, 20.0, 100.0, 50.0)));
        assert_eq!(parse_bounds("[10,20][10,20]"), None);

        let layout = json!({
            "attributes": {"type": "root", "bounds": "[0,0][1080,2340]"},
            "children": [
                {"attributes": {"type": "Button", "text": "设置", "bounds": "[40,100][240,180]", "visible": "true"}},
                {"attributes": {"type": "Text", "text": "隐藏项", "bounds": "[0,0][10,10]", "visible": "false"}}
            ]
        });
        let mut items = Vec::new();
        collect_layout_elements(&layout, &mut items);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "设置");
        assert_eq!((items[0].x, items[0].y, items[0].width, items[0].height), (40.0, 100.0, 200.0, 80.0));

        let aa_out = "Mission ID #12\n  app name [com.huawei.hmos.settings]\n  state #FOREGROUND\n";
        assert_eq!(parse_foreground_bundle(aa_out).as_deref(), Some("com.huawei.hmos.settings"));

        let bm_out = r#"com.demo.app:
{"entryModuleName":"entry","hapModuleInfos":[{"moduleName":"entry","mainElementName":"EntryAbility"}]}"#;
        assert_eq!(
            parse_launch_ability(bm_out, "com.demo.app").unwrap(),
            ("EntryAbility".into(), Some("entry".into()))
        );
    }

    /// End-to-end protocol test against a simulated HarmonyOS NEXT daemon verifying:
    /// USB reset -> AUTH_NONE -> AUTH_PUBLICKEY (TLV authtype=1) -> RSA-PSS-SHA512 signature -> AUTH_OK
    /// -> CMD_UNITY_EXECUTE shell (screenshot JPEG, dumpLayout JSON, tap, Chinese type_text, launch_app).
    #[tokio::test]
    async fn full_webusb_hdc_handshake_rsa_verify_and_device_commands() {
        let dir = TempDir::new().unwrap();
        let (tx, mut rx) = mpsc::channel::<Frame>(64);
        let cancel = CancellationToken::new();
        let controller =
            HarmonyController::new("harmony:MATE70PRO".into(), 512, dir.path().to_path_buf(), tx, cancel.clone())
                .with_keypair(HdcKeypair::generate_for_test(2048));

        let daemon_ctrl = controller.clone();
        let seen_cmds = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_bg = seen_cmds.clone();

        // Spawn simulated HarmonyOS NEXT hdcd over raw USB frames 18/19.
        tokio::spawn(async move {
            let mut dec = UsbStreamDecoder::default();
            let mut client_pubkey: Option<RsaPublicKey> = None;
            let challenge = "harmony-challenge-token-01234567";
            while let Some(frame) = rx.recv().await {
                if frame.kind != FRAME_USB_OUT {
                    continue;
                }
                dec.push(&frame.payload).unwrap();
                while let Some(msg) = dec.pop() {
                    let send_back =
                        |sid: u32, cid: u32, cmd: u32, payload: &[u8]| encode_usb_message(sid, cid, cmd, payload, 512);
                    match msg.command {
                        CMD_KERNEL_HANDSHAKE => {
                            let hs = SessionHandShake::decode(&msg.payload).unwrap();
                            match hs.auth_type {
                                AUTH_NONE => {
                                    let tlv = format!("{:<16}{:<16}1", TAG_AUTH_TYPE, "1");
                                    let ask_pk = SessionHandShake {
                                        banner: HANDSHAKE_MESSAGE.into(),
                                        auth_type: AUTH_PUBLICKEY,
                                        session_id: hs.session_id,
                                        connect_key: hs.connect_key,
                                        buf: tlv,
                                        version: HDC_HOST_VERSION.into(),
                                    };
                                    for chunk in send_back(hs.session_id, 0, CMD_KERNEL_HANDSHAKE, &ask_pk.encode()) {
                                        daemon_ctrl
                                            .handle_usb_in(Frame {
                                                kind: FRAME_USB_IN,
                                                request_id: 0,
                                                stream_id: 0,
                                                payload: chunk,
                                            })
                                            .await
                                            .unwrap();
                                    }
                                }
                                AUTH_PUBLICKEY => {
                                    let (_, pem) = hs.buf.split_once('\x0C').expect("hostname\\x0Cpem");
                                    client_pubkey = Some(RsaPublicKey::from_public_key_pem(pem).unwrap());
                                    let ask_sig = SessionHandShake {
                                        banner: HANDSHAKE_MESSAGE.into(),
                                        auth_type: AUTH_SIGNATURE,
                                        session_id: hs.session_id,
                                        connect_key: hs.connect_key,
                                        buf: challenge.into(),
                                        version: HDC_HOST_VERSION.into(),
                                    };
                                    for chunk in send_back(hs.session_id, 0, CMD_KERNEL_HANDSHAKE, &ask_sig.encode()) {
                                        daemon_ctrl
                                            .handle_usb_in(Frame {
                                                kind: FRAME_USB_IN,
                                                request_id: 0,
                                                stream_id: 0,
                                                payload: chunk,
                                            })
                                            .await
                                            .unwrap();
                                    }
                                }
                                AUTH_SIGNATURE => {
                                    let sig_bytes = base64::engine::general_purpose::STANDARD.decode(&hs.buf).unwrap();
                                    let vk = VerifyingKey::<Sha512>::new(client_pubkey.clone().unwrap());
                                    let sig = rsa::pss::Signature::try_from(sig_bytes.as_slice()).unwrap();
                                    vk.verify(challenge.as_bytes(), &sig)
                                        .expect("daemon verifies host PSS-SHA512 signature");
                                    let ok_tlv = format!(
                                        "{:<16}{:<16}Mate70Pro{:<16}{:<16}SUCCESS",
                                        TAG_DEVNAME, "9", TAG_DAEMON_AUTHSTATUS, "7"
                                    );
                                    let ok_hs = SessionHandShake {
                                        banner: HANDSHAKE_MESSAGE.into(),
                                        auth_type: AUTH_OK,
                                        session_id: hs.session_id,
                                        connect_key: hs.connect_key,
                                        buf: ok_tlv,
                                        version: HDC_HOST_VERSION.into(),
                                    };
                                    for chunk in send_back(hs.session_id, 0, CMD_KERNEL_HANDSHAKE, &ok_hs.encode()) {
                                        daemon_ctrl
                                            .handle_usb_in(Frame {
                                                kind: FRAME_USB_IN,
                                                request_id: 0,
                                                stream_id: 0,
                                                payload: chunk,
                                            })
                                            .await
                                            .unwrap();
                                    }
                                }
                                _ => {}
                            }
                        }
                        CMD_UNITY_EXECUTE => {
                            let cmd = String::from_utf8_lossy(&msg.payload).trim_end_matches('\0').to_owned();
                            seen_bg.lock().await.push(cmd.clone());
                            let body: Vec<u8> = if cmd.contains("snapshot_display") {
                                let img = image::RgbImage::from_pixel(40, 80, image::Rgb([12, 34, 56]));
                                let mut buf = Vec::new();
                                image::DynamicImage::ImageRgb8(img)
                                    .write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Jpeg)
                                    .unwrap();
                                buf
                            } else if cmd.contains("dumpLayout") {
                                json!({
                                    "children": [
                                        {"attributes": {"type": "Button", "text": "搜索", "bounds": "[100,200][300,260]"}}
                                    ]
                                })
                                .to_string()
                                .into_bytes()
                            } else if cmd.starts_with("bm dump -n") {
                                r#"{"entryModuleName":"entry","hapModuleInfos":[{"moduleName":"entry","mainElementName":"EntryAbility"}]}"#.as_bytes().to_vec()
                            } else if cmd == "aa dump -l" {
                                b"Mission ID #1\n  app name [com.huawei.hmos.settings]\n  state #FOREGROUND\n".to_vec()
                            } else {
                                b"ok\n".to_vec()
                            };
                            for chunk in send_back(daemon_ctrl.0.session_id, msg.channel_id, CMD_KERNEL_ECHO_RAW, &body)
                            {
                                daemon_ctrl
                                    .handle_usb_in(Frame {
                                        kind: FRAME_USB_IN,
                                        request_id: 0,
                                        stream_id: 0,
                                        payload: chunk,
                                    })
                                    .await
                                    .unwrap();
                            }
                            for chunk in
                                send_back(daemon_ctrl.0.session_id, msg.channel_id, CMD_KERNEL_CHANNEL_CLOSE, &[0])
                            {
                                daemon_ctrl
                                    .handle_usb_in(Frame {
                                        kind: FRAME_USB_IN,
                                        request_id: 0,
                                        stream_id: 0,
                                        payload: chunk,
                                    })
                                    .await
                                    .unwrap();
                            }
                        }
                        _ => {}
                    }
                }
            }
        });

        controller.start().await.unwrap();
        for _ in 0..50 {
            if controller.snapshot().await["ready"] == true {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(controller.snapshot().await["ready"], true, "HDC handshake should complete");

        // Screenshot returns valid JPEG with geometry 40x80.
        let shot = controller
            .request(json!({"op":"screenshot","region":null}), Duration::from_secs(5), cancel.clone())
            .await
            .unwrap();
        assert_eq!(shot["kind"], "image");
        assert_eq!(shot["geometry"]["width"], 40);
        assert_eq!(shot["geometry"]["height"], 80);

        // ListElements parses JSON layout.
        let els = controller
            .request(
                json!({"op":"list_elements","filter":"","limit":20,"max_age_ms":0,"keep_locked":false}),
                Duration::from_secs(5),
                cancel.clone(),
            )
            .await
            .unwrap();
        assert!(els["text"].as_str().unwrap().contains("搜索"), "{els}");

        // Chinese input + submit sends uitest uiInput text + Enter 2054.
        let typed = controller
            .request(json!({"op":"type_text","text":"你好鸿蒙","submit":true}), Duration::from_secs(5), cancel.clone())
            .await
            .unwrap();
        assert_eq!(typed["kind"], "text");

        // Launch app resolves EntryAbility via bm dump -n and invokes aa start.
        let launched = controller
            .request(
                json!({"op":"launch_app","app":"com.huawei.hmos.settings"}),
                Duration::from_secs(5),
                cancel.clone(),
            )
            .await
            .unwrap();
        assert!(launched["text"].as_str().unwrap().contains("EntryAbility"), "{launched}");

        let cmds = seen_cmds.lock().await.clone();
        assert!(cmds.iter().any(|c| c.contains("uitest uiInput text '你好鸿蒙'")), "{cmds:?}");
        assert!(cmds.iter().any(|c| c == "uitest uiInput keyEvent 2054"), "{cmds:?}");
        assert!(
            cmds.iter().any(|c| c.contains("aa start -a 'EntryAbility' -b 'com.huawei.hmos.settings'")),
            "{cmds:?}"
        );

        controller.close().await;
    }
}
