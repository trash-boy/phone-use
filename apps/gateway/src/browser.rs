//! Every platform executes in the authenticated browser tab that owns the USB device.
//! The gateway sends `phone_use_protocol::Request` JSON (frame 14), the browser answers with an
//! `phone_use_protocol::Response` (frame 15), and frame 16 retires a call the gateway gave up on.
//! The browser reports device state with frame 17 events. No server-side device stack,
//! USB stream or per-device process exists.
use crate::{
    identity::Platform,
    relay::{self, Frame, MAX_PAYLOAD},
};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

/// Largest accepted event payload; setup transcripts are kept to their tail.
const MAX_EVENT: usize = 64 * 1024;
const MAX_TRANSCRIPT: usize = 16 * 1024;
const MAX_PENDING: usize = 64;

/// What the browser last reported about its device.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceState {
    /// `ready`, or a progress token such as `connecting`, `pairing`, `setup`,
    /// `wda_starting` or `failed`.
    pub state: String,
    /// The device has been ready since the browser attached.
    pub was_ready: bool,
    pub message: Option<String>,
    pub detail: Value,
    pub busy: bool,
    pub busy_reason: Option<String>,
    pub setup: Value,
}
impl DeviceState {
    pub fn ready(&self) -> bool {
        self.state == "ready"
    }
    /// Whether requests are dispatched. Before the first `ready`, `ready` or `degraded` admits them;
    /// iOS Session admission additionally requires an explicit first browser Ready.
    /// Afterwards transient states (such as `wda_starting`) are informational, the browser
    /// answers requests itself, and only `failed` or `closed` stop dispatch.
    pub fn accepting(&self) -> bool {
        (self.ready() || self.state == "degraded")
            || (self.was_ready && !matches!(self.state.as_str(), "failed" | "closed"))
    }
}

/// Check one fresh foreground observation and optionally a Settings row or
/// calculator panel. The target comes from a local allowlist.
pub(crate) struct AppCheck {
    pub expected: String,
    pub label: Option<&'static str>,
    pub calculator: bool,
    pub calculator_preview: bool,
    pub verified: oneshot::Sender<AppProof>,
}

pub(crate) struct AppProof {
    pub matched: bool,
    pub target: Option<phone_use_protocol::ElementData>,
    pub calculator: Option<(u64, phone_use_protocol::CalculatorPanel)>,
}

pub(crate) struct GuardedRead {
    pub id: uuid::Uuid,
    pub app_check: Option<AppCheck>,
    pub image: Option<oneshot::Sender<Arc<crate::model::Observation>>>,
}

enum ImagePart {
    Waiting(uuid::Uuid, oneshot::Sender<Arc<crate::model::Observation>>),
    Received(Arc<crate::model::Observation>),
}

/// One dispatch attempt. Marked only at the point the frame enters the transport.
#[derive(Default)]
pub(crate) struct Dispatch {
    pub deadline: Option<phone_use_protocol::ActionDeadline>,
    pub lease: Option<phone_use_execution::control::ControlLease>,
    pub input_blocked: bool,
    pub sent: bool,
    pub step: Option<crate::tasks::StepDispatch>,
    pub read: Option<crate::tasks::ReadReply>,
    pub frame_guard: Option<uuid::Uuid>,
    pub app_check: Option<AppCheck>,
    pub early_image: Option<oneshot::Sender<Arc<crate::model::Observation>>>,
    pub(super) task_lease: Option<bool>,
}

