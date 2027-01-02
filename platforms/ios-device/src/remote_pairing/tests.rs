use super::*;
use idevice::remote_pairing::PairableHostInfo;
use phone_use_runtime::mdns::Service;
use serde_json::json;
use std::fs;
use tokio::net::TcpListener;
use tokio::time::timeout;

mod loopback;

const UDID: &str = "00008110-001234567890ABCD";

fn record() -> Record {
    let mut keys = RpPairingFile::generate("test host");
    keys.alt_irk = Some(vec![7; 16]);
    Record { device: PairedDevice { udid: UDID.into(), name: "测试 iPhone".into(), model: "iPhone14,4".into() }, keys }
}

#[test]
fn pairing_publishes_peer_metadata_and_failed_replacements_preserve_working_keys() {
    let dir = tempfile::tempdir().unwrap();
    let store = RemotePairingStore::new(dir.path());
    let first = record();
    let mut peer = idevice::remote_pairing::PeerDevice {
        account_id: "test".into(),
        name: first.device.name.clone(),
        model: first.device.model.clone(),
        remotepairing_udid: UDID.into(),
        alt_irk: first.keys.alt_irk.clone().unwrap(),
    };
    let public = first.keys.e_public_key;
    assert_eq!(store.save_peer(None, &peer, first.keys).unwrap(), first.device);
    assert!(store.save_peer(Some("abcd"), &peer, record().keys).is_err());
    assert!(store.load("abcd").unwrap().is_none());
    peer.name = "x".repeat(65536);
    assert!(store.save_peer(Some(UDID), &peer, record().keys).is_err());
    let mut inconsistent = record();
    inconsistent.keys.e_public_key = public;
    assert!(store.save(&inconsistent).is_err());
    let saved = store.load(UDID).unwrap().unwrap();
    assert_eq!(saved.keys.e_public_key, public);
    assert_eq!(saved.device, first.device);
    assert_eq!(fs::read_dir(&store.dir).unwrap().count(), 1);
    peer.name = "USB bootstrap".into();
    peer.remotepairing_udid = UDID.to_ascii_lowercase();
    store.save_peer(Some(UDID), &peer, record().keys).unwrap();
    assert_eq!(store.load(UDID).unwrap().unwrap().device.name, peer.name);
}

#[test]
fn atomic_private_plist_is_idevice_compatible_and_replaces_the_inode() {
    let dir = tempfile::tempdir().unwrap();
    let store = RemotePairingStore::new(dir.path());
    assert!(store.records().unwrap().is_empty());
    let first = record();
    store.save(&first).unwrap();
    let path = dir.path().join("remote-pairing").join(format!("{UDID}.plist"));
    let previous = dir.path().join("old");
    fs::hard_link(&path, &previous).unwrap();
    let next = record();
    store.save(&next).unwrap();
    assert!(matches!(store.ensure_current(&first), Err(DeviceError::NotPaired)));
    store.ensure_current(&next).unwrap();
    let saved = store.load(UDID).unwrap().unwrap();
    assert_eq!(saved.device, next.device);
    assert_eq!(saved.keys.alt_irk(), next.keys.alt_irk());
    assert_eq!(saved.keys.private_key_bytes(), next.keys.private_key_bytes());
    let old = RpPairingFile::from_bytes(&fs::read(previous).unwrap()).unwrap();
    assert_eq!(old.public_key_bytes(), first.keys.public_key_bytes());
    assert_ne!(old.public_key_bytes(), saved.keys.public_key_bytes());
    assert_eq!(fs::read_dir(&store.dir).unwrap().count(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(store.load(UDID), Err(DeviceError::Io(e)) if e.kind() == std::io::ErrorKind::PermissionDenied));
    }
}

#[test]
fn rejects_unsafe_incomplete_or_misfiled_records_and_cleans_up_failed_persist() {
    let dir = tempfile::tempdir().unwrap();
    let store = RemotePairingStore::new(dir.path());
    let mut item = record();
    for bad in ["", "../abc", "/dev/null", "--", "x\\y"] {
        item.device.udid = bad.into();
        assert!(store.save(&item).is_err());
        assert!(store.load(bad).is_err());
    }
    assert!(!store.dir.exists());
    item.device.udid = UDID.into();
    store.save(&item).unwrap();
    item.keys.alt_irk = None;
    assert!(store.save(&item).is_err());
    fs::copy(store.dir.join(format!("{UDID}.plist")), store.dir.join("abcd.plist")).unwrap();
    fs::write(store.dir.join("dead.plist"), b"broken").unwrap();
    assert!(store.load("abcd").is_err());
    assert!(store.load("dead").is_err());
    assert_eq!(store.records().unwrap().len(), 1);
    fs::create_dir(store.dir.join("bad.plist")).unwrap();
    let mut bad = record();
    bad.device.udid = "bad".into();
    assert!(store.save(&bad).is_err());
    assert_eq!(fs::read_dir(store.dir).unwrap().count(), 4);
}

