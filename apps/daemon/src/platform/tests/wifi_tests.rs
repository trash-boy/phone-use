use super::*;
use phone_use_protocol::{Data, TransportKind};
use std::os::unix::fs::PermissionsExt;

const ADDR: &str = "10.0.0.9:5555";

mod mdns;

async fn update(d: &Daemon, adb: &FakeAdb, discovery: &mut AndroidDiscovery, list: &str) {
    *adb.list.lock().unwrap() = list.to_owned();
    let found = discover(&adb.server).await.unwrap();
    discovery.identify(&adb.server, &found, d.controlled_udid().as_deref()).await;
    let mut g = d.inner.lock().await;
    discovery.note_android(&mut g, &adb.server, Ok(found));
    d.publish(&g);
}

#[tokio::test]
async fn wifi_enable_prefers_usb_then_rebinds_the_same_selection() {
    tokio::task::LocalSet::new().run_until(async {
        let (mut d, dir) = crate::core::tests::test_daemon("wifi-routes");
        let adb = FakeAdb::new().await;
        Arc::get_mut(&mut d).unwrap().wifi.server = adb.server.clone();
        let mut scan = AndroidDiscovery::default();
        let usb = "SERIAL device model:Pixel transport_id:1\n";
        let wifi = "10.0.0.9:5555 device model:Pixel transport_id:2\n";
        let tls = "adb-SERIAL-abc._adb-tls-connect._tcp device model:Pixel transport_id:3\n";
        let id = "android:SERIAL";
        assert!(matches!(call(&d, Request::WifiEnable { port: 5555, platform: None }).await, Response::Error { .. }));
        update(&d, &adb, &mut scan, usb).await;
        {
            let mut g = d.inner.lock().await;
            g.persisted.selected_udid = Some(id.into());
            d.online_peer(&mut g, id).await;
            d.publish(&g);
        }
        assert!(text(call(&d, Request::WifiEnable { port: 5555, platform: None }).await).contains(ADDR));
        assert!(text(call(&d, Request::WifiList).await).contains(ADDR));
        update(&d, &adb, &mut scan, &format!("{wifi}{tls}{usb}")).await;
        assert!(text(call(&d, Request::ListDevices).await).contains("[USB]"));
        assert_eq!(d.inner.lock().await.peers.len(), 1);
        let listed = text(call(&d, Request::ListDevices).await);
        assert!(listed.contains("transport=usb") && !listed.contains("endpoint="));
        let report = text(call(&d, Request::Doctor).await);
        assert!(report.contains("Android ADB 10.0.0.9:5555 [device]"), "{report}");
        assert!(report.contains("adb-SERIAL-abc._adb-tls-connect._tcp [device]"));
        assert!(matches!(call(&d, Request::Screenshot { region: None }).await, Response::Image { .. }));
        assert!(adb.commands.lock().unwrap().iter().any(|s| s == "host:transport:SERIAL"));
        update(&d, &adb, &mut scan, wifi).await;
        assert!(text(call(&d, Request::ListDevices).await).contains("[Wi-Fi]"));
        let snapshot: crate::Snapshot = serde_json::from_str(&text(call(&d, Request::Daemon).await)).unwrap();
        assert_eq!(snapshot.transport, Some(TransportKind::Wifi));
        assert_eq!(snapshot.pinned.as_deref(), Some(id));
        assert_eq!(snapshot.device.unwrap().udid, id);
        assert_eq!(snapshot.devices.len(), 1);
        assert!(matches!(call(&d, Request::Screenshot { region: None }).await, Response::Image { .. }));
        assert!(adb.commands.lock().unwrap().iter().any(|s| s == "host:transport:10.0.0.9:5555"));
        let Response::Text { data: Some(Data::Status(status)), .. } = call(&d, Request::Status).await else { panic!() };
        assert_eq!(status.transport, Some(TransportKind::Wifi));
        assert_eq!(status.endpoint.as_deref(), Some(ADDR));
        assert_eq!(status.via.as_deref(), Some("ADB"));
        assert!(text(call(&d, Request::ListDevices).await).contains("via=ADB"));
        assert!(text(call(&d, Request::ListDevices).await).contains(&format!("transport=wifi endpoint={ADDR}")));
        assert!(matches!(call(&d, Request::WifiEnable { port: 5555, platform: None }).await, Response::Error { .. }));
        update(&d, &adb, &mut scan, tls).await;
        assert_eq!(d.inner.lock().await.peers[id].identity.transport, Some(TransportKind::Wifi));
        update(&d, &adb, &mut scan, &format!("{tls}{usb}OTHER device model:Pixel\n")).await;
        let g = d.inner.lock().await;
        assert_eq!(g.peers.len(), 2, "unknown serial must not merge by model");
        assert_eq!(g.peers[id].identity.transport, Some(TransportKind::Usb));
        assert_eq!(g.current_id(), Some(id));
        drop(g);
        std::fs::remove_dir_all(dir).unwrap();
    }).await;
}

#[tokio::test]
async fn wifi_legacy_pin_and_offline_route_do_not_override_a_ready_connection() {
    let adb = FakeAdb::new().await;
    let mut scan = AndroidDiscovery::default();
    let pin = "android:10.0.0.9:5555";
    for (state, expected) in [("device", "SERIAL"), ("offline", ADDR)] {
        *adb.list.lock().unwrap() = format!("SERIAL {state} transport_id:1\n{ADDR} device transport_id:2\n");
        let entries = discover(&adb.server).await.unwrap();
        scan.identify(&adb.server, &entries, Some(pin)).await;
        let routes = scan.routes(entries);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[pin].serial, expected);
    }
    assert_eq!(adb.commands.lock().unwrap().iter().filter(|s| s.contains("ro.serialno")).count(), 2);
}

