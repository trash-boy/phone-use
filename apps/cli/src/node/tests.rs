use super::*;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use protocol::relay::{CANCEL, EVENT, Frame, HELLO, PING, PONG, REQUEST, RESULT};
use tokio::net::{TcpListener, UnixListener};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{Message, handshake::derive_accept_key, protocol::Role};

type Socket = tokio_tungstenite::WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;

struct Fixture {
    _dir: tempfile::TempDir,
    socket: PathBuf,
    node: Node,
    device: watch::Sender<Option<Value>>,
    events: mpsc::UnboundedReceiver<(String, Value)>,
    relays: mpsc::UnboundedReceiver<Socket>,
    calls: mpsc::UnboundedReceiver<Value>,
    closed: mpsc::UnboundedReceiver<()>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn next<T>(rx: &mut mpsc::UnboundedReceiver<T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("test timed out").expect("channel closed")
}

fn phone(id: &str, name: &str, model: &str) -> Value {
    json!({"udid":id,"name":name,"product_type":model,"product_version":"27.0"})
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("ctl.sock");
        let daemon = UnixListener::bind(&socket).unwrap();
        let (device, current) = watch::channel(None::<Value>);
        let (calls_tx, calls) = mpsc::unbounded_channel();
        let (closed_tx, closed) = mpsc::unbounded_channel();
        let daemon_task = tokio::spawn(async move {
            loop {
                let (stream, _) = daemon.accept().await.unwrap();
                let (current, calls, closed) = (current.clone(), calls_tx.clone(), closed_tx.clone());
                tokio::spawn(async move {
                    let mut stream = BufReader::new(stream);
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    let request: Value = serde_json::from_str(&line).unwrap();
                    let response = if request["op"] == "daemon" {
                        Response::text(json!({"device": current.borrow().clone()}).to_string())
                    } else {
                        calls.send(request.clone()).unwrap();
                        if request["op"] == "task_open" {
                            let opened = Response::text(json!({"id":"local", "token":"daemon-only"}).to_string());
                            let event = json!({"event":"task","data":{"id":"local", "udid":current.borrow().clone().unwrap()["udid"]}});
                            let reply = format!("{}\n{event}\n", serde_json::to_string(&opened).unwrap());
                            stream.get_mut().write_all(reply.as_bytes()).await.unwrap();
                            line.clear();
                            assert_eq!(stream.read_line(&mut line).await.unwrap(), 0);
                            let _ = closed.send(());
                            return;
                        }
                        if request["op"] == "wait_for" {
                            line.clear();
                            assert_eq!(
                                stream.read_line(&mut line).await.unwrap(),
                                0,
                                "CANCEL didn't close daemon socket"
                            );
                            let _ = closed.send(());
                            return;
                        }
                        if request["op"] == "screenshot" {
                            Response::error("Unsupported operation on this platform")
                        } else {
                            Response::text("from daemon")
                        }
                    };
                    let mut reply = serde_json::to_vec(&response).unwrap();
                    reply.push(b'\n');
                    let _ = stream.get_mut().write_all(&reply).await;
                });
            }
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let node = Node::new_secure(&base, "CONTROL_SECRET", Some("https://console.example")).unwrap();
        let (events_tx, events) = mpsc::unbounded_channel();
        let (relays_tx, relays) = mpsc::unbounded_channel();
        let sessions = Arc::new(Mutex::new(Vec::<Value>::new()));
        let gateway_task = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (events, relays, sessions, base) =
                    (events_tx.clone(), relays_tx.clone(), sessions.clone(), base.clone());
                tokio::spawn(async move {
                    let service = service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
                        let (events, relays, sessions, base) =
                            (events.clone(), relays.clone(), sessions.clone(), base.clone());
                        async move {
                            assert_eq!(req.headers()["origin"], "https://console.example");
                            let path = req.uri().path().to_owned();
                            if path.starts_with("/relay/") {
                                assert_eq!(req.headers()["authorization"], "Bearer SESSION_SECRET");
                                let accept = derive_accept_key(req.headers()["sec-websocket-key"].as_bytes());
                                let upgrade = hyper::upgrade::on(&mut req);
                                tokio::spawn(async move {
                                    let io = TokioIo::new(upgrade.await.unwrap());
                                    let ws =
                                        tokio_tungstenite::WebSocketStream::from_raw_socket(io, Role::Server, None)
                                            .await;
                                    let _ = relays.send(ws);
                                });
                                return Ok::<_, Infallible>(
                                    hyper::Response::builder()
                                        .status(101)
                                        .header("upgrade", "websocket")
                                        .header("connection", "Upgrade")
                                        .header("sec-websocket-accept", accept)
                                        .body(Full::new(Bytes::new()))
                                        .unwrap(),
                                );
                            }
                            let method = req.method().to_string();
                            let auth = req.headers()["authorization"].to_str().unwrap().to_owned();
                            let body = req.collect().await.unwrap().to_bytes();
                            let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                            let reply = if method == "POST" {
                                assert_eq!(auth, "Bearer CONTROL_SECRET");
                                assert_eq!(path, "/api/sessions");
                                let mut sessions = sessions.lock().unwrap();
                                let id = sessions.len() + 1;
                                sessions.push(body["device"].clone());
                                json!({"id": format!("s{id}"), "deviceId": body["device"]["serialNumber"],
                                    "token":"SESSION_SECRET", "relayUrl": format!("{}/relay/s{id}", base.replace("http:", "ws:"))})
                            } else {
                                assert_eq!(method, "DELETE");
                                assert_eq!(auth, "Bearer SESSION_SECRET");
                                Value::Null
                            };
                            let _ = events.send((format!("{method} {path}"), body));
                            Ok(hyper::Response::new(Full::new(Bytes::from(reply.to_string()))))
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .with_upgrades()
                        .await;
                });
            }
        });
        Self { _dir: dir, socket, node, device, events, relays, calls, closed, tasks: vec![daemon_task, gateway_task] }
    }
}

