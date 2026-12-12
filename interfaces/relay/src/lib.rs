//! An executor node: the phones on this computer, connected to a phone-use gateway the way the browser connects
//! them, so the gateway's MCP and HTTP API drive them like any other session.
//!
//! One device is one session: `POST /api/sessions` (the gateway's access token) gives a relay URL and a session
//! token; the WebSocket opened with them carries the relay's frames ([`phone_use_protocol::relay`]). The node says hello
//! (the device), then answers each request (an `phone_use_protocol::Request`) with a result (an `phone_use_protocol::Response`),
//! one at a time; a cancel signals and awaits core input cleanup; queued requests may be dropped. When the socket closes the gateway ends the session: staying
//! connected means a new session ([`Node::serve`] again).

use std::collections::VecDeque;
use std::future::Future;

use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use phone_use_protocol::Response;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use phone_use_protocol::relay::{CANCEL, ERROR, EVENT, Frame, HELLO, PING, PONG, REQUEST, RESULT};

/// A backend for one relay session. Futures need not be `Send` and run on the caller's executor.
///
/// A cancelled `handle` future is dropped, then `cancel` runs. Backends with asynchronous input
/// cleanup may return a cancellation handle from `prepare_cancellation`: the relay signals it and
/// drives the request to completion before releasing the device, keeping heartbeats live.
pub trait RelayBackend {
    /// The identity in `POST /api/sessions` and in the hello: `platform`, `serialNumber`, `vendorId`,
    /// `productId`, `productName`
    fn identity(&self) -> Value;
    /// The answer to one request (a request frame's `request`: JSON tagged by `op`)
    fn handle(&mut self, request: Value) -> impl Future<Output = Response>;
    /// Only daemon bridges need a second, device-local lease. Never accept a remote task token.
    fn supports_task_lease(&self) -> bool {
        false
    }
    fn task_lease(&mut self, _active: bool) -> impl Future<Output = Response> {
        std::future::ready(Response::error("Device-local leases are not supported"))
    }
    /// Called after a cancelled request future has been dropped (and when a session ends).
    /// Backends that own their connection in `handle` can rely on future drop to close it.
    fn cancel(&mut self) {}

    /// Core inputs must quiesce before another request or relay session can own the device.
    fn prepare_cancellation(&mut self) -> Option<phone_use_execution::context::CancelHandle> {
        None
    }

    /// Where the last request's time went (`screencap=1x1800 jpeg=1x60`), for the gateway's log
    fn take_timing(&mut self) -> String {
        String::new()
    }
}

/// Backwards-compatible name for the Android-direct node's original backend API.
pub use RelayBackend as Device;

pub async fn quiesce(
    cancel: Option<&phone_use_execution::context::CancelHandle>,
    work: impl Future<Output = Response>,
) {
    if let Some(cancel) = cancel {
        cancel.cancel();
    }
    let _ = work.await;
}
#[cfg(test)]
mod tests;

/// Where the gateway is and the access token that may create sessions on it
#[derive(Clone)]
pub struct Node {
    base: reqwest::Url,
    token: String,
    origin: String,
    http: reqwest::Client,
    secure: bool,
}

/// A session the gateway created for a device
#[derive(Debug)]
struct Created {
    id: String,
    device_id: String,
    token: String,
    relay_url: String,
}

impl Created {
    fn from_response(status: reqwest::StatusCode, body: Value) -> Result<Self> {
        let field = |k: &str| {
            body[k]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| anyhow!("the gateway's session has no {k} (HTTP {status})"))
        };
        Ok(Self {
            id: field("id")?,
            device_id: field("deviceId")?,
            token: field("token")?,
            relay_url: field("relayUrl")?,
        })
    }
    fn relay_request(&self, secure: bool) -> Result<tokio_tungstenite::tungstenite::http::Request<()>> {
        let mut url = reqwest::Url::parse(&self.relay_url).context("invalid relay URL")?;
        if secure && (!url.has_host() || !(url.scheme() == "wss" || (url.scheme() == "ws" && loopback(&url)))) {
            bail!("the relay must use WSS unless its host is loopback");
        }
        if secure && (!url.username().is_empty() || url.password().is_some()) {
            bail!("the relay URL must not contain credentials");
        }
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(key, _)| !key.eq_ignore_ascii_case("token") && !key.eq_ignore_ascii_case("approvalToken"))
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        url.set_query(None);
        if !pairs.is_empty() {
            url.query_pairs_mut().extend_pairs(pairs);
        }
        Ok(url.as_str().into_client_request()?)
    }
}