#[tokio::test]
async fn wifi_saved_endpoints_retry_offline_and_forget_even_when_disconnected() {
    let (mut d, dir) = crate::core::tests::test_daemon("wifi-reconnect");
    let adb = FakeAdb::new().await;
    Arc::get_mut(&mut d).unwrap().wifi.server = adb.server.clone();
    let file = dir.join("wifi-devices.json");
    let pair = Request::WifiPair { addr: "phone:42".into(), code: "012345".into() };
    let connect = Request::WifiConnect { addr: ADDR.into(), platform: None };
    let disconnect = Request::WifiDisconnect { addr: ADDR.into(), platform: None };
    for req in [&pair, &connect, &disconnect, &Request::WifiEnable { port: 5555, platform: None }, &Request::WifiList] {
        assert_eq!(capability_of(req), None);
    }
    assert!(text(call(&d, pair).await).contains("Paired"));
    assert!(matches!(call(&d, Request::WifiConnect { addr: "bad:1".into(), platform: None }).await, Response::Error { .. }));
    assert!(!file.exists());
    for _ in 0..2 {
        assert!(text(call(&d, connect.clone()).await).contains(ADDR));
    }
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(saved, serde_json::json!([{"platform":"android","addr":ADDR}]));
    let restarted = Wifi::new(&dir, adb.server.clone());
    let mut entries = vec![DeviceEntry {
        serial: ADDR.into(),
        transport_id: None,
        model: String::new(),
        product: String::new(),
        state: "device".into(),
    }];
    assert!(restarted.reconnect(&entries, &AndroidDiscovery::default()).is_none());
    entries[0].state = "offline".into();
    restarted.reconnect(&entries, &AndroidDiscovery::default()).unwrap().await.unwrap();
    assert!(restarted.reconnect(&[], &AndroidDiscovery::default()).is_none(), "backoff");
    entries[0].state = "device".into();
    assert!(restarted.reconnect(&entries, &AndroidDiscovery::default()).is_none());
    let retry = restarted.reconnect(&[], &AndroidDiscovery::default()).unwrap();
    restarted.manage(&d, disconnect).await.unwrap();
    retry.await.unwrap();
    assert!(restarted.reconnect(&[], &AndroidDiscovery::default()).is_none());
    assert_eq!(adb.commands.lock().unwrap().last().unwrap(), &format!("host:disconnect:{ADDR}"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "[]");
    std::fs::write(&file, "invalid JSON").unwrap();
    let corrupt = Wifi::new(&dir, adb.server.clone());
    assert!(corrupt.manage(&d, connect).await.is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "invalid JSON");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn wifi_manual_connect_learns_the_ready_serial_without_multicast() {
    let (d, dir) = crate::core::tests::test_daemon("wifi-ready-serial");
    let adb = FakeAdb::new().await;
    let wifi = Wifi::new(&dir, adb.server.clone());
    *adb.list.lock().unwrap() = format!("{ADDR} device transport_id:3\n");
    wifi.manage(&d, Request::WifiConnect { addr: ADDR.into(), platform: None }).await.unwrap();
    let saved = Wifi::saved_targets(&dir).unwrap();
    assert_eq!(saved[0].serial.as_deref(), Some("HW-123"));
    assert_eq!(saved[0].addr, ADDR);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn wifi_disconnect_resolves_saved_harmony_before_discovery_and_respects_android_override() {
    let (d, dir) = crate::core::tests::test_daemon("wifi-platform-disconnect");
    let adb = FakeAdb::new().await;
    let wifi = Wifi::new(&dir, adb.server.clone());
    let file = dir.join("wifi-devices.json");
    let harmony = serde_json::json!({"platform":"harmony", "addr":ADDR});
    let android = serde_json::json!({"platform":"android", "addr":ADDR});
    std::fs::write(&file, serde_json::json!([harmony, android]).to_string()).unwrap();
    let disconnect = |platform| wifi.manage(&d, Request::WifiDisconnect { addr: ADDR.into(), platform });
    assert!(disconnect(None).await.unwrap_err().to_string().contains("--platform"));
    assert!(adb.commands.lock().unwrap().is_empty());
    disconnect(Some(phone_use_protocol::WifiPlatform::Android)).await.unwrap();
    let remaining: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(remaining, serde_json::json!([harmony]));
    disconnect(None).await.unwrap();
    assert_eq!(*adb.commands.lock().unwrap(), [format!("host:disconnect:{ADDR}")]);
    assert_eq!(std::fs::read_to_string(file).unwrap(), "[]");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn wifi_stalled_reconnect_times_out_and_disconnect_failure_still_forgets() {
    let (d, dir) = crate::core::tests::test_daemon("wifi-timeout");
    let file = dir.join("wifi-devices.json");
    std::fs::write(&file, r#"[{"platform":"harmony","addr":"other:1"},{"platform":"android","addr":"phone:2"}]"#)
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let wifi = Wifi::new(&dir, AdbServer::at("127.0.0.1", listener.local_addr().unwrap().port()));
    let retry = wifi.reconnect(&[], &AndroidDiscovery::default()).unwrap();
    let (mut stream, _) = listener.accept().await.unwrap();
    assert_eq!(request(&mut stream).await.as_deref(), Some("host:connect:phone:2"));
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(6)).await;
    retry.await.unwrap();
    tokio::time::resume();
    drop(listener);
    assert!(wifi.manage(&d, Request::WifiDisconnect { addr: "phone:2".into(), platform: None }).await.is_err());
    assert!(wifi.reconnect(&[], &AndroidDiscovery::default()).is_none());
    let remaining: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert_eq!(remaining, serde_json::json!([{"platform":"harmony","addr":"other:1"}]));
    std::fs::remove_dir_all(dir).unwrap();
}