async fn receive(ws: &mut Socket) -> Frame {
    let message = tokio::time::timeout(Duration::from_secs(5), ws.next()).await.unwrap().unwrap().unwrap();
    Frame::decode(&message.into_data()).unwrap()
}

async fn send(ws: &mut Socket, kind: u8, id: u32, value: Value) {
    ws.send(Message::Binary(Frame::json(kind, id, &value).encode().unwrap().into())).await.unwrap();
}

#[tokio::test]
async fn daemon_node_forwards_fenced_requests_errors_and_cancel() {
    let mut f = Fixture::new().await;
    let id = "00008110-001234567890001E";
    f.device.send_replace(Some(phone(id, "Desk phone", "iPhone17,1")));
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let (socket, node) = (f.socket.clone(), f.node.clone());
    let running = tokio::spawn(async move {
        follow(
            &socket,
            &node,
            false,
            Selection::Empty,
            async {
                let _ = stopped.await;
            },
            Duration::from_millis(10),
        )
        .await
    });
    assert_eq!(next(&mut f.events).await.0, "POST /api/sessions");
    let mut ws = next(&mut f.relays).await;
    let hello = receive(&mut ws).await;
    assert_eq!(hello.kind, HELLO);
    let identity = hello.value().unwrap();
    assert_eq!(identity["platform"], "ios");
    assert_eq!(identity["serialNumber"], id);
    assert!(identity["productName"].as_str().unwrap().contains("Desk phone"));
    assert!(identity["productName"].as_str().unwrap().contains("iPhone 16 Pro"));
    send(&mut ws, EVENT, 0, json!({"ready":true})).await;
    assert_eq!(receive(&mut ws).await.kind, EVENT);
    for (number, op, kind) in [(1, "status", "text"), (2, "screenshot", "error")] {
        send(
            &mut ws,
            REQUEST,
            number,
            json!({"deviceId":id,"trace":{"traceId":"abcd","spanId":"1234","operationId":"5678"},
            "request":{"op":op,"expect_udid":"WRONG","cancel_on_close":false,"task":"gateway-secret","TASK_TOKEN":"gateway-secret"}}),
        )
        .await;
        let call = next(&mut f.calls).await;
        assert_eq!(call[protocol::EXPECT_UDID], id);
        assert_eq!(call[protocol::CANCEL_ON_CLOSE], true);
        assert_eq!(call["trace"]["traceId"], "abcd");
        assert!(call.get(protocol::TASK).is_none());
        assert!(call.get("TASK_TOKEN").is_none());
        let result = receive(&mut ws).await;
        assert_eq!((result.kind, result.request_id), (RESULT, number));
        assert_eq!(result.value().unwrap()["result"]["kind"], kind);
    }
    send(&mut ws, REQUEST, 3, json!({"deviceId":id,"request":{"op":"wait_for","text":"pending","timeout_ms":60000}}))
        .await;
    next(&mut f.calls).await;
    send(&mut ws, CANCEL, 3, Value::Null).await;
    next(&mut f.closed).await;
    send(&mut ws, PING, 4, Value::Null).await;
    assert_eq!(receive(&mut ws).await.kind, PONG, "cancel emitted a result");
    stop.send(()).unwrap();
    running.await.unwrap();
    assert_eq!(next(&mut f.events).await.0, "DELETE /api/sessions/s1");
}