fn loopback(url: &reqwest::Url) -> bool {
    let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|a| a.is_loopback())
}

impl Node {
    /// `gateway`: its base URL (`https://host`); `origin`: one of its `ALLOWED_ORIGINS`, by default the
    /// gateway's own
    pub fn new(gateway: &str, token: &str, origin: Option<&str>) -> Result<Self> {
        Self::build(gateway, token, origin, false)
    }

    /// A credential-bearing daemon bridge: require HTTPS/WSS except on loopback, refuse URL
    /// credentials and redirects, and don't send requests through environment proxies.
    /// `new` retains the Android-direct node's existing transport configuration.
    pub fn new_secure(gateway: &str, token: &str, origin: Option<&str>) -> Result<Self> {
        Self::build(gateway, token, origin, true)
    }

    fn build(gateway: &str, token: &str, origin: Option<&str>, secure: bool) -> Result<Self> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut base = reqwest::Url::parse(gateway).with_context(|| format!("invalid gateway URL {gateway}"))?;
        if !["http", "https"].contains(&base.scheme()) || !base.has_host() {
            bail!("the gateway URL must be http(s)");
        }
        if secure && base.scheme() != "https" && !loopback(&base) {
            bail!("the gateway must use HTTPS unless its host is loopback");
        }
        if secure && (!base.username().is_empty() || base.password().is_some()) {
            bail!("the gateway URL must not contain credentials");
        }
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        let origin = origin.map_or_else(|| base.origin().ascii_serialization(), str::to_owned);
        let mut http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(20));
        if secure {
            http = http.no_proxy().redirect(reqwest::redirect::Policy::none());
        }
        Ok(Self { base, token: token.to_owned(), origin, http: http.build()?, secure })
    }

    async fn create(&self, identity: &Value) -> Result<Created> {
        let url = self.base.join("api/sessions")?;
        let reply = self
            .http
            .post(url.clone())
            .bearer_auth(&self.token)
            .header("origin", &self.origin)
            .json(&json!({"device": identity}))
            .send()
            .await
            .with_context(|| format!("can't reach the gateway at {url}"))?;
        let status = reply.status();
        let body: Value = reply.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            let message = body["error"].as_str().or(body["message"].as_str()).unwrap_or("").to_owned();
            bail!("the gateway refused the session ({status}): {message}");
        }
        Created::from_response(status, body)
    }

    /// One session for `device`, until the gateway or the device ends it (an error) or `stop` resolves (`Ok`)
    pub async fn serve<D: RelayBackend>(&self, device: &mut D, stop: impl Future<Output = ()>) -> Result<()> {
        let identity = device.identity();
        tokio::pin!(stop);
        let created = {
            let creating = self.create(&identity);
            tokio::pin!(creating);
            tokio::select! {
            r = &mut creating => r?,
            _ = &mut stop => {
                // A POST already sent may have created a session. Read its reply so it can be
                // deleted even if selection changes while registration is in flight.
                if let Ok(created) = creating.await { self.close(&created).await; }
                return Ok(());
            }
            }
        };
        eprintln!("phone-use-node: {} → session {}", created.device_id, created.id);
        let served = self.relay(device, identity, &created, &mut stop).await;
        device.cancel();
        {
            // the gateway keeps a session without its device for minutes, refusing the next one: end it now
            self.close(&created).await;
        }
        served
    }

    async fn close(&self, created: &Created) {
        if let Ok(url) = self.base.join(&format!("api/sessions/{}", created.id)) {
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                self.http.delete(url).bearer_auth(&created.token).header("origin", &self.origin).send(),
            )
            .await;
        }
    }

    async fn relay<D: RelayBackend>(
        &self,
        device: &mut D,
        identity: Value,
        created: &Created,
        stop: impl Future<Output = ()>,
    ) -> Result<()> {
        let mut request = created.relay_request(self.secure)?;
        request.headers_mut().insert("authorization", format!("Bearer {}", created.token).parse()?);
        request.headers_mut().insert("origin", self.origin.parse()?);
        tokio::pin!(stop);
        let (ws, _) = tokio::select! {
            _=&mut stop=>return Ok(()),
            r=tokio::time::timeout(std::time::Duration::from_secs(10),tokio_tungstenite::connect_async(request))=>r.context("Relay connection timed out")?,
        }
            .context("can't open the relay")?;
        let (sink, stream) = ws.split();
        self.relay_io(device, identity, created, &mut stop, sink, stream).await
    }

    async fn relay_io<D, S, R>(
        &self,
        device: &mut D,
        identity: Value,
        created: &Created,
        stop: impl Future<Output = ()>,
        sink: S,
        stream: R,
    ) -> Result<()>
    where
        D: RelayBackend,
        S: futures_util::Sink<Message> + Unpin,
        S::Error: std::error::Error + Send + Sync + 'static,
        R: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
    {
        relay_io(device, identity, &created.device_id, stop, sink, stream).await
    }
}

