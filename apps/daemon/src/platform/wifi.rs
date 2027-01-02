//! Local Wi-Fi management. ADB operations share one queue. HDC authentication runs
//! outside that queue, with per-endpoint cancellation for disconnect and replacement.
mod ios;
use super::{AdbServer, AndroidDiscovery, Daemon, DeviceEntry, Platform, Request};
use anyhow::{Context, Result, ensure};
use phone_use_android::server::WirelessDevice;
use phone_use_protocol::{Data, Outcome, Response, TransportKind, WifiPlatform, WifiTarget};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::{Instant, timeout};

const FILE: &str = "wifi-devices.json";
const ANDROID: &str = "android";
const HARMONY: &str = "harmony";
pub(super) const FIRST_RETRY: Duration = Duration::from_secs(4);
pub(super) const MAX_RETRY: Duration = Duration::from_secs(120);
const CONNECT_BUDGET: Duration = Duration::from_secs(5);

// Without a pairing GUID, a cache entry may belong to the previous owner of this IP.
// Re-evaluate the live claims on every browse, including after failed connections.
fn qr_candidates<'a>(devices: &'a [WirelessDevice], paired: Option<&str>, ip: std::net::IpAddr) -> Vec<&'a WirelessDevice> {
    if let Some(id) = paired {
        return devices.iter().filter(|d| d.serial.as_deref() == Some(id)).collect();
    }
    let local: Vec<_> = devices.iter().filter(|d| d.live_instance.is_some() && d.addr.ip() == ip).collect();
    if let Some(first) = local.first() && first.serial.is_some() && local.iter().all(|d| d.serial == first.serial) {
        local
    } else {
        Vec::new()
    }
}

// Redistribute unused time after fast failures. One stalled ADB request must not
// consume the discovery round or starve later ports on every retry.
async fn try_candidate(server: &AdbServer, device: &WirelessDevice, deadline: Instant, remaining: usize) -> bool {
    let budget = (deadline.saturating_duration_since(Instant::now()) / remaining as u32).min(CONNECT_BUDGET);
    let addr = device.addr.to_string();
    let attempt = server.connect_ready(&addr, device.serial.as_deref(), device.live_instance.as_deref());
    matches!(timeout(budget, attempt).await, Ok(Ok(())))
}

pub(crate) struct Wifi {
    pub(super) server: AdbServer,
    pub(crate) ios: crate::watch::RemoteWatch,
    challenge: Mutex<Option<ios::Challenge>>,
    dir: PathBuf,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    targets: Option<Vec<WifiTarget>>,
    retries: HashMap<String, (Instant, Duration)>,
    pending: HashMap<String, tokio::sync::oneshot::Sender<()>>,
    // Resolve a disconnect queued against the address that was current when a move started.
    previous: HashMap<String, String>,
    qr: Option<tokio::sync::watch::Sender<()>>,
}

impl Wifi {
    /// Use the same responder and identity resolution as automatic reconnect.
    pub(crate) async fn android_endpoints(&self) -> Vec<WirelessDevice> {
        self.server.wireless_devices().await
    }

    /// Read the atomically published file without waiting for pairing or reconnect work.
    pub(crate) fn saved_targets(dir: &Path) -> Result<Vec<WifiTarget>> {
        match std::fs::read(dir.join(FILE)) {
            Ok(bytes) => serde_json::from_slice(&bytes).context(FILE),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e).context(FILE),
        }
    }
}

impl State {
    fn load(&mut self, dir: &Path) -> Result<&[WifiTarget]> {
        if self.targets.is_none() {
            self.targets = Some(Wifi::saved_targets(dir)?);
        }
        Ok(self.targets.as_deref().unwrap())
    }

    fn publish(&mut self, dir: &Path, targets: Vec<WifiTarget>) -> Result<()> {
        if self.targets.as_ref() != Some(&targets) {
            phone_use_ios_unlock::durable::write_atomic(dir, FILE, &serde_json::to_vec_pretty(&targets)?, 0o600)
                .context(FILE)?;
            self.targets = Some(targets);
        }
        Ok(())
    }