#[tokio::test]
async fn gateway_leases_are_local_device_bound_and_released_on_end_or_drop() {
    let mut f = Fixture::new().await;
    let mut node = backend(false);
    node.socket = f.socket.clone();
    assert!(node.supports_task_lease());
    // Model an old daemon that changes selection and ignores expect_udid.
    f.device.send_replace(Some(phone("android:OTHER", "Other", "Other")));
    assert!(matches!(node.task_lease(true).await, Response::Error { .. }));
    assert_eq!(next(&mut f.calls).await[protocol::EXPECT_UDID], "android:PIXEL");
    next(&mut f.closed).await;
    f.device.send_replace(Some(phone("android:PIXEL", "Pixel", "Pixel 9")));
    let acquired = node.task_lease(true).await;
    assert!(matches!(&acquired, Response::Text { text, .. } if text == "acquired"));
    assert_eq!(next(&mut f.calls).await["op"], "task_open");
    assert!(matches!(node.task_lease(true).await, Response::Error { .. }));
    node.handle(json!({"op":"status","task":"untrusted"})).await;
    assert_eq!(next(&mut f.calls).await[protocol::TASK], "daemon-only");
    assert!(matches!(node.task_lease(false).await, Response::Text { .. }));
    let finish = next(&mut f.calls).await;
    assert_eq!(finish["op"], "task_finish");
    assert_eq!(finish[protocol::TASK], "daemon-only");
    next(&mut f.closed).await;
    let (_, forwarded) = node.prepare(json!({"op":"status","task":"untrusted"})).unwrap();
    assert!(forwarded.get(protocol::TASK).is_none());
    assert!(matches!(node.task_lease(true).await, Response::Text { .. }));
    drop(node);
    next(&mut f.closed).await;
}

#[test]
fn gateway_nodes_cannot_request_android_unlock() {
    for allow_dev in [false, true] {
        for check_only in [false, true] {
            let req = json!({"op":"android_unlock", "check_only":check_only});
            assert!(backend(allow_dev).prepare(req).is_err());
        }
    }
}

#[test]
fn gateway_deadlines_use_remaining_time_and_preserve_input_restrictions() {
    let node = backend(false);
    let before = protocol::monotonic_ns().unwrap();
    let (_, req) = node
        .prepare(json!({"op":"screenshot", "relay_remaining_ms": 43,
        "relay_input_blocked":true,"action_deadline_monotonic_ns":u64::MAX}))
        .unwrap();
    let after = protocol::monotonic_ns().unwrap();
    let deadline = req[protocol::ACTION_DEADLINE].as_u64().unwrap();
    assert!((before + 43_000_000..=after + 43_000_000).contains(&deadline));
    assert_eq!(req[protocol::RELAY_INPUT_BLOCKED], true);
    assert!(req.get("relay_remaining_ms").is_none());
    assert!(node.prepare(json!({"op":"tap","x":1,"y":2,"relay_remaining_ms":0})).is_err());
}