/// Serve the ordinary relay protocol through bounded in-memory byte channels.
/// No HTTP client, WebSocket, token or listener is created. Cancellation follows the
/// same cleanup rules as a network node. `device_id` is the canonical ID returned by
/// the gateway attachment, just as network nodes use the registration response.
pub async fn serve_in_process<D: RelayBackend>(
    device: &mut D,
    device_id: &str,
    outbound: tokio::sync::mpsc::Sender<Vec<u8>>,
    inbound: &mut tokio::sync::mpsc::Receiver<Vec<u8>>,
    stop: impl Future<Output = ()>,
) -> Result<()> {
    let identity = device.identity();
    let sink = Box::pin(futures_util::sink::unfold(outbound, |tx, message| async move {
        let Message::Binary(bytes) = message else {
            return Err(std::io::Error::other("Expected relay frame"));
        };
        tx.send(bytes.to_vec()).await.map_err(|_| std::io::Error::other("Relay closed"))?;
        Ok(tx)
    }));
    let stream = Box::pin(futures_util::stream::unfold(inbound, |rx| async {
        rx.recv().await.map(|bytes| (Ok(Message::Binary(bytes.into())), rx))
    }));
    let result = relay_io(device, identity, device_id, stop, sink, stream).await;
    device.cancel();
    result
}

// A stalled write must end the transport before the gateway's usual 45s
// device timeout. As in the gateway writer the bound includes the sink flush.
const WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

struct Outbound {
    message: Message,
    deadline: tokio::time::Instant,
    flushed: tokio::sync::oneshot::Sender<()>,
}

struct Outbox {
    frames: tokio::sync::mpsc::Sender<Outbound>,
    last_flush: Option<tokio::sync::oneshot::Receiver<()>>,
}

impl Outbox {
    fn write(&mut self, message: Message) -> Result<()> {
        let deadline = tokio::time::Instant::now() + WRITE_TIMEOUT;
        let (flushed, done) = tokio::sync::oneshot::channel();
        self.frames
            .try_send(Outbound { message, deadline, flushed })
            .map_err(|_| anyhow!("Relay output queue full or closed"))?;
        // The writer is FIFO. Acknowledging the newest frame covers earlier
        // frames too, including receipts queued while a write was blocked.
        self.last_flush = Some(done);
        Ok(())
    }

    fn send(&mut self, frame: Frame) -> Result<()> {
        self.write(Message::Binary(frame.encode()?.into()))
    }

    async fn flushed(&mut self) -> Result<()> {
        // Re-entering select after a read must keep waiting for this flush.
        if let Some(done) = &mut self.last_flush {
            done.await.context("Relay writer stopped")?;
            self.last_flush = None;
        }
        Ok(())
    }
}

