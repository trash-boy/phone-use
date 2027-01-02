use super::*;
use tokio::net::{TcpListener, UdpSocket};

const NAME: &str = "studio-0123456789abcdef";
const PASSWORD: &str = "0123456789abcdef0123456789abcdef";
const OLD: &str = "10.0.0.9:31001";
const NEW: &str = "10.0.0.9:41234";

fn scan_request(seconds: u32) -> Request {
    Request::WifiPairQr { name: NAME.into(), password: PASSWORD.into(), timeout: seconds }
}

fn answer(query: &[u8], instance: &str, port: u16) -> Vec<u8> {
    fn rr(out: &mut Vec<u8>, offset: u8, kind: u8, data: &[u8]) {
        out.extend([0xc0, offset, 0, kind, 0, 1, 0, 0, 0, 30, 0, data.len() as u8]);
        out.extend(data);
    }
    assert!(query.ends_with(&[0, 0, 12, 0x80, 1]));
    let mut out = query.to_vec();
    out[2] = 0x84;
    out[7] = 3;
    let name = out.len() as u8 + 12;
    let mut ptr = vec![instance.len() as u8];
    ptr.extend(instance.as_bytes());
    ptr.extend([0xc0, 12]);
    rr(&mut out, 12, 12, &ptr);
    let host = out.len() as u8 + 18;
    let mut srv = vec![0; 4];
    srv.extend(port.to_be_bytes());
    srv.extend(b"\x05phone\x05local\0");
    rr(&mut out, name, 33, &srv);
    rr(&mut out, host, 1, &[10, 0, 0, 9]);
    out
}

const BOTH_PORTS: &str = "adb-HW-123-abc _adb-tls-connect._tcp. 10.0.0.9:31001\n\
    adb-HW-123-abc _adb-tls-connect._tcp. 10.0.0.9:41234";

#[derive(Default, Clone, Copy, PartialEq)]
enum OldPort {
    #[default]
    Ready,
    OtherDevice,
    Offline,
    Stalled,
}

#[derive(Default, Clone, Copy)]
struct Behavior {
    omit_guid: bool,
    old: OldPort,
    delayed_alias: bool,
}

struct Mock {
    server: AdbServer,
    commands: Arc<Mutex<Vec<String>>>,
    tcp: tokio::task::JoinHandle<()>,
    udp: tokio::task::JoinHandle<()>,
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.tcp.abort();
        self.udp.abort();
    }
}

impl Mock {
    async fn start(pairing: bool, connect_port: u16, cache: &'static str) -> Self {
        Self::with_ports(pairing, vec![connect_port], cache).await
    }

    async fn with_ports(pairing: bool, ports: Vec<u16>, cache: &'static str) -> Self {
        Self::configured(pairing, ports, cache, Behavior::default()).await
    }