#[tokio::test]
async fn daemon_node_follows_switch_disconnect_and_no_device() {
    let mut f = Fixture::new().await;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let (socket, node) = (f.socket.clone(), f.node.clone());
    let running = tokio::spawn(async move {
        follow(
            &socket,
            &node,
            false,
            Selection::Empty,
            async {
                let _ = stopped.await;
            },
            Duration::from_millis(10),
        )
        .await
    });
    assert!(tokio::time::timeout(Duration::from_millis(80), f.events.recv()).await.is_err());
    f.device.send_replace(Some(phone("android:PIXEL", "Pixel", "Pixel 9")));
    assert_eq!(next(&mut f.events).await.0, "POST /api/sessions");
    let mut first = next(&mut f.relays).await;
    assert_eq!(receive(&mut first).await.value().unwrap()["platform"], "android");
    f.device.send_replace(Some(phone("harmony:MATE", "Mate", "Mate 70")));
    assert_eq!(next(&mut f.events).await.0, "DELETE /api/sessions/s1");
    let post = next(&mut f.events).await;
    assert_eq!(post.0, "POST /api/sessions");
    assert_eq!(post.1["device"]["platform"], "harmony");
    let mut second = next(&mut f.relays).await;
    assert_eq!(receive(&mut second).await.value().unwrap()["model"], "Mate 70");
    // A dropped relay is deleted, then re-registered after backoff.
    second.close(None).await.unwrap();
    assert_eq!(next(&mut f.events).await.0, "DELETE /api/sessions/s2");
    assert_eq!(next(&mut f.events).await.0, "POST /api/sessions");
    let mut third = next(&mut f.relays).await;
    receive(&mut third).await;
    f.device.send_replace(None);
    assert_eq!(next(&mut f.events).await.0, "DELETE /api/sessions/s3");
    assert!(tokio::time::timeout(Duration::from_millis(80), f.events.recv()).await.is_err());
    stop.send(()).unwrap();
    running.await.unwrap();
}

#[test]
fn daemon_node_requires_https_except_on_loopback() {
    for url in ["http://example.com", "http://192.168.1.2", "ftp://localhost"] {
        assert!(Node::new_secure(url, "SECRET", None).is_err(), "{url}");
    }
    for url in ["https://example.com", "http://localhost", "http://127.0.0.2", "http://[::1]"] {
        assert!(Node::new_secure(url, "SECRET", None).is_ok(), "{url}");
    }
}