    // Addresses also key disconnect and backoff. Defer a move until the previous
    // owner moves or is forgotten, so both serials remain independently retryable.
    fn available_for(&self, addr: &str, serial: &str) -> bool {
        !self.targets.iter().flatten().any(|t| {
            t.platform == ANDROID && t.addr == addr && t.serial.as_deref().is_some_and(|id| id != serial)
        })
    }

    fn save(&mut self, dir: &Path, platform: &str, addr: &str, serial: Option<String>) -> Result<()> {
        let mut targets = self.load(dir)?.to_vec();
        if platform == ANDROID && let Some(id) = &serial {
            ensure!(self.available_for(addr, id), "Wireless endpoint {addr} is saved for another Android device");
        }
        let old = serial.as_ref().and_then(|id| targets.iter().find(|t| {
            t.platform == platform && t.serial.as_ref() == Some(id) && t.addr != addr
        })).map(|t| t.addr.clone());
        if serial.is_some() {
            targets.retain(|t| t.platform != platform || t.serial != serial || t.addr == addr);
        }
        if let Some(t) = targets.iter_mut().find(|t| t.platform == platform && t.addr == addr) {
            if serial.is_some() { t.serial = serial; }
        } else {
            targets.push(WifiTarget { platform: platform.into(), addr: addr.into(), serial });
        }
        self.publish(dir, targets)?;
        if platform == ANDROID {
            self.retries.remove(addr);
            self.previous.remove(addr);
            if let Some(old) = old {
                self.retries.remove(&old);
                self.previous.retain(|_, current| current != &old);
                self.previous.insert(old, addr.to_owned());
            }
        }
        Ok(())
    }

    fn forget(&mut self, dir: &Path, platform: &str, addr: &str) -> Result<()> {
        let mut targets = self.load(dir)?.to_vec();
        let serial = targets.iter().find(|t| t.platform == platform && t.addr == addr).and_then(|t| t.serial.clone());
        targets.retain(|t| t.platform != platform || (t.addr != addr && (serial.is_none() || t.serial != serial)));
        self.publish(dir, targets)?;
        if platform == ANDROID {
            self.retries.remove(addr);
            self.previous.retain(|_, current| current != addr);
            self.qr = None;
        }
        Ok(())
    }

    fn disconnect_platform(&self, g: &crate::core::Inner, addr: &str) -> Result<WifiPlatform> {
        let saved = |platform: &str| {
            self.targets.iter().flatten().any(|t| t.addr == addr && t.platform == platform)
        };
        let harmony = saved(HARMONY) || g.has_harmony_wifi(addr)
            || self.pending.get(addr).is_some_and(|tx| !tx.is_closed());
        let android = saved(ANDROID) || self.previous.contains_key(addr) || g.peers.values().any(|p| {
            p.identity.platform == Platform::Android && p.identity.adb_serial.as_deref() == Some(addr)
        });
        ensure!(!(android && harmony), "{}", phone_use_l10n::tr!(
            "安卓和鸿蒙均使用此地址，请指定 --platform android 或 --platform harmony",
            "Both Android and HarmonyOS use this address. Specify --platform android or --platform harmony."
        ));
        Ok(if harmony { WifiPlatform::Harmony } else { WifiPlatform::Android })
    }