#[derive(Clone)]
pub struct BrowserController(Arc<Inner>);
struct PendingCall {
    image: Option<ImagePart>,
    sender: oneshot::Sender<Value>,
    request: Option<phone_use_protocol::Request>,
    step: Option<crate::tasks::StepDispatch>,
    read: Option<crate::tasks::ReadReply>,
}
struct FrameWatch {
    read: u32,
    guard: uuid::Uuid,
    changed: CancellationToken,
}
struct Inner {
    platform: Platform,
    device_id: String,
    outbound: mpsc::Sender<Frame>,
    next: AtomicU32,
    guarded_read: std::sync::Mutex<Option<FrameWatch>>,
    pending: Mutex<HashMap<u32, PendingCall>>,
    state: watch::Sender<DeviceState>,
    health: std::sync::Mutex<Option<(phone_use_protocol::HealthSnapshot, std::time::Instant)>>,
    cancel: CancellationToken,
    /// The session this controller serves, for its log lines
    log_session: std::sync::OnceLock<String>,
    control_fence: std::sync::OnceLock<phone_use_execution::control::ControlFence>,
}
fn label(platform: Platform) -> &'static str {
    match platform {
        Platform::Ios => "iOS",
        Platform::Android => "Android",
        Platform::Harmony => "HarmonyOS",
    }
}
fn short_text(value: &Value, limit: usize) -> Option<String> {
    value.as_str().filter(|s| !s.is_empty()).map(|s| s.chars().take(limit).collect())
}
fn tail(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut start = text.len() - limit;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

/// Content-free runtime diagnostics. Keep the formatter shared with the secret-string test.
fn safe_request_log_detail(result: &Result<Value>) -> (&'static str, String) {
    match result {
        Ok(v) if v["kind"] == "image" => {
            ("image", format!(" image_b64={}", v["jpeg_base64"].as_str().map_or(0, str::len)))
        }
        Ok(v) if v["kind"] == "text" => ("text", format!(" text_len={}", v["text"].as_str().map_or(0, str::len))),
        Ok(_) => ("error", " code=OPERATION_NEEDS_RECONCILIATION".into()),
        Err(_) => ("failed", " code=DELIVERY_UNKNOWN".into()),
    }
}

impl BrowserController {
    pub fn new(
        platform: Platform,
        device_id: String,
        outbound: mpsc::Sender<Frame>,
        cancel: CancellationToken,
    ) -> Self {
        // The Android executor predates device events: an accepted hello means ADB is authorized.
        let initial = if platform == Platform::Android {
            DeviceState {
                state: "ready".into(),
                was_ready: true,
                message: None,
                detail: Value::Null,
                busy: false,
                busy_reason: None,
                setup: json!({"state":"complete","transcript":"Android USB debugging authorized. No Apple account or WDA signing is needed.","exitCode":0}),
            }
        } else {
            DeviceState {
                state: "connecting".into(),
                was_ready: false,
                message: None,
                detail: Value::Null,
                busy: false,
                busy_reason: None,
                setup: json!({"state":"idle","transcript":"","exitCode":null}),
            }
        };
        Self(Arc::new(Inner {
            platform,
            device_id,
            outbound,
            next: AtomicU32::new(1),
            guarded_read: Default::default(),
            pending: Mutex::new(HashMap::new()),
            state: watch::channel(initial).0,
            health: std::sync::Mutex::new(None),
            cancel,
            log_session: std::sync::OnceLock::new(),
            control_fence: std::sync::OnceLock::new(),
        }))
    }
    fn frame_watch(&self) -> std::sync::MutexGuard<'_, Option<FrameWatch>> {
        self.0.guarded_read.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub(crate) fn frame_change(&self, guard: uuid::Uuid) -> Option<CancellationToken> {
        self.frame_watch().as_ref().filter(|w| w.guard == guard).map(|w| w.changed.clone())
    }
    /// The user is reviewing an action. Pause ongoing sampling, but keep the
    /// one-shot fingerprint for the mandatory check if they approve it.
    pub(crate) fn pause_frame_watch(&self) -> Result<()> {
        if let Some(id) = self.frame_watch().as_ref().map(|w| w.read) {
            let message = json!({"deviceId":self.0.device_id, "pauseFrameGuard": id});
            self.0.outbound.try_send(Frame::json(relay::EVENT, 0, &message))?;
        }
        Ok(())
    }
    fn retire_read(&self, id: u32) {
        self.frame_watch().take_if(|w| w.read == id);
        let _ = self.0.outbound.try_send(Frame::json(relay::CANCEL, id, &Value::Null));
    }
    /// Retire only the completed read's local sampling. Never cancel an input.
    pub(crate) fn end_frame_watch(&self) {
        if let Some(watch) = self.frame_watch().take() {
            let _ = self.0.outbound.try_send(Frame::json(relay::CANCEL, watch.read, &Value::Null));
        }
    }
    pub fn platform(&self) -> Platform {
        self.0.platform
    }
    pub fn state(&self) -> DeviceState {
        let mut state = self.0.state.borrow().clone();
        if state.ready()
            && self.health().is_some_and(|(h, age)| {
                ["screenshot", "coordinate_input"]
                    .iter()
                    .any(|id| h.capabilities.availability(id, age) != phone_use_protocol::Availability::Available)
            })
        {
            state.state = "degraded".into();
        }
        state
    }
    fn health(&self) -> Option<(phone_use_protocol::HealthSnapshot, u64)> {
        self.0.health.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().map(|(h, at)| {
            (h.clone(), if self.0.cancel.is_cancelled() { u64::MAX } else { at.elapsed().as_millis() as u64 })
        })
    }
    fn health_projection(&self) -> phone_use_protocol::HealthSnapshot {
        let (mut health, age) = self.health().unwrap_or_default();
        for entry in health.capabilities.entries.values_mut() {
            if age >= entry.valid_for_ms {
                entry.availability = phone_use_protocol::Availability::Stale;
            }
        }
        if age >= phone_use_protocol::HEALTH_TTL_MS {
            health.device = phone_use_protocol::Availability::Stale;
            health.transport = phone_use_protocol::Availability::Stale;
        }
        health
    }
    pub(crate) fn wda_recovery(&self) -> Option<String> {
        let health = self.health_projection();
        let wda = health.capabilities.entries.get("wda")?;
        (self.0.platform == Platform::Ios && wda.availability != phone_use_protocol::Availability::Available).then(
            || {
                format!(
                    "WDA unavailable ({}): {}",
                    wda.constraints.get("phase").and_then(Value::as_str).unwrap_or("recovering"),
                    wda.reason.as_deref().unwrap_or("awaiting host health")
                )
            },
        )
    }
    pub fn subscribe(&self) -> watch::Receiver<DeviceState> {
        self.0.state.subscribe()
    }
    fn daemon(&self, state: &DeviceState) -> Value {
        json!({"state":{"state":state.state,"platform":self.0.platform,"message":state.message},"detail":state.detail,"busy":state.busy,"health":self.health_projection()})
    }
    pub fn snapshot(&self) -> Value {
        let state = self.state();
        let closed = self.0.cancel.is_cancelled();
        json!({
            "ready": !closed && state.ready(),
            "health": self.health_projection(),
            "daemon": if closed { json!("closed") } else { self.daemon(&state) },
            "setup": state.setup,
            "device": {"state":state.state,"message":state.message,"busy":state.busy,"busyReason":state.busy_reason,"detail":state.detail},
        })
    }
    pub async fn request(&self, request: Value, timeout: Duration, cancel: CancellationToken) -> Result<Value> {
        self.request_with_deadline(request, timeout, cancel, None).await
    }
    /// Names the session in this controller's log lines
    pub(crate) fn set_control_fence(&self, fence: phone_use_execution::control::ControlFence) {
        let _ = self.0.control_fence.set(fence);
    }
    pub fn set_log_session(&self, id: &str) {
        let _ = self.0.log_session.set(id.to_owned());
    }

    pub async fn request_with_deadline(
        &self,
        request: Value,
        timeout: Duration,
        cancel: CancellationToken,
        deadline: Option<phone_use_protocol::ActionDeadline>,
    ) -> Result<Value> {
        self.request_with_fence(request, timeout, cancel, &mut Dispatch { deadline, ..Default::default() }).await
    }
    /// Lease messages are relay metadata, never decoded from arbitrary command arguments.
    pub(crate) async fn task_lease(&self, active: bool) -> Result<bool> {
        let mut dispatch = Dispatch { task_lease: Some(active), input_blocked: true, ..Default::default() };
        let response =
            self.request_with_fence(Value::Null, Duration::from_secs(10), self.0.cancel.clone(), &mut dispatch).await?;
        Ok(response["kind"] == "text")
    }
    pub(crate) async fn request_with_fence(
        &self,
        request: Value,
        timeout: Duration,
        cancel: CancellationToken,
        dispatch: &mut Dispatch,
    ) -> Result<Value> {
        let deadline = dispatch.deadline;
        let lease = dispatch.lease.as_ref();
        let input_blocked = dispatch.input_blocked;
        let platform = label(self.0.platform);
        // A status/daemon read does not borrow input authority, even when its caller
        // carries a task's pre-recovery grant. The remote scope still forbids implicit input.
        let typed = serde_json::from_value::<phone_use_protocol::Request>(request.clone()).ok();
        let read_only = typed.as_ref().is_some_and(|r| !r.requires_control());
        let lease = lease.filter(|_| !read_only);
        let input_blocked = input_blocked || read_only;
        if self.0.cancel.is_cancelled() || cancel.is_cancelled() {
            bail!("{platform} session closed");
        }
        if let Some((health, age)) = self.health()
            && let Ok(typed) = serde_json::from_value::<phone_use_protocol::Request>(request.clone())
            && let Err(error) = phone_use_mcp::contract::check_capabilities(&typed, &health.capabilities, age)
        {
            let mut envelope = error.envelope(crate::mcp::CallTrace::capture().context.clone());
            if matches!(
                error.code,
                phone_use_protocol::ErrorCode::CapabilityUnavailable | phone_use_protocol::ErrorCode::CapabilityStale
            ) && let Some(reason) = self.wda_recovery()
            {
                envelope.message = reason;
            }
            return Ok(serde_json::to_value(phone_use_protocol::Response::execution_error(envelope))?);
        }
        // Status polling is answered from the last reported state, never from the device.
        if request["op"] == "daemon" {
            return Ok(json!({"kind":"text","text":self.daemon(&self.state()).to_string()}));
        }
        // The action deadline bounds dispatch, not completion: a call sent in time gets its full timeout.
        if deadline.is_some_and(|d| d.expired().unwrap_or(true)) {
            bail!("Action expired before dispatch; request was not sent");
        }
        #[allow(deprecated)] // fetch_update supports the workspace MSRV (Rust 1.88).
        let id = self
            .0
            .next
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_add(1))
            .map_err(|_| anyhow!("{platform} request ID limit reached"))?;
        let (sender, mut receiver) = oneshot::channel();
        // `timeoutMs` is the gateway's wait (the browser may abandon the call after it);
        // `lang` asks for English reply text, which the task loop and agents expect.
        let mut payload = json!({"deviceId":self.0.device_id,"request":request,"cancelReceipt":true,"timeoutMs":timeout.as_millis() as u64,"lang":"en","trace":crate::mcp::CallTrace::capture().context,"control":{"generation":lease.as_ref().map(|l|l.generation()),"owner":lease.as_ref().map(|l|format!("{:?}",l.owner())),"inputBlocked":input_blocked}});
        let started = std::time::Instant::now();
        if !input_blocked && dispatch.step.as_ref().is_some_and(|step| step.warm_window_reader) {
            payload["control"]["warmWindowReader"] = json!(true);
        }
        if let Some(guard) = dispatch.frame_guard {
            payload["control"]["frameGuard"] = json!(guard.to_string());
            if let Some(check) = &dispatch.app_check
                && request["op"] == "observe"
            {
                payload["control"]["probeForeground"] = json!(true);
                if let Some(label) = check.label {
                    payload["control"]["navigationLabel"] = json!(label);
                } else if check.calculator && input_blocked {
                    payload["control"]["calculatorPanel"] = json!(true);
                    if check.calculator_preview {
                        payload["control"]["calculatorPreview"] = json!(true);
                    }
                }
            }
            // A task read has no input lease. Bind the reference to the observed
            // control generation without granting it any input privileges.
            payload["control"]["frameGeneration"] = json!(self.0.control_fence.get().map(|f| f.snapshot().generation));
        }
        let image = dispatch.frame_guard.zip(dispatch.early_image.take()).map(|(guard, sender)| {
            payload["control"]["earlyImage"] = json!(true);
            ImagePart::Waiting(guard, sender)
        });
        // Count dispatch attempts before waiting: a cancelled caller may finish while its queued worker unwinds.
        let _ = crate::mcp::CALL_TRACE.try_with(|trace| trace.requests.fetch_add(1, Ordering::Relaxed));
        let op = typed
            .as_ref()
            .and_then(|r| serde_json::to_value(r).ok())
            .and_then(|v| v["op"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "unknown".into());
        let operation = async {
            let slot = self.0.outbound.reserve().await.map_err(|_| anyhow!("{platform} relay closed"))?;
            let mut pending = self.0.pending.lock().await;
            if pending.len() >= MAX_PENDING {
                bail!("{platform} command queue full");
            }
            if let Some(lease) = &lease {
                lease.check().map_err(|_| anyhow!("Control revoked before relay send"))?;
            }
            if let Some(active) = dispatch.task_lease {
                payload["taskLease"] = active.into();
            }
            if let Some(deadline) = deadline {
                // The permit may have taken most of the budget. Never transmit a host-local
                // monotonic timestamp to another machine. An additional UTC ceiling accounts
                // for time spent in the writer queue and on the wire when clocks are in sync.
                let remaining = deadline.wire_ns().saturating_sub(phone_use_protocol::monotonic_ns()?) / 1_000_000;
                if remaining == 0 {
                    bail!("Action expired before dispatch; request was not sent");
                }
                payload["remainingMs"] = remaining.into();
                payload["expiresAtMs"] = (chrono::Utc::now().timestamp_millis() + remaining as i64).into();
            }
            let frame = Frame::json(relay::REQUEST, id, &payload);
            if deadline.is_some_and(|d| d.expired().unwrap_or(true)) {
                bail!("Action expired before dispatch; request was not sent");
            }
            // Register the waiter at the actual send, never while queued for a slot.
            let entry =
                PendingCall { image, sender, request: typed, step: dispatch.step.clone(), read: dispatch.read.clone() };
            let send = || {
                // A scene change can arrive before the read reply (or during OCR).
                // Latch it at admission, never on an input request or a shared read.
                if let Some(guard) = dispatch.frame_guard
                    && matches!(request["op"].as_str(), Some("observe" | "screenshot"))
                {
                    *self.frame_watch() = Some(FrameWatch { read: id, guard, changed: CancellationToken::new() });
                }
                pending.insert(id, entry);
                slot.send(frame);
            };
            if let Some(step) = &dispatch.step {
                if !step.submit(send) {
                    bail!("Task goal changed before relay send");
                }
            } else {
                send();
            }
            drop(pending);
            dispatch.sent = true;
            if let Some(lease) = &lease {
                let revoked = lease.cancellation();
                tokio::select! {
                    result = &mut receiver => return result.map_err(|_| anyhow!("Device response interrupted; sent action is not retried")),
                    () = revoked.cancelled() => {
                        let _ = self.0.outbound.send(Frame::json(relay::CANCEL, id, &Value::Null)).await;
                    }
                }
            }
            (&mut receiver).await.map_err(|_| anyhow!("Device response interrupted; sent action is not retried"))
        };
        let mut result = tokio::select! {biased;
            _=self.0.cancel.cancelled()=>Err(anyhow!("{platform} session closed")),
            _=cancel.cancelled()=>Err(anyhow!("{platform} command cancelled; sent actions are not retried")),
            result=tokio::time::timeout(timeout,operation)=>result.unwrap_or_else(|_|Err(anyhow!("Device request timeout; sent action is not retried"))),
        };
        // Receipt acceptance and cancellation retire the same pending entry.
        // If the receiver was ready when cancellation won select, the receipt
        // still settles the control fence and must not generate a second CANCEL.
        self.0.pending.lock().await.remove(&id);
        if result.is_err() && dispatch.sent {
            if let Ok(received) = receiver.try_recv() {
                result = Ok(received);
            } else {
                self.frame_watch().take_if(|w| w.read == id);
                let _ = self.0.outbound.try_send(Frame::json(relay::CANCEL, id, &Value::Null));
            }
        }
        // Negotiate on a read before allowing any guarded touch. Older peers
        // ignore control extensions, so a missing acknowledgement must fail closed.
        if let Some(guard) = dispatch.frame_guard
            && matches!(request["op"].as_str(), Some("observe" | "screenshot"))
            && let Ok(value) = &mut result
            && value["kind"] != "error"
        {
            if value.as_object_mut().and_then(|o| o.remove("frameGuard")) != Some(json!(guard.to_string())) {
                self.retire_read(id);
                bail!("WebUSB frame guard unavailable");
            }
            let app = value.as_object_mut().and_then(|o| o.remove("observedApp"));
            let row = value.as_object_mut().and_then(|o| o.remove("observedTarget"));
            let panel = value.as_object_mut().and_then(|o| o.remove("observedCalculator"));
            if cancel.is_cancelled() {
                self.retire_read(id);
            } else if let Some(check) = dispatch.app_check.take()
                && request["op"] == "observe"
                && value["kind"] == "text"
                && let Some(observed) = app.as_ref().and_then(Value::as_str).filter(|s| !s.is_empty())
                && self.frame_change(guard).is_some_and(|changed| !changed.is_cancelled())
            {
                let matched = observed == check.expected;
                let target = check.label.filter(|_| matched).and_then(|label| {
                    let element: phone_use_protocol::ElementData = serde_json::from_value(row?).ok()?;
                    element.label.eq_ignore_ascii_case(label).then_some(element)
                });
                let calculator = panel
                    .filter(|p| {
                        matched
                            && check.calculator
                            && check.label.is_none()
                            && p["keys"].as_array().is_some_and(|keys| (12..=13).contains(&keys.len()))
                    })
                    .and_then(|mut p| {
                        let context = p.as_object_mut()?.remove("context")?;
                        let stamp = u64::from_str_radix(context.as_str().filter(|s| s.len() == 16)?, 16).ok()?;
                        Some((stamp, serde_json::from_value(p).ok()?))
                    });
                let _ = check.verified.send(AppProof { matched, target, calculator });
            }
        }
        // Timing per device call, for "why is it slow": the op, how long the browser took, what came back (the
        // kind and the image size; an error's text, which is the executor's own, shortened)
        let (outcome, detail) = safe_request_log_detail(&result);
        // the browser says how long it worked on the request: the rest of the round trip is the network (gateway ⇄
        // browser, both ways) and the page's event loop
        let total = started.elapsed().as_millis() as u64;
        let split = match result.as_ref().ok().and_then(|v| v["browserMs"].as_f64()) {
            Some(b) if b >= 0.0 => {
                let b = (b as u64).min(total);
                format!(" browser_ms={b} net_ms={}", total - b)
            }
            _ => String::new(),
        };
        // the page's own account of the rest: how long the request waited there before it started, and how long
        // its previous result took to leave the page (its upload)
        let page_ms = |key: &str| result.as_ref().ok().and_then(|v| v[key].as_f64()).filter(|ms| *ms >= 0.0);
        let split = match (page_ms("queueMs"), page_ms("prevUploadMs")) {
            (None, None) => split,
            (queue, upload) => format!(
                "{split}{}{}",
                queue.map_or_else(String::new, |q| format!(" queue_ms={}", q as u64)),
                upload.map_or_else(String::new, |u| format!(" prev_upload_ms={}", u as u64)),
            ),
        };
        // the MCP tool call this request answers, when there is one: it counts its own requests
        let call = crate::mcp::CALL_TRACE
            .try_with(|trace| {
                trace.device_ms.fetch_add(total, Ordering::Relaxed);
                format!(
                    " call={} trace={} operation={}",
                    trace.call, trace.context.trace_id, trace.context.operation_id
                )
            })
            .unwrap_or_default();
        eprintln!(
            "{} event=device_request session={} device={} op={op} id={id}{call} result={outcome} duration_ms={total}{split}{detail}",
            chrono::Utc::now().to_rfc3339(),
            self.0.log_session.get().map_or("-", String::as_str),
            platform,
        );
        result
    }
    /// Frame 20 is provisional: only a pending, negotiated read may feed the
    /// task's local image processor. Do not publish a preview or a receipt here.
    pub(crate) async fn handle_image(&self, frame: Frame) -> Result<()> {
        let id = frame.request_id;
        if frame.kind != relay::OBSERVATION_IMAGE
            || id == 0
            || id >= self.0.next.load(Ordering::SeqCst)
            || frame.payload.len() > MAX_PAYLOAD
        {
            bail!("Invalid observation part");
        }
        let mut pending = self.0.pending.lock().await;
        let Some(call) = pending.get_mut(&id) else { return Ok(()) };
        let Some(ImagePart::Waiting(guard, _)) = &call.image else { bail!("Unexpected observation part") };
        let envelope: Value = serde_json::from_slice(&frame.payload)?;
        if envelope["deviceId"] != self.0.device_id || envelope["frameGuard"] != guard.to_string() {
            bail!("Mismatched observation part");
        }
        let image: Value = serde_json::from_str(envelope["text"].as_str().unwrap_or_default())
            .map_err(|_| anyhow!("Invalid observation part"))?;
        if image["deviceId"] != self.0.device_id
            || !image["caption"].is_string()
            || !image["coordinateMapping"].is_object()
            || !image["imageBase64"].is_string()
        {
            bail!("Invalid observation metadata");
        }
        let image = Arc::new(crate::model::Observation::from_value(image));
        let bytes = image.jpeg.as_deref().ok_or_else(|| anyhow!("Invalid observation encoding"))?;
        crate::ocr::image_dimensions(image.value["imageBase64"].as_str().unwrap_or_default(), Some(bytes))
            .map_err(|_| anyhow!("Invalid observation dimensions"))?;
        let Some(ImagePart::Waiting(_, notify)) = call.image.replace(ImagePart::Received(image.clone())) else {
            unreachable!()
        };
        drop(pending);
        let _ = notify.send(image);
        Ok(())
    }

    /// A frame 15 result. Results must name this device, answer an issued call and parse
    /// as a native response; late results for retired calls are dropped.
    pub async fn handle_result(&self, frame: Frame) -> Result<()> {
        let platform = label(self.0.platform);
        if frame.kind != relay::RESULT
            || frame.request_id == 0
            || frame.request_id >= self.0.next.load(Ordering::SeqCst)
            || frame.payload.len() > MAX_PAYLOAD
        {
            bail!("Invalid {platform} response");
        }
        let value: Value = serde_json::from_slice(&frame.payload)?;
        if value["deviceId"] != self.0.device_id
            || !matches!(value["result"]["kind"].as_str(), Some("image" | "text" | "error"))
        {
            bail!("{platform} response identity or type mismatch");
        }
        let _: phone_use_protocol::Response = serde_json::from_value(value["result"].clone())?;
        let mut result = value["result"].clone();
        result.as_object_mut().unwrap().remove("deliveryInferred");
        let mut pending = self.0.pending.lock().await;
        if let Some(call) = pending.remove(&frame.request_id) {
            if let Some(step) = &call.step {
                step.check_wire_receipt(&mut result);
            }
            phone_use_protocol::DeliveryFacts::normalize(&mut result);
            if let Some(ImagePart::Received(image)) = call.image
                && result["kind"] != "error"
            {
                let mut body: Value = serde_json::from_str(result["text"].as_str().unwrap_or_default())
                    .map_err(|_| anyhow!("Invalid observation completion"))?;
                if body.get("imageBase64") != Some(&Value::Null)
                    || ["deviceId", "caption", "geometry", "coordinateMapping"]
                        .iter()
                        .any(|&k| body[k] != image.value[k])
                    || frame.payload.len() + image.value["imageBase64"].as_str().map_or(0, str::len) > MAX_PAYLOAD
                {
                    bail!("Mismatched observation completion");
                }
                body["imageBase64"] = image.value["imageBase64"].clone();
                result["text"] = body.to_string().into();
            }
            let ios = self.0.platform == Platform::Ios;
            if let Some(request) = &call.request {
                if ios && matches!(request, phone_use_protocol::Request::TypeText { .. }) {
                    crate::error::normalize_legacy_typing_failure(&mut result);
                }
                if let Some(step) = call.step {
                    step.record_reply(request, &result, ios);
                }
                if let Some(read) = call.read {
                    read.record(request, &result, ios);
                }
            }
            let _ = call.sender.send(result);
        }
        Ok(())
    }
    /// A frame 17 device event: `{"deviceId", "event": {"type": ...}}`. Unknown event types
    /// are ignored so newer browsers keep working; malformed known events are protocol errors.
    pub fn handle_event(&self, frame: &Frame) -> Result<()> {
        if frame.kind != relay::EVENT || frame.payload.len() > MAX_EVENT {
            bail!("Invalid device event");
        }
        let value: Value = serde_json::from_slice(&frame.payload)?;
        if value["deviceId"] != self.0.device_id {
            bail!("Device event identity mismatch");
        }
        let event = &value["event"];
        let state_token = |v: &Value| {
            v.as_str()
                .filter(|s| (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
                .map(str::to_owned)
                .ok_or_else(|| anyhow!("Invalid device event"))
        };
        let detail = |v: &Value| match v {
            Value::Null => Ok(Value::Null),
            Value::Object(_) => Ok(v.clone()),
            _ => Err(anyhow!("Invalid device event")),
        };
        match event["type"].as_str() {
            Some("scene_changed") => {
                let read = event["readId"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|&id| id != 0)
                    .ok_or_else(|| anyhow!("Invalid scene change"))?;
                // IDs never repeat on this authenticated relay. This is only a
                // wake-up for read-only work, not a cancellation of the task.
                if let Some(w) = self.frame_watch().as_ref().filter(|w| w.read == read) {
                    w.changed.cancel();
                }
            }
            Some("health_updated") => {
                let incoming: phone_use_protocol::HealthSnapshot = serde_json::from_value(event["snapshot"].clone())
                    .map_err(|_| anyhow!("Invalid health snapshot"))?;
                if incoming.device_epoch != incoming.capabilities.device_epoch {
                    bail!("Invalid health epoch");
                }
                let mut current = self.0.health.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let previous_wda = current.as_ref().and_then(|(h, _)| h.capabilities.entries.get("wda")).cloned();
                let accepted = match current.as_mut() {
                    Some((health, at)) => {
                        let accepted = health.accept_full(incoming.clone());
                        if accepted {
                            *at = std::time::Instant::now();
                        }
                        accepted
                    }
                    None => {
                        *current = Some((incoming.clone(), std::time::Instant::now()));
                        true
                    }
                };
                if accepted && let Some(wda) = incoming.capabilities.entries.get("wda") {
                    let changed_runner = previous_wda
                        .as_ref()
                        .is_some_and(|old| old.constraints.get("generation") != wda.constraints.get("generation"));
                    let lost = previous_wda.as_ref().is_some_and(|old| {
                        old.availability == phone_use_protocol::Availability::Available
                            && old.availability != wda.availability
                    });
                    if (lost || changed_runner)
                        && let Some(fence) = self.0.control_fence.get()
                    {
                        fence.backend_lost();
                    }
                    let phase = wda.constraints.get("phase").and_then(Value::as_str).unwrap_or("recovering");
                    self.0.state.send_modify(|s| {
                        s.detail = json!({"supervisor":wda.constraints,"healthRevision":incoming.revision});
                        // Supervisor health refines an established browser session; it cannot establish one.
                        if !s.was_ready && !matches!(phase, "failed" | "needs_human") {
                            return;
                        }
                        s.state = if wda.availability == phone_use_protocol::Availability::Available {
                            "ready"
                        } else if matches!(phase, "failed" | "needs_human") {
                            phase
                        } else {
                            "degraded"
                        }
                        .into();
                        s.was_ready |= s.ready();
                        s.message = wda.reason.clone();
                    });
                }
            }
            Some("ready") => {
                let detail = detail(&event["detail"])?;
                self.0.state.send_modify(|s| {
                    s.state = "ready".into();
                    s.was_ready = true;
                    s.message = None;
                    if !detail.is_null() {
                        s.detail = detail;
                    }
                });
            }
            Some("state") => {
                let state = state_token(&event["state"])?;
                let detail = detail(&event["detail"])?;
                let message = short_text(&event["message"], 500);
                self.0.state.send_modify(|s| {
                    s.was_ready |= state == "ready";
                    s.state = state;
                    s.message = message;
                    if !detail.is_null() {
                        s.detail = detail;
                    }
                });
            }
            Some("setup") => {
                let state = event["state"]
                    .as_str()
                    .filter(|s| ["idle", "running", "complete", "failed"].contains(s))
                    .ok_or_else(|| anyhow!("Invalid device event"))?;
                let transcript = match &event["transcript"] {
                    Value::Null => None,
                    Value::String(t) => Some(tail(t, MAX_TRANSCRIPT)),
                    _ => bail!("Invalid device event"),
                };
                let progress = match &event["progress"] {
                    Value::Null => Value::Null,
                    Value::Number(n) if n.as_f64().is_some_and(|p| (0.0..=1.0).contains(&p)) => {
                        event["progress"].clone()
                    }
                    _ => bail!("Invalid device event"),
                };
                let step = short_text(&event["step"], 200);
                self.0.state.send_modify(|s| {
                    let transcript = transcript.unwrap_or_else(|| s.setup["transcript"].as_str().unwrap_or("").to_owned());
                    let exit_code = match state {
                        "complete" => json!(0),
                        "failed" => json!(1),
                        _ => Value::Null,
                    };
                    s.setup = json!({"state":state,"transcript":transcript,"exitCode":exit_code,"progress":progress,"step":step});
                });
            }
            Some("busy") => {
                let busy = event["busy"].as_bool().ok_or_else(|| anyhow!("Invalid device event"))?;
                let reason = short_text(&event["reason"], 200);
                self.0.state.send_modify(|s| {
                    s.busy = busy;
                    s.busy_reason = if busy { reason } else { None };
                });
            }
            Some(_) => {}
            None => bail!("Invalid device event"),
        }
        Ok(())
    }
    pub async fn close(&self) {
        self.0.cancel.cancel();
        self.0.pending.lock().await.clear();
        self.0.state.send_modify(|s| {
            s.state = "closed".into();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn controller(platform: Platform) -> (BrowserController, mpsc::Receiver<Frame>) {
        let (tx, rx) = mpsc::channel(16);
        (BrowserController::new(platform, "android:ABC".into(), tx, CancellationToken::new()), rx)
    }
    #[tokio::test]
    async fn early_image_is_provisional_single_use_and_requires_matching_completion() {
        let (c, mut outbound) = controller(Platform::Ios);
        let guard = uuid::Uuid::new_v4();
        let (tx, mut rx) = oneshot::channel();
        let mut dispatch = Dispatch { frame_guard: Some(guard), early_image: Some(tx), ..Default::default() };
        let request = c.request_with_fence(
            json!({"op":"observe","limit":80,"snapshot_timeout_ms":1000}),
            Duration::from_secs(3),
            CancellationToken::new(),
            &mut dispatch,
        );
        tokio::pin!(request);
        assert!(futures_util::poll!(&mut request).is_pending());
        let sent = outbound.try_recv().unwrap();
        assert_eq!(sent.value().unwrap()["control"]["earlyImage"], true);
        let device = "android:ABC";
        let mut image = json!({"deviceId":device,"caption":"test", "imageBase64":crate::gateway::boundary_tests::test_jpeg(),
            "coordinateMapping":{"offsetX":0,"offsetY":0,"scaleX":1,"scaleY":1}});
        let part = |id: uuid::Uuid, image: &Value| {
            Frame::json(
                relay::OBSERVATION_IMAGE,
                sent.request_id,
                &json!({"deviceId":device,"frameGuard":id.to_string(),"text":image.to_string()}),
            )
        };
        assert!(c.handle_image(part(uuid::Uuid::new_v4(), &image)).await.is_err());
        assert!(rx.try_recv().is_err());
        c.handle_image(part(guard, &image)).await.unwrap();
        assert!(rx.await.unwrap().jpeg.is_some());
        assert!(c.handle_image(part(guard, &image)).await.is_err());
        assert!(futures_util::poll!(&mut request).is_pending());
        image["imageBase64"] = Value::Null;
        image["coordinateMapping"]["offsetX"] = json!(9);
        let result = json!({"kind":"text","frameGuard":guard.to_string(),"text":image.to_string()});
        assert!(
            c.handle_result(Frame::json(relay::RESULT, sent.request_id, &json!({"deviceId":device,"result":result})))
                .await
                .is_err()
        );
        assert!(request.await.is_err());
        // A delayed image for the retired ID is ignored, not rebound.
        c.handle_image(part(guard, &image)).await.unwrap();
    }

    #[test]
    fn scene_notifications_are_latched_and_bound_to_one_read() {
        let (c, mut outbound) = controller(Platform::Ios);
        let guard = uuid::Uuid::new_v4();
        let changed = |id| event(json!({"type":"scene_changed", "readId":id}));
        *c.frame_watch() = Some(FrameWatch { read: 3, guard, changed: CancellationToken::new() });
        assert!(c.handle_event(&changed(0)).is_err());
        c.handle_event(&changed(2)).unwrap();
        assert!(!c.frame_change(guard).unwrap().is_cancelled());
        assert!(c.frame_change(uuid::Uuid::new_v4()).is_none());
        c.handle_event(&changed(3)).unwrap();
        c.handle_event(&changed(3)).unwrap();
        assert!(c.frame_change(guard).unwrap().is_cancelled());
        assert!(outbound.try_recv().is_err());
        c.end_frame_watch();
        assert_eq!(outbound.try_recv().unwrap().request_id, 3);
        c.handle_event(&changed(3)).unwrap();
        assert!(c.frame_change(guard).is_none());
    }
    #[tokio::test]
    async fn expired_tap_cannot_enter_a_backpressured_relay() {
        let (tx, mut rx) = mpsc::channel(1);
        let permit = tx.reserve().await.unwrap();
        let c = BrowserController::new(Platform::Android, "android:ABC".into(), tx.clone(), CancellationToken::new());
        let deadline =
            phone_use_protocol::ActionDeadline::parse(json!(phone_use_protocol::monotonic_ns().unwrap() + 60_000_000))
                .unwrap();
        let work = c.request_with_deadline(
            json!({"op":"tap","x":1,"y":2}),
            Duration::from_secs(2),
            CancellationToken::new(),
            Some(deadline),
        );
        tokio::pin!(work);
        assert!(futures_util::poll!(&mut work).is_pending());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(deadline.expired().unwrap());
        drop(permit);
        assert!(work.await.unwrap_err().to_string().contains("expired"));
        assert!(rx.try_recv().is_err(), "expired tap submitted after reserve");
        assert!(c.0.pending.lock().await.is_empty());
    }
    fn event(value: Value) -> Frame {
        Frame::json(relay::EVENT, 0, &json!({"deviceId":"android:ABC","event":value}))
    }
    #[tokio::test]
    async fn supervisor_health_cannot_establish_initial_browser_readiness() {
        use phone_use_execution::wda_supervisor::Supervisor;
        let (c, _) = controller(Platform::Ios);
        c.handle_event(&event(json!({"type":"state","state":"pairing","message":"Tap Trust"}))).unwrap();
        let mut supervisor = Supervisor::default();
        supervisor.begin_launch(tokio::time::Instant::now());
        supervisor.ready(tokio::time::Instant::now());
        for phase in ["ready", "recovering", "ready"] {
            if phase == "recovering" {
                supervisor.lost(tokio::time::Instant::now(), "runner exited");
            } else {
                supervisor.ready(tokio::time::Instant::now());
            }
            c.handle_event(&event(json!({"type":"health_updated","snapshot":supervisor.health(9)}))).unwrap();
            assert!(!c.snapshot()["ready"].as_bool().unwrap());
            assert!(!c.state().was_ready);
            assert_eq!(c.state().state, "pairing");
            assert_eq!(c.state().message.as_deref(), Some("Tap Trust"));
        }
        c.handle_event(&event(json!({"type":"ready"}))).unwrap();
        assert!(c.state().was_ready);
        assert_eq!(c.snapshot()["ready"], true);
    }

    #[tokio::test]
    async fn supervisor_health_rejects_stale_ready_retires_grants_and_keeps_status_readable() {
        use phone_use_execution::{
            control::{ControlFence, Owner},
            wda_supervisor::Supervisor,
        };
        let (c, mut rx) = controller(Platform::Ios);
        c.handle_event(&event(json!({"type":"ready"}))).unwrap();
        let fence = ControlFence::default();
        c.set_control_fence(fence.clone());
        let grant = fence.lease(Owner::Actor).unwrap();
        let old_observation = fence.observation();
        let mut supervisor = Supervisor::default();
        supervisor.begin_launch(tokio::time::Instant::now());
        supervisor.ready(tokio::time::Instant::now());
        let ready = supervisor.health(9);
        c.handle_event(&event(json!({"type":"health_updated","snapshot":ready}))).unwrap();
        assert!(c.snapshot()["ready"].as_bool().unwrap());
        supervisor.lost(tokio::time::Instant::now(), "runner exited");
        c.handle_event(&event(json!({"type":"health_updated","snapshot":supervisor.health(9)}))).unwrap();
        assert_eq!(c.snapshot()["ready"], false);
        assert!(grant.current());
        assert!(grant.check().is_err());
        assert!(!old_observation.observed());
        c.handle_event(&event(json!({"type":"health_updated","snapshot":ready}))).unwrap();
        assert_eq!(c.snapshot()["ready"], false, "late Ready cannot overwrite Recovering");
        let denied =
            c.request(json!({"op":"tap","x":1,"y":1}), Duration::from_secs(1), CancellationToken::new()).await.unwrap();
        assert_eq!(denied["failure"]["delivery"], "not_sent");
        assert!(rx.try_recv().is_err());
        let status = c.request(json!({"op":"daemon"}), Duration::from_secs(1), CancellationToken::new()).await.unwrap();
        let state: Value = serde_json::from_str(status["text"].as_str().unwrap()).unwrap();
        assert_eq!(state["health"]["capabilities"]["entries"]["wda"]["constraints"]["phase"], "recovering");
        supervisor.begin_launch(tokio::time::Instant::now() + Duration::from_secs(1));
        supervisor.ready(tokio::time::Instant::now());
        c.handle_event(&event(json!({"type":"health_updated","snapshot":supervisor.health(9)}))).unwrap();
        assert_eq!(c.snapshot()["ready"], true);
        assert!(fence.lease(Owner::Actor).is_err(), "healthy does not reconcile old input");
        assert!(fence.observation().observed());
        assert!(fence.lease(Owner::Actor).is_ok());
    }

    #[tokio::test]
    async fn m1_full_health_snapshots_reject_old_revisions_and_recheck_before_send() {
        use phone_use_protocol::{Availability, CapabilityState, HealthSnapshot, Support};
        let (c, mut rx) = controller(Platform::Android);
        assert_eq!(c.snapshot()["health"]["transport"], "unknown");
        let mut health = HealthSnapshot {
            device_epoch: 7,
            revision: 2,
            transport: Availability::Available,
            device: Availability::Available,
            ..Default::default()
        };
        health.capabilities.device_epoch = 7;
        health.capabilities.revision = 2;
        for id in ["screenshot", "coordinate_input"] {
            health.capabilities.entries.insert(
                id.into(),
                CapabilityState {
                    support: Support::Native,
                    availability: Availability::Available,
                    ..Default::default()
                },
            );
        }
        c.handle_event(&event(json!({"type":"health_updated","snapshot":health}))).unwrap();
        let mut old = health.clone();
        old.revision = 1;
        c.handle_event(&event(json!({"type":"health_updated","snapshot":old}))).unwrap();
        assert_eq!(c.snapshot()["health"]["revision"], 2);
        old = health.clone();
        old.device_epoch = 6;
        old.capabilities.device_epoch = 6;
        old.revision = 9;
        c.handle_event(&event(json!({"type":"health_updated","snapshot":old}))).unwrap();
        assert_eq!(c.snapshot()["health"]["deviceEpoch"], 7);
        c.0.health.lock().unwrap().as_mut().unwrap().1 = std::time::Instant::now() - Duration::from_secs(11);
        assert_eq!(c.snapshot()["health"]["capabilities"]["entries"]["screenshot"]["availability"], "stale");
        assert_eq!(c.snapshot()["ready"], false);
        let response =
            c.request(json!({"op":"tap","x":1,"y":2}), Duration::from_secs(1), CancellationToken::new()).await.unwrap();
        assert_eq!(response["error"]["code"], "CAPABILITY_STALE");
        assert_eq!(response["failure"]["delivery"], "not_sent");
        health.revision = 3;
        health.capabilities.revision = 3;
        health.capabilities.entries.get_mut("coordinate_input").unwrap().support = Support::Unsupported;
        c.handle_event(&event(json!({"type":"health_updated","snapshot":health}))).unwrap();
        let response =
            c.request(json!({"op":"tap","x":1,"y":2}), Duration::from_secs(1), CancellationToken::new()).await.unwrap();
        assert_eq!(response["error"]["code"], "UNSUPPORTED_CAPABILITY");
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn p0b_initial_terminal_wda_health_is_visible_before_first_ready() {
        let (c, _) = controller(Platform::Ios);
        for phase in ["failed", "needs_human"] {
            let mut h = phone_use_execution::wda_supervisor::Supervisor::default().health(9);
            h.revision = if phase == "failed" { 2 } else { 3 };
            h.capabilities.revision = h.revision;
            let wda = h.capabilities.entries.get_mut("wda").unwrap();
            wda.constraints.insert("phase".into(), phase.into());
            wda.reason = Some("runner requires attention".into());
            c.handle_event(&event(json!({"type":"health_updated","snapshot":h}))).unwrap();
            assert_eq!(c.state().state, phase);
            assert_eq!(c.state().message.as_deref(), Some("runner requires attention"));
            assert!(!c.state().was_ready);
        }
    }

    #[test]
    fn m1_log_formatter_never_writes_sdk_errors_or_payload_content() {
        for secret in ["token_SECRET", "password_SECRET", "approvalToken_SECRET", "type_text_SECRET"] {
            for value in [
                Ok(json!({"kind":"error","message":secret,"timing":secret})),
                Ok(json!({"kind":"text","text":secret})),
                Err(anyhow!(secret.to_owned())),
            ] {
                let (state, detail) = safe_request_log_detail(&value);
                assert!(!format!("{state} {detail}").contains(secret));
            }
        }
    }
    #[tokio::test]
    async fn responses_bind_to_identity_and_id_and_use_native_response_types() {
        let (c, mut rx) = controller(Platform::Android);
        let copy = c.clone();
        let task = tokio::spawn(async move {
            copy.request(json!({"op":"press_button","button":"home"}), Duration::from_secs(1), CancellationToken::new())
                .await
        });
        let frame = rx.recv().await.unwrap();
        assert_eq!(frame.kind, relay::REQUEST);
        let sent: Value = serde_json::from_slice(&frame.payload).unwrap();
        assert_eq!(sent["request"]["op"], "press_button");
        assert!(sent["timeoutMs"].as_u64().unwrap() <= 1000);
        assert_eq!(sent["lang"], "en");
        let bad = |device: &str, result: Value| {
            Frame::json(relay::RESULT, frame.request_id, &json!({"deviceId":device,"result":result}))
        };
        assert!(c.handle_result(bad("android:OTHER", json!({"kind":"text","text":"ok"}))).await.is_err());
        assert!(c.handle_result(bad("android:ABC", json!({"kind":"image"}))).await.is_err());
        c.handle_result(bad("android:ABC", json!({"kind":"text","text":"ok"}))).await.unwrap();
        assert_eq!(task.await.unwrap().unwrap()["text"], "ok");
        // Late duplicates are ignored, never treated as new commands.
        c.handle_result(bad("android:ABC", json!({"kind":"text","text":"late"}))).await.unwrap();
        assert!(c.0.pending.lock().await.is_empty());
        // Results for IDs never issued are protocol errors.
        let unissued = Frame::json(
            relay::RESULT,
            frame.request_id + 5,
            &json!({"deviceId":"android:ABC","result":{"kind":"text","text":"x"}}),
        );
        assert!(c.handle_result(unissued).await.is_err());
    }
    #[tokio::test]
    async fn cancellation_and_timeout_retire_requests_and_notify_browser_without_replay() {
        let (c, mut rx) = controller(Platform::Ios);
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let copy = c.clone();
        let task =
            tokio::spawn(async move { copy.request(json!({"op":"tap"}), Duration::from_secs(1), task_cancel).await });
        let sent = rx.recv().await.unwrap();
        cancel.cancel();
        assert!(task.await.unwrap().is_err());
        let retired = rx.recv().await.unwrap();
        assert_eq!(retired.kind, relay::CANCEL);
        assert_eq!(retired.request_id, sent.request_id);
        let copy = c.clone();
        let timed = tokio::spawn(async move {
            copy.request(json!({"op":"screenshot"}), Duration::from_millis(10), CancellationToken::new()).await
        });
        assert_eq!(rx.recv().await.unwrap().kind, relay::REQUEST);
        assert!(timed.await.unwrap().unwrap_err().to_string().contains("timeout"));
        assert_eq!(rx.recv().await.unwrap().kind, relay::CANCEL);
        assert!(c.0.pending.lock().await.is_empty());
        assert!(rx.try_recv().is_err());
        c.close().await;
        assert!(c.request(json!({"op":"tap"}), Duration::from_secs(1), CancellationToken::new()).await.is_err());
        assert_eq!(c.snapshot()["ready"], false);
    }
    #[tokio::test]
    async fn expired_deadline_is_never_sent() {
        let (c, mut rx) = controller(Platform::Ios);
        let deadline =
            phone_use_protocol::ActionDeadline::admit_at(phone_use_protocol::monotonic_ns().unwrap() - 31_000_000_000)
                .unwrap();
        let error = c
            .request_with_deadline(
                json!({"op":"tap"}),
                Duration::from_secs(1),
                CancellationToken::new(),
                Some(deadline),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("expired"));
        assert!(rx.try_recv().is_err());
    }
    #[tokio::test]
    async fn status_polling_does_not_touch_device_or_block_commands() {
        let (c, mut rx) = controller(Platform::Android);
        let result = c.request(json!({"op":"daemon"}), Duration::from_secs(1), CancellationToken::new()).await.unwrap();
        assert_eq!(serde_json::from_str::<Value>(result["text"].as_str().unwrap()).unwrap()["state"]["state"], "ready");
        assert!(rx.try_recv().is_err());
    }
    #[tokio::test]
    async fn readonly_status_ignores_a_revoked_input_grant() {
        use phone_use_execution::control::{ContactRelease, ControlFence, Owner};
        let (c, mut rx) = controller(Platform::Android);
        let fence = ControlFence::default();
        let lease = fence.lease(Owner::Actor).unwrap();
        fence.start(&lease).unwrap().finish(phone_use_protocol::Delivery::Unknown, ContactRelease::Unknown);
        let copy = c.clone();
        let call = tokio::spawn(async move {
            copy.request_with_fence(
                json!({"op":"status"}),
                Duration::from_secs(1),
                CancellationToken::new(),
                &mut Dispatch { lease: Some(lease), input_blocked: true, ..Default::default() },
            )
            .await
        });
        let frame = tokio::time::timeout(Duration::from_millis(100), rx.recv())
            .await
            .expect("read-only request must reach relay")
            .unwrap();
        let envelope: Value = serde_json::from_slice(&frame.payload).unwrap();
        assert_eq!(envelope["control"]["inputBlocked"], true);
        assert!(envelope["control"]["generation"].is_null());
        c.handle_result(Frame::json(
            relay::RESULT,
            frame.request_id,
            &json!({"deviceId":"android:ABC","result":{"kind":"text","text":"recovering"}}),
        ))
        .await
        .unwrap();
        assert_eq!(call.await.unwrap().unwrap()["text"], "recovering");
        assert_eq!(fence.snapshot().phase, phone_use_execution::control::ControlPhase::NeedsReconciliation);
    }
    #[tokio::test]
    async fn events_drive_readiness_setup_and_busy_for_browser_stacks() {
        let (c, _rx) = controller(Platform::Ios);
        assert_eq!(c.snapshot()["ready"], false);
        assert_eq!(c.snapshot()["setup"]["state"], "idle");
        c.handle_event(&event(json!({"type":"state","state":"pairing","message":"Trust this computer"}))).unwrap();
        assert_eq!(c.snapshot()["device"]["state"], "pairing");
        assert_eq!(c.snapshot()["daemon"]["state"]["message"], "Trust this computer");
        c.handle_event(&event(
            json!({"type":"setup","state":"running","transcript":"x".repeat(40_000),"progress":0.5,"step":"ddi"}),
        ))
        .unwrap();
        let setup = c.snapshot()["setup"].clone();
        assert_eq!(setup["state"], "running");
        assert_eq!(setup["transcript"].as_str().unwrap().len(), MAX_TRANSCRIPT);
        assert_eq!(setup["step"], "ddi");
        c.handle_event(&event(json!({"type":"setup","state":"complete"}))).unwrap();
        assert_eq!(c.snapshot()["setup"]["exitCode"], 0);
        assert_eq!(c.snapshot()["setup"]["transcript"].as_str().unwrap().len(), MAX_TRANSCRIPT, "transcript is kept");
        c.handle_event(&event(json!({"type":"ready","detail":{"model":"iPhone"}}))).unwrap();
        assert_eq!(c.snapshot()["ready"], true);
        assert_eq!(c.snapshot()["daemon"]["detail"]["model"], "iPhone");
        c.handle_event(&event(json!({"type":"busy","busy":true,"reason":"local user"}))).unwrap();
        assert_eq!(c.snapshot()["device"]["busy"], true);
        c.handle_event(&event(json!({"type":"state","state":"wda_starting"}))).unwrap();
        assert_eq!(c.snapshot()["ready"], false, "health reflects the current state");
        assert!(c.state().accepting(), "a transient state after ready keeps dispatching");
        let daemon = c.request(json!({"op":"daemon"}), Duration::from_secs(1), CancellationToken::new()).await.unwrap();
        assert!(daemon["text"].as_str().unwrap().contains("wda_starting"));
        c.handle_event(&event(json!({"type":"future-thing","x":1}))).unwrap();
        c.handle_event(&event(json!({"type":"state","state":"failed","message":"unplugged"}))).unwrap();
        assert_eq!(c.snapshot()["ready"], false);
        for bad in [
            json!({"type":"state","state":"Ready!"}),
            json!({"type":"setup","state":"weird"}),
            json!({"type":"setup","state":"running","progress":2}),
            json!({"type":"busy"}),
            json!({"type":"ready","detail":"x"}),
            json!({}),
        ] {
            assert!(c.handle_event(&event(bad.clone())).is_err(), "{bad}");
        }
        let foreign = Frame::json(relay::EVENT, 0, &json!({"deviceId":"other","event":{"type":"ready"}}));
        assert!(c.handle_event(&foreign).is_err());
    }
}
