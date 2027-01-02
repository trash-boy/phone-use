//! 接着多台设备时：列出来、选一台控制。
//!
//! 同一时间只控制一台（一个 WDA 会话、一把设备锁）。选哪台见 [`crate::machine::pick_device`]：
//! 选定了就只认那一台；没选定时正在控制的那台一直用到它断开。切换时拆掉上一台的会话，在新的一台上拉起 WDA

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use phone_use_ios_device::{Device, DeviceInfo, UsbDevice};

use crate::core::{Daemon, Elsewhere, Inner, device_label};

pub(crate) fn wifi_hint() -> &'static str {
    phone_use_l10n::tr!(
        "在可信局域网内，iOS 17+ 用 phone-use wifi pair --platform ios，Android 11+ 用 phone-use wifi pair 后运行 phone-use wifi connect。已通过 USB 授权的设备可用 phone-use wifi enable。",
        "On a trusted LAN use phone-use wifi pair --platform ios for iOS 17+. For Android 11+ use phone-use wifi pair followed by phone-use wifi connect. For a trusted USB device use phone-use wifi enable."
    )
}

/// 按 UDID 或设备名找设备，返回下标：先比 UDID（不分大小写），再比设备名，最后是设备名包含这段文字且只有一台
pub fn resolve_device(devices: &[DeviceInfo], query: &str) -> Result<usize, String> {
    let q = query.trim();
    let listed = || devices.iter().map(device_label).collect::<Vec<_>>().join(phone_use_l10n::tr!("、", ", "));
    if devices.is_empty() {
        return Err(phone_use_l10n::tr!("没有已连接的设备", "No device connected").into());
    }
    if let Some(i) = devices.iter().position(|d| {
        d.udid.eq_ignore_ascii_case(q)
            || ["android:", "harmony:"]
                .iter()
                .any(|prefix| d.udid.strip_prefix(prefix).is_some_and(|serial| serial == q))
    }) {
        return Ok(i);
    }
    let by_name: Vec<usize> = (0..devices.len()).filter(|&i| devices[i].name == q).collect();
    let hits = if by_name.is_empty() {
        let lq = q.to_lowercase();
        (0..devices.len()).filter(|&i| !lq.is_empty() && devices[i].name.to_lowercase().contains(&lq)).collect()
    } else {
        by_name
    };
    match hits[..] {
        [i] => Ok(i),
        [] => Err(phone_use_l10n::trf!(
            "没有接着「{q}」,接着的有 {}",
            "“{q}” is not connected; connected are {}",
            listed()
        )),
        _ => Err(phone_use_l10n::trf!(
            "「{q}」对上了不止一台:{};用 UDID 指定",
            "“{q}” matches more than one device: {}; use the UDID",
            hits.iter().map(|&i| device_label(&devices[i])).collect::<Vec<_>>().join(phone_use_l10n::tr!("、", ", "))
        )),
    }
}

const METADATA_RETRY: Duration = Duration::from_secs(60);
/// Other devices' details are read in the background, this many at a time, each within [`PROBE_BUDGET`]
/// (docs/dev/multi-instance-plan.md 4.1)
pub(crate) const PROBES_AT_ONCE: usize = 2;
const PROBE_BUDGET: Duration = Duration::from_secs(2);

// A sleeping phone can leave wireless lockdown unanswered even when WDA is reachable.
// Limit the time spent waiting for optional metadata under the daemon lock.
async fn leased_info(device: &Device) -> Option<DeviceInfo> {
    if device.transport() == phone_use_protocol::TransportKind::Wifi && !device.is_remote_pairing() {
        tokio::time::timeout(PROBE_BUDGET, device.info()).await.ok()?.ok()
    } else {
        device.info().await.ok()
    }
}

#[derive(Default)]
pub(crate) struct CachedInfo {
    pub value: Option<DeviceInfo>,
    retry_at: Option<Instant>,
}

impl CachedInfo {
    /// Whether the details are to be read now: incomplete, and not tried within [`METADATA_RETRY`]. A read due is
    /// counted as tried
    fn due(&mut self, now: Instant) -> bool {
        if self.retry_at.is_some_and(|retry| now < retry) {
            return false;
        }
        if self
            .value
            .as_ref()
            .is_some_and(|i| !i.name.is_empty() && !i.product_type.is_empty() && !i.product_version.is_empty())
        {
            return false;
        }
        self.retry_at = Some(now + METADATA_RETRY);
        true
    }