async fn relay_io<D, S, R>(
    device: &mut D,
    identity: Value,
    device_id: &str,
    stop: impl Future<Output = ()>,
    mut sink: S,
    mut stream: R,
) -> Result<()>
where
    D: RelayBackend,
    S: futures_util::Sink<Message> + Unpin,
    S::Error: std::error::Error + Send + Sync + 'static,
    R: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    // Drive the writer alongside device work without spawning a Send task. A
    // blocked pong must not stall gesture cleanup or processing of CANCEL. The
    // queue is bounded; never retry a frame after a partial write or silently
    // drop a receipt and continue the session.
    let (out, mut frames) = tokio::sync::mpsc::channel::<Outbound>(8);
    let writer = async move {
        while let Some(frame) = frames.recv().await {
            tokio::time::timeout_at(frame.deadline, sink.send(frame.message))
                .await
                .context("Relay write timed out")??;
            let _ = frame.flushed.send(());
        }
        Ok::<(), anyhow::Error>(())
    };
    let shutdown = async move {
        tokio::select! {
            biased;
            _ = stop => Ok(()),
            result = writer => result,
        }
    };
    tokio::pin!(shutdown);
    let mut outbox = Outbox { frames: out, last_flush: None };

    let mut hello = identity.clone();
    hello["build"] = json!(env!("CARGO_PKG_VERSION"));
    if device.supports_task_lease() {
        hello["taskLease"] = json!(true);
    }
    outbox.send(Frame::json(HELLO, 0, &hello))?;

    let device_id = device_id.to_owned();
    let mut queue = VecDeque::<Queued>::new();
    let mut last_id = 0u32;
    loop {
        // Keep consuming CANCEL while a receipt is blocked. If flush and
        // input become ready together, drain buffered cancellations first.
        // Only start work once the previous writes have actually flushed.
        tokio::select! {
            biased;
            result = &mut shutdown => return result,
            message = stream.next() => {
                match incoming(message, &mut last_id)? {
                    Incoming::Request(item) => enqueue(&mut queue, item)?,
                    Incoming::Cancel(id) => {
                        if let Some(receipt) = cancel_queued(&mut queue, id, &device_id) {
                            outbox.send(receipt)?;
                        }
                    }
                    Incoming::Ping(id) => outbox.send(Frame::json(PONG, id, &Value::Null))?,
                    Incoming::Ready => {
                        let event = json!({"deviceId": device_id, "event": {"type": "ready"}});
                        outbox.send(Frame::json(EVENT, 0, &event))?;
                    }
                    Incoming::Nothing => {}
                }
                continue;
            }
            result = outbox.flushed(), if !queue.is_empty() => result?,
        }
        let Queued { id, payload, arrived } = queue.pop_front().expect("dispatch requires a queued request");
        if payload["deviceId"].as_str().is_some_and(|d| d != device_id) {
            let refused = Response::error(format!("this relay serves {device_id}"));
            let frame = Frame::json(RESULT, id, &json!({"deviceId": device_id, "result": refused}));
            outbox.send(frame)?;
            continue;
        }
        let lang = payload["lang"].as_str().and_then(phone_use_l10n::parse).unwrap_or_else(phone_use_l10n::own_lang);
        let receipt = payload["cancelReceipt"] == true;
        let mut request = payload["request"].clone();
        let remaining = payload.get("remainingMs").map(|ms| {
            let local = ms
                .as_u64()
                .unwrap_or(0)
                .min(phone_use_protocol::ACTION_LIFETIME.as_millis() as u64)
                .saturating_sub(arrived.elapsed().as_millis() as u64);
            let Some(expires) = payload.get("expiresAtMs") else { return local };
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(u64::MAX, |time| time.as_millis() as u64);
            local.min(expires.as_u64().unwrap_or(0).saturating_sub(now))
        });
        if remaining == Some(0) {
            let response = not_sent("Action expired in node queue");
            outbox.send(Frame::json(RESULT, id, &json!({"deviceId":device_id,"result":response})))?;
            continue;
        }
        if let Some(fields) = request.as_object_mut() {
            fields.remove("relay_remaining_ms");
            fields.remove("relay_input_blocked");
            if device.supports_task_lease() {
                if let Some(ms) = remaining {
                    fields.insert("relay_remaining_ms".into(), ms.into());
                }
                if payload["control"]["inputBlocked"] == true {
                    fields.insert("relay_input_blocked".into(), true.into());
                }
            }
        }
        if let (Some(trace), Some(request)) = (payload.get("trace"), request.as_object_mut()) {
            request.insert("trace".into(), trace.clone());
        }
        let response = {
            let cancellation = device.prepare_cancellation();
            let scope = phone_use_execution::control::InputScope::remote(
                cancellation.clone().unwrap_or_default(),
                payload["control"]["inputBlocked"] != true,
            );
            let execute = async {
                match payload.get("taskLease") {
                    Some(Value::Bool(active)) if device.supports_task_lease() => device.task_lease(*active).await,
                    Some(_) => not_sent("Invalid task lease request"),
                    None => device.handle(request).await,
                }
            };
            let work = scope.run(phone_use_l10n::scope(lang, execute));
            tokio::pin!(work);
            let mut cancelled = false;
            loop {
                let end = tokio::select! {
                    biased;
                    result = &mut shutdown => result,
                    response = &mut work => break if cancelled && !receipt { None } else { Some(response) },
                    message = stream.next() => {
                        let result = match incoming(message, &mut last_id) {
                            Err(error) => Err(error),
                            Ok(Incoming::Request(item)) => enqueue(&mut queue, item),
                            Ok(Incoming::Cancel(c)) if c == id => {
                                if let Some(cancel) = &cancellation {
                                    cancel.cancel();
                                    cancelled = true;
                                    continue;
                                }
                                break None;
                            }
                            Ok(Incoming::Cancel(c)) => cancel_queued(&mut queue, c, &device_id).map_or(Ok(()), |f| outbox.send(f)),
                            Ok(Incoming::Ping(p)) => outbox.send(Frame::json(PONG, p, &Value::Null)),
                            Ok(Incoming::Ready | Incoming::Nothing) => continue,
                        };
                        match result { Ok(()) => continue, Err(e) => Err(e) }
                    }
                };
                if cancellation.is_some() {
                    quiesce(cancellation.as_ref(), &mut work).await;
                }
                return end;
            }
        };
        let response = match response {
            Some(response) => response,
            None => {
                device.cancel();
                if !receipt {
                    continue;
                }
                // Dropping a socket is not proof that the device stopped or released a contact.
                Response::error("Node cancelled; device outcome unknown")
                    .with_failure(phone_use_protocol::Delivery::Unknown, phone_use_protocol::FailureStage::Reply)
            }
        };
        let mut response = serde_json::to_value(&response)?;
        let timing = device.take_timing();
        if !timing.is_empty() {
            response["timing"] = json!(timing);
        }
        let result = Frame::json(RESULT, id, &json!({"deviceId": device_id, "result": response}));
        let bytes = match result.encode() {
            Ok(bytes) => bytes,
            // a picture too large for the relay: say so instead of leaving the call to time out
            Err(e) => {
                Frame::json(RESULT, id, &json!({"deviceId": device_id, "result": Response::error(format!("{e:#}"))}))
                    .encode()?
            }
        };
        outbox.write(Message::Binary(bytes.into()))?;
    }
}
struct Queued {
    id: u32,
    payload: Value,
    arrived: tokio::time::Instant,
}
// Match the gateway's pending request bound. Never stop reading at capacity:
// doing so would also stop the peer from cancelling an enqueued command.
const MAX_QUEUED: usize = 64;
fn enqueue(queue: &mut VecDeque<Queued>, item: Queued) -> Result<()> {
    if queue.len() >= MAX_QUEUED {
        bail!("Relay request queue full");
    }
    queue.push_back(item);
    Ok(())
}
fn not_sent(reason: &str) -> Response {
    Response::error(reason)
        .with_failure(phone_use_protocol::Delivery::NotSent, phone_use_protocol::FailureStage::Preflight)
}
fn cancel_queued(queue: &mut VecDeque<Queued>, id: u32, device_id: &str) -> Option<Frame> {
    let index = queue.iter().position(|item| item.id == id)?;
    let item = queue.remove(index)?;
    (item.payload["cancelReceipt"] == true).then(|| {
        Frame::json(RESULT, id, &json!({"deviceId":device_id, "result":not_sent("Cancelled before dispatch")}))
    })
}
enum Incoming {
    Request(Queued),
    Cancel(u32),
    Ping(u32),
    Ready,
    Nothing,
}

