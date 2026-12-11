//! An executor node: the phones on this computer, connected to a phone-use gateway the way the browser connects
//! them, so the gateway's MCP and HTTP API drive them like any other session.
//!
//! One device is one session: `POST /api/sessions` (the gateway's access token) gives a relay URL and a session
//! token; the WebSocket opened with them carries the relay's frames ([`ictl_protocol::relay`]). The node says hello
//! (the device), then answers each request (an `ictl_protocol::Request`) with a result (an `ictl_protocol::Response`),
//! one at a time; a cancel signals and awaits core input cleanup; queued requests may be dropped. When the socket closes the gateway ends the session: staying
//! connected means a new session ([`Node::serve`] again).

use std::collections::VecDeque;
use std::future::Future;

use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use ictl_protocol::Response;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use ictl_protocol::relay::{CANCEL, ERROR, EVENT, Frame, HELLO, PING, PONG, REQUEST, RESULT};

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
    /// Called after a cancelled request future has been dropped (and when a session ends).
    /// Backends that own their connection in `handle` can rely on future drop to close it.
    fn cancel(&mut self) {}

    /// Core inputs must quiesce before another request or relay session can own the device.
    fn prepare_cancellation(&mut self) -> Option<ictl_adb::execution_core::context::CancelHandle> {
        None
    }

    /// Where the last request's time went (`screencap=1x1800 jpeg=1x60`), for the gateway's log
    fn take_timing(&mut self) -> String {
        String::new()
    }
}

/// Backwards-compatible name for the Android-direct node's original backend API.
pub use RelayBackend as Device;

/// adb doesn't say which USB device a serial is, and the gateway only checks these aren't zero: Google's vendor id
/// and the product id of its ADB interface
const ADB_VENDOR: u16 = 0x18d1;
const ADB_PRODUCT: u16 = 0x4ee7;

/// An Android phone: [`ictl_adb::AndroidExecutor`] over a shell (the local adb server's, natively)
pub struct AndroidDevice<S = ictl_adb::server::AdbShell, I = ictl_adb::NativeImages> {
    executor: ictl_adb::AndroidExecutor<S, I>,
    model: String,
}

impl AndroidDevice {
    pub fn adb(server: &ictl_adb::server::AdbServer, entry: &ictl_adb::server::DeviceEntry) -> Self {
        Self::new(&entry.serial, &entry.model, server.shell(entry.serial.clone()), ictl_adb::NativeImages)
    }
}

impl<S: ictl_adb::Shell, I: ictl_adb::Images> AndroidDevice<S, I> {
    pub fn new(serial: &str, model: &str, shell: S, images: I) -> Self {
        Self { executor: ictl_adb::AndroidExecutor::new(serial, shell, images), model: model.to_owned() }
    }
}

impl<S: ictl_adb::Shell, I: ictl_adb::Images> RelayBackend for AndroidDevice<S, I> {
    fn identity(&self) -> Value {
        let mut identity = json!({
            "platform": "android",
            "serialNumber": format!("android:{}", self.executor.serial()),
            "vendorId": ADB_VENDOR,
            "productId": ADB_PRODUCT,
        });
        if !self.model.is_empty() {
            identity["productName"] = json!(self.model);
        }
        identity
    }

    async fn handle(&mut self, request: Value) -> Response {
        self.executor.handle_json(request).await
    }

    fn prepare_cancellation(&mut self) -> Option<ictl_adb::execution_core::context::CancelHandle> {
        self.executor.prepare_cancellation()
    }

    fn take_timing(&mut self) -> String {
        self.executor.take_timing()
    }
}