#[tokio::test]
async fn discovery_requires_an_unambiguous_matching_tag_and_preserves_manual_endpoints() {
    let host = PairableHostInfo { alt_irk: [7; 16], ..Default::default() };
    let mut service = Service {
        instance: UDID.into(), target: "test.local.".into(), addr: "127.0.0.1:49152".parse().unwrap(),
        txt: vec![b"AUTHTAG=bad".to_vec(), vec![255]],
    };
    let kind = ServiceKind::RemotePairing;
    let records = [record()];
    assert!(discovery::endpoint(kind, service.clone(), &records).paired.is_none());
    service.txt.extend(host.mdns_txt_records("rotating-id").into_iter().map(|(k, v)| format!("{k}={v}").into_bytes()));
    let matched = discovery::endpoint(kind, service.clone(), &records);
    assert_eq!(matched.paired.as_ref(), Some(&records[0].device));
    assert_eq!(matched.identifier.as_deref(), Some("rotating-id"));
    let paired_dir = tempfile::tempdir().unwrap();
    let paired = RemotePairingStore::new(paired_dir.path());
    assert!(paired.devices(vec![service.clone()]).unwrap().is_empty());
    paired.save(&records[0]).unwrap();
    let endpoints = paired.devices(vec![service.clone()]).unwrap();
    assert_eq!(endpoints.len(), 1);
    let device = Device::from_usb(&endpoints[0]);
    assert_eq!(device.udid, UDID);
    assert!(device.is_remote_pairing() && device.paired().await.unwrap());
    assert_eq!(device.network_address(), Some(service.addr.to_string()));
    assert!(device.usb().is_err());
    paired.save(&record()).unwrap();
    assert!(!device.is_connection(&paired.devices(vec![service.clone()]).unwrap()[0]));
    assert!(!device.paired().await.unwrap());
    assert!(discovery::endpoint(kind, service.clone(), &[record(), record()]).paired.is_none());
    service.txt.push(b"Identifier=other".to_vec());
    assert!(discovery::endpoint(kind, service.clone(), &records).paired.is_none());
    service.txt.retain(|s| !s.starts_with(b"identifier="));
    let manual = discovery::endpoint(ServiceKind::ManualPairing, service.clone(), &records);
    assert_eq!(manual.addr, service.addr);
    assert_eq!(manual.kind, ServiceKind::ManualPairing);
    assert!(manual.paired.is_none());
    let dir = tempfile::tempdir().unwrap();
    let store = RemotePairingStore::new(dir.path());
    assert!(matches!(manual.open_tunnel(&store).await, Err(DeviceError::InvalidInput(_))));
    let unknown = discovery::endpoint(kind, service, &records);
    assert!(matches!(unknown.open_tunnel(&store).await, Err(DeviceError::NotPaired)));
}

#[test]
fn pin_validation_and_ipv6_parameters() {
    assert_eq!(PairingPin::new("003456").unwrap().0, "003456");
    for code in ["", "12345", "1234567", "12345 ", "abcd12", "１２３４５６"] {
        assert!(PairingPin::new(code).is_err());
    }
    let mut info = TunnelInfo {
        client_address: "fd00::2".into(),
        server_address: "fd00::1".into(),
        netmask: String::new(),
        server_rsd_port: 1234,
        mtu: 16000,
    };
    assert_eq!(parameters(&info).unwrap().2, 8132);
    info.mtu = 1;
    assert!(parameters(&info).is_err());
    info.mtu = 1280;
    assert_eq!(parameters(&info).unwrap().2, 1220);
    info.server_rsd_port = 0;
    assert!(parameters(&info).is_err());
    info.server_rsd_port = 1234;
    for ip in ["invalid", "127.0.0.1", "::", "fd00::2", "ff02::1"] {
        info.server_address = ip.into();
        assert!(parameters(&info).is_err());
    }
}

async fn reject_verify(listener: &TcpListener) -> RpPairingSocket<TcpStream> {
    let (stream, _) = listener.accept().await.unwrap();
    let mut peer = RpPairingSocket::new_device(stream);
    assert!(peer.recv_plain().await.unwrap().as_dictionary().unwrap().contains_key("request"));
    peer.send_plain(json!({"response":{"_1":{"handshake":{"_0":{}}}}}), 0).await.unwrap();
    peer.recv_plain().await.unwrap();
    peer.send_plain(json!({"event":{"_0":{"pairingData":{"_0":{"data":"BwEC"}}}}}), 1).await.unwrap();
    peer.recv_plain().await.unwrap(); // pairVerifyFailed
    peer
}