#[tokio::test]
async fn daemon_node_memory_transport_preserves_refusals_and_fences_and_closes_on_cancel() {
    // Exercise the wire exchange without OS socket permissions as well as in the socket fixture above.
    let backend = DaemonBackend {
        socket: PathBuf::new(),
        task: None,
        allow_dev_tools: false,
        device: serde_json::from_value(phone("android:PIXEL", "Pixel", "Pixel 9")).unwrap(),
    };
    let (client, server) = tokio::io::duplex(4096);
    let request = json!({"op":"tap", "x":1, "y":2, "expect_udid":"other", "cancel_on_close":false,
        "expect_view":"view", "task":"gateway-secret", "TASK_TOKEN":"gateway-secret",
        "task_step":123, "watched":true, "background":true, "authorization":"gateway-secret",
        "trace":{"traceId":"abcd","spanId":"1234","operationId":"5678", "taskId":"gateway-task",
            "stepId":"gateway-step","token":"gateway-secret"}});
    let daemon = async {
        let mut server = BufReader::new(server);
        let mut line = String::new();
        server.read_line(&mut line).await.unwrap();
        let forwarded: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(forwarded[protocol::EXPECT_UDID], "android:PIXEL");
        assert_eq!(forwarded[protocol::CANCEL_ON_CLOSE], true);
        let fields = forwarded.as_object().unwrap();
        assert_eq!(fields.len(), 8, "unexpected daemon request metadata: {forwarded}");
        assert_eq!(forwarded[protocol::RELAY_INPUT_BLOCKED], false);
        for key in
            ["op", "x", "y", protocol::EXPECT_UDID, protocol::CANCEL_ON_CLOSE, protocol::LANG, protocol::TRACE_CONTEXT]
        {
            assert!(fields.contains_key(key), "missing {key}");
        }
        assert_eq!(
            forwarded["trace"],
            json!({"traceId":"abcd","spanId":"1234","operationId":"5678","parentSpanId":null})
        );
        assert!(!forwarded.to_string().contains("gateway-secret"));
        let refusal = Response::error("The controlled device changed; not carried out");
        let mut bytes = serde_json::to_vec(&refusal).unwrap();
        bytes.push(b'\n');
        server.get_mut().write_all(&bytes).await.unwrap();
        refusal
    };
    let (response, refusal) = tokio::join!(backend.handle_with(request, async { Ok(client) }), daemon);
    assert_eq!(response, refusal);

    let (client, server) = tokio::io::duplex(4096);
    let mut daemon = BufReader::new(server);
    let work = backend.handle_with(json!({"op":"wait_for","text":"pending","timeout_ms":60000}), async { Ok(client) });
    {
        tokio::pin!(work);
        let mut line = String::new();
        tokio::select! {
            result = &mut work => panic!("call ended before cancellation: {result:?}"),
            _ = daemon.read_line(&mut line) => {},
        }
        assert!(!line.is_empty());
        // Dropping a pending call is exactly how the relay handles CANCEL for this backend.
    }
    let mut rest = String::new();
    assert_eq!(tokio::time::timeout(Duration::from_secs(1), daemon.read_line(&mut rest)).await.unwrap().unwrap(), 0);
}

#[tokio::test]
async fn daemon_node_preserves_the_legacy_read_receipt_before_relay() {
    let backend = backend(false);
    let trace = protocol::TraceContext {
        trace_id: "abcd".into(),
        span_id: "1234".into(),
        operation_id: "5678".into(),
        ..Default::default()
    };
    let request = json!({"op":"wait_for","text":"item","timeout_ms":1000,"trace":trace});
    // Reproduce the old daemon's actual encoder, not today's ExecutionResponse::new.
    let envelope = protocol::ExecutionResponse {
        response: Response::error("Timed out"),
        operation_id: trace.operation_id.clone(),
        trace: trace.clone(),
        delivery: protocol::Delivery::NotSent,
        error: Some(protocol::ExecutionError::legacy_error_adapter(None, trace)),
    };
    let mut wire = serde_json::to_value(envelope).unwrap();
    assert_eq!(wire["error"]["delivery"], "unknown");
    assert!(wire.get("failure").is_none());
    for delivery in ["not_sent", "unknown"] {
        wire["delivery"] = json!(delivery);
        let (client, server) = tokio::io::duplex(4096);
        let daemon = async {
            let mut server = BufReader::new(server);
            let mut line = String::new();
            server.read_line(&mut line).await.unwrap();
            assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["op"], "wait_for");
            server.get_mut().write_all(format!("{wire}\n").as_bytes()).await.unwrap();
        };
        let (response, ()) = tokio::join!(backend.handle_with(request.clone(), async { Ok(client) }), daemon);
        let relay = serde_json::to_value(response).unwrap();
        assert_eq!(relay["message"], "Timed out");
        assert_eq!(relay["error"]["delivery"], delivery);
        assert_eq!(relay["failure"]["delivery"], delivery);
        assert_eq!(relay["error"]["operationId"], "5678");
    }
}