/// What a message from the gateway asks; the end of the socket and a broken frame are errors
fn incoming(
    message: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>,
    last_id: &mut u32,
) -> Result<Incoming> {
    let message = match message {
        None => bail!("the gateway closed the relay"),
        Some(m) => m.context("relay")?,
    };
    let bytes = match message {
        Message::Binary(b) => b,
        Message::Close(c) => {
            let why = c.map(|c| format!("{} {}", u16::from(c.code), c.reason)).unwrap_or_default();
            bail!("the gateway closed the relay {why}")
        }
        // tungstenite answers the gateway's heartbeat pings by itself
        _ => return Ok(Incoming::Nothing),
    };
    let f = Frame::decode(&bytes)?;
    let payload = f.value()?;
    Ok(match f.kind {
        REQUEST => {
            if f.request_id <= *last_id {
                bail!("request {} out of order (after {})", f.request_id, last_id);
            }
            *last_id = f.request_id;
            Incoming::Request(Queued { id: f.request_id, payload, arrived: tokio::time::Instant::now() })
        }
        CANCEL => Incoming::Cancel(f.request_id),
        PING => Incoming::Ping(f.request_id),
        EVENT if payload["ready"] == true => Incoming::Ready,
        ERROR => bail!("the gateway reported an error: {payload}"),
        PONG | EVENT => Incoming::Nothing,
        other => bail!("unexpected relay frame {other}"),
    })
}