    /// Takes what a read gave, keeping the fields it left empty from before
    fn take(&mut self, mut info: DeviceInfo) {
        if let Some(cached) = &self.value {
            for (field, previous) in [
                (&mut info.product_type, &cached.product_type),
                (&mut info.name, &cached.name),
                (&mut info.product_version, &cached.product_version),
            ] {
                if field.is_empty() {
                    field.clone_from(previous);
                }
            }
        }
        self.value = Some(info);
    }
}

#[cfg(test)]
impl CachedInfo {
    /// [`Self::due`], then the read's details [`taken`](Self::take)
    async fn refresh(&mut self, now: Instant, probe: impl Future<Output = Option<DeviceInfo>>) {
        if self.due(now)
            && let Some(info) = probe.await
        {
            self.take(info);
        }
    }
}

/// Details read in the background, by UDID and the usbmuxd connection they were read over ([`Daemon::probed`])
pub(crate) type Probed = std::sync::Arc<std::sync::Mutex<HashMap<UsbDevice, DeviceInfo>>>;

/// Reads a device other than the one controlled, for display (#243)
struct Aside {
    slot: Probed,
    probes: std::sync::Arc<tokio::sync::Semaphore>,
    dir: std::path::PathBuf,
    me: String,
}

impl Aside {
    /// Under a probe's lease, within [`PROBE_BUDGET`]; a device another instance controls is described by its
    /// lease's hint instead
    async fn read(self, d: UsbDevice) {
        let Ok(_permit) = self.probes.acquire_owned().await else { return };
        use crate::lease::{Claim, Holder};
        let info = match crate::lease::try_claim(&self.dir, &d.udid, Holder::probe(&self.me)) {
            Ok(Claim::Got(_probe)) => {
                tokio::time::timeout(PROBE_BUDGET, Device::from_usb(&d).info()).await.ok().and_then(Result::ok)
            }
            Ok(Claim::Held(Some(h))) if h.instance_name().is_some() => {
                Some(DeviceInfo { udid: d.udid.clone(), name: h.name, product_type: h.model, product_version: h.ios })
            }
            _ => None,
        };
        if let Some(info) = info {
            self.slot.lock().unwrap_or_else(|p| p.into_inner()).insert(d, info);
        }
    }
}