    async fn configured(pairing: bool, ports: Vec<u16>, cache: &'static str, behavior: Behavior) -> Self {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = AdbServer::at("127.0.0.1", listener.local_addr().unwrap().port())
            .with_mdns(socket.local_addr().unwrap());
        let udp = tokio::spawn(async move {
            let mut buf = [0; 512];
            let mut ports = ports.into_iter();
            let mut connect_port = 0;
            loop {
                let (n, peer) = socket.recv_from(&mut buf).await.unwrap();
                let query = &buf[..n];
                let pair = query[13..].starts_with(b"_adb-tls-pairing");
                if !pair { connect_port = ports.next().unwrap_or(connect_port); }
                let wrong = if pair { "studio-other" } else { "adb-OTHER-aaa" };
                if pair || !behavior.omit_guid {
                    socket.send_to(&answer(query, wrong, 34000), peer).await.unwrap();
                }
                let (instance, port) = if pair && pairing { (NAME, 33333) }
                    else if !pair && connect_port != 0 { ("adb-HW-123-abc", connect_port) }
                    else { continue };
                socket.send_to(&answer(query, instance, port), peer).await.unwrap();
            }
        });
        let commands = Arc::new(Mutex::new(Vec::new()));
        let log = commands.clone();
        let tcp = tokio::spawn(async move {
            let mut stalled = Vec::new();
            let mut listed = false;
            loop {
                let (mut s, _) = listener.accept().await.unwrap();
                let Some(cmd) = request(&mut s).await else { continue };
                log.lock().unwrap().push(cmd.clone());
                if let Some(transport) = cmd.strip_prefix("host:transport:") {
                    s.write_all(b"OKAY").await.unwrap();
                    let probe = request(&mut s).await.unwrap();
                    assert_eq!(probe, "exec:getprop ro.serialno");
                    log.lock().unwrap().push(probe);
                    let id = if transport == OLD && behavior.old == OldPort::OtherDevice { "B" } else { "HW-123" };
                    s.write_all(format!("OKAY{id}\n").as_bytes()).await.unwrap();
                    continue;
                }
                let body = match cmd.as_str() {
                    "host:mdns:services" => cache,
                    "host:devices-l" if behavior.delayed_alias => {
                        if listed { "adb-HW-123-abc._adb-tls-connect._tcp device transport_id:4\n" }
                        else { listed = true; "" }
                    }
                    "host:devices-l" if behavior.old == OldPort::Offline =>
                        "10.0.0.9:31001 offline transport_id:1\n10.0.0.9:41234 device transport_id:2\n",
                    "host:devices-l" => "10.0.0.9:31001 device transport_id:1\n10.0.0.9:41234 device transport_id:2\n",
                    "host:pair:0123456789abcdef0123456789abcdef:10.0.0.9:33333" => {
                        if behavior.omit_guid { "Successfully paired to 10.0.0.9:33333" }
                        else { "Successfully paired to 10.0.0.9:33333 [guid=adb-HW-123-abc]" }
                    }
                    "host:connect:10.0.0.9:41234" => "connected to 10.0.0.9:41234",
                    "host:connect:10.0.0.9:31001" => match behavior.old {
                        OldPort::Offline => "already connected to 10.0.0.9:31001",
                        OldPort::Stalled => { stalled.push(s); continue; }
                        _ => "connected to 10.0.0.9:31001",
                    },
                    "host:disconnect:10.0.0.9:41234" => "disconnected 10.0.0.9:41234",
                    _ => "failed to connect",
                };
                let _ = s.write_all(format!("OKAY{:04x}{body}", body.len()).as_bytes()).await;
            }
        });
        Self { server, commands, tcp, udp }
    }
}

