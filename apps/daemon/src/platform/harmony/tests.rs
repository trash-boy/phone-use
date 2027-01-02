use super::*;
use phone_use_harmony::proto::*;
use phone_use_protocol::WifiPlatform;
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::{TcpListener, TcpStream}, time::timeout};

const ID: &str = "harmony:MATE";
const HDC: Option<WifiPlatform> = Some(WifiPlatform::Harmony);

async fn accept(listener: &TcpListener) -> TcpStream {
    accept_as(listener, "MATE").await
}

async fn accept_as(listener: &TcpListener, serial: &str) -> TcpStream {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut decoder = TcpStreamDecoder::default();
    let mut buf = [0; 1024];
    loop {
        let n = stream.read(&mut buf).await.unwrap();
        assert_ne!(n, 0);
        decoder.push(&buf[..n]).unwrap();
        if let Some(msg) = decoder.pop() {
            assert_eq!(msg.command, CMD_KERNEL_HANDSHAKE);
            let mut hs = SessionHandShake::decode(&msg.payload).unwrap();
            assert_eq!(hs.auth_type, AUTH_NONE);
            hs.auth_type = AUTH_OK;
            hs.connect_key = serial.into();
            hs.buf = "Mate".into();
            stream.write_all(&encode_tcp_message(0, CMD_KERNEL_HANDSHAKE, &hs.encode())).await.unwrap();
            return stream;
        }
    }
}

struct Usb(String);
impl Executor for Usb {
    async fn handle(&mut self, request: Request) -> Response {
        assert!(matches!(request, Request::WifiEnable { .. }));
        Response::text(self.0.clone())
    }
    fn take_timing(&self) -> String { String::new() }
}

fn usb(addr: String) -> Device {
    let identity = DeviceRecord {
        id: ID.into(), name: "Mate".into(), model: "Mate".into(), platform: Platform::Harmony,
        state: "device".into(), transport: Some(TransportKind::Usb), adb_serial: None,
    };
    let actor = Actor::spawn(move || Usb(addr)).unwrap();
    Device { identity, actor: Some(actor) }
}