impl Daemon {
    /// Read identity on attachment; lockdown can return partial metadata until the device is trusted.
    /// The device whose lease this instance holds is read here, under the device lock: its details are used at once
    /// (`online`). The others are read in the background and taken at the next round, each under a short lease of
    /// its own (`Aside`), so a device another instance controls is never read
    pub(crate) async fn note_connected(&self, g: &mut Inner, devices: Vec<UsbDevice>) {
        g.infos.retain(|udid, _| devices.iter().any(|d| d.udid == *udid));
        let probed = std::mem::take(&mut *self.probed.lock().unwrap_or_else(|p| p.into_inner()));
        let now = Instant::now();
        let mine = g.lease.as_ref().map(|l| l.udid().to_owned());
        let mut here = Vec::new();
        for d in &devices {
            if !g.connected.contains(d) {
                g.infos.remove(&d.udid);
            }
            let cached = g.infos.entry(d.udid.clone()).or_default();
            // read over this very connection: one from before a replug may be another device's state
            if let Some(info) = probed.get(d) {
                cached.take(info.clone());
            }
            if !cached.due(now) {
                continue;
            }
            if mine.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(&d.udid)) {
                // The selected RemotePairing device reads its version in online_paired
                // using the very same adapter that will carry control and WDA.
                if !matches!(d.transport, phone_use_ios_device::MuxTransport::RemotePairing { .. }) {
                    here.push(d.clone());
                }
            } else {
                let aside = Aside {
                    slot: self.probed.clone(),
                    probes: self.probes.clone(),
                    dir: self.cfg.devices_dir(),
                    me: self.cfg.instance_name().to_owned(),
                };
                tokio::task::spawn_local(aside.read(d.clone()));
            }
        }
        // the ones read here, at once rather than one after another
        let mut reads = tokio::task::JoinSet::new();
        for d in here {
            reads.spawn_local(async move { (d.udid.clone(), leased_info(&Device::from_usb(&d)).await) });
        }
        while let Some(done) = reads.join_next().await {
            if let Ok((udid, Some(info))) = done
                && let Some(cached) = g.infos.get_mut(&udid)
            {
                cached.take(info);
            }
        }
        g.connected = devices;
    }

    /// The details of the device whose lease was just taken, read now when there are none yet: `online` needs them
    /// at once (the iOS version decides how it is driven)
    /// The iOS version is read now, whatever the retry delay says: reading the device aside (before its lease was
    /// taken) may have spent it without getting there
    pub(crate) async fn read_leased(&self, g: &mut Inner, device: &Device) {
        let cached = g.infos.entry(device.udid.clone()).or_default();
        if cached.value.as_ref().is_none_or(|i| i.major_version() == 0)
            && let Some(info) = leased_info(device).await
        {
            cached.take(info);
        }
    }

    /// The instance controlling `udid`, when it isn't this one (its lease's hint)
    pub(crate) fn controlled_elsewhere(&self, g: &Inner, udid: &str) -> Option<String> {
        if g.lease.as_ref().is_some_and(|l| l.is_for(udid)) {
            return None;
        }
        crate::lease::holder(&self.cfg.devices_dir(), udid).and_then(|h| h.instance_name().map(str::to_owned))
    }

    /// What `select` refuses here, read now, every time (another instance may be under way): which of `udids`
    /// (beside the one controlled, `current`) another instance controls or, for the default instance, a named one is
    /// registered to (`may_take` in `switch.rs`); and whether `select auto` is ([`Self::restricted`]).
    /// The device hints go by it, so they offer no switch `select` refuses. A registry that can't be read: no device
    /// counted as registered (whose it is isn't known), but the default instance switches to none (`select` refuses
    /// every one, saying why), nor goes back to automatic
    pub(crate) fn switchable<'a>(&self, current: Option<&str>, udids: impl IntoIterator<Item = &'a str>) -> Switchable {
        let scan = self.cfg.instance.is_none().then(|| crate::instance::scan(&self.cfg.registry_dir()).ok());
        let no_auto = match &scan {
            Some(Some(s)) => s.any(),
            // a named instance is pinned; a registry that can't be read counts as having some
            _ => true,
        };
        let mut elsewhere = BTreeMap::new();
        for u in udids {
            if current.is_some_and(|c| c.eq_ignore_ascii_case(u)) {
                continue;
            }
            let controlled = crate::lease::holder(&self.cfg.devices_dir(), u)
                .and_then(|h| h.instance_name().map(str::to_owned))
                .filter(|n| n != self.cfg.instance_name())
                .map(Elsewhere::Controlled);
            let registered = || {
                let s = scan.as_ref()?.as_ref()?;
                s.reserved_by(u).map(|n| Elsewhere::Registered(n.to_owned()))
            };
            if let Some(e) = controlled.or_else(registered) {
                elsewhere.insert(u.to_owned(), e);
            }
        }
        // the default instance with a registry that can't be read
        let no_switch = matches!(scan, Some(None));
        Switchable { elsewhere, no_auto, no_switch }
    }

    pub(crate) fn list_devices_text(&self, g: &Inner) -> String {
        let infos = self.connected_infos(g);
        if infos.is_empty() {
            let message = match self.pinned(g) {
                Some(p) => {
                    phone_use_l10n::trf!(
                        "没有已连接的设备(选定的是 {p})",
                        "No device connected (selected: {p})"
                    )
                }
                None => phone_use_l10n::tr!("没有已连接的设备", "No device connected").into(),
            };
            return format!("{message}\n{}", wifi_hint());
        }
        let current = g.current_id();
        let sw = self.switchable(current, infos.iter().map(|i| i.udid.as_str()));
        let mode = match (&self.cfg.udid, self.pinned(g)) {
            (Some(u), _) => phone_use_l10n::trf!("IPHONE_UDID 固定为 {u}", "IPHONE_UDID pins {u}"),
            (None, Some(p)) => phone_use_l10n::trf!("选定了 {p}", "{p} selected"),
            // beside named instances the default one doesn't choose by itself: one has to be selected
            (None, None) if sw.no_auto => phone_use_l10n::tr!(
                "没选定(有命名实例时默认实例不自动选)",
                "none selected (beside named instances the default instance doesn't choose one by itself)"
            )
            .into(),
            (None, None) => phone_use_l10n::tr!(
                "自动选(正在控制的那台断开才换)",
                "automatic (switches only when the controlled one disconnects)"
            )
            .into(),
        };
        let mut lines = vec![phone_use_l10n::trf!("接着 {} 台,{mode}:", "{} connected, {mode}:", infos.len())];
        for i in &infos {
            let mark = if Some(i.udid.as_str()) == current {
                phone_use_l10n::tr!("→ 正在控制 ", "→ controlled ")
            } else {
                "  "
            };
            if let Some(d) = g.peers.get(&i.udid) {
                let by = sw.elsewhere.get(&i.udid).map(|e| e.describe()).unwrap_or_default();
                let transport = d.identity.transport.unwrap_or_default();
                lines.push(format!(
                    "{mark}{} [{}] [{transport}] {} {} {by}",
                    device_label(i),
                    d.identity.platform,
                    transport.describe_via(g.peer_endpoint(d), Inner::peer_via(d)),
                    d.identity.hint()
                ));
                continue;
            }
            let pin = if self.cfg.passcode_file_for(&i.udid).is_file() {
                phone_use_l10n::tr!("已设", "set")
            } else {
                phone_use_l10n::tr!("没设", "not set")
            };
            let by = sw
                .elsewhere
                .get(&i.udid)
                .map(|e| phone_use_l10n::trf!("（{}）", " ({})", e.describe()))
                .unwrap_or_default();
            let route = g.connected.iter().find(|d| d.udid == i.udid).map(|d| &d.transport);
            let transport = route.map(|t| t.kind()).unwrap_or_default();
            let via = match route {
                Some(phone_use_ios_device::MuxTransport::RemotePairing { .. }) => Some("RemotePairing"),
                Some(phone_use_ios_device::MuxTransport::Network { .. }) => Some("usbmuxd"),
                _ => None,
            };
            let link = transport.describe_via(route.and_then(|t| t.network_address()).as_deref(), via);
            lines.push(phone_use_l10n::trf!(
                "{mark}{} [iOS] [{transport}] {link} 自动解锁密码{pin}{by}",
                "{mark}{} [iOS] [{transport}] {link} auto-unlock passcode {pin}{by}",
                device_label(i)
            ));
        }
        if sw.no_switch && infos.len() > 1 {
            lines.push(
                phone_use_l10n::tr!(
                    "读不了实例登记:现在不能切换设备(phone-use select 会说明原因)",
                    "The instance registry can't be read: no device can be switched to now (phone-use select says why)"
                )
                .into(),
            );
        }
        // nothing to switch to when every other device is another instance's
        if self.cfg.udid.is_none() && infos.len() > 1 && sw.free(current, infos.iter().map(|i| i.udid.as_str())) {
            lines.push(if sw.no_auto {
                phone_use_l10n::tr!(
                    "切换:phone-use select 或 phone_select_device 工具(UDID 或设备名)",
                    "Switch: phone-use select or the phone_select_device tool (UDID or device name)"
                )
            } else {
                phone_use_l10n::tr!(
                    "切换:phone-use select 或 phone_select_device 工具(UDID 或设备名),auto 改回自动选",
                    "Switch: phone-use select or the phone_select_device tool (UDID or device name), auto to go back to automatic"
                )
            }
            .into());
        }
        lines.join("\n")
    }
}