#[test]
fn wifi_node_keeps_hello_and_lease_identity_across_transport_changes() {
    for (id, platform) in [("A", "ios"), ("android:SERIAL", "android"), ("harmony:MATE", "harmony")] {
        let mut snapshot = json!({"device": phone(id, "Desk", "Model")});
        let legacy = selection_from_snapshot(&snapshot.to_string()).unwrap();
        snapshot["transport"] = json!("usb");
        let usb = selection_from_snapshot(&snapshot.to_string()).unwrap();
        snapshot["transport"] = json!("wifi");
        let wifi = selection_from_snapshot(&snapshot.to_string()).unwrap();
        assert!(legacy.same_target(&wifi) && usb.same_target(&wifi));
        assert!(!wifi.same_target(&Selection::Empty));
        let (Selection::Device(wireless), Selection::Device(wired)) = (wifi, usb) else { panic!() };
        assert_eq!(wireless.transport, Some(protocol::TransportKind::Wifi));
        assert_eq!(wired.transport, Some(protocol::TransportKind::Usb));
        let hello = wireless.identity();
        assert_eq!(hello, wired.identity());
        assert_eq!(hello["platform"], platform);
        assert_eq!(hello["serialNumber"], id);
        assert!(hello.get("transport").is_none());
    }
    assert_eq!(selection_from_snapshot(r#"{"device":null,"transport":"wifi"}"#).unwrap(), Selection::Empty);
}

#[test]
fn daemon_node_hello_uses_real_identity_and_bounds_gateway_label() {
    for (id, name, model, platform, label) in [
        ("00008110-001234567890001E", "Desk", "iPhone17,1", "ios", "Desk (iPhone 16 Pro)"),
        ("android:PIXEL", "Pixel", "Pixel 9", "android", "Pixel (Pixel 9)"),
        ("harmony:MATE", "Mate", "Mate 70", "harmony", "Mate (Mate 70)"),
    ] {
        let device: ControlledDevice = serde_json::from_value(phone(id, name, model)).unwrap();
        let hello = device.identity();
        assert_eq!(hello["platform"], platform);
        assert_eq!(hello["serialNumber"], id);
        assert_eq!(hello["productName"], label);
    }
    let device: ControlledDevice = serde_json::from_value(phone("android:LONG", &"📱".repeat(300), "Pixel")).unwrap();
    assert_eq!(device.identity()["productName"].as_str().unwrap().encode_utf16().count(), 256);
}

fn admin_requests() -> Vec<Request> {
    vec![
        Request::Resign { force: true },
        Request::UnlockReset,
        Request::UnlockResetDevice { udid: None },
        Request::SetupStep { udid: "phone".into(), step: protocol::SetupStepKind::Pair },
        Request::WdaForward { udid: "phone".into() },
        Request::ScreenStream,
        Request::MjpegStream,
        Request::TaskOpen { title: "task".into(), owner: "gateway".into(), apps: vec![] },
        Request::TaskEvents { id: "current".into() },
        Request::TaskList,
        Request::TaskControl {
            id: "current".into(),
            action: "confirm".into(),
            step: Some(1),
            approve: true,
            by: None,
            for_pid: None,
        },
        Request::TaskAgent,
        Request::TaskCheck,
        Request::TaskStep { tool: "tap".into(), args: Value::Null },
        Request::TaskStepDone { step: 1, ok: true, ms: 0, text: String::new() },
        Request::TaskConfirm { action: "approve".into(), detail: String::new() },
        Request::TaskNote { text: "note".into() },
        Request::TaskFinish { ok: true, summary: String::new() },
        Request::SelectDevice { device: "other-phone".into(), exact: false },
        Request::PinCurrent { udid: "phone".into(), expect_token: "local-token".into() },
        Request::Daemon,
        Request::Doctor,
        Request::WifiPair { addr: "phone:1".into(), code: "012345".into() },
        Request::WifiPairQr { name: "studio-a".into(), password: "test".into(), timeout: 120 },
        Request::WifiConnect { addr: "phone:2".into(), platform: None },
        Request::WifiDisconnect { addr: "phone:2".into(), platform: None },
        Request::WifiEnable { port: 5555, platform: None },
        Request::WifiList,
    ]
}

fn dev_requests() -> Vec<Request> {
    vec![
        Request::InstallApp { path: "/daemon/private/app.ipa".into() },
        Request::UninstallApp { app: "example.app".into() },
        Request::WebTargets,
        Request::WebEval { target: String::new(), expression: "document.title".into(), timeout_ms: 1000 },
        Request::AppLogs { process: String::new(), grep: String::new(), since_secs: 60, limit: 10, errors_only: false },
        Request::CrashReports { filter: String::new(), name: String::new() },
    ]
}

fn backend(allow_dev_tools: bool) -> DaemonBackend {
    DaemonBackend {
        socket: PathBuf::new(),
        task: None,
        device: serde_json::from_value(phone("android:PIXEL", "Pixel", "Pixel 9")).unwrap(),
        allow_dev_tools,
    }
}

async fn assert_rejected_before_connect(backend: &DaemonBackend, request: Value, message: &str) {
    let connect = std::future::poll_fn(|_| -> std::task::Poll<std::io::Result<tokio::io::DuplexStream>> {
        panic!("a rejected request tried to open the daemon socket");
    });
    let response = backend.handle_with(request.clone(), connect).await;
    assert_eq!(response, preflight_error(message), "{request}");
}

#[tokio::test]
async fn daemon_node_denies_all_admin_operations_before_connect_even_with_dev_tools() {
    phone_use_l10n::scope(phone_use_l10n::Lang::En, async {
        for allow_dev_tools in [false, true] {
            let backend = backend(allow_dev_tools);
            for request in admin_requests() {
                assert_rejected_before_connect(
                    &backend,
                    serde_json::to_value(request).unwrap(),
                    "Not allowed through a gateway node",
                )
                .await;
            }
        }
    })
    .await;
}

#[tokio::test]
async fn daemon_node_rejects_malformed_requests_before_connect_and_localizes_errors() {
    for (lang, invalid, denied) in [
        (phone_use_l10n::Lang::En, "Invalid gateway node request", "Not allowed through a gateway node"),
        (phone_use_l10n::Lang::Zh, "网关节点请求无效", "不允许通过网关节点执行"),
    ] {
        phone_use_l10n::scope(lang, async {
            let backend = backend(false);
            for request in [
                Value::Null,
                json!([]),
                json!({}),
                json!({"op":"unknown"}),
                json!({"op":"tap","x":"wrong","y":2}),
                json!({"op":"tap","x":1}),
            ] {
                assert_rejected_before_connect(&backend, request, invalid).await;
            }
            assert_rejected_before_connect(&backend, json!({"op":"doctor"}), denied).await;
        })
        .await;
    }
}

#[tokio::test]
async fn daemon_node_dev_tools_require_explicit_opt_in() {
    phone_use_l10n::scope(phone_use_l10n::Lang::En, async {
        for request in dev_requests() {
            let mut request = serde_json::to_value(request).unwrap();
            request[protocol::TASK] = "gateway-secret".into();
            assert_rejected_before_connect(&backend(false), request.clone(), "Not allowed through a gateway node")
                .await;
            let (client, server) = tokio::io::duplex(4096);
            let daemon = async {
                let mut server = BufReader::new(server);
                let mut line = String::new();
                server.read_line(&mut line).await.unwrap();
                let forwarded: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(forwarded["op"], request["op"]);
                assert_eq!(forwarded[protocol::EXPECT_UDID], "android:PIXEL");
                assert!(forwarded.get(protocol::TASK).is_none());
                let response = Response::text("developer tool allowed");
                let mut reply = serde_json::to_vec(&response).unwrap();
                reply.push(b'\n');
                server.get_mut().write_all(&reply).await.unwrap();
                response
            };
            let backend = backend(true);
            let (response, expected) = tokio::join!(backend.handle_with(request.clone(), async { Ok(client) }), daemon);
            assert_eq!(response, expected);
        }
    })
    .await;
}

#[tokio::test]
async fn daemon_node_rejected_requests_never_reach_a_fake_daemon_socket() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ctl.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let mut backend = backend(false);
    backend.socket = socket;
    phone_use_l10n::scope(phone_use_l10n::Lang::En, async {
        for request in admin_requests().into_iter().chain(dev_requests()) {
            let response =
                tokio::time::timeout(Duration::from_secs(1), backend.handle(serde_json::to_value(request).unwrap()))
                    .await
                    .unwrap();
            assert_eq!(response, preflight_error("Not allowed through a gateway node"));
        }
    })
    .await;
    assert!(tokio::time::timeout(Duration::from_millis(20), listener.accept()).await.is_err());
}

#[tokio::test]
async fn daemon_node_startup_reports_a_missing_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("missing.sock");
    let error = phone_use_l10n::scope(phone_use_l10n::Lang::En, initial_selection(&socket)).await.unwrap_err();
    let message = error.to_string();
    assert!(message.contains("Cannot reach the local daemon"), "{message}");
    assert!(message.contains("phone-use service start"), "{message}");
    assert!(message.contains(&socket.display().to_string()), "{message}");
}