#[tokio::test]
async fn wifi_qr_pairs_matching_instance_then_connects_only_the_paired_serial() {
    let (d, dir) = crate::core::tests::test_daemon("wifi-qr");
    let mock = Mock::start(true, 41234, "adb-HW-123-abc _adb-tls-connect._tcp. 10.0.0.9:31001").await;
    let wifi = Wifi::new(&dir, mock.server.clone());
    let response = wifi.manage(&d, scan_request(5)).await.unwrap();
    assert!(matches!(response, Response::Text { data: Some(Data::WifiConnected { addr }), .. } if addr == NEW));
    assert_eq!(*mock.commands.lock().unwrap(), ["host:mdns:services", &format!("host:pair:{PASSWORD}:10.0.0.9:33333"),
        "host:mdns:services", "host:connect:10.0.0.9:41234",
        "host:devices-l", "host:transport:10.0.0.9:41234", "exec:getprop ro.serialno"]);
    let raw = std::fs::read_to_string(dir.join("wifi-devices.json")).unwrap();
    assert!(!raw.contains(PASSWORD) && !raw.contains(NAME));
    let saved = Wifi::saved_targets(&dir).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].serial.as_deref(), Some("HW-123"));
    assert_eq!(saved[0].addr, NEW);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn wifi_qr_retries_stale_cache_after_pairing_and_saves_only_the_live_port() {
    let (d, dir) = crate::core::tests::test_daemon("wifi-qr-refresh");
    let mock = Mock::with_ports(true, vec![0, 41234],
        "adb-HW-123-abc _adb-tls-connect._tcp. 10.0.0.9:41233").await;
    let wifi = Wifi::new(&dir, mock.server.clone());
    wifi.manage(&d, scan_request(5)).await.unwrap();
    assert_eq!(*mock.commands.lock().unwrap(), ["host:mdns:services", &format!("host:pair:{PASSWORD}:10.0.0.9:33333"),
        "host:mdns:services", "host:connect:10.0.0.9:41233", "host:mdns:services", "host:connect:10.0.0.9:41234",
        "host:devices-l", "host:transport:10.0.0.9:41234", "exec:getprop ro.serialno"]);
    let saved = Wifi::saved_targets(&dir).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].addr, NEW);
    assert_eq!(saved[0].serial.as_deref(), Some("HW-123"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn wifi_qr_tries_other_addresses_for_the_same_serial_in_one_browse() {
    let (d, dir) = crate::core::tests::test_daemon("wifi-qr-alternates");
    let mock = Mock::start(true, 0, "adb-HW-123-abc _adb-tls-connect._tcp. 10.0.0.9:41233\n\
        adb-HW-123-abc _adb-tls-connect._tcp. 10.0.0.9:41234").await;
    let wifi = Wifi::new(&dir, mock.server.clone());
    wifi.manage(&d, scan_request(5)).await.unwrap();
    assert_eq!(*mock.commands.lock().unwrap(), ["host:mdns:services", &format!("host:pair:{PASSWORD}:10.0.0.9:33333"),
        "host:mdns:services", "host:connect:10.0.0.9:41233", "host:connect:10.0.0.9:41234",
        "host:devices-l", "host:transport:10.0.0.9:41234", "exec:getprop ro.serialno"]);
    assert_eq!(Wifi::saved_targets(&dir).unwrap()[0].addr, NEW);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn wifi_qr_without_guid_ignores_stale_cache_then_verifies_the_live_device() {
    let (d, dir) = crate::core::tests::test_daemon("wifi-qr-no-guid");
    // B is still authorized and would even pass a serial check at the old port.
    let mock = Mock::configured(true, vec![0, 41234], "adb-B-old _adb-tls-connect._tcp. 10.0.0.9:31001",
        Behavior { omit_guid: true, old: OldPort::OtherDevice, ..Default::default() }).await;
    let wifi = Wifi::new(&dir, mock.server.clone());
    wifi.manage(&d, scan_request(5)).await.unwrap();
    assert_eq!(*mock.commands.lock().unwrap(), ["host:mdns:services", &format!("host:pair:{PASSWORD}:10.0.0.9:33333"),
        "host:mdns:services", "host:mdns:services", "host:connect:10.0.0.9:41234",
        "host:devices-l", "host:transport:10.0.0.9:41234", "exec:getprop ro.serialno"]);
    let saved = Wifi::saved_targets(&dir).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].addr, NEW);
    assert_eq!(saved[0].serial.as_deref(), Some("HW-123"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn wifi_qr_waits_for_the_exact_live_instance_when_adb_lists_only_a_name() {
    let (d, dir) = crate::core::tests::test_daemon("wifi-qr-alias");
    let mock = Mock::configured(true, vec![41234], "", Behavior { delayed_alias: true, ..Default::default() }).await;
    let wifi = Wifi::new(&dir, mock.server.clone());
    wifi.manage(&d, scan_request(5)).await.unwrap();
    assert_eq!(*mock.commands.lock().unwrap(), ["host:mdns:services", &format!("host:pair:{PASSWORD}:10.0.0.9:33333"),
        "host:mdns:services", "host:connect:10.0.0.9:41234", "host:devices-l", "host:devices-l",
        "host:transport:adb-HW-123-abc._adb-tls-connect._tcp", "exec:getprop ro.serialno"]);
    assert_eq!(Wifi::saved_targets(&dir).unwrap()[0].addr, NEW);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn wifi_qr_rejects_offline_ack_and_wrong_hardware_before_saving() {
    let (d, dir) = crate::core::tests::test_daemon("wifi-qr-confirm");
    for old in [OldPort::Offline, OldPort::OtherDevice] {
        let mock = Mock::configured(true, vec![0], BOTH_PORTS, Behavior { old, ..Default::default() }).await;
        let wifi = Wifi::new(&dir, mock.server.clone());
        wifi.manage(&d, scan_request(5)).await.unwrap();
        let commands = mock.commands.lock().unwrap();
        let connects: Vec<_> = commands.iter().filter_map(|cmd| cmd.strip_prefix("host:connect:")).collect();
        assert_eq!(connects, [OLD, NEW]);
        assert_eq!(commands.iter().any(|cmd| cmd == "host:transport:10.0.0.9:31001"), old == OldPort::OtherDevice);
        assert_eq!(Wifi::saved_targets(&dir).unwrap()[0].addr, NEW);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

fn save_old(dir: &std::path::Path) {
    std::fs::write(dir.join("wifi-devices.json"),
        format!(r#"[{{"platform":"android","addr":"{OLD}","serial":"HW-123"}}]"#)).unwrap();
}

#[tokio::test]
async fn wifi_mdns_reconnect_reaches_second_port_after_stall_offline_or_mismatch() {
    let (_d, dir) = crate::core::tests::test_daemon("wifi-mdns-budget");
    for old in [OldPort::Stalled, OldPort::Offline, OldPort::OtherDevice] {
        save_old(&dir);
        let mock = Mock::configured(false, vec![0], BOTH_PORTS, Behavior { old, ..Default::default() }).await;
        let wifi = Wifi::new(&dir, mock.server.clone());
        let retry = wifi.reconnect(&[], &AndroidDiscovery::default()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), retry).await.unwrap().unwrap();
        let commands = mock.commands.lock().unwrap();
        let connects: Vec<_> = commands.iter().filter_map(|cmd| cmd.strip_prefix("host:connect:")).collect();
        assert_eq!(connects, [OLD, NEW]);
        assert_eq!(Wifi::saved_targets(&dir).unwrap()[0].addr, NEW);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn wifi_mdns_ready_address_reused_by_another_phone_does_not_suppress_following() {
    let (_d, dir) = crate::core::tests::test_daemon("wifi-mdns-ready-reuse");
    save_old(&dir);
    for (old, port) in [(OldPort::Ready, 41234), (OldPort::OtherDevice, 0), (OldPort::OtherDevice, 41234)] {
        let mock = Mock::configured(false, vec![port], "", Behavior { old, ..Default::default() }).await;
        let wifi = Wifi::new(&dir, mock.server.clone());
        let mut scan = AndroidDiscovery::default();
        let entries = mock.server.devices().await.unwrap();
        scan.identify(&mock.server, &entries, None).await;
        wifi.learn_serials(&scan, &entries);
        mock.commands.lock().unwrap().clear();
        let retry = wifi.reconnect(&entries, &scan);
        if old == OldPort::Ready {
            assert!(retry.is_none());
            assert!(mock.commands.lock().unwrap().is_empty());
            continue;
        }
        retry.unwrap().await.unwrap();
        let saved = Wifi::saved_targets(&dir).unwrap();
        assert_eq!(saved[0].serial.as_deref(), Some("HW-123"));
        assert_eq!(saved[0].addr, if port == 0 { OLD } else { NEW });
        assert!(!mock.commands.lock().unwrap().iter().any(|cmd| cmd == "host:connect:10.0.0.9:31001"));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn wifi_mdns_stale_cache_or_disputed_socket_cannot_trigger_static_retry() {
    let (_d, dir) = crate::core::tests::test_daemon("wifi-mdns-identity");
    let file = dir.join("wifi-devices.json");
    // The responder always announces OTHER on 34000. Exercise cache vs live,
    // two live claims, and two conflicting cache entries with no live owner.
    for (addr, port, cache) in [
        ("10.0.0.9:34000", 0, "adb-HW-123-old _adb-tls-connect._tcp. 10.0.0.9:34000"),
        ("10.0.0.9:34000", 34000, ""),
        (OLD, 0, "adb-HW-123-old _adb-tls-connect._tcp. 10.0.0.9:31001\n\
            adb-B-new _adb-tls-connect._tcp. 10.0.0.9:31001"),
    ] {
        let initial = format!(r#"[{{"platform":"android","addr":"{addr}","serial":"HW-123"}}]"#);
        std::fs::write(&file, &initial).unwrap();
        let mock = Mock::start(false, port, cache).await;
        Wifi::new(&dir, mock.server.clone()).reconnect(&[], &AndroidDiscovery::default()).unwrap().await.unwrap();
        assert_eq!(*mock.commands.lock().unwrap(), ["host:mdns:services"]);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), initial);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn wifi_mdns_address_reuse_preserves_both_serials_across_restart() {
    let (d, dir) = crate::core::tests::test_daemon("wifi-mdns-reuse");
    let file = dir.join("wifi-devices.json");
    let initial = serde_json::json!([
        {"platform":"android", "addr":"10.0.0.9:32000", "serial":"HW-123"},
        {"platform":"android", "addr":NEW, "serial":"B"}
    ]).to_string();
    std::fs::write(&file, &initial).unwrap();
    let first = Mock::start(false, 41234, "").await;
    Wifi::new(&dir, first.server.clone()).reconnect(&[], &AndroidDiscovery::default()).unwrap().await.unwrap();
    assert_eq!(*first.commands.lock().unwrap(), ["host:mdns:services"]);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), initial);

    // After restart B becomes reachable elsewhere. Its move frees the port for HW-123.
    let mock = Mock::configured(false, vec![41234], "adb-B-new _adb-tls-connect._tcp. 10.0.0.9:31001",
        Behavior { old: OldPort::OtherDevice, ..Default::default() }).await;
    let wifi = Wifi::new(&dir, mock.server.clone());
    for _ in 0..2 { wifi.reconnect(&[], &AndroidDiscovery::default()).unwrap().await.unwrap(); }
    let moved = Wifi::saved_targets(&dir).unwrap();
    assert_eq!(moved.len(), 2);
    assert!(moved.iter().any(|t| t.serial.as_deref() == Some("B") && t.addr == OLD));
    let restarted = Wifi::new(&dir, mock.server.clone());
    restarted.reconnect(&[], &AndroidDiscovery::default()).unwrap().await.unwrap();
    let saved = Wifi::saved_targets(&dir).unwrap();
    assert_eq!(saved.len(), 2);
    assert!(saved.iter().any(|t| t.serial.as_deref() == Some("HW-123") && t.addr == NEW));
    restarted.manage(&d, Request::WifiDisconnect { addr: NEW.into(), platform: None }).await.unwrap();
    let remaining = Wifi::saved_targets(&dir).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].serial.as_deref(), Some("B"));
    assert_eq!(remaining[0].addr, OLD);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn wifi_mdns_port_move_after_restart_and_queued_disconnect_stop_following() {
    let (d, dir) = crate::core::tests::test_daemon("wifi-mdns-move");
    let initial = Mock::start(false, 31001, "").await;
    Wifi::new(&dir, initial.server.clone()).manage(&d, Request::WifiConnect { addr: OLD.into(), platform: None }).await.unwrap();
    assert_eq!(Wifi::saved_targets(&dir).unwrap()[0].serial.as_deref(), Some("HW-123"));
    let failed = Mock::start(false, 41233, "").await;
    Wifi::new(&dir, failed.server.clone()).reconnect(&[], &AndroidDiscovery::default()).unwrap().await.unwrap();
    assert_eq!(Wifi::saved_targets(&dir).unwrap()[0].addr, OLD);
    let mock = Mock::start(false, 41234, "").await;
    let wifi = Wifi::new(&dir, mock.server.clone());
    let retry = wifi.reconnect(&[DeviceEntry { serial: OLD.into(), state: "offline".into(),
        model: String::new(), product: String::new(), transport_id: None }], &AndroidDiscovery::default()).unwrap();
    assert!(wifi.reconnect(&[], &AndroidDiscovery::default()).is_none());
    retry.await.unwrap();
    let saved = Wifi::saved_targets(&dir).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].addr, NEW);
    assert_eq!(saved[0].serial.as_deref(), Some("HW-123"));
    wifi.manage(&d, Request::WifiDisconnect { addr: OLD.into(), platform: None }).await.unwrap();
    assert_eq!(*mock.commands.lock().unwrap(), ["host:mdns:services", "host:connect:10.0.0.9:41234",
        "host:devices-l", "host:transport:10.0.0.9:41234", "exec:getprop ro.serialno", "host:disconnect:10.0.0.9:41234"]);
    assert!(wifi.reconnect(&[], &AndroidDiscovery::default()).is_none());
    assert!(Wifi::saved_targets(&dir).unwrap().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn wifi_qr_disconnect_after_failed_connect_cancels_rediscovery() {
    let (d, dir) = crate::core::tests::test_daemon("wifi-qr-retry-cancel");
    let mock = Mock::with_ports(true, vec![41233, 41234], "").await;
    let wifi = Wifi::new(&dir, mock.server.clone());
    let scan = wifi.manage(&d, scan_request(5));
    let disconnect = async {
        loop {
            if mock.commands.lock().unwrap().iter().any(|cmd| cmd == "host:connect:10.0.0.9:41233") { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        wifi.manage(&d, Request::WifiDisconnect { addr: NEW.into(), platform: None }).await.unwrap();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(4), async { tokio::join!(scan, disconnect) }).await.unwrap();
    assert!(result.unwrap_err().to_string().contains("cancelled"));
    assert!(!mock.commands.lock().unwrap().iter().any(|cmd| cmd == "host:connect:10.0.0.9:41234"));
    assert!(Wifi::saved_targets(&dir).unwrap().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn wifi_qr_disconnect_and_replacement_cancel_pending_discovery() {
    let (d, dir) = crate::core::tests::test_daemon("wifi-qr-cancel");
    let mock = Mock::start(true, 41234, "").await;
    let wifi = Wifi::new(&dir, mock.server.clone());
    let first = wifi.manage(&d, scan_request(10));
    let second = wifi.manage(&d, scan_request(10));
    tokio::pin!(first, second);
    // Start each scan and suspend it in UDP discovery before the next operation.
    for scan in [&mut first, &mut second] {
        tokio::select! {
            biased;
            _ = scan => panic!("scan completed before discovery"),
            _ = tokio::task::yield_now() => (),
        }
    }
    assert!(first.await.unwrap_err().to_string().contains("cancelled"));
    wifi.manage(&d, Request::WifiDisconnect { addr: NEW.into(), platform: None }).await.unwrap();
    assert!(second.await.unwrap_err().to_string().contains("cancelled"));
    assert!(mock.commands.lock().unwrap().iter().all(|cmd| !cmd.starts_with("host:pair:") && !cmd.starts_with("host:connect:")));
    assert!(Wifi::saved_targets(&dir).unwrap().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn wifi_legacy_serial_is_learned_only_from_a_ready_matching_transport() {
    let (_d, dir) = crate::core::tests::test_daemon("wifi-mdns-upgrade");
    let adb = FakeAdb::new().await;
    let wifi = Wifi::new(&dir, adb.server.clone());
    let file = dir.join("wifi-devices.json");
    std::fs::write(&file, format!(r#"[{{"platform":"android","addr":"{OLD}"}}]"#)).unwrap();
    let mut scan = AndroidDiscovery::default();
    *adb.list.lock().unwrap() = format!("{OLD} offline transport_id:1\n{NEW} device transport_id:2\n");
    let entries = discover(&adb.server).await.unwrap();
    scan.identify(&adb.server, &entries, None).await;
    wifi.learn_serials(&scan, &entries);
    assert_eq!(Wifi::saved_targets(&dir).unwrap()[0].serial, None);
    *adb.list.lock().unwrap() = format!("{OLD} device transport_id:3\n");
    let entries = discover(&adb.server).await.unwrap();
    scan.identify(&adb.server, &entries, None).await;
    wifi.learn_serials(&scan, &entries);
    assert_eq!(Wifi::saved_targets(&dir).unwrap()[0].serial.as_deref(), Some("HW-123"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn wifi_qr_uses_adb_cache_and_times_out_without_matching_scan() {
    let (d, dir) = crate::core::tests::test_daemon("wifi-qr-timeout");
    let mock = Mock::start(false, 0, "").await;
    let wifi = Wifi::new(&dir, mock.server.clone());
    assert!(wifi.manage(&d, scan_request(0)).await.is_err());
    assert!(wifi.manage(&d, scan_request(1)).await.is_err());
    assert!(mock.commands.lock().unwrap().iter().all(|cmd| cmd == "host:mdns:services"));
    assert!(Wifi::saved_targets(&dir).unwrap().is_empty());
    let cache = Mock::start(false, 0, "studio-0123456789abcdef _adb-tls-pairing._tcp. 10.0.0.9:33333\n\
        adb-HW-123-abc _adb-tls-connect._tcp. 10.0.0.9:41234").await;
    let wifi = Wifi::new(&dir, cache.server.clone());
    wifi.manage(&d, scan_request(5)).await.unwrap();
    assert_eq!(Wifi::saved_targets(&dir).unwrap()[0].addr, NEW);
    std::fs::remove_dir_all(dir).unwrap();
}