#[cfg(test)]
mod p2_tests {
    use super::*;
    #[test]
    fn p2_missing_session_fields_never_expose_response_tokens() {
        for field in ["id", "deviceId", "token", "relayUrl"] {
            let mut body = json!({"id":"s","deviceId":"d","token":"SECRET","approvalToken":"SECRET","relayUrl":"ws://localhost?token=SECRET"});
            body.as_object_mut().unwrap().remove(field);
            let error = Created::from_response(reqwest::StatusCode::CREATED, body).unwrap_err().to_string();
            assert!(!error.contains("SECRET"));
            assert!(error.contains(field));
            assert!(error.contains("201"));
        }
    }
    #[test]
    fn daemon_bridge_refuses_insecure_relay_without_changing_android_direct_transport() {
        assert!(Node::new("http://gateway.example", "secret", None).is_ok());
        assert!(Node::new_secure("http://gateway.example", "secret", None).is_err());
        let mut created = Created {
            id: "s".into(),
            device_id: "d".into(),
            token: "SECRET".into(),
            relay_url: "ws://gateway.example/relay/s".into(),
        };
        assert!(created.relay_request(false).is_ok());
        assert!(created.relay_request(true).is_err());
        for url in ["wss://gateway.example/relay/s", "ws://[::1]/relay/s"] {
            created.relay_url = url.into();
            assert!(created.relay_request(true).is_ok());
        }
    }

    #[test]
    fn p2_relay_dial_url_never_contains_query_token() {
        let created = Created {
            id: "s".into(),
            device_id: "d".into(),
            token: "SECRET".into(),
            relay_url: "ws://localhost/relay/s?token=SECRET&role=device".into(),
        };
        let request = created.relay_request(true).unwrap();
        assert!(!request.uri().to_string().contains("SECRET"));
        assert!(request.uri().to_string().contains("role=device"));
    }
}