#[tokio::test]
async fn harmony_wifi_enable_deduplicates_usb_falls_back_and_reconnects() {
    let (d, dir) = crate::core::tests::test_daemon("hdc-wifi-switch");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let file = dir.join("wifi-devices.json");
    let android = serde_json::json!({"platform":"android", "addr":addr});
    std::fs::write(&file, serde_json::json!([android]).to_string()).unwrap();
    assert!(d.wifi.manage(&d, Request::WifiEnable { port: 5555, platform: HDC }).await.is_err());
    {
        let mut g = d.inner.lock().await;
        g.peers.insert(ID.into(), usb(addr.clone()));
        d.online_peer(&mut g, ID).await;
    }
    let request = Request::WifiEnable { port: listener.local_addr().unwrap().port(), platform: None };
    let (result, stream) = timeout(Duration::from_secs(60), async {
        tokio::join!(d.wifi.manage(&d, request), accept(&listener))
    }).await.unwrap();
    assert!(matches!(result.unwrap(), Response::Text { data: Some(phone_use_protocol::Data::WifiEnabled { .. }), .. }));
    let saved = || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(saved(), serde_json::json!([android, {"platform":"harmony","addr":addr}]));
    let mut g = d.inner.lock().await;
    assert_eq!(g.peers.len(), 1);
    assert_eq!(g.current_transport(), Some(TransportKind::Usb));
    let found = || vec![native::DeviceInfo { serial: "MATE".into(), product: "Mate".into() }];
    d.note_harmony(&mut g, found());
    assert_eq!(g.current_transport(), Some(TransportKind::Usb));
    d.note_harmony(&mut g, vec![]);
    assert_eq!(g.current_id(), Some(ID));
    assert_eq!(g.current_transport(), Some(TransportKind::Wifi));
    assert_eq!(g.current_endpoint().as_deref(), Some(addr.as_str()));
    assert!(d.list_devices_text(&g).contains(&format!("transport=wifi endpoint={addr}")));
    assert_eq!(g.harmony_wifi_state(&addr).as_deref(), Some("device"));
    assert_eq!(g.peers.len(), 1);
    let mut status = g.harmony.wifi[&addr].actor.1.clone().unwrap();
    drop(stream);
    timeout(Duration::from_secs(3), status.wait_for(|s| s.state != "device")).await.unwrap().unwrap();
    d.note_harmony(&mut g, vec![]);
    assert!(!g.peers.contains_key(ID));
    let link = g.harmony.wifi.get_mut(&addr).unwrap();
    assert!(!link.retry_due(Instant::now()));
    link.next = Some(Instant::now());
    d.refresh_harmony_wifi(&mut g);
    let mut status = g.harmony.wifi[&addr].actor.1.clone().unwrap();
    let mut stream = timeout(Duration::from_secs(5), accept(&listener)).await.unwrap();
    timeout(Duration::from_secs(3), status.wait_for(|s| s.state == "device")).await.unwrap().unwrap();
    d.refresh_harmony_wifi(&mut g);
    assert_eq!(g.current_transport(), Some(TransportKind::Wifi));
    assert_eq!(g.current_id(), Some(ID));
    drop(g);
    assert!(d.wifi.manage(&d, Request::WifiEnable { port: 5555, platform: HDC }).await.is_err());
    let ambiguous = d.wifi.manage(&d, Request::WifiDisconnect { addr: addr.clone(), platform: None }).await;
    assert!(ambiguous.unwrap_err().to_string().contains("--platform"));
    assert_eq!(saved(), serde_json::json!([android, {"platform":"harmony","addr":addr}]));
    assert!(d.inner.lock().await.harmony_actor(&addr).is_some());
    d.wifi.manage(&d, Request::WifiDisconnect { addr: addr.clone(), platform: HDC }).await.unwrap();
    assert_eq!(saved(), serde_json::json!([android]));
    assert_eq!(timeout(Duration::from_secs(3), stream.read(&mut [0])).await.unwrap().unwrap(), 0);
    let mut g = d.inner.lock().await;
    d.refresh_harmony_wifi(&mut g);
    assert!(g.harmony.wifi.is_empty());
    assert!(!g.peers.contains_key(ID));
    drop(g);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn harmony_wifi_enable_reauthenticates_before_replacing_a_live_route() {
    let (d, dir) = crate::core::tests::test_daemon("hdc-wifi-reenable");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let port = listener.local_addr().unwrap().port();
    let mut g = d.inner.lock().await;
    g.peers.insert(ID.into(), usb(addr.clone()));
    d.online_peer(&mut g, ID).await;
    drop(g);
    let enable = || d.wifi.manage(&d, Request::WifiEnable { port, platform: None });
    let (first, mut stream) = timeout(Duration::from_secs(60), async {
        tokio::join!(enable(), accept(&listener))
    }).await.unwrap();
    first.unwrap();
    let original = d.inner.lock().await.harmony_actor(&addr).unwrap();
    let (wrong, mut rejected) = timeout(Duration::from_secs(5), async {
        tokio::join!(enable(), accept_as(&listener, "OTHER"))
    }).await.unwrap();
    assert!(wrong.unwrap_err().to_string().contains("identity"));
    assert_eq!(timeout(Duration::from_secs(3), rejected.read(&mut [0])).await.unwrap().unwrap(), 0);
    assert!(d.inner.lock().await.harmony_actor(&addr).unwrap().0.same_channel(&original.0));
    let (again, mut replacement) = timeout(Duration::from_secs(5), async {
        tokio::join!(enable(), accept(&listener))
    }).await.unwrap();
    again.unwrap();
    assert!(!d.inner.lock().await.harmony_actor(&addr).unwrap().0.same_channel(&original.0));
    drop(original);
    assert_eq!(timeout(Duration::from_secs(3), stream.read(&mut [0])).await.unwrap().unwrap(), 0);
    d.wifi.manage(&d, Request::WifiDisconnect { addr: addr.clone(), platform: None }).await.unwrap();
    assert_eq!(timeout(Duration::from_secs(3), replacement.read(&mut [0])).await.unwrap().unwrap(), 0);
    let mut g = d.inner.lock().await;
    d.refresh_harmony_wifi(&mut g);
    assert!(!g.has_harmony_wifi(&addr));
    assert_eq!(g.current_transport(), Some(TransportKind::Usb));
    assert_eq!(std::fs::read_to_string(dir.join("wifi-devices.json")).unwrap(), "[]");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn harmony_wifi_pending_authorization_suppresses_an_existing_due_retry() {
    let (d, dir) = crate::core::tests::test_daemon("hdc-wifi-pending-retry");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let file = dir.join("wifi-devices.json");
    std::fs::write(&file, serde_json::json!([{"platform":"harmony","addr":addr}]).to_string()).unwrap();
    let mut device = usb(addr.clone());
    device.identity.state = "offline".into();
    device.identity.transport = Some(TransportKind::Wifi);
    let (_tx, rx) = watch::channel(device.identity);
    let mut old = device.actor.unwrap();
    old.1 = Some(rx);
    let mut g = d.inner.lock().await;
    g.set_harmony_wifi(addr.clone(), Some(old.clone()));
    let due = Instant::now();
    g.harmony.wifi.get_mut(&addr).unwrap().next = Some(due);
    drop(g);
    let connect = d.wifi.manage(&d, Request::WifiConnect { addr: addr.clone(), platform: HDC });
    let pending = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        assert!(stream.read(&mut [0; 1024]).await.unwrap() > 0);
        let mut g = d.inner.lock().await;
        d.refresh_harmony_wifi(&mut g);
        assert!(g.harmony.wifi[&addr].actor.0.same_channel(&old.0));
        assert_eq!(g.harmony.wifi[&addr].next, Some(due));
        drop(g);
        d.wifi.manage(&d, Request::WifiDisconnect { addr: addr.clone(), platform: None }).await.unwrap();
        stream.read_to_end(&mut Vec::new()).await.unwrap();
    };
    let (result, ()) = timeout(Duration::from_secs(60), async { tokio::join!(connect, pending) }).await.unwrap();
    assert!(result.unwrap_err().to_string().contains("cancelled"));
    let mut g = d.inner.lock().await;
    d.refresh_harmony_wifi(&mut g);
    assert!(g.harmony.wifi.is_empty());
    assert_eq!(std::fs::read_to_string(file).unwrap(), "[]");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn harmony_wifi_disconnect_cancels_pending_connect_without_persisting() {
    let (d, dir) = crate::core::tests::test_daemon("hdc-wifi-cancel");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    for bad in ["", "localhost:0", "host:65536", "missing-port"] {
        assert!(d.wifi.manage(&d, Request::WifiConnect { addr: bad.into(), platform: HDC }).await.is_err());
    }
    for platform in [HDC, None] {
        let connect = d.wifi.manage(&d, Request::WifiConnect { addr: addr.clone(), platform: HDC });
        let disconnect = async {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut bytes = [0; 1024];
            assert!(s.read(&mut bytes).await.unwrap() > 0);
            d.wifi.manage(&d, Request::WifiDisconnect { addr: addr.clone(), platform }).await.unwrap();
            s.read_to_end(&mut Vec::new()).await.unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(60), async { tokio::join!(connect, disconnect) }).await.unwrap();
        assert!(result.unwrap_err().to_string().contains("cancelled"));
        assert!(!dir.join("wifi-devices.json").exists());
        assert!(d.inner.lock().await.harmony.wifi.is_empty());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn harmony_wifi_restores_saved_target_without_usb_or_android_discovery() {
    let (d, dir) = crate::core::tests::test_daemon("hdc-wifi-restore");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let saved = serde_json::json!([
        {"platform":"harmony", "addr":addr},
        {"platform":"harmony", "addr":"invalid"},
        {"platform":"android", "addr":"phone:5555"}
    ]);
    std::fs::write(dir.join("wifi-devices.json"), saved.to_string()).unwrap();
    let mut g = d.inner.lock().await;
    d.refresh_harmony_wifi(&mut g);
    assert_eq!(g.harmony.wifi.len(), 1);
    let mut status = g.harmony.wifi[&addr].actor.1.clone().unwrap();
    let _stream = timeout(Duration::from_secs(60), accept(&listener)).await.unwrap();
    timeout(Duration::from_secs(3), status.wait_for(|s| s.state == "device")).await.unwrap().unwrap();
    d.refresh_harmony_wifi(&mut g);
    assert_eq!(g.peers[ID].identity.transport, Some(TransportKind::Wifi));
    let original = g.peers[ID].actor.clone().unwrap();
    drop(g);
    let req = Request::WifiConnect { addr: addr.clone(), platform: HDC };
    assert!(matches!(d.wifi.manage(&d, req).await.unwrap(), Response::Text { .. }));
    let mut g = d.inner.lock().await;
    assert!(g.peers[ID].actor.as_ref().unwrap().0.same_channel(&original.0));
    let mut other = usb(addr.clone());
    other.identity.id = "harmony:OTHER".into();
    g.peers.insert(other.identity.id.clone(), other);
    d.note_harmony(&mut g, vec![native::DeviceInfo { serial: "OTHER".into(), product: "Mate".into() }]);
    assert_eq!(g.peers.len(), 2, "same name is not a hardware identity");
    drop(g);
    drop(original);
    d.wifi.manage(&d, Request::WifiDisconnect { addr, platform: HDC }).await.unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn harmony_wifi_silent_peer_fails_health_check_without_eof() {
    tokio::task::LocalSet::new().run_until(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let key = HdcKeypair::generate(1024).unwrap();
        let abort = Abort::new();
        let connect = native::connect_tcp(&addr, key, NativeHost::new(|_| {}), &abort, Default::default());
        let (session, mut peer) = timeout(Duration::from_secs(5), async {
            tokio::join!(connect, accept(&listener))
        }).await.unwrap();
        let session = session.unwrap();
        tokio::time::pause();
        let start = Instant::now();
        timeout(Duration::from_secs(28), HarmonyExecutor::monitor(&session.device)).await.unwrap();
        assert!(start.elapsed() >= Duration::from_secs(25));
        tokio::time::resume();
        assert!(session.device.is_closed());
        assert!(session.device.status_message().contains("health check failed"));
        let mut decoder = TcpStreamDecoder::default();
        let mut buf = [0; 512];
        let probe = loop {
            let n = timeout(Duration::from_secs(1), peer.read(&mut buf)).await.unwrap().unwrap();
            assert_ne!(n, 0);
            decoder.push(&buf[..n]).unwrap();
            if let Some(msg) = decoder.pop() { break msg; }
        };
        assert_eq!(probe.command, CMD_UNITY_EXECUTE);
        assert_eq!(probe.payload, b"echo phone-use\0");
    }).await;
}

#[tokio::test]
async fn harmony_wifi_retry_cap_and_refusal() {
    let mut device = usb(String::new());
    device.identity.state = "offline".into();
    let (tx, rx) = watch::channel(device.identity);
    let mut actor = device.actor.take().unwrap();
    actor.1 = Some(rx);
    let mut link = Link::new(actor);
    let mut now = Instant::now();
    for seconds in [4, 8, 16, 32, 64, 120, 120] {
        assert!(!link.retry_due(now));
        now += Duration::from_secs(seconds);
        assert!(!link.retry_due(now - Duration::from_millis(1)));
        assert!(link.retry_due(now));
    }
    tx.send_modify(|r| r.state = "device".into());
    assert!(!link.retry_due(now));
    assert_eq!(link.delay, Duration::from_secs(4));
    tx.send_modify(|r| r.state = "HDC authorization refused: denied".into());
    assert!(!link.retry_due(now));
    assert!(!link.retry_due(now + Duration::from_secs(500)));
}