#[tokio::test]
async fn reconnect_never_reenters_pair_setup_after_failed_verification() {
    let dir = tempfile::tempdir().unwrap();
    let store = RemotePairingStore::new(dir.path());
    store.save(&record()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    timeout(Duration::from_secs(5), async {
        tokio::join!(async {
            assert!(matches!(store.open_tunnel(UDID, addr).await, Err(DeviceError::NotPaired)));
        }, async {
            let mut peer = reject_verify(&listener).await;
            assert!(peer.recv_plain().await.is_err());
        });
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn consent_failure_and_cancellation_release_pairing_guard_without_publishing_keys() {
    let dir = tempfile::tempdir().unwrap();
    let store = RemotePairingStore::new(dir.path());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    async fn pin() -> PairingPin {
        panic!("no PIN on rejection")
    }
    let network = Device::from_usb(&crate::UsbDevice { udid: UDID.into(), device_id: 1,
        transport: MuxTransport::Network { addr: addr.ip(), scope_id: None } });
    assert!(matches!(store.pair_usb(&network, pin).await, Err(DeviceError::InvalidInput(_))));
    timeout(Duration::from_secs(5), async {
        tokio::select! {
            _ = store.pair_wireless(addr, pin) => panic!("unexpected completion"),
            _ = async {
                let (_socket, _) = listener.accept().await.unwrap();
                assert!(matches!(store.pair_wireless(addr, pin).await, Err(DeviceError::PairingPending)));
            } => ()
        }
        tokio::join!(async {
            assert!(matches!(store.pair_wireless(addr, pin).await, Err(DeviceError::PairingDenied)));
        }, async {
            let mut peer = reject_verify(&listener).await;
            peer.recv_plain().await.unwrap();
            peer.send_plain(json!({"event":{"_0":{"pairingRejectedWithError":{}}}}), 2).await.unwrap();
        });
    })
    .await
    .unwrap();
    assert!(!store.dir.exists());
    assert!(PAIRING.try_lock().is_ok());
}

#[tokio::test]
async fn lockdown_setup_requests_pin_only_after_the_challenge_and_does_not_save_on_disconnect() {
    use std::cell::Cell;
    let dir = tempfile::tempdir().unwrap();
    let store = RemotePairingStore::new(dir.path());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stream = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
    let lockdown = RemotePairingLockdownService::new(idevice::Idevice::new(Box::new(stream), LABEL));
    let client = lockdown.into_client(LABEL).unwrap();
    let requested = Cell::new(false);
    timeout(Duration::from_secs(5), async {
        let setup = store.setup(client, Some(UDID), || async {
            assert!(!requested.replace(true));
            PairingPin::new("003456").unwrap()
        });
        let phone = async {
            let mut peer = reject_verify(&listener).await;
            peer.recv_plain().await.unwrap();
            assert!(!requested.get());
            // A salt and public value in the server's TLV8 challenge. Disconnect before completion.
            let data = RpPairingSocket::<TcpStream>::serialize_bytes(&[2, 1, 1, 3, 1, 5]);
            peer.send_plain(json!({"event":{"_0":{"pairingData":{"_0":{"data":data}}}}}), 2).await.unwrap();
            peer.recv_plain().await.unwrap();
        };
        let (result, ()) = tokio::join!(setup, phone);
        assert!(result.is_err());
    })
    .await
    .unwrap();
    assert!(requested.get());
    assert!(!store.dir.exists());
}

#[test]
fn system_hint_requires_the_requested_paired_network_device() {
    let mut value = json!({"result":{"devices":[{"hardwareProperties":{"udid":UDID},"connectionProperties":{
        "pairingState":"paired", "transportType":"localNetwork", "tunnelIPAddress":"fd00::1"
    }}]}});
    let parse = |v: &serde_json::Value| system::parse(v.to_string().as_bytes(), UDID);
    assert_eq!(parse(&value).unwrap().tunnel_ip, Some("fd00::1".parse().unwrap()));
    assert!(system::parse(value.to_string().as_bytes(), "abcd").is_none());
    assert!(system::parse(b"not json", UDID).is_none());
    let connection = &mut value["result"]["devices"][0]["connectionProperties"];
    connection["tunnelIPAddress"] = json!(null);
    assert_eq!(parse(&value).unwrap().tunnel_ip, None);
    value["result"]["devices"][0]["connectionProperties"]["transportType"] = json!("wired");
    assert!(parse(&value).is_none());
    value["result"]["devices"][0]["connectionProperties"]["transportType"] = json!("localNetwork");
    value["result"]["devices"][0]["connectionProperties"]["pairingState"] = json!("unpaired");
    assert!(parse(&value).is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn missing_or_stalled_devicectl_is_optional_and_bounded() {
    use tokio::process::Command;
    let budget = Duration::from_millis(80);
    assert!(system::run(Command::new("/nonexistent/devicectl"), UDID, budget).await.is_none());
    let mut slow = Command::new("/bin/sh");
    slow.args(["-c", "exec sleep 10"]);
    assert!(timeout(Duration::from_secs(2), system::run(slow, UDID, budget)).await.unwrap().is_none());
}
