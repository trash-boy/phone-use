//! Every platform executes in the authenticated browser tab that owns the USB device.
//! The gateway sends `ictl_protocol::Request` JSON (frame 14), the browser answers with an
//! `ictl_protocol::Response` (frame 15), and frame 16 retires a call the gateway gave up on.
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
    /// afterwards transient states (such as `wda_starting`) are informational, the browser
    /// answers requests itself, and only `failed` or `closed` stop dispatch.
    pub fn accepting(&self) -> bool {
        (self.ready() || self.state == "degraded")
            || (self.was_ready && !matches!(self.state.as_str(), "failed" | "closed"))
    }
}

#[derive(Clone)]
pub struct BrowserController(Arc<Inner>);
struct Inner {
    platform: Platform,
    device_id: String,
    outbound: mpsc::Sender<Frame>,
    next: AtomicU32,
    pending: Mutex<HashMap<u32, oneshot::Sender<Value>>>,
    state: watch::Sender<DeviceState>,
    cancel: CancellationToken,
    /// The session this controller serves, for its log lines
    log_session: std::sync::OnceLock<String>,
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
            pending: Mutex::new(HashMap::new()),
            state: watch::channel(initial).0,
            cancel,
            log_session: std::sync::OnceLock::new(),
        }))
    }
    pub fn platform(&self) -> Platform {
        self.0.platform
    }
    pub fn state(&self) -> DeviceState {
        self.0.state.borrow().clone()
    }
    pub fn subscribe(&self) -> watch::Receiver<DeviceState> {
        self.0.state.subscribe()
    }
    fn daemon(&self, state: &DeviceState) -> Value {
        json!({"state":{"state":state.state,"platform":self.0.platform,"message":state.message},"detail":state.detail,"busy":state.busy})
    }
    pub fn snapshot(&self) -> Value {
        let state = self.state();
        let closed = self.0.cancel.is_cancelled();
        json!({
            "ready": !closed && state.ready(),
            "daemon": if closed { json!("closed") } else { self.daemon(&state) },
            "setup": state.setup,
            "device": {"state":state.state,"message":state.message,"busy":state.busy,"busyReason":state.busy_reason,"detail":state.detail},
        })
    }
    pub async fn request(&self, request: Value, timeout: Duration, cancel: CancellationToken) -> Result<Value> {
        self.request_with_deadline(request, timeout, cancel, None).await
    }
    /// Names the session in this controller's log lines
    pub fn set_log_session(&self, id: &str) {
        let _ = self.0.log_session.set(id.to_owned());
    }

    pub async fn request_with_deadline(
        &self,
        request: Value,
        timeout: Duration,
        cancel: CancellationToken,
        deadline: Option<ictl_protocol::ActionDeadline>,
    ) -> Result<Value> {
        let platform = label(self.0.platform);
        if self.0.cancel.is_cancelled() || cancel.is_cancelled() {
            bail!("{platform} session closed");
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
        let (sender, receiver) = oneshot::channel();
        {
            let mut pending = self.0.pending.lock().await;
            if pending.len() >= MAX_PENDING {
                bail!("{platform} command queue full");
            }
            pending.insert(id, sender);
        }
        // `timeoutMs` is the gateway's wait (the browser may abandon the call after it);
        // `lang` asks for English reply text, which the task loop and agents expect.
        let payload =
            json!({"deviceId":self.0.device_id,"request":request,"timeoutMs":timeout.as_millis() as u64,"lang":"en"});
        let started = std::time::Instant::now();
        let op: String = request["op"].as_str().unwrap_or("?").chars().take(32).collect();
        let operation = async {
            self.0
                .outbound
                .send(Frame::json(relay::REQUEST, id, &payload))
                .await
                .map_err(|_| anyhow!("{platform} relay closed"))?;
            receiver.await.map_err(|_| anyhow!("Device response interrupted; sent action is not retried"))
        };
        let result = tokio::select! {biased;
            _=self.0.cancel.cancelled()=>Err(anyhow!("{platform} session closed")),
            _=cancel.cancelled()=>Err(anyhow!("{platform} command cancelled; sent actions are not retried")),
            result=tokio::time::timeout(timeout,operation)=>result.unwrap_or_else(|_|Err(anyhow!("Device request timeout; sent action is not retried"))),
        };
        self.0.pending.lock().await.remove(&id);
        if result.is_err() {
            let _ = self.0.outbound.try_send(Frame::json(relay::CANCEL, id, &Value::Null));
        }
        // Timing per device call, for "why is it slow": the op, how long the browser took, what came back (the
        // kind and the image size; an error's text, which is the executor's own, shortened)
        let (outcome, detail) = match &result {
            Ok(v) => {
                let kind = v["kind"].as_str().unwrap_or("?").to_owned();
                let detail = match kind.as_str() {
                    "image" => format!(" image_b64={}", v["jpeg_base64"].as_str().map_or(0, str::len)),
                    "error" => format!(
                        " error={:?}",
                        v["message"].as_str().unwrap_or("").chars().take(160).collect::<String>()
                    ),
                    _ => format!(" text_len={}", v["text"].as_str().map_or(0, str::len)),
                };
                // the executor's stage timings (`png=1x3412 ax=2x380`): names and milliseconds only
                let timing: String = v["timing"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '=' | ' '))
                    .take(300)
                    .collect();
                let detail = if timing.is_empty() { detail } else { format!("{detail} timing=\"{timing}\"") };
                (kind, detail)
            }
            Err(e) => {
                ("failed".to_owned(), format!(" error={:?}", e.to_string().chars().take(160).collect::<String>()))
            }
        };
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
                trace.requests.fetch_add(1, Ordering::Relaxed);
                trace.device_ms.fetch_add(total, Ordering::Relaxed);
                format!(" call={}", trace.call)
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
        let _: ictl_protocol::Response = serde_json::from_value(value["result"].clone())?;
        if let Some(sender) = self.0.pending.lock().await.remove(&frame.request_id) {
            let _ = sender.send(value["result"].clone());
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
    fn event(value: Value) -> Frame {
        Frame::json(relay::EVENT, 0, &json!({"deviceId":"android:ABC","event":value}))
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
            ictl_protocol::ActionDeadline::admit_at(ictl_protocol::monotonic_ns().unwrap() - 31_000_000_000).unwrap();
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
