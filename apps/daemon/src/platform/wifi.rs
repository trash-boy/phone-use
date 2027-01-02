//! Local Wi-Fi management. ADB operations share one queue. HDC authentication runs
//! outside that queue, with per-endpoint cancellation for disconnect and replacement.
use super::{AdbServer, Daemon, DeviceEntry, Platform, Request};
use anyhow::{Context, Result, ensure};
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

pub(crate) struct Wifi {
    pub(super) server: AdbServer,
    dir: PathBuf,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    targets: Option<Vec<WifiTarget>>,
    retries: HashMap<String, (Instant, Duration)>,
    pending: HashMap<String, tokio::sync::oneshot::Sender<()>>,
}

impl Wifi {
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

    fn set(&mut self, dir: &Path, platform: &str, addr: &str, keep: bool) -> Result<()> {
        let mut targets = self.load(dir)?.to_vec();
        let target = WifiTarget { platform: platform.into(), addr: addr.into() };
        if targets.contains(&target) != keep {
            if keep {
                targets.push(target);
            } else {
                targets.retain(|t| t != &target);
            }
            phone_use_ios_unlock::durable::write_atomic(dir, FILE, &serde_json::to_vec_pretty(&targets)?, 0o600)
                .context(FILE)?;
            self.targets = Some(targets);
        }
        if platform == ANDROID {
            self.retries.remove(addr);
        }
        Ok(())
    }

    fn disconnect_platform(&self, g: &crate::core::Inner, addr: &str) -> Result<WifiPlatform> {
        let saved = |platform: &str| {
            self.targets.iter().flatten().any(|t| t.addr == addr && t.platform == platform)
        };
        let harmony = saved(HARMONY) || g.has_harmony_wifi(addr)
            || self.pending.get(addr).is_some_and(|tx| !tx.is_closed());
        let android = saved(ANDROID) || g.peers.values().any(|p| {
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
    fn due(&mut self, entries: &[DeviceEntry], now: Instant) -> Option<String> {
        let mut due = None;
        for target in self.targets.as_ref()? {
            let addr = &target.addr;
            if target.platform != ANDROID || !phone_use_android::server::valid_endpoint(addr) {
                continue;
            }
            if entries.iter().any(|e| &e.serial == addr && e.state != "offline") {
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
    fn wifi_retries_double_to_the_cap_and_ignore_other_platforms() {
        let mut state = State {
            targets: Some(vec![
                WifiTarget { platform: "harmony".into(), addr: "other:42".into() },
                WifiTarget { platform: ANDROID.into(), addr: "bad".into() },
                WifiTarget { platform: ANDROID.into(), addr: "phone:5555".into() },
            ]),
            ..Default::default()
        };
        let mut now = Instant::now();
        for seconds in [4, 8, 16, 32, 64, 120, 120] {
            assert_eq!(state.due(&[], now).as_deref(), Some("phone:5555"));
            now += Duration::from_secs(seconds);
            assert_eq!(state.due(&[], now - Duration::from_millis(1)), None);
        }
    }
}

impl Wifi {
    pub(crate) fn new(dir: &Path, server: AdbServer) -> Self {
        Self { server, dir: dir.into(), state: Arc::default() }
    }

    pub(super) fn reconnect(&self, entries: &[DeviceEntry]) -> Option<tokio::task::JoinHandle<()>> {
        let mut state = self.state.clone().try_lock_owned().ok()?;
        if let Err(e) = state.load(&self.dir) {
            tracing::warn!("Cannot load wireless targets: {e}");
            return None;
        }
        let addr = state.due(entries, Instant::now())?;
        let server = self.server.clone();
        Some(tokio::spawn(async move {
            let _guard = state;
            if !matches!(timeout(CONNECT_BUDGET, server.connect(&addr)).await, Ok(Ok(()))) {
                tracing::debug!("ADB wireless reconnect deferred for {addr}");
            }
        }))
    }

    async fn enable(&self, d: &Daemon, port: u16) -> Result<String> {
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
        Ok(addr)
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
        state.set(&self.dir, HARMONY, &addr, true)?;
        g.set_harmony_wifi(addr.clone(), Some(actor));
        d.publish(&g);
        d.wake.notify_one();
        let text = phone_use_l10n::trf!("已通过 HDC 连接 {addr}", "Connected via HDC to {addr}");
        let data = if usb_id.is_some() { Data::WifiEnabled { addr } } else { Data::WifiConnected { addr } };
        Ok(Response::text_data(text, Outcome::default(), Some(data)))
    }

    pub(crate) async fn manage(&self, d: &Daemon, req: Request) -> Result<Response> {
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
            drop(g);
            if let Some(device) = selected && platform.is_none() {
                device.set_wifi_connections(true).await?;
                d.wake.notify_one();
                let text = phone_use_l10n::tr!(
                    "已启用 iOS 无线连接。请让设备与电脑处于同一可信网络，拔线后用 phone-use devices 确认 Wi-Fi 连接。",
                    "iOS Wi-Fi connections enabled. Keep the device and computer on the same trusted network. Unplug USB and check phone-use devices for Wi-Fi."
                );
                return Ok(Response::text_data(text, Outcome::default(), Some(Data::WifiEnabled { addr: device.udid })));
            }
        }
        let mut state = self.state.lock().await;
        let (text, data) = match req {
            Request::WifiPair { addr, code } => {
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
                state.set(&self.dir, ANDROID, &addr, true)?;
                (phone_use_l10n::trf!("已连接 {addr}", "Connected to {addr}"), Data::WifiConnected { addr })
            }
            Request::WifiEnable { port, .. } => {
                ensure!(port > 0, "Invalid TCP port");
                state.load(&self.dir)?;
                let addr = self.enable(d, port).await?;
                state.set(&self.dir, ANDROID, &addr, true)?;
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
                    state.set(&self.dir, HARMONY, &addr, false)?;
                    state.pending.remove(&addr);
                    g.set_harmony_wifi(addr.clone(), None);
                    d.publish(&g);
                    d.wake.notify_one();
                } else {
                    drop(g);
                    // Forget even if the device is already gone or the local server is down.
                    state.set(&self.dir, ANDROID, &addr, false)?;
                    self.server.disconnect(&addr).await.context(phone_use_l10n::tr!(
                        "已停止自动重连，ADB 断开失败",
                        "Automatic reconnect stopped, ADB disconnect failed"
                    ))?;
                }
                let text = phone_use_l10n::trf!("已断开并移除 {addr}", "Disconnected and removed {addr}");
                (text, Data::WifiDisconnected { addr })
            }
            Request::WifiList => {
                let targets = state.load(&self.dir)?.to_vec();
                let text = if targets.is_empty() {
                    phone_use_l10n::tr!("没有保存的 Wi-Fi 设备", "No saved Wi-Fi devices").to_owned()
                } else {
                    targets.iter().map(|t| format!("{}\t{}", t.platform, t.addr)).collect::<Vec<_>>().join("\n")
                };
                (text, Data::WifiList { targets })
            }
            _ => unreachable!("Wi-Fi lane"),
        };
        Ok(Response::text_data(text, Outcome::default(), Some(data)))
    }
}
