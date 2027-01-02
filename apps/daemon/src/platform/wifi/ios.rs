//! Local RemotePairing management. The CLI can answer a PIN challenge on a
//! second request without starting a second pairing exchange on the phone.
use super::*;
use phone_use_ios_device::{Device, remote_pairing::{PairedDevice, PairingPin, RemoteEndpoint, RemotePairingStore, ServiceKind}};
use std::net::SocketAddr;
use tokio::sync::{Notify, watch};

pub(super) struct Challenge {
    addr: SocketAddr,
    session: String,
    pin: watch::Sender<Option<PairingPin>>,
    task: tokio::task::JoinHandle<phone_use_ios_device::Result<PairedDevice>>,
}

impl Drop for Challenge {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn choose(found: &[RemoteEndpoint], name: Option<&str>) -> Result<SocketAddr> {
    let mut matches: Vec<_> = found.iter().filter(|e| {
        name.is_none_or(|n| e.instance.eq_ignore_ascii_case(n)
            || e.paired.as_ref().is_some_and(|p| p.name.eq_ignore_ascii_case(n)))
    }).collect();
    if matches.iter().any(|e| e.kind == ServiceKind::ManualPairing) {
        matches.retain(|e| e.kind == ServiceKind::ManualPairing);
    }
    // One SRV instance can resolve to several A and AAAA records. Prefer a LAN
    // address over link-local addresses, especially IPv6 without a scope ID.
    let best = matches.iter().min_by_key(|e| match e.addr {
        SocketAddr::V4(a) => (a.ip().is_link_local(), false, false),
        SocketAddr::V6(a) => (a.ip().is_unicast_link_local(), true, a.scope_id() == 0),
    }).context(phone_use_l10n::tr!(
        "没有找到配对设备，请确认同一局域网或指定 host:port", "No pairing service found. Check the LAN or specify host:port."
    ))?;
    ensure!(matches.iter().all(|e| e.instance.eq_ignore_ascii_case(&best.instance)
        && e.identifier == best.identifier && e.addr.port() == best.addr.port()),
        "{}", phone_use_l10n::tr!("匹配到多台设备，请指定名称或 host:port", "Multiple devices match. Specify a name or host:port."));
    Ok(best.addr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use idevice::remote_pairing::{RpPairingFile, RpPairingSocket, RpPairingSocketProvider};
    use phone_use_ios_device::{MuxTransport, UsbDevice};
    use std::fs;
    use tokio::net::{TcpListener, TcpStream};

    #[test]
    fn wifi_ios_selects_manual_and_rejects_ambiguous_or_missing_names() {
        let endpoint = |name: &str, port| RemoteEndpoint { kind: ServiceKind::RemotePairing,
            addr: SocketAddr::from(([127, 0, 0, 1], port)), instance: name.into(), paired: None, identifier: None };
        let mut found = vec![endpoint("one", 1), endpoint("two", 2)];
        assert!(choose(&found, None).is_err());
        assert!(choose(&found, Some("three")).is_err());
        assert_eq!(choose(&found, Some("ONE")).unwrap().port(), 1);
        found[1].kind = ServiceKind::ManualPairing;
        assert_eq!(choose(&found, None).unwrap().port(), 2);
    }

    #[test]
    fn wifi_ios_one_instance_can_have_multiple_addresses_but_not_conflicting_identities() {
        let endpoint = |addr: &str| RemoteEndpoint {
            kind: ServiceKind::ManualPairing,
            addr: addr.parse().unwrap(),
            instance: "My iPhone".into(),
            identifier: Some("one".into()),
            paired: None,
        };
        let mut found = vec![endpoint("[fe80::1]:1234"), endpoint("[fd00::1]:1234")];
        assert_eq!(choose(&found, None).unwrap(), found[1].addr);
        assert_eq!(choose(&found, Some("my iphone")).unwrap(), found[1].addr);
        found.extend([endpoint("192.168.1.20:1234"), endpoint("10.0.0.20:1234")]);
        assert_eq!(choose(&found, None).unwrap(), found[2].addr);
        found[3].identifier = Some("two".into());
        assert!(choose(&found, Some("My iPhone")).is_err());
        for e in &mut found {
            e.identifier = None;
        }
        assert_eq!(choose(&found, None).unwrap(), found[2].addr);
        found[3].addr.set_port(4321);
        assert!(choose(&found, None).is_err());
    }

    // Consent is process-wide, even for daemons with distinct temporary stores.
    // Keep the intentional overlap inside the challenge test.
    static CONSENT_TEST: Mutex<()> = Mutex::const_new(());

    fn saved_pairing(dir: &Path) -> (PathBuf, String, [u8; 32]) {
        let root = dir.join("remote-pairing");
        fs::create_dir_all(&root).unwrap();
        let mut keys = RpPairingFile::generate("test");
        keys.alt_irk = Some(vec![1; 16]);
        let xml = String::from_utf8(keys.to_bytes()).unwrap().replace("</dict>",
            "<key>name</key><string>Test Phone</string><key>model</key><string>Model</string><key>udid</key><string>AB-CD</string></dict>");
        phone_use_ios_unlock::durable::write_atomic(&root, "AB-CD.plist", xml.as_bytes(), 0o600).unwrap();
        (root.join("AB-CD.plist"), xml, keys.e_public_key.to_bytes())
    }

    fn disconnect(addr: &str) -> Request {
        Request::WifiDisconnect { addr: addr.into(), platform: Some(WifiPlatform::Ios) }
    }

    #[tokio::test]
    async fn wifi_ios_local_requests_list_offline_and_remove_only_the_matched_pairing() {
        let _consent = CONSENT_TEST.lock().await;
        let (d, dir) = crate::core::tests::test_daemon("wifi-ios-list");
        let (path, xml, revision) = saved_pairing(&dir);
        let list = d.wifi.manage(&d, Request::WifiIosList).await.unwrap();
        assert!(matches!(list, Response::Text { text, data: Some(Data::WifiList { targets }), .. }
            if text.contains("Test Phone") && !text.contains("private_key") && targets[0].addr == "AB-CD"));
        assert!(d.wifi.manage(&d, disconnect("missing")).await.is_err());
        assert!(path.exists());
        let addr = "127.0.0.1:30210";
        let endpoint = |revision| UsbDevice { udid: "AB-CD".into(), device_id: 0, transport: MuxTransport::RemotePairing {
            addr: addr.parse().unwrap(), store: d.wifi.store(), revision,
        }};
        d.wifi.ios.update(vec![endpoint([0; 32])], std::time::Instant::now());
        assert!(d.wifi.manage(&d, disconnect(addr)).await.is_err());
        assert!(path.exists());
        d.wifi.ios.update(vec![endpoint(revision)], std::time::Instant::now());
        assert!(matches!(d.wifi.manage(&d, Request::WifiList).await.unwrap(), Response::Text { text, .. } if text.contains(addr)));
        assert!(d.wifi.manage(&d, disconnect(addr)).await.is_ok());
        assert!(!path.exists());
        assert!(d.wifi.ios.endpoints().is_empty());
        assert!(d.wifi.manage(&d, disconnect("AB-CD")).await.is_err());
        phone_use_ios_unlock::durable::write_atomic(path.parent().unwrap(), "AB-CD.plist", xml.as_bytes(), 0o600).unwrap();
        assert!(d.wifi.manage(&d, disconnect("ab-cd")).await.is_ok());
        assert!(!path.exists());
        assert!(d.wifi.manage(&d, Request::WifiIosPair { addr: None, code: Some("12".into()) }).await.is_err());
        assert!(d.wifi.manage(&d, Request::WifiIosPin { session: "old".into(), code: "123456".into() }).await.is_err());
        drop(d);
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn wifi_ios_challenge_preserves_the_exchange_and_rejects_stale_replies() {
        let _consent = CONSENT_TEST.lock().await;
        tokio::task::LocalSet::new().run_until(async {
            let (d, dir) = crate::core::tests::test_daemon("wifi-ios-pin");
            let (other, other_dir) = crate::core::tests::test_daemon("wifi-ios-other");
            let (path, xml, _) = saved_pairing(&other_dir);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap().to_string();
            let ask_pin = async || {
                let mut peer = RpPairingSocket::new_device(listener.accept().await.unwrap().0);
                peer.recv_plain().await.unwrap();
                peer.send_plain(serde_json::json!({"response":{"_1":{"handshake":{"_0":{}}}}}), 0).await.unwrap();
                peer.recv_plain().await.unwrap();
                peer.send_plain(serde_json::json!({"event":{"_0":{"pairingData":{"_0":{"data":"BwEC"}}}}}), 1).await.unwrap();
                peer.recv_plain().await.unwrap();
                peer.recv_plain().await.unwrap();
                let data = RpPairingSocket::<TcpStream>::serialize_bytes(&[2, 1, 1, 3, 1, 5]);
                peer.send_plain(serde_json::json!({"event":{"_0":{"pairingData":{"_0":{"data":data}}}}}), 2).await.unwrap();
                peer
            };
            let phone = async {
                let mut abandoned = ask_pin().await;
                assert!(abandoned.recv_plain().await.is_err(), "retry must close the abandoned exchange");
                let mut peer = ask_pin().await;
                peer.recv_plain().await.unwrap();
            };
            let cli = async {
                let request = Request::WifiIosPair { addr: Some(addr), code: None };
                let Response::Text { data: Some(Data::WifiIosChallenge { session: old }), .. } =
                    d.wifi.manage(&d, request.clone()).await.unwrap() else { panic!() };
                let err = d.wifi.pair_ios(Some("127.0.0.1:1".into()), None).await.unwrap_err();
                assert!(matches!(err.downcast_ref(), Some(phone_use_ios_device::DeviceError::PairingPending)));
                assert_eq!(d.wifi.challenge.lock().await.as_ref().unwrap().session, old);
                let Response::Text { data: Some(Data::WifiIosChallenge { session }), .. } = d.wifi.manage(&d, request).await.unwrap() else { panic!() };
                assert_ne!(old, session);
                assert!(d.wifi.answer_ios(old, "001122".into()).await.is_err());
                assert!(d.wifi.answer_ios("wrong".into(), "001122".into()).await.is_err());
                let err = other.wifi.manage(&other, disconnect("AB-CD")).await.err().unwrap();
                assert!(matches!(err.downcast_ref(), Some(phone_use_ios_device::DeviceError::PairingPending)));
                assert!(d.wifi.answer_ios(session, "001122".into()).await.is_err()); // phone dropped after PIN
                assert!(d.wifi.challenge.lock().await.is_none());
                assert_eq!(fs::read_to_string(&path).unwrap(), xml);
                other.wifi.manage(&other, disconnect("AB-CD")).await.unwrap();
                assert!(!path.exists());
                assert!(d.wifi.store().paired_devices().unwrap().is_empty());
            };
            timeout(Duration::from_secs(6), async { tokio::join!(phone, cli) }).await.unwrap();
            drop(other);
            fs::remove_dir_all(other_dir).unwrap();
            drop(d);
            fs::remove_dir_all(dir).unwrap();
        }).await;
    }
}

fn paired(peer: PairedDevice) -> Response {
    let addr = peer.udid;
    let text = phone_use_l10n::trf!("已配对 {addr}，将在同一局域网内自动连接", "Paired {addr}. The daemon will connect automatically on the same LAN.");
    Response::text_data(text, Outcome::default(), Some(Data::WifiPaired { addr }))
}

impl Wifi {
    fn store(&self) -> RemotePairingStore {
        RemotePairingStore::new(&self.dir)
    }

    pub(super) async fn pair_ios(&self, addr: Option<String>, code: Option<String>) -> Result<Response> {
        let code = code.as_deref().map(PairingPin::new).transpose()?;
        let previous = self.challenge.lock().await.as_ref().map(|c| c.session.clone());
        let store = self.store();
        let addr = match addr.as_deref().map(str::trim) {
            Some(s) if s.contains(':') => {
                let addr = tokio::net::lookup_host(s).await?.next().context("Unknown iOS host")?;
                ensure!(addr.port() != 0 && !addr.ip().is_multicast() && !addr.ip().is_unspecified(), "Invalid iOS endpoint");
                addr
            }
            Some("") => anyhow::bail!("Empty iOS device name"),
            name => choose(&store.discover(Duration::from_secs(3)).await?, name)?,
        };
        // Retrying the same endpoint supersedes an abandoned CLI prompt. Never
        // cancel a different phone, an answered PIN, or a newer prompt that
        // appeared during discovery. Join before trying the shared consent lock.
        let abandoned = self.challenge.lock().await.take_if(|c| {
            c.task.is_finished() || (previous.as_ref() == Some(&c.session) && c.addr == addr)
        });
        if let Some(mut old) = abandoned {
            old.task.abort();
            let _ = (&mut old.task).await;
        }
        let challenge = Arc::new(Notify::new());
        let requested = challenge.clone();
        let (pin, rx) = watch::channel(code);
        let mut exchange = Box::pin(async move {
            store.pair_wireless(addr, || {
                let mut rx = rx.clone();
                let requested = requested.clone();
                async move {
                    if rx.borrow().is_none() {
                        requested.notify_one();
                    }
                    loop {
                        if let Some(code) = rx.borrow_and_update().clone() {
                            return code;
                        }
                        if rx.changed().await.is_err() {
                            return std::future::pending().await;
                        }
                    }
                }
            }).await
        });
        tokio::select! {
            result = &mut exchange => {
                let peer = result?;
                self.ios.refresh.notify_one();
                Ok(paired(peer))
            }
            _ = challenge.notified() => {
                let session = uuid::Uuid::new_v4().to_string();
                *self.challenge.lock().await = Some(Challenge {
                    addr, session: session.clone(), pin, task: tokio::task::spawn_local(exchange),
                });
                Ok(Response::text_data("RemotePairing", Outcome::default(), Some(Data::WifiIosChallenge { session })))
            }
        }
    }

    pub(super) async fn answer_ios(&self, session: String, code: String) -> Result<Response> {
        let mut challenge = self.challenge.lock().await.take_if(|c| c.session == session)
            .context("Unknown or expired iOS pairing session")?;
        let code = PairingPin::new(&code)?;
        challenge.pin.send(Some(code)).map_err(|_| anyhow::anyhow!("Expired iOS pairing session"))?;
        let peer = (&mut challenge.task).await??;
        self.ios.refresh.notify_one();
        Ok(paired(peer))
    }

    pub(super) async fn enable_ios(&self, device: Device, major: u32) -> Result<Response> {
        ensure!(device.transport() == TransportKind::Usb, "Select a trusted USB iOS device first");
        let classic = device.set_wifi_connections(true).await;
        let major = if major == 0 { device.info().await.map_or(0, |i| i.major_version()) } else { major };
        let addr = device.udid.clone();
        let text = if major >= 17 || major == 0 {
            let store = self.store();
            let challenge = Notify::new();
            let setup = store.pair_usb(&device, || async {
                challenge.notify_one();
                std::future::pending().await
            });
            let result = tokio::select! {
                result = setup => result.map(|_| ()),
                _ = challenge.notified() => Err(phone_use_ios_device::DeviceError::PairingPending),
            };
            match result {
                Ok(()) => {
                    self.ios.refresh.notify_one();
                    phone_use_l10n::trf!("已保存 {addr} 的 RemotePairing 凭证，可拔线后用 phone-use devices 确认连接。", "Saved RemotePairing credentials for {addr}. Unplug USB and check phone-use devices.")
                }
                Err(e) => {
                    let hint = phone_use_l10n::trf!("RemotePairing 未完成（{e}），请运行 phone-use wifi pair --platform ios 并输入信任码。", "RemotePairing incomplete ({e}). Run phone-use wifi pair --platform ios and enter the trust code.");
                    classic.context(hint.clone())?;
                    hint
                }
            }
        } else {
            classic?;
            phone_use_l10n::tr!("已启用 iOS 无线连接，请拔线后用 phone-use devices 确认连接。", "iOS Wi-Fi enabled. Unplug USB and check phone-use devices.").to_owned()
        };
        Ok(Response::text_data(text, Outcome::default(), Some(Data::WifiEnabled { addr })))
    }

    pub(super) fn list_ios(&self, mut targets: Vec<WifiTarget>) -> Result<Response> {
        let online = self.ios.endpoints();
        let mut lines: Vec<_> = targets.iter().map(|t| format!("{}\t{}", t.platform, t.addr)).collect();
        for peer in self.store().paired_devices()? {
            let addr = online.iter().find(|d| d.udid == peer.udid).and_then(|d| d.transport.network_address());
            let name: String = peer.name.chars().filter(|c| !c.is_control()).collect();
            lines.push(format!("ios\t{}\t{}\t{}", peer.udid, name, addr.as_deref().unwrap_or("-")));
            targets.push(WifiTarget { platform: "ios".into(), addr: addr.unwrap_or_else(|| peer.udid.clone()), serial: Some(peer.udid) });
        }
        let text = if lines.is_empty() {
            phone_use_l10n::tr!("没有保存的 Wi-Fi 设备", "No saved Wi-Fi devices").to_owned()
        } else { lines.join("\n") };
        Ok(Response::text_data(text, Outcome::default(), Some(Data::WifiList { targets })))
    }

    pub(super) async fn disconnect_ios(&self, d: &Daemon, addr: String) -> Result<Response> {
        let store = self.store();
        let mut g = d.inner.lock().await;
        let endpoints = self.ios.endpoints();
        let mut matches = store.paired_devices()?.into_iter().filter(|peer| {
            peer.udid.eq_ignore_ascii_case(&addr) || endpoints.iter().any(|e| {
                e.udid == peer.udid && e.transport.network_address().as_deref() == Some(&addr)
            })
        });
        let peer = matches.next().context("No matching iOS pairing. Use phone-use wifi list --platform ios.")?;
        ensure!(matches.next().is_none(), "Ambiguous iOS address. Specify the UDID.");
        if !peer.udid.eq_ignore_ascii_case(&addr) {
            let endpoint = endpoints.iter().find(|e| e.udid == peer.udid && e.transport.network_address().as_deref() == Some(&addr))
                .context("Missing RemotePairing endpoint")?;
            ensure!(Device::from_usb(endpoint).paired().await?, "Pairing changed. Check phone-use wifi list --platform ios.");
        }
        store.forget(&peer.udid)?;
        self.ios.remove(&peer.udid);
        g.connected.retain(|e| e.udid != peer.udid || !matches!(e.transport, phone_use_ios_device::MuxTransport::RemotePairing { .. }));
        if g.ios.device.as_ref().is_some_and(|dev| dev.udid == peer.udid && dev.is_remote_pairing()) {
            d.forget_device(&mut g).await;
            g.ios.device = None;
            g.selected = None;
            g.info = None;
            d.set_state(&mut g, crate::machine::DeviceState::Absent);
        }
        d.publish(&g);
        d.wake.notify_one();
        let text = phone_use_l10n::trf!("已移除 {addr} 的 RemotePairing 凭证", "Removed RemotePairing credentials for {addr}");
        Ok(Response::text_data(text, Outcome::default(), Some(Data::WifiDisconnected { addr })))
    }
}