/// What [`Daemon::switchable`] found
pub(crate) struct Switchable {
    /// The devices this instance can't switch to, by UDID
    pub elsewhere: BTreeMap<String, Elsewhere>,
    /// `select auto` is refused
    pub no_auto: bool,
    /// `select` refuses every device: the default instance can't read the registry. Not `no_auto`: beside named
    /// instances a device registered to none can still be switched to
    pub no_switch: bool,
}

impl Switchable {
    /// Whether any of `udids` other than `current` can be switched to
    pub fn free<'a>(&self, current: Option<&str>, udids: impl IntoIterator<Item = &'a str>) -> bool {
        !self.no_switch
            && udids
                .into_iter()
                .any(|u| current.is_none_or(|c| !c.eq_ignore_ascii_case(u)) && !self.elsewhere.contains_key(u))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(udid: &str, name: &str) -> DeviceInfo {
        DeviceInfo {
            udid: udid.into(),
            name: name.into(),
            product_type: "iPhone16,2".into(),
            product_version: "27.0".into(),
        }
    }

    #[tokio::test]
    async fn incomplete_metadata_retries_without_polling_lockdown_each_tick() {
        let start = Instant::now();
        let mut cached = CachedInfo::default();
        cached.refresh(start, async { None }).await;
        cached
            .refresh(start + Duration::from_secs(10), async { panic!("retried a failed query on the next tick") })
            .await;
        let mut partial = dev("A", "Tablet");
        partial.product_version.clear();
        cached.refresh(start + METADATA_RETRY, async { Some(partial) }).await;
        cached
            .refresh(start + METADATA_RETRY + Duration::from_secs(10), async {
                panic!("retried partial metadata on the next tick")
            })
            .await;
        cached.refresh(start + 2 * METADATA_RETRY, async { Some(dev("A", "")) }).await;
        let info = cached.value.as_ref().unwrap();
        assert_eq!((&*info.name, &*info.product_version), ("Tablet", "27.0"));
        cached.refresh(start + 3 * METADATA_RETRY, async { panic!("retried complete metadata") }).await;
    }

    #[test]
    fn passcode_file_is_per_device_and_stays_in_its_dir() {
        let cfg = crate::Config::from_env(std::path::Path::new("/data"));
        assert_eq!(
            cfg.passcode_file_for("00008020-000925043499002E"),
            cfg.passcodes_dir().join("00008020-000925043499002E")
        );
        let odd = cfg.passcode_file_for("../../etc/x");
        assert_eq!(odd.parent(), Some(cfg.passcodes_dir().as_path()));
        assert_ne!(cfg.passcode_file_for("A"), cfg.legacy_passcode_file());
    }

    #[tokio::test]
    async fn wifi_rebinding_rejects_old_probe_and_updates_status_and_list() {
        use phone_use_ios_device::MuxTransport;
        use phone_use_protocol::TransportKind;
        let (d, dir) = crate::core::tests::test_daemon("wifi-metadata");
        let mut g = d.inner.lock().await;
        let empty = d.list_devices_text(&g);
        for action in ["pair", "connect", "enable"] {
            assert!(empty.contains(&format!("phone-use wifi {action}")), "{empty}");
        }
        let usb = UsbDevice::usb("A", 1);
        let wifi = UsbDevice { transport: MuxTransport::Network { addr: std::net::Ipv4Addr::LOCALHOST.into(), scope_id: None }, ..usb.clone() };
        g.connected.push(usb.clone());
        g.ios.device = Some(Device::from_usb(&usb));
        assert_eq!(g.current_transport(), Some(TransportKind::Usb));
        assert!(d.list_devices_text(&g).contains("[USB]"));
        assert_eq!(g.current_via(), None);
        assert!(!d.list_devices_text(&g).contains("via="));
        let mut old = dev("A", "old");
        old.product_type = "old model".into();
        d.probed.lock().unwrap().insert(usb, old);
        d.probed.lock().unwrap().insert(wifi.clone(), dev("A", "new"));
        d.note_connected(&mut g, vec![wifi.clone()]).await;
        assert!(!g.ios.device.as_ref().unwrap().is_connection(&wifi));
        g.ios.device = Some(Device::from_usb(&wifi));
        assert_eq!(g.current_transport(), Some(TransportKind::Wifi));
        assert_eq!(g.infos["A"].value.as_ref().unwrap().name, "new");
        assert!(d.list_devices_text(&g).contains("[Wi-Fi]"));
        assert!(d.list_devices_text(&g).contains("transport=wifi endpoint=127.0.0.1"));
        assert_eq!(g.current_endpoint().as_deref(), Some("127.0.0.1"));
        assert_eq!(g.current_via(), Some("usbmuxd"));
        assert!(d.list_devices_text(&g).contains("via=usbmuxd"));
        d.publish(&g);
        drop(g);
        let response = d.handle(phone_use_protocol::Request::Daemon, Instant::now(), Default::default()).await;
        let phone_use_protocol::Response::Text { text, .. } = response else { panic!("missing snapshot") };
        let snapshot: crate::Snapshot = serde_json::from_str(&text).unwrap();
        assert_eq!(snapshot.transport, Some(TransportKind::Wifi));
        assert_eq!(snapshot.device.unwrap().udid, "A");
        drop(d);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn wifi_remote_unplug_keeps_lease_and_discards_stale_usb_state() {
        use crate::lease::{Claim, Holder, try_claim};
        use phone_use_ios_device::{MuxTransport, remote_pairing::RemotePairingStore};
        let (d, dir) = crate::core::tests::test_daemon("wifi-remote-lease");
        let mut g = d.inner.lock().await;
        let usb = UsbDevice::usb("AB-CD", 8);
        let remote = UsbDevice {
            transport: MuxTransport::RemotePairing {
                addr: "127.0.0.1:41234".parse().unwrap(),
                store: RemotePairingStore::new(&dir),
                revision: [1; 32],
            },
            ..UsbDevice::usb("AB-CD", 0)
        };
        let Claim::Got(lease) = try_claim(&d.cfg.devices_dir(), &usb.udid, Holder::instance(d.cfg.instance_name())).unwrap()
            else { panic!("missing lease") };
        d.took(&mut g, lease);
        g.connected.push(usb.clone());
        g.ios.device = Some(Device::from_usb(&usb));
        g.state = crate::machine::DeviceState::Ready;
        g.ios.preparing = Some(tokio::spawn(std::future::pending()));
        d.probed.lock().unwrap().insert(usb, dev("AB-CD", "stale"));
        let before = d.forwards.generation();
        d.note_connected(&mut g, vec![remote.clone()]).await;
        assert!(g.infos["AB-CD"].value.is_none());
        // No record in the fixture. Rebinding must retire the USB runner and
        // enter NeedsTrust without connecting to a host or releasing the lease.
        d.online(&mut g, &remote).await;
        assert!(g.ios.preparing.is_none());
        assert_eq!(g.state, crate::machine::DeviceState::NeedsTrust);
        assert!(g.ios.device.as_ref().unwrap().is_connection(&remote));
        assert_ne!(d.forwards.generation(), before);
        assert!(g.lease.as_ref().unwrap().is_for("AB-CD"));
        assert!(matches!(try_claim(&d.cfg.devices_dir(), "AB-CD", Holder::instance("other")).unwrap(), Claim::Held(_)));
        assert_eq!(d.connected_infos(&g).len(), 1);
        assert!(d.list_devices_text(&g).contains("transport=wifi endpoint=127.0.0.1:41234"));
        assert!(d.list_devices_text(&g).contains("via=RemotePairing"));
        assert_eq!(g.current_via(), Some("RemotePairing"));
        drop(g);
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wifi_empty_device_prompts_are_transport_neutral() {
        use phone_use_l10n::{Lang, with_lang};
        for (lang, expected) in [(Lang::Zh, "没有已连接的设备"), (Lang::En, "No device connected")] {
            assert_eq!(with_lang(lang, || resolve_device(&[], "x").unwrap_err()), expected);
        }
    }

    #[test]
    fn device_is_found_by_udid_then_name() {
        let ds = [dev("00008130-AAAA", "办公 iPhone"), dev("00008020-BBBB", "办公 iPad"), dev("C", "iPad 2")];
        assert_eq!(resolve_device(&ds, "00008020-bbbb"), Ok(1));
        assert_eq!(resolve_device(&ds, "办公 iPhone"), Ok(0));
        assert_eq!(resolve_device(&ds, " iphone "), Ok(0));
        // 「iPad」两台都包含：要用 UDID 指定
        assert!(resolve_device(&ds, "ipad").unwrap_err().contains("不止一台"));
        assert!(resolve_device(&ds, "Mac").unwrap_err().contains("没有接着"));
        assert!(resolve_device(&[], "x").is_err());
        // 名字完全相同的优先于包含
        assert_eq!(resolve_device(&ds, "iPad 2"), Ok(2));
    }
}