    // One due address per discovery tick. Reset only on a ready transport, since even
    // "already connected" can describe an offline transport.
    fn due(&mut self, entries: &[DeviceEntry], discovery: &AndroidDiscovery, now: Instant) -> Option<String> {
        let mut due = None;
        for target in self.targets.as_ref()? {
            let addr = &target.addr;
            if target.platform != ANDROID || !phone_use_android::server::valid_endpoint(addr) {
                continue;
            }
            let mismatch = target.serial.as_deref().zip(discovery.hardware_serial(addr))
                .is_some_and(|(saved, actual)| saved != actual);
            if !mismatch && entries.iter().any(|e| &e.serial == addr && e.ready()) {
                self.retries.remove(addr);
                continue;
            }
            let (next, _) = self.retries.entry(addr.clone()).or_insert((now, FIRST_RETRY));
            if *next <= now && due.is_none_or(|(time, _)| *next < time) {
                due = Some((*next, addr));
            }
        }
        let (_, addr) = due?;
        let (next, delay) = self.retries.get_mut(addr)?;
        *next = now + *delay;
        *delay = (*delay * 2).min(MAX_RETRY);
        Some(addr.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn wifi_enable_rejects_wireless_ios_before_touching_adb_or_persistence() {
        use phone_use_ios_device::{Device, MuxTransport, UsbDevice};
        let (d, dir) = crate::core::tests::test_daemon("wifi-ios-enable");
        let endpoint = UsbDevice {
            transport: MuxTransport::Network { addr: std::net::Ipv4Addr::LOCALHOST.into(), scope_id: None },
            ..UsbDevice::usb("A", 1)
        };
        d.inner.lock().await.ios.device = Some(Device::from_usb(&endpoint));
        let error = d.wifi.manage(&d, Request::WifiEnable { port: 5555, platform: None }).await.unwrap_err();
        assert!(error.to_string().contains("USB"));
        assert!(d.wifi.state.lock().await.targets.is_none());
        drop(d);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn wifi_qr_without_guid_requires_one_live_identity_on_the_pairing_ip() {
        let ip = "10.0.0.9".parse().unwrap();
        let device = |addr: &str, id: Option<&str>| WirelessDevice {
            addr: addr.parse().unwrap(), serial: id.map(str::to_owned), live_instance: Some("live".into()),
        };
        let a = device("10.0.0.9:1234", Some("A"));
        let other = device("10.0.0.8:1234", Some("B"));
        let mut devices = vec![other];
        assert!(qr_candidates(&devices, None, ip).is_empty());
        devices.push(a);
        assert_eq!(qr_candidates(&devices, None, ip), [&devices[1]]);
        devices.push(device("10.0.0.9:2345", Some("B")));
        assert!(qr_candidates(&devices, None, ip).is_empty());
        devices[2].serial = None;
        assert!(qr_candidates(&devices, None, ip).is_empty());
        devices[2].serial = Some("A".into());
        assert_eq!(qr_candidates(&devices, None, ip), [&devices[1], &devices[2]]);
    }

    #[tokio::test]
    async fn wifi_save_refuses_to_replace_another_serial_or_change_retry_state() {
        let (_d, dir) = crate::core::tests::test_daemon("wifi-save-conflict");
        let mut state = State::default();
        state.save(&dir, ANDROID, "a:1", Some("A".into())).unwrap();
        state.save(&dir, ANDROID, "b:2", Some("B".into())).unwrap();
        let before = Wifi::saved_targets(&dir).unwrap();
        state.due(&[], &AndroidDiscovery::default(), Instant::now());
        let retries = state.retries.clone();
        assert!(state.save(&dir, ANDROID, "b:2", Some("A".into())).is_err());
        assert_eq!(state.load(&dir).unwrap(), before);
        assert_eq!(Wifi::saved_targets(&dir).unwrap(), before);
        assert_eq!(state.retries, retries);
        assert!(state.previous.is_empty());
        state.save(&dir, ANDROID, "c:3", Some("B".into())).unwrap();
        state.save(&dir, ANDROID, "b:2", Some("A".into())).unwrap();
        assert!(!state.previous.contains_key("b:2"));
        assert_eq!(state.previous["a:1"], "b:2");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wifi_retries_double_to_the_cap_and_ignore_other_platforms() {
        let mut state = State {
            targets: Some(vec![
                WifiTarget { platform: "harmony".into(), addr: "other:42".into(), serial: None },
                WifiTarget { platform: ANDROID.into(), addr: "bad".into(), serial: None },
                WifiTarget { platform: ANDROID.into(), addr: "phone:5555".into(), serial: None },
            ]),
            ..Default::default()
        };
        let mut now = Instant::now();
        for seconds in [4, 8, 16, 32, 64, 120, 120] {
            assert_eq!(state.due(&[], &AndroidDiscovery::default(), now).as_deref(), Some("phone:5555"));
            now += Duration::from_secs(seconds);
            assert_eq!(state.due(&[], &AndroidDiscovery::default(), now - Duration::from_millis(1)), None);
        }
    }
}

impl Wifi {
    pub(crate) fn new(dir: &Path, server: AdbServer) -> Self {
        Self { server, dir: dir.into(), state: Arc::default(), ios: Default::default(), challenge: Mutex::default() }
    }

    pub(super) fn reconnect(&self, entries: &[DeviceEntry], discovery: &AndroidDiscovery) -> Option<tokio::task::JoinHandle<()>> {
        let mut state = self.state.clone().try_lock_owned().ok()?;
        if let Err(e) = state.load(&self.dir) {
            tracing::warn!("Cannot load wireless targets: {e}");
            return None;
        }
        let addr = state.due(entries, discovery, Instant::now())?;
        let serial = state.targets.as_ref()?.iter().find(|t| t.platform == ANDROID && t.addr == addr)?.serial.clone();
        let occupied: std::collections::HashSet<_> = entries.iter().filter(|e| {
            e.ready() && serial.as_deref().zip(discovery.hardware_serial(&e.serial))
                .is_some_and(|(saved, actual)| saved != actual)
        }).map(|e| e.serial.clone()).collect();
        let server = self.server.clone();
        let dir = self.dir.clone();
        Some(tokio::spawn(async move {
            // Keep the retry, move and atomic publication in the same queue as disconnect.
            let deadline = Instant::now() + CONNECT_BUDGET;
            let retry = async {
                let saved = addr.parse::<std::net::SocketAddr>().ok();
                if serial.is_some() || saved.is_some() {
                    let devices = server.wireless_devices().await;
                    if let Some(id) = &serial {
                        let candidates: Vec<_> = devices.iter().filter(|d| d.serial.as_ref() == Some(id)).collect();
                        for (index, device) in candidates.iter().enumerate() {
                            let endpoint = device.addr.to_string();
                            if occupied.contains(&endpoint) || !state.available_for(&endpoint, id)
                                || !try_candidate(&server, device, deadline, candidates.len() - index).await
                            {
                                continue;
                            }
                            if endpoint != addr {
                                state.save(&dir, ANDROID, &endpoint, Some(id.clone()))?;
                            }
                            return Ok(());
                        }
                        ensure!(candidates.is_empty(), "Advertised wireless endpoints unavailable");
                    }
                    // Only fall back to the saved socket if there is no conflicting claim.
                    if let Some(owner) = devices.iter().find(|d| Some(d.addr) == saved) {
                        ensure!(serial.is_none() && owner.serial.is_some(), "Wireless endpoint changed identity");
                    }
                }
                ensure!(!occupied.contains(&addr), "Wireless endpoint changed identity");
                server.connect_ready(&addr, serial.as_deref(), None).await
            };
            if !matches!(tokio::time::timeout_at(deadline, retry).await, Ok(Ok(()))) {
                tracing::debug!("ADB wireless reconnect deferred for {addr}");
            }
        }))
    }

    /// Upgrade legacy targets only from a ready, identified transport at the saved endpoint.
    pub(super) fn learn_serials(&self, discovery: &super::android::AndroidDiscovery, entries: &[DeviceEntry]) {
        let Ok(mut state) = self.state.try_lock() else { return };
        let Ok(targets) = state.load(&self.dir) else { return };
        let mut updated = targets.to_vec();
        for t in &mut updated {
            if t.platform == ANDROID && t.serial.is_none() && entries.iter().any(|e| e.ready() && e.serial == t.addr) {
                t.serial = discovery.hardware_serial(&t.addr).map(str::to_owned);
            }
        }
        if let Err(e) = state.publish(&self.dir, updated) {
            tracing::warn!("Cannot save wireless serials: {e}");
        }
    }

    async fn enable(&self, d: &Daemon, port: u16) -> Result<(String, String)> {
        let serial = {
            let g = d.inner.lock().await;
            g.current_id()
                .and_then(|id| g.peers.get(id))
                .filter(|p| {
                    p.identity.platform == Platform::Android
                        && p.identity.transport == Some(TransportKind::Usb)
                        && p.identity.state == "device"
                        && p.actor.is_some()
                })
                .and_then(|p| p.identity.adb_serial.clone())
                .context(phone_use_l10n::tr!(
                    "请先选择已授权的 USB 安卓设备",
                    "Select an authorized USB Android device first"
                ))?
        };
        // adbd restarts on tcpip, so read the address while the USB shell is still available.
        let addr = format!("{}:{port}", self.server.wlan_ipv4(&serial).await?);
        let hardware = self.server.hardware_serial(&serial).await.unwrap_or_else(|| serial.clone());
        self.server.enable_tcpip(&serial, port).await?;
        timeout(Duration::from_secs(12), async {
            for delay in [250, 500, 1000] {
                if self.server.connect(&addr).await.is_ok() {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            self.server.connect(&addr).await
        })
        .await
        .with_context(|| format!("ADB connect timed out: {addr}"))??;
        Ok((addr, hardware))
    }

    async fn connected_serial(&self, addr: &str) -> Option<String> {
        // A ready transport can identify itself even on networks that filter multicast.
        // Some servers acknowledge connect before listing it, or list only an mDNS name.
        let probe = async {
            let entries = self.server.devices().await.ok()?;
            if entries.iter().any(|e| e.ready() && e.serial == addr) {
                self.server.hardware_serial(addr).await
            } else {
                None
            }
        };
        if let Ok(Some(id)) = timeout(Duration::from_secs(2), probe).await {
            return Some(id);
        }
        let endpoint = addr.parse::<std::net::SocketAddr>().ok()?;
        self.server.wireless_devices().await.into_iter().find(|d| d.addr == endpoint).and_then(|d| d.serial)
    }

    pub(super) fn harmony_targets(&self) -> Vec<String> {
        let Ok(mut state) = self.state.try_lock() else { return Vec::new() };
        state.pending.retain(|_, tx| !tx.is_closed());
        if state.load(&self.dir).is_err() {
            return Vec::new();
        }
        state.targets.iter().flatten()
            .filter(|t| t.platform == HARMONY && !state.pending.contains_key(&t.addr))
            .filter(|t| phone_use_android::server::valid_endpoint(&t.addr))
            .map(|t| t.addr.clone())
            .collect()
    }

    async fn connect_harmony(
        &self,
        d: &Daemon,
        addr: String,
        usb_id: Option<String>,
        mut state: tokio::sync::MutexGuard<'_, State>,
    ) -> Result<Response> {
        ensure!(phone_use_android::server::valid_endpoint(&addr), "Expected host:port");
        state.load(&self.dir)?;
        let (tx, mut cancelled) = tokio::sync::oneshot::channel();
        // tmode may have restarted hdcd or changed which phone owns this address.
        // Keep the old route until the new handshake confirms the selected serial.
        let g = d.inner.lock().await;
        let actor = if usb_id.is_some() {
            d.spawn_harmony_tcp(addr.clone(), true)?
        } else if let Some(actor) = g.harmony_actor(&addr) {
            actor
        } else {
            d.spawn_harmony_tcp(addr.clone(), false)?
        };
        state.pending.insert(addr.clone(), tx);
        drop(g);
        drop(state);
        let mut status = actor.1.clone().context("Missing HDC status")?;
        let wait = status.wait_for(|r| !matches!(r.state.as_str(), "connecting" | "unauthorized"));
        tokio::select! {
            biased;
            _ = &mut cancelled => anyhow::bail!("HDC connection cancelled"),
            result = timeout(Duration::from_secs(150), wait) => { result.context("HDC authorization timed out")??; }
        }
        // Recheck the generation under the persistence lock. No late auth response can undo a disconnect.
        let mut state = self.state.lock().await;
        ensure!(matches!(cancelled.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)), "HDC connection cancelled");
        state.pending.remove(&addr);
        let mut g = d.inner.lock().await;
        let record = status.borrow().clone();
        ensure!(record.state == "device" && !actor.0.is_closed(), "{}", record.hint());
        if let Some(id) = &usb_id {
            ensure!(id == &record.id, "HDC Wi-Fi identity does not match selected USB device");
        }
        state.save(&self.dir, HARMONY, &addr, None)?;
        g.set_harmony_wifi(addr.clone(), Some(actor));
        d.publish(&g);
        d.wake.notify_one();
        let text = phone_use_l10n::trf!("已通过 HDC 连接 {addr}", "Connected via HDC to {addr}");
        let data = if usb_id.is_some() { Data::WifiEnabled { addr } } else { Data::WifiConnected { addr } };
        Ok(Response::text_data(text, Outcome::default(), Some(data)))
    }

    async fn pair_qr(&self, name: &str, password: &str, seconds: u32) -> Result<Response> {
        ensure!(seconds > 0 && name.strip_prefix("studio-").is_some_and(|id| {
            id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit())
        }) && password.len() == 32 && password.bytes().all(|b| b.is_ascii_hexdigit()), "Invalid QR pairing request");
        let (tx, generation) = tokio::sync::watch::channel(());
        let mut cancelled = generation.clone();
        let deadline = Instant::now() + Duration::from_secs(seconds.into());
        let run = async {
            // A new scan supersedes the previous one. Never hold the queue while waiting for mDNS.
            let mut state = self.state.lock().await;
            state.load(&self.dir)?;
            state.qr = Some(tx);
            drop(state);
            let pairing = loop {
                if let Some(addr) = self.server.pairing_endpoint(name).await { break addr; }
                tokio::time::sleep(Duration::from_millis(250)).await;
            };
            let state = self.state.lock().await;
            ensure!(generation.has_changed().is_ok(), "QR pairing cancelled");
            let paired = self.server.pair(&pairing.to_string(), password).await?;
            drop(state);
            loop {
                let devices = self.server.wireless_devices().await;
                let candidates = qr_candidates(&devices, paired.as_deref(), pairing.ip());
                for (index, device) in candidates.iter().enumerate() {
                    let Some(serial) = &device.serial else { continue };
                    let addr = device.addr.to_string();
                    let mut state = self.state.lock().await;
                    ensure!(generation.has_changed().is_ok(), "QR pairing cancelled");
                    if !state.available_for(&addr, serial)
                        || !try_candidate(&self.server, device, deadline, candidates.len() - index).await
                    {
                        continue;
                    }
                    state.save(&self.dir, ANDROID, &addr, device.serial.clone())?;
                    state.qr = None;
                    let text = phone_use_l10n::trf!("已配对并连接 {addr}", "Paired and connected to {addr}");
                    return Ok(Response::text_data(text, Outcome::default(), Some(Data::WifiConnected { addr })));
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        };
        tokio::select! {
            biased;
            _ = cancelled.changed() => anyhow::bail!("QR pairing cancelled"),
            result = tokio::time::timeout_at(deadline, run) => result.context(phone_use_l10n::tr!(
                "扫码配对或连接超时，请检查同一局域网内的无线调试和 mDNS", "QR pairing or connection timed out. Check wireless debugging and mDNS on the same LAN."
            ))?,
        }
    }

    pub(crate) async fn manage(&self, d: &Daemon, req: Request) -> Result<Response> {
        match req {
            Request::WifiIosPair { addr, code } => return Box::pin(self.pair_ios(addr, code)).await,
            Request::WifiIosPin { session, code } => return self.answer_ios(session, code).await,
            Request::WifiIosList => return self.list_ios(Vec::new()),
            Request::WifiDisconnect { addr, platform: Some(WifiPlatform::Ios) } => {
                return self.disconnect_ios(d, addr).await;
            }
            Request::WifiConnect { platform: Some(WifiPlatform::Ios), .. } => {
                anyhow::bail!("iOS reconnects automatically. Use phone-use wifi pair --platform ios.");
            }
            _ => (),
        }
        if let Request::WifiPairQr { name, password, timeout } = req {
            return self.pair_qr(&name, &password, timeout).await;
        }
        if let Request::WifiConnect { addr, platform: Some(WifiPlatform::Harmony) } = req {
            return self.connect_harmony(d, addr, None, self.state.lock().await).await;
        }
        // Pin the request to this USB handle, but let supervision run during lockdown I/O.
        // The acknowledgement belongs to that UDID even if the selection has since changed.
        if let Request::WifiEnable { port, platform } = req {
            let g = d.inner.lock().await;
            let selected = g.ios.device.clone();
            if platform == Some(WifiPlatform::Harmony) || (platform.is_none() && g.selected_platform() == Platform::Harmony) {
                ensure!(port != 0, "Invalid TCP port");
                let peer = g.current_id().and_then(|id| g.peers.get(id)).filter(|p| {
                    p.identity.platform == Platform::Harmony && p.identity.transport == Some(TransportKind::Usb)
                        && p.identity.state == "device"
                }).context("Select an authorized USB HarmonyOS device first")?;
                let id = peer.identity.id.clone();
                let actor = peer.actor.clone().context("USB HDC unavailable")?;
                drop(g);
                // Serialize tmode until its endpoint has a cancellation token. Authentication
                // then releases the queue so disconnect can cancel a pending phone dialog.
                let mut state = self.state.lock().await;
                state.load(&self.dir)?;
                let addr = match actor.handle_leased(req, None).await {
                    Response::Text { text, .. } => text,
                    response => return Ok(response),
                };
                return self.connect_harmony(d, addr, Some(id), state).await;
            }
            let major = g.info.as_ref().map_or(0, |info| info.major_version());
            drop(g);
            if platform == Some(WifiPlatform::Ios) || (platform.is_none() && selected.is_some()) {
                let device = selected.context("Select a trusted USB iOS device first")?;
                let result = Box::pin(self.enable_ios(device, major)).await;
                d.wake.notify_one();
                return result;
            }
        }
        let mut state = self.state.lock().await;
        let (text, data) = match req {
            Request::WifiPair { addr, code } => {
                ensure!(code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()), "Expected six pairing digits");
                self.server.pair(&addr, &code).await?;
                let text = phone_use_l10n::trf!(
                    "已配对 {addr}，请用无线调试连接端口运行 phone-use wifi connect",
                    "Paired {addr}. Run phone-use wifi connect with the wireless debugging connection port."
                );
                (text, Data::WifiPaired { addr })
            }
            Request::WifiConnect { addr, .. } => {
                state.load(&self.dir)?;
                self.server.connect(&addr).await?;
                let serial = self.connected_serial(&addr).await;
                state.save(&self.dir, ANDROID, &addr, serial)?;
                (phone_use_l10n::trf!("已连接 {addr}", "Connected to {addr}"), Data::WifiConnected { addr })
            }
            Request::WifiEnable { port, .. } => {
                ensure!(port > 0, "Invalid TCP port");
                state.load(&self.dir)?;
                let (addr, serial) = self.enable(d, port).await?;
                state.save(&self.dir, ANDROID, &addr, Some(serial))?;
                let text = phone_use_l10n::trf!("已连接 {addr}，可拔下 USB 线", "Connected to {addr}. You can unplug USB.");
                (text, Data::WifiEnabled { addr })
            }
            Request::WifiDisconnect { addr, platform } => {
                ensure!(phone_use_android::server::valid_endpoint(&addr), "Expected host:port");
                state.load(&self.dir)?;
                let mut g = d.inner.lock().await;
                let platform = match platform {
                    Some(platform) => platform,
                    None => state.disconnect_platform(&g, &addr)?,
                };
                if platform == WifiPlatform::Harmony {
                    state.forget(&self.dir, HARMONY, &addr)?;
                    state.pending.remove(&addr);
                    g.set_harmony_wifi(addr.clone(), None);
                    d.publish(&g);
                    d.wake.notify_one();
                } else {
                    drop(g);
                    // Forget even if the device is already gone or the local server is down.
                    let addr = state.previous.get(&addr).cloned().unwrap_or_else(|| addr.clone());
                    state.forget(&self.dir, ANDROID, &addr)?;
                    self.server.disconnect(&addr).await.context(phone_use_l10n::tr!(
                        "已停止自动重连，ADB 断开失败",
                        "Automatic reconnect stopped, ADB disconnect failed"
                    ))?;
                }
                let text = phone_use_l10n::trf!("已断开并移除 {addr}", "Disconnected and removed {addr}");
                (text, Data::WifiDisconnected { addr })
            }
            Request::WifiList => return self.list_ios(state.load(&self.dir)?.to_vec()),
            _ => unreachable!("Wi-Fi lane"),
        };
        Ok(Response::text_data(text, Outcome::default(), Some(data)))
    }
}