#[test]
fn daemon_node_dev_tools_cli_defaults_off_and_can_be_enabled() {
    use clap::Parser;
    for (extra, expected) in [(vec![], false), (vec!["--allow-dev-tools"], true)] {
        let mut args = vec!["phone-use", "node", "--gateway", "https://gateway.example"];
        args.extend(extra);
        match crate::Cli::try_parse_from(args).unwrap().command.unwrap() {
            crate::Command::Node { allow_dev_tools, .. } => assert_eq!(allow_dev_tools, expected),
            _ => panic!("expected the node subcommand"),
        }
    }
}

#[tokio::test]
async fn metadata_changes_keep_the_relay_and_refresh_the_next_hello() {
    let mut f = Fixture::new().await;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let (socket, node) = (f.socket.clone(), f.node.clone());
    let running = tokio::spawn(async move {
        follow(
            &socket,
            &node,
            false,
            Selection::Empty,
            async {
                let _ = stopped.await;
            },
            Duration::from_millis(10),
        )
        .await
    });
    f.device.send_replace(Some(phone("android:PIXEL", "Desk phone", "Pixel 9")));
    assert_eq!(next(&mut f.events).await.0, "POST /api/sessions");
    let mut ws = next(&mut f.relays).await;
    assert_eq!(receive(&mut ws).await.kind, HELLO);
    f.device.send_replace(Some(phone("android:PIXEL", "Desk phone renamed", "Pixel 9")));
    let action = tokio::time::timeout(Duration::from_millis(400), f.events.recv()).await;
    assert!(action.is_err(), "same physical device and only the display name changed: {action:?}");
    f.device.send_replace(Some(phone("android:PIXEL", "Desk phone renamed", "Pixel 9 Pro")));
    assert!(tokio::time::timeout(Duration::from_millis(100), f.events.recv()).await.is_err());
    send(&mut ws, PING, 1, Value::Null).await;
    assert_eq!(receive(&mut ws).await.kind, PONG);
    ws.close(None).await.unwrap();
    assert_eq!(next(&mut f.events).await.0, "DELETE /api/sessions/s1");
    let (event, body) = next(&mut f.events).await;
    assert_eq!(event, "POST /api/sessions");
    assert_eq!(body["device"]["productName"], "Desk phone renamed (Pixel 9 Pro)");
    let mut reconnected = next(&mut f.relays).await;
    let hello = receive(&mut reconnected).await.value().unwrap();
    assert_eq!(hello["deviceName"], "Desk phone renamed");
    assert_eq!(hello["model"], "Pixel 9 Pro");
    stop.send(()).unwrap();
    running.await.unwrap();
}