async fn quiesce(
    cancel: Option<&ictl_adb::execution_core::context::CancelHandle>,
    work: impl Future<Output = Response>,
) {
    if let Some(cancel) = cancel {
        cancel.cancel();
    }
    let _ = work.await;
}
#[cfg(test)]
mod gesture_tests;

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
    let send = |f: Frame| -> Result<Message> { Ok(Message::Binary(f.encode()?.into())) };

    let mut hello = identity.clone();
    hello["build"] = json!(env!("CARGO_PKG_VERSION"));
    sink.send(send(Frame::json(HELLO, 0, &hello))?).await?;

    let device_id = device_id.to_owned();
    let mut queue: VecDeque<(u32, Value)> = VecDeque::new();
    let mut last_id = 0u32;
    tokio::pin!(stop);
    loop {
        let Some((id, payload)) = queue.pop_front() else {
            tokio::select! {
                _ = &mut stop => return Ok(()),
                message = stream.next() => {
                    match incoming(message, &mut last_id)? {
                        Incoming::Request(id, payload) => queue.push_back((id, payload)),
                        Incoming::Cancel(id) => queue.retain(|(q, _)| *q != id),
                        Incoming::Ping(id) => sink.send(send(Frame::json(PONG, id, &Value::Null))?).await?,
                        Incoming::Ready => {
                            let event = json!({"deviceId": device_id, "event": {"type": "ready"}});
                            sink.send(send(Frame::json(EVENT, 0, &event))?).await?;
                        }
                        Incoming::Nothing => {}
                    }
                }
            }
            continue;
        };
        if payload["deviceId"].as_str().is_some_and(|d| d != device_id) {
            let refused = Response::error(format!("this relay serves {device_id}"));
            let frame = Frame::json(RESULT, id, &json!({"deviceId": device_id, "result": refused}));
            sink.send(send(frame)?).await?;
            continue;
        }
        let lang = payload["lang"].as_str().and_then(ictl_l10n::parse).unwrap_or_else(ictl_l10n::own_lang);
        let mut request = payload["request"].clone();
        if let (Some(trace), Some(request)) = (payload.get("trace"), request.as_object_mut()) {
            request.insert("trace".into(), trace.clone());
        }
        let response = {
            let cancellation = device.prepare_cancellation();
            let scope = ictl_adb::execution_core::control::InputScope::remote(
                cancellation.clone().unwrap_or_default(),
                payload["control"]["inputBlocked"] != true,
            );
            let work = scope.run(ictl_l10n::scope(lang, device.handle(request)));
            tokio::pin!(work);
            let mut cancelled = false;
            loop {
                tokio::select! {
                    _ = &mut stop => {
                        if cancellation.is_some() {quiesce(cancellation.as_ref(), &mut work).await;}
                        return Ok(());
                    },
                    response = &mut work => break if cancelled {None}else{Some(response)},
                    message = stream.next() => match incoming(message, &mut last_id) {
                        Err(error)=>{
                            if cancellation.is_some() {quiesce(cancellation.as_ref(), &mut work).await;}
                            return Err(error);
                        }
                        Ok(Incoming::Request(id, payload)) => queue.push_back((id, payload)),
                        Ok(Incoming::Cancel(c)) if c == id => {
                            if let Some(cancel) = &cancellation { cancel.cancel(); cancelled=true; }
                            else {break None;}
                        },
                        Ok(Incoming::Cancel(c)) => queue.retain(|(q, _)| *q != c),
                        Ok(Incoming::Ping(p)) => sink.send(send(Frame::json(PONG, p, &Value::Null))?).await?,
                        Ok(Incoming::Ready | Incoming::Nothing) => {}
                    },
                }
            }
        };
        let Some(response) = response else {
            device.cancel();
            continue;
        };
        let mut response = serde_json::to_value(&response)?;
        let timing = device.take_timing();
        if !timing.is_empty() {
            response["timing"] = json!(timing);
        }
        let result = Frame::json(RESULT, id, &json!({"deviceId": device_id, "result": response}));
        let message = match send(result) {
            Ok(m) => m,
            // a picture too large for the relay: say so instead of leaving the call to time out
            Err(e) => send(Frame::json(
                RESULT,
                id,
                &json!({"deviceId": device_id, "result": Response::error(format!("{e:#}"))}),
            ))?,
        };
        sink.send(message).await?;
    }
}
enum Incoming {
    Request(u32, Value),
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
            Incoming::Request(f.request_id, payload)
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
