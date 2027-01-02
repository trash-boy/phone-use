//! `phone-use doctor`：逐层诊断，每项失败都给出修复办法。

use std::time::Duration;

#[cfg(feature = "ios-signing")]
use crate::core::DeviceProfile;
use crate::core::{Daemon, Inner};
#[cfg(feature = "ios-signing")]
use crate::machine::DeviceState;

fn has_wireless_ios(devices: &[phone_use_ios_device::UsbDevice]) -> bool {
    devices.iter().any(|d| d.transport.kind() == phone_use_protocol::TransportKind::Wifi)
}

mod discovery;
use discovery::Discovery;

pub(crate) struct Wireless {
    discovery: Discovery,
    mux: Option<Result<Vec<phone_use_ios_device::UsbDevice>, String>>,
    saved: anyhow::Result<Vec<phone_use_protocol::WifiTarget>>,
}

impl Wireless {
    pub(crate) fn report(&self, g: &Inner) -> (String, u32) {
        let mut lines = vec![phone_use_l10n::tr!("== Wi-Fi 无线控制", "== Wi-Fi control").to_owned()];
        let mut issues = self.discovery.report(&mut lines, self.saved.as_deref().unwrap_or_default());
        match &self.mux {
            None => lines.push(phone_use_l10n::tr!("纯无线模式，已跳过 usbmuxd", "Wi-Fi only, skipped usbmuxd").into()),
            Some(Err(e)) => lines.push(format!("usbmuxd Network: {e}")),
            Some(Ok(devices)) if !has_wireless_ios(devices) => lines.push(phone_use_l10n::tr!(
                "usbmuxd Network：未发现网络设备", "usbmuxd Network: no network devices visible"
            ).into()),
            Some(Ok(devices)) => {
                for device in devices {
                    if let Some(addr) = device.transport.network_address() {
                        lines.push(format!("usbmuxd Network: {} {addr}", device.udid));
                    }
                }
            }
        }
        if !g.adb_available {
            lines.push(phone_use_l10n::tr!("ADB 无线调试：服务不可用", "ADB wireless: server unavailable").into());
        } else if g.adb_wifi.is_empty() {
            lines.push(phone_use_l10n::tr!("ADB 无线调试：未发现无线设备", "ADB wireless: no wireless devices visible").into());
        }
        let saved = self.saved.as_deref().unwrap_or_default();
        for (addr, state) in &g.adb_wifi {
            if !saved.iter().any(|t| t.platform == "android" && &t.addr == addr) {
                lines.push(format!("ADB {addr} [{state}]"));
            }
        }
        match &self.saved {
            Err(e) => {
                lines.push(phone_use_l10n::trf!("❌ 无法读取 {e:#}", "❌ Cannot read {e:#}"));
                issues += 1;
            }
            Ok(targets) if targets.is_empty() => lines.push(phone_use_l10n::tr!(
                "wifi-devices.json：没有已保存的目标", "wifi-devices.json: no saved targets"
            ).into()),
            Ok(targets) => {
                lines.push(phone_use_l10n::tr!("已保存的目标 (wifi-devices.json)", "Saved targets (wifi-devices.json)").into());
                for target in targets {
                    let addr = &target.addr;
                    let (platform, state) = match target.platform.as_str() {
                        "android" if !g.adb_available => ("Android ADB", Some("server unavailable".into())),
                        "android" => ("Android ADB", g.adb_wifi.get(addr).cloned()),
                        "harmony" => ("HarmonyOS NEXT HDC", g.harmony_wifi_state(addr)),
                        other => (other, Some("unsupported platform".into())),
                    };
                    let state = state.as_deref().unwrap_or("offline");
                    let status = match state {
                        "device" => phone_use_l10n::tr!("✅ 已连接", "✅ Connected"),
                        "unauthorized" => phone_use_l10n::tr!("⚠️ 等待手机授权", "⚠️ Awaiting authorization"),
                        "connecting" => phone_use_l10n::tr!("⚠️ 正在连接", "⚠️ Connecting"),
                        "server unavailable" => phone_use_l10n::tr!("⚠️ 状态未知", "⚠️ Unknown"),
                        _ => phone_use_l10n::tr!("⚠️ 未连接", "⚠️ Disconnected"),
                    };
                    issues += u32::from(state != "device");
                    lines.push(format!("{status} {platform} {addr} [{state}]"));
                }
            }
        }
        lines.push(phone_use_l10n::tr!(
            "发现不到服务时，确认处于同一可信网段，关闭路由器 AP/访客隔离和组播过滤，放行 mDNS（UDP 5353）。休眠后断线请唤醒手机，检查 WLAN 休眠策略和无线调试开关。\niOS 17+ 用 phone-use wifi pair --platform ios 输入信任码。Android 11+ 用 phone-use wifi pair --qr，或配对后用当前连接端口运行 phone-use wifi connect。鸿蒙需授权 HDC。",
            "Missing services? Check the trusted subnet, disable router AP/guest isolation and multicast filtering, and allow mDNS (UDP 5353). After sleep, wake the phone and check WLAN sleep settings and wireless debugging.\nFor iOS 17+ enter the PIN with phone-use wifi pair --platform ios. For Android 11+ use phone-use wifi pair --qr or run phone-use wifi connect with the current connection port after pairing. Authorize HDC on HarmonyOS."
        ).into());
        (lines.join("\n"), issues)
    }
}

impl Daemon {
    pub(crate) async fn doctor_wireless(&self) -> Wireless {
        let store = phone_use_ios_device::remote_pairing::RemotePairingStore::new(&self.cfg.data_dir);
        let mux = async {
            if self.cfg.wifi_only {
                return None;
            }
            Some(phone_use_ios_device::list_endpoints().await.map_err(|e| e.to_string()))
        };
        let (mux, ios, android) = tokio::join!(
            mux,
            store.discover(Duration::from_millis(1500)),
            self.wifi.android_endpoints(),
        );
        Wireless {
            discovery: Discovery { paired: store.paired_devices(), ios, android },
            mux,
            saved: crate::platform::Wifi::saved_targets(&self.cfg.data_dir),
        }
    }

    /// What [`Self::doctor`] checks without the phone, done before it takes the device lock (`ffmpeg -version` alone
    /// can take 5 s for each ffmpeg found, and the phone was held meanwhile)
    pub(crate) async fn doctor_host(&self, wireless: Wireless) -> DoctorHost {
        let network_visible = wireless.mux.as_ref().is_none_or(|mux| mux.as_deref().is_ok_and(has_wireless_ios))
            || !self.wifi.ios.endpoints().is_empty();
        DoctorHost {
            wireless,
            usb: if network_visible { None } else { phone_use_ios_device::host_ios_usb_present().await },
            signing: self.doctor_signing_host().await,
            picture: viewer_picture().await,
            removed_env: crate::protocol::env::active_removed(),
        }
    }

    pub(crate) async fn doctor(&self, g: &mut Inner, host: DoctorHost) -> String {
        let (wireless, mut fails) = host.wireless.report(g);
        let mut out = vec![wireless];
        if !g.adb_available {
            out.push(crate::platform::adb_hint().into());
        }
        for d in g.peers.values() {
            out.push(format!("{} {} {} {}", d.identity.platform, d.identity.id, d.identity.model, d.identity.hint()));
        }

        let remote = g.ios.device.as_ref().is_some_and(|d| d.is_remote_pairing());
        out.push(phone_use_l10n::tr!("== iPhone/iPad 连接", "== iPhone/iPad connection").into());
        match host.wireless.mux {
            _ if remote => out.push("RemotePairing (RSD)".into()),
            None => {}
            Some(Ok(_)) => out.push(phone_use_l10n::tr!("✅ usbmuxd 在运行", "✅ usbmuxd is running").into()),
            Some(Err(e)) => {
                out.push(phone_use_l10n::trf!("❌ 连不上 usbmuxd：{e}\n     → {}", "❌ Can't reach usbmuxd: {e}\n     → {}",
                    if cfg!(target_os = "macos") {
                        phone_use_l10n::tr!("macOS 自带 usbmuxd，应一直在运行：sudo launchctl kickstart -k system/com.apple.usbmuxd", "macOS ships usbmuxd and it should always be running: sudo launchctl kickstart -k system/com.apple.usbmuxd")
                    } else {
                        phone_use_l10n::tr!("用的是系统的 usbmuxd 服务（插上手机时由 udev 拉起）：确认已安装 usbmuxd、手机已插好", "using the system usbmuxd service (udev starts it when the phone is plugged in): make sure usbmuxd is installed and the phone is plugged in")
                    }
                ));
                fails += 1;
            }
        }
        // 判断不了（不是 Linux/macOS）就不报，免得误报「没有设备」
        match host.usb.filter(|_| !remote) {
            Some(true) => {
                out.push(phone_use_l10n::tr!("✅ USB 上有 iPhone/iPad", "✅ An iPhone/iPad is on USB").into())
            }
            Some(false) => {
                out.push(phone_use_l10n::tr!("❌ USB 上没有 iPhone/iPad\n     → 插好数据线;用 USB-C 转接头的话换一根试试", "❌ No iPhone/iPad on USB\n     → check the data cable; if you use a USB-C adapter, try another cable").into());
                fails += 1;
            }
            None => {}
        }
        match (&g.ios.device, &g.info) {
            (Some(d), info) => {
                let i = info.clone().unwrap_or_default();
                out.push(phone_use_l10n::trf!(
                    "✅ 已连接 {} {} iOS {}",
                    "✅ Connected {} {} iOS {}",
                    d.udid,
                    i.product_type,
                    i.product_version
                ));
                let major = i.major_version();
                if major > 0 && major < 17 {
                    out.push(
                        phone_use_l10n::tr!(
                            "⚠️  iOS 低于 17  未在此版本测试过",
                            "⚠️  iOS below 17  not tested on this version"
                        )
                        .into(),
                    );
                } else if major > 0 && major < 27 {
                    out.push(
                        phone_use_l10n::tr!(
                            "⚠️  iOS 低于 27  HID 后备路线(免签名截图/点击)不可用,只能走 WDA",
                            "⚠️  iOS below 27  no HID fallback (screenshots/taps without signing), WDA only"
                        )
                        .into(),
                    );
                }
            }
            // 选定的那台没接、别的接着：usbmuxd 没问题，不是重启它能解决的
            (None, _) if self.pinned(g).is_some() && !g.connected.is_empty() => {
                let p = self.pinned(g).unwrap_or_default();
                // what select would do (as the device hints say): a named instance doesn't switch, the default
                // one only to a device no other instance has or is registered to
                let sw = self.switchable(None, g.connected.iter().map(|d| d.udid.as_str()));
                let how = match (&self.cfg.instance, &self.cfg.udid) {
                    (Some(_), _) => None,
                    (None, Some(_)) => Some(phone_use_l10n::tr!(
                        "或改 ~/.config/phone-use/env 里的 IPHONE_UDID",
                        "or change IPHONE_UDID in ~/.config/phone-use/env"
                    )),
                    (None, None) if !sw.free(None, g.connected.iter().map(|d| d.udid.as_str())) => None,
                    // beside named instances the default one can't go back to automatic
                    (None, None) if sw.no_auto => Some(phone_use_l10n::tr!(
                        "或 phone-use select 换成接着的另一台",
                        "or switch to another connected device with phone-use select"
                    )),
                    (None, None) => Some(phone_use_l10n::tr!(
                        "或 phone-use select 换成接着的另一台(auto 改回自动选)",
                        "or switch to another connected device with phone-use select (auto for automatic)"
                    )),
                };
                let how = how.map(|h| phone_use_l10n::trf!(";{h}", "; {h}")).unwrap_or_default();
                out.push(phone_use_l10n::trf!(
                    "❌ 选定的设备 {p} 没连接\n     → 接上它{how}",
                    "❌ The selected device {p} is not connected\n     → plug it in{how}"
                ));
                fails += 1;
            }
            (None, _) if self.cfg.wifi_only => {
                out.push(self.list_devices_text(g));
                return out.join("\n");
            }
            (None, _) => {
                out.push(
                    if cfg!(target_os = "macos") {
                        phone_use_l10n::tr!("❌ 守护进程看不到 iPhone/iPad\n     → 重新插拔数据线;仍不行就 sudo launchctl kickstart -k system/com.apple.usbmuxd", "❌ The daemon can't see an iPhone/iPad\n     → replug the cable; if that doesn't help, sudo launchctl kickstart -k system/com.apple.usbmuxd")
                    } else {
                        phone_use_l10n::tr!("❌ 守护进程看不到 iPhone/iPad\n     → 重新插拔数据线;仍不行就 sudo systemctl restart usbmuxd", "❌ The daemon can't see an iPhone/iPad\n     → replug the cable; if that doesn't help, sudo systemctl restart usbmuxd")
                    }
                    .into(),
                );
                fails += 1;
            }
        }
        out.push(phone_use_l10n::trf!("   状态：{}", "   State: {}", g.state.describe()));
        if let Some(l) = self.devices_line(g) {
            out.push(format!("   {l}"));
        }

        // 原生控制（iOS 27 起）不用 WDA：签名的事照样列出来（WDA 暂时还装着、照常重签），但不算问题
        let native = self.native(g);
        let fails_before_signing = fails;
        fails += self.doctor_signing(g, host.signing, &mut out, native).await;

        if native {
            fails = fails_before_signing;
            out.push(phone_use_l10n::tr!("== 原生控制", "== Native control").into());
            match Box::pin(self.ax_read(g, crate::tools::AX_WAIT)).await {
                Ok(_) => out.push(
                    phone_use_l10n::tr!(
                        "✅ 无障碍服务可用（读界面、按名字点击不用 WDA；触摸、按键经 HID）",
                        "✅ Accessibility service available (reading the screen and tapping by text without WDA; touches and keys through HID)"
                    )
                    .into(),
                ),
                Err(e) => {
                    out.push(phone_use_l10n::trf!(
                        "❌ 读不了界面：{e}\n     → 等守护进程准备好(状态见上);一直不行就设 PHONE_USE_IOS_BACKEND=wda 改回 WDA",
                        "❌ Can't read the screen: {e}\n     → wait for the daemon to get the phone ready (state above); if it never does, set PHONE_USE_IOS_BACKEND=wda to go back to WDA"
                    ));
                    fails += 1;
                }
            }
        }
        if !native {
            out.push("== WDA".into());
        }
        match self.wda(g) {
            _ if native => {}
            Some(w) if w.ready().await.unwrap_or(false) => out.push(
                phone_use_l10n::tr!(
                    "✅ WDA 就绪",
                    "✅ WDA ready"
                )
                .into(),
            ),
            _ => {
                out.push(phone_use_l10n::trf!("❌ WDA 不可用：{}", "❌ WDA unavailable: {}", g.state.describe()));
                fails += 1;
            }
        }

        let (lines, failed) = self.instance_lines();
        out.extend(lines);
        fails += failed;

        out.push(phone_use_l10n::tr!("== 附加功能", "== Extras").into());
        if self.cfg.notify.any() {
            out.push(phone_use_l10n::tr!("✅ 通知已配置", "✅ Notifications configured").into());
        } else {
            out.push(phone_use_l10n::tr!("⚠️  没有配置通知  重签失败、手机离线、需要输密码时不会提醒你", "⚠️  No notifications configured  you won't be alerted when re-signing fails, the phone goes offline or a passcode is needed").into());
        }
        let unlock = self.unlock_cfg(g.ios.device.as_ref().map(|d| d.udid.as_str()));
        if self.cfg.legacy_passcode_file().is_file() {
            out.push(
                phone_use_l10n::tr!("⚠️  有一份旧版本保存的锁屏密码,没记是哪台设备的;同时接着几台时不会用它\n     \
→ 在要用的设备连着时运行 phone-use passcode set(USB 上只接着一台时会自动归到那台名下)", "⚠️  There is a passcode saved by an older version without a device; it isn't used while several devices are connected\n     → run phone-use passcode set while the device you want is connected (with only one device on USB it is assigned to it automatically)")
                    .into(),
            );
        }
        if unlock.disabled_by_failure() {
            out.push(
                phone_use_l10n::tr!("❌ 自动解锁已停用(之前输错过或输入中途出错)\n     → 核对密码后 phone-use unlock-reset", "❌ Auto-unlock is disabled (a wrong passcode or an error while entering it)\n     → check the passcode, then phone-use unlock-reset").into(),
            );
            fails += 1;
        } else if unlock.enabled() {
            out.push(phone_use_l10n::tr!("✅ 自动解锁已启用(这台设备)", "✅ Auto-unlock enabled (this device)").into());
        } else if g.ios.device.is_some() {
            out.push(phone_use_l10n::tr!("⚠️  这台设备没设自动解锁密码  锁屏时需要人工解锁(可选:phone-use passcode set)", "⚠️  No auto-unlock passcode for this device  unlock it by hand when locked (optional: phone-use passcode set)").into());
        } else {
            out.push(
                phone_use_l10n::tr!(
                    "⚠️  没接 iPhone/iPad,看不了自动解锁（仅 iPhone/iPad 支持）",
                    "⚠️  No iPhone/iPad connected, can't check auto-unlock (iPhone/iPad only)"
                )
                .into(),
            );
        }
        let store = self.cfg.unlock_disabled();
        if store.legacy() {
            out.push(
                phone_use_l10n::tr!("⚠️  旧版本停用过自动解锁、没记是哪台设备:还没解除的设备都停用着,逐台核对密码后各运行一次 unlock-reset(别的设备加 --device)", "⚠️  An older version disabled auto-unlock without saying for which device: every device not yet re-enabled stays disabled; check each one's passcode and run unlock-reset for each (--device for another one)").into(),
            );
        } else if !store.settled() {
            out.push(
                phone_use_l10n::tr!("⚠️  自动解锁的停用记录没整理好(上次中断或数据目录不可写),所有设备暂时停用;看 daemon.log,修好后重启守护进程", "⚠️  The auto-unlock disabled records aren't in order (cut short last time, or the data directory isn't writable), so every device is disabled for now; see daemon.log and restart the daemon once fixed").into(),
            );
        }
        out.push(host.picture);
        out.extend(format_removed_env_notices(&host.removed_env));
        out.push(String::new());
        out.push(if fails == 0 {
            phone_use_l10n::tr!("全部正常", "All good").into()
        } else {
            phone_use_l10n::trf!("{fails} 项需要处理", "{fails} item(s) need attention")
        });
        out.join("\n")
    }
}

impl Daemon {
    /// The instances' part (docs/dev/multi-instance-plan.md 5.5), only when there are named ones: the output of a
    /// lone default instance stays as it was
    fn instance_lines(&self) -> (Vec<String>, u32) {
        let (mut out, mut fails) = (Vec::new(), 0);
        let scan = match crate::instance::scan(&self.cfg.registry_dir()) {
            Ok(s) => s,
            Err(e) => {
                out.push(phone_use_l10n::tr!("== 实例", "== Instances").into());
                out.push(phone_use_l10n::trf!(
                    "❌ 读不了实例登记（{}）：{e}",
                    "❌ The instance registry can't be read ({}): {e}",
                    self.cfg.registry_dir().display()
                ));
                return (out, 1);
            }
        };
        if !scan.any() && self.cfg.instance.is_none() {
            return (out, 0);
        }
        out.push(phone_use_l10n::tr!("== 实例", "== Instances").into());
        let names: Vec<&str> = scan.registered.iter().map(|r| r.name.as_str()).collect();
        out.push(phone_use_l10n::trf!(
            "✅ 这是实例 {}；登记的命名实例：{}",
            "✅ This is the instance {}; named instances registered: {}",
            self.cfg.instance_name(),
            if names.is_empty() { "-".into() } else { names.join(", ") }
        ));
        let mut seen_udid: Vec<(String, &str)> = Vec::new();
        let mut seen_port: Vec<(u16, &str)> = Vec::new();
        for r in &scan.registered {
            let u = r.managed.udid.to_ascii_uppercase();
            if let Some((_, other)) = seen_udid.iter().find(|(x, _)| *x == u) {
                out.push(phone_use_l10n::trf!(
                    "❌ 实例 {} 和 {other} 登记了同一台设备 {u}",
                    "❌ The instances {} and {other} have the same device {u}",
                    r.name
                ));
                fails += 1;
            }
            if let Some((_, other)) = seen_port.iter().find(|(p, _)| *p == r.managed.port) {
                out.push(phone_use_l10n::trf!(
                    "❌ 实例 {} 和 {other} 登记了同一个端口 {}",
                    "❌ The instances {} and {other} have the same port {}",
                    r.name,
                    r.managed.port
                ));
                fails += 1;
            }
            seen_udid.push((u, &r.name));
            seen_port.push((r.managed.port, &r.name));
        }
        if self.cfg.instance.is_none()
            && let Some(u) = &self.cfg.udid
            && let Some(by) = scan.reserved_by(u)
        {
            out.push(phone_use_l10n::trf!(
                "❌ 共用设置里的 IPHONE_UDID={u} 是实例 {by} 的设备\n     → 从 ~/.config/phone-use/env 删掉它，用 phone-use select 给默认实例选另一台",
                "❌ IPHONE_UDID={u} in the shared settings is the instance {by}'s device\n     → remove it from ~/.config/phone-use/env and select another device for the default instance with phone-use select"
            ));
            fails += 1;
        }
        for p in &scan.pending {
            out.push(phone_use_l10n::trf!(
                "⚠️  实例 {} 的添加没做完\n     → phone-use instance add --resume {} 继续，或 instance remove {} 清掉",
                "⚠️  Adding the instance {} didn't finish\n     → continue with phone-use instance add --resume {}, or clear it with instance remove {}",
                p.name, p.name, p.name
            ));
        }
        for (udid, r) in crate::adopt::all(&self.cfg.adopt_dir()) {
            if r.cleanup_pending {
                out.push(phone_use_l10n::trf!(
                    "⚠️  {udid} 上的后台 WDA（进程 {}）该结束而没结束：下一个控制这台的实例会结束它",
                    "⚠️  The background WDA on {udid} (pid {}) was to be ended and wasn't: the next instance to control the device ends it",
                    r.pid
                ));
            }
        }
        if self.cfg.unlock_disabled().legacy() {
            out.push(
                phone_use_l10n::tr!(
                    "⚠️  有旧版本的自动解锁停用记录，不知道是哪台：所有设备都停用\n     → 核对每台的密码后 phone-use unlock-reset --device <UDID>",
                    "⚠️  There is an older version's auto-unlock disabled record, of no known device: every device is disabled\n     → check each device's passcode, then phone-use unlock-reset --device <UDID>"
                )
                .into(),
            );
        }
        if !crate::protocol::running_as_root() && std::path::Path::new("/run/phone-use/ctl.sock").exists() {
            out.push(
                phone_use_l10n::tr!(
                    "⚠️  root 的守护进程也在运行：它和本用户的实例会争同一批设备",
                    "⚠️  A daemon of root's is running too: it and this user's instances would compete for the same devices"
                )
                .into(),
            );
        }
        out.push(
            phone_use_l10n::tr!(
                "ℹ️  有命名实例时不要降级到 0.3.2：先 instance remove 掉所有命名实例",
                "ℹ️  With named instances don't downgrade to 0.3.2: instance remove every named instance first"
            )
            .into(),
        );
        (out, fails)
    }
}

// Host-only signing checks are kept behind function boundaries; no account is opened in a signing-free build.
#[cfg(feature = "ios-signing")]
struct DoctorSigning {
    signed_in: bool,
    anisette: Result<phone_use_ios_sign::account::OriginCheck, String>,
}

#[cfg(not(feature = "ios-signing"))]
struct DoctorSigning;

#[cfg(feature = "ios-signing")]
impl Daemon {
    async fn doctor_signing_host(&self) -> DoctorSigning {
        DoctorSigning {
            signed_in: self.account().selected_email().await.is_ok(),
            anisette: self.account().anisette_origin().map_err(|e| e.to_string()),
        }
    }

    async fn doctor_signing(&self, g: &mut Inner, host: DoctorSigning, out: &mut Vec<String>, native: bool) -> u32 {
        let mut fails = 0;
        out.push(if native {
            phone_use_l10n::tr!(
                "== Apple ID 与签名(原生控制用不到,仅供参考)",
                "== Apple ID and signing (not needed for native control, for reference)"
            )
            .into()
        } else {
            phone_use_l10n::tr!("== Apple ID 与签名", "== Apple ID and signing").into()
        });
        match host.signed_in {
            true => out.push(phone_use_l10n::tr!("✅ 已登录 Apple ID", "✅ Signed in to an Apple ID").into()),
            false => {
                out.push(
                    phone_use_l10n::tr!(
                        "❌ 没有登录 Apple ID\n     → phone-use login",
                        "❌ Not signed in to an Apple ID\n     → phone-use login"
                    )
                    .into(),
                );
                fails += 1;
            }
        }
        if host.signed_in {
            use phone_use_ios_sign::account::OriginCheck;
            match &host.anisette {
                Ok(OriginCheck::Fresh | OriginCheck::Known) => {}
                Ok(OriginCheck::Unknown) => out.push(
                    phone_use_l10n::tr!(
                        "⚠️  Anisette 状态是旧版本生成的，没记是用哪个地址生成的（单实例照旧能用；要加命名实例时先处理）\n     → phone-use login --reprovision-anisette（确知就是现在的地址：--confirm-anisette-origin）",
                        "⚠️  The anisette state was made by an older version, without recording with which address (fine for a single instance; deal with it before adding a named instance)\n     → phone-use login --reprovision-anisette (or --confirm-anisette-origin if you know it was the current address)"
                    )
                    .into(),
                ),
                Ok(OriginCheck::Mismatch { recorded, configured }) => {
                    out.push(phone_use_l10n::trf!(
                        "❌ Anisette 状态是用 {recorded} 生成的，现在配置的是 {configured}：会话检查和签名都不会用它\n     → 改回原来的地址，或 phone-use login --reprovision-anisette",
                        "❌ The anisette state was made with {recorded}, but {configured} is configured: session checks and signing won't use it\n     → set the old address again, or phone-use login --reprovision-anisette"
                    ));
                    fails += 1;
                }
                Err(e) => {
                    out.push(phone_use_l10n::trf!("❌ 读不了 Anisette 状态：{e}", "❌ Can't read the anisette state: {e}"));
                    fails += 1;
                }
            }
        }
        match &g.persisted.wda_bundle {
            Some(b) => {
                out.push(phone_use_l10n::trf!("✅ WDA 已签名 {b}", "✅ WDA signed {b}"));
                // 接着手机时看手机上装的那份：最近一次签名可能是给别的手机签的
                if g.ios.device.is_some() {
                    self.refresh_device_profile(g).await;
                }
                let whose = match &g.ios.dev.device_profile {
                    DeviceProfile::Expires(_) => {
                        phone_use_l10n::tr!("这台手机上的描述文件", "The provisioning profile on this phone")
                    }
                    DeviceProfile::Unknown(e) => {
                        out.push(phone_use_l10n::trf!("⚠️  读不到手机上的描述文件({e}),下面按上次签名的记录", "⚠️  Can't read the provisioning profiles on the phone ({e}), going by the last signing record"));
                        phone_use_l10n::tr!("描述文件", "The provisioning profile")
                    }
                    _ => phone_use_l10n::tr!("描述文件", "The provisioning profile"),
                };
                match g.ios.dev.device_profile.left(&g.persisted) {
                    _ if g.ios.dev.device_profile == DeviceProfile::Missing => {
                        out.push(
                            phone_use_l10n::tr!("❌ 这台手机上没有装当前 Apple ID 签的 WDA\n     → phone-use setup(会把这台手机注册到 Apple ID 并装上 WDA)", "❌ No WDA signed by the current Apple ID on this phone\n     → phone-use setup (registers this phone with the Apple ID and installs WDA)")
                                .into(),
                        );
                        fails += 1;
                    }
                    Some(left) if left.is_zero() => {
                        out.push(phone_use_l10n::trf!(
                            "❌ {whose}已过期\n     → phone-use resign --force",
                            "❌ {whose} has expired\n     → phone-use resign --force"
                        ));
                        fails += 1;
                    }
                    Some(left) if left < Duration::from_secs(48 * 3600) => {
                        out.push(phone_use_l10n::trf!(
                            "⚠️  {whose}只剩 {} 小时  守护进程会自动重签",
                            "⚠️  {whose} has only {} hours left  the daemon re-signs automatically",
                            left.as_secs() / 3600
                        ));
                    }
                    Some(left) => out.push(phone_use_l10n::trf!(
                        "✅ {whose}有效  还剩 {} 天",
                        "✅ {whose} is valid  {} days left",
                        left.as_secs() / 86400
                    )),
                    None => out.push(
                        phone_use_l10n::tr!(
                            "⚠️  不知道描述文件什么时候到期",
                            "⚠️  Unknown when the provisioning profile expires"
                        )
                        .into(),
                    ),
                }
                // 描述文件有效不代表能启动：签 WDA 的证书一被吊销（同一个 Apple ID 在别处新建证书、满了吊销旧的），
                // 每台设备上用它签的 WDA 都起不来
                match (g.ios.device.is_some(), g.ios.dev.wda_signed_elsewhere) {
                    (true, Some(true)) if g.state == DeviceState::Ready => out.push(phone_use_l10n::tr!(
                        "⚠️  这台设备上的 WDA 不是本机的签名证书签的(别的机器或旧的数据目录签的)  现在能用;签它的证书一被吊销就起不来,那时守护进程会自动重签",
                        "⚠️  The WDA on this device wasn't signed with this machine's certificate (another machine or an old data directory signed it)  works now; once that certificate is revoked it won't start, and the daemon re-signs it then"
                    ).into()),
                    (true, Some(true)) => {
                        out.push(phone_use_l10n::tr!(
                            "❌ 这台设备上的 WDA 不是本机的签名证书签的(别的机器或旧的数据目录签的,签它的证书多半已被吊销)\n     → phone-use sign",
                            "❌ The WDA on this device wasn't signed with this machine's certificate (another machine or an old data directory signed it, and that certificate was most likely revoked)\n     → phone-use sign"
                        ).into());
                        fails += 1;
                    }
                    (true, Some(false)) => out.push(
                        phone_use_l10n::tr!(
                            "✅ 这台设备上的 WDA 是本机的签名证书签的",
                            "✅ The WDA on this device was signed with this machine's certificate"
                        )
                        .into(),
                    ),
                    _ => {}
                }
                match g.ios.own_cert {
                    Some((at, true)) => out.push(phone_use_l10n::trf!(
                        "✅ 本机的签名证书还在 Apple ID 的团队里  {}前查过",
                        "✅ This machine's signing certificate is still in the Apple ID's team  checked {} ago",
                        ago(at.elapsed())
                    )),
                    Some((at, false)) => {
                        out.push(phone_use_l10n::trf!(
                            "❌ 本机的签名证书已不在 Apple ID 的团队里({}前查的):别处新建证书时把它吊销了,用它签的 WDA 都起不来\n     → phone-use sign(新建证书并重签这台;其他设备切过去时会自动重签)",
                            "❌ This machine's signing certificate is no longer in the Apple ID's team (checked {} ago): it was revoked when a certificate was created elsewhere, so WDA signed with it won't start\n     → phone-use sign (creates a new certificate and re-signs this device; other devices are re-signed automatically when you switch to them)",
                            ago(at.elapsed())
                        ));
                        fails += 1;
                    }
                    // 守护进程启动约 90 秒后的会话检查才第一次查
                    None => {}
                }
            }
            None => {
                out.push(
                    phone_use_l10n::tr!(
                        "❌ WDA 还没签名安装\n     → phone-use sign",
                        "❌ WDA not signed and installed yet\n     → phone-use sign"
                    )
                    .into(),
                );
                fails += 1;
            }
        }
        if let Some(r) = g.persisted.last_resign_text() {
            out.push(phone_use_l10n::trf!("   上次重签：{r}", "   Last re-sign: {r}"));
        }

        fails
    }
}

#[cfg(not(feature = "ios-signing"))]
impl Daemon {
    async fn doctor_signing_host(&self) -> DoctorSigning {
        DoctorSigning
    }

    async fn doctor_signing(&self, _g: &mut Inner, _host: DoctorSigning, out: &mut Vec<String>, _native: bool) -> u32 {
        out.push(phone_use_l10n::ios_signing_unavailable().into());
        0
    }
}

/// [`Daemon::doctor`]'s checks of this machine ([`Daemon::doctor_host`])
pub(crate) struct DoctorHost {
    wireless: Wireless,
    usb: Option<bool>,
    signing: DoctorSigning,
    picture: String,
    removed_env: Vec<&'static crate::protocol::env::RemovedVar>,
}

/// Gentle `doctor` warning lines for removed environment variables that are still set to a non-empty value.
fn format_removed_env_notices(removed: &[&crate::protocol::env::RemovedVar]) -> Vec<String> {
    removed
        .iter()
        .map(|v| {
            phone_use_l10n::trf!(
                "⚠️  已移除的配置项 {}（{}），可从 ~/.config/phone-use/env 或环境中移除，移除后重启守护进程生效",
                "⚠️  Removed setting {} ({}); you can remove it from ~/.config/phone-use/env or your environment and restart the daemon",
                v.name,
                v.reason()
            )
        })
        .collect()
}

/// 控制台（`phone-use viewer`）的画面能不能用 H.264：macOS 上本程序直接调 VideoToolbox 编 WDA 的 JPEG，不用
/// ffmpeg，但 iOS 27 起的手机自己的 HEVC 视频要在浏览器解不了 HEVC 时转成 H.264，这得有 ffmpeg（[`mac_picture`]）；
/// 其他系统要有 ffmpeg，Linux 上用显卡编码还要能打开 `/dev/dri/renderD*`（`render` 组）。只看前提，不试编码：
/// 用哪个编码器，`viewer` 启动时会说
async fn viewer_picture() -> String {
    if crate::config::env(crate::protocol::env::VIEWER_CODEC).is_some_and(|v| v.eq_ignore_ascii_case("mjpeg")) {
        return phone_use_l10n::tr!(
            "✅ 控制台画面按设置用 MJPEG(PHONE_USE_VIEWER_CODEC=mjpeg)",
            "✅ Viewer picture uses MJPEG as set (PHONE_USE_VIEWER_CODEC=mjpeg)"
        )
        .into();
    }
    let mut version = None;
    for p in crate::config::ffmpeg_paths() {
        // killed if it doesn't answer in time (the timeout drops it; without this it would run on)
        let run = tokio::process::Command::new(&p)
            .arg("-version")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output();
        if let Ok(Ok(o)) = tokio::time::timeout(Duration::from_secs(5), run).await
            && o.status.success()
        {
            let line = String::from_utf8_lossy(&o.stdout).lines().next().unwrap_or_default().to_owned();
            version = Some(line.split_whitespace().nth(2).unwrap_or("?").to_owned());
            break;
        }
    }
    if cfg!(target_os = "macos") {
        return mac_picture(version.as_deref());
    }
    let Some(version) = version else {
        return phone_use_l10n::trf!(
            "⚠️  没找到 ffmpeg  控制台画面用 MJPEG,流量约为 H.264 的 15 倍,走外网会卡(可选:{})",
            "⚠️  ffmpeg not found  the viewer's picture uses MJPEG, about 15 times the traffic of H.264, which stutters over the internet (optional: {})",
            if cfg!(target_os = "macos") { "brew install ffmpeg" } else { "sudo apt install ffmpeg" }
        );
    };
    if cfg!(target_os = "linux") {
        let nodes: Vec<std::path::PathBuf> = std::fs::read_dir("/dev/dri")
            .map(|d| {
                d.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("renderD")))
                    .collect()
            })
            .unwrap_or_default();
        let usable = nodes.iter().any(|n| std::fs::OpenOptions::new().read(true).write(true).open(n).is_ok());
        if !nodes.is_empty() && !usable {
            return phone_use_l10n::trf!(
                "⚠️  ffmpeg {version} 在,但打不开显卡({}),控制台画面只能用 CPU 编码
     → sudo usermod -aG render $USER,重新登录后生效",
                "⚠️  ffmpeg {version} is there, but the GPU ({}) can't be opened, so the viewer's picture is encoded on the CPU
     → sudo usermod -aG render $USER, then log in again",
                nodes[0].display()
            );
        }
    }
    phone_use_l10n::trf!(
        "✅ 控制台画面可用 H.264(ffmpeg {version};用哪个编码器,运行 viewer 时显示)",
        "✅ The viewer's picture can use H.264 (ffmpeg {version}; the encoder is shown when viewer starts)"
    )
}

/// [`viewer_picture`] on macOS, given ffmpeg's version if there is one. WDA's picture is H.264 without ffmpeg; the
/// phone's own HEVC (iOS 27 and later) is shown as it is where the browser decodes HEVC, and transcoded by ffmpeg
/// where it doesn't: without ffmpeg such a page gets no picture (the control page's `/video` refuses, 404)
fn mac_picture(ffmpeg: Option<&str>) -> String {
    match ffmpeg {
        Some(version) => phone_use_l10n::trf!(
            "✅ 控制台画面用 H.264(VideoToolbox,本程序直接调用);浏览器解不了手机的 HEVC 视频(iOS 27 起)时由 ffmpeg {version} 转成 H.264",
            "✅ The viewer's picture uses H.264 (VideoToolbox, called directly); ffmpeg {version} turns the phone's HEVC video (iOS 27 and later) into H.264 for a browser that can't decode HEVC"
        ),
        None => phone_use_l10n::tr!(
            "✅ 控制台画面用 H.264(VideoToolbox,本程序直接调用,WDA 的画面不需要 ffmpeg)
   iOS 27 起画面是手机自己的 HEVC 视频:浏览器解不了 HEVC 时要 ffmpeg 转成 H.264,没找到 ffmpeg 就没有画面(可选:brew install ffmpeg)",
            "✅ The viewer's picture uses H.264 (VideoToolbox, called directly, no ffmpeg needed for WDA's picture)
   From iOS 27 the picture is the phone's own HEVC video: a browser that can't decode HEVC needs ffmpeg to turn it into H.264, and without ffmpeg it gets no picture (optional: brew install ffmpeg)"
        )
        .into(),
    }
}

/// 多久以前，粗到分钟、小时
#[cfg(any(feature = "ios-signing", test))]
fn ago(d: Duration) -> String {
    let m = d.as_secs() / 60;
    if m < 60 {
        phone_use_l10n::trf!("{} 分钟", "{} min", m.max(1))
    } else {
        phone_use_l10n::trf!("{} 小时", "{} h", m / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "ios-signing"))]
    #[tokio::test]
    async fn missing_signing_is_one_informational_line() {
        let (daemon, dir) = crate::core::tests::test_daemon("doctor-no-signing");
        let mut g = daemon.inner.lock().await;
        for lang in [phone_use_l10n::Lang::Zh, phone_use_l10n::Lang::En] {
            phone_use_l10n::scope(lang, async {
                let host = daemon.doctor_signing_host().await;
                let mut out = vec![];
                assert_eq!(daemon.doctor_signing(&mut g, host, &mut out, false).await, 0);
                assert_eq!(out, [phone_use_l10n::ios_signing_unavailable()]);
            })
            .await;
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn wifi_doctor_distinguishes_saved_platforms_mux_visibility_and_unavailable_services() {
        use phone_use_ios_device::{MuxTransport, UsbDevice};
        let (d, dir) = crate::core::tests::test_daemon("doctor-wifi");
        let mut g = d.inner.lock().await;
        let saved = || crate::platform::Wifi::saved_targets(&dir);
        let mut check = Wireless {
            discovery: Discovery { paired: Ok(vec![]), ios: Ok(vec![]), android: vec![] },
            mux: Some(Ok(vec![])),
            saved: saved(),
        };
        let (empty, issues) = check.report(&g);
        assert_eq!(issues, 0);
        assert!(empty.contains("wifi-devices.json") && empty.contains("usbmuxd Network"));
        let path = dir.join("wifi-devices.json");
        std::fs::write(&path, "broken").unwrap();
        check.saved = saved();
        check.mux = Some(Err("mux down".into()));
        let (broken, issues) = check.report(&g);
        assert_eq!(issues, 1);
        assert!(broken.contains("wifi-devices.json") && broken.contains("mux down"));
        std::fs::write(&path, r#"[{"platform":"android","addr":"phone:5555"},{"platform":"harmony","addr":"phone:5555"}]"#).unwrap();
        check.saved = saved();
        check.mux = Some(Ok(vec![UsbDevice::usb("A", 1), UsbDevice {
            transport: MuxTransport::Network { addr: "fe80::1".parse().unwrap(), scope_id: Some(3) },
            ..UsbDevice::usb("A", 2)
        }]));
        let (down, issues) = check.report(&g);
        assert!(down.contains("server unavailable") && down.contains("HDC phone:5555 [offline]"));
        assert_eq!(issues, 2);
        g.adb_available = true;
        for (state, expected) in [("unauthorized", 2), ("offline", 2), ("device", 1)] {
            g.adb_wifi.insert("phone:5555".into(), state.into());
            let (report, issues) = check.report(&g);
            assert_eq!(issues, expected);
            assert!(report.contains(&format!("ADB phone:5555 [{state}]")));
            assert!(report.contains("usbmuxd Network: A fe80::1%3"));
            assert!(report.contains("phone-use wifi pair") && report.contains("AP"));
        }
        drop(g);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn wifi_doctor_pairs_only_authenticated_services_and_distinguishes_live_serials_from_cache() {
        use phone_use_android::server::WirelessDevice;
        use phone_use_ios_device::remote_pairing::{PairedDevice, RemoteEndpoint, ServiceKind};
        use phone_use_l10n::{Lang, with_lang};
        let (daemon, dir) = crate::core::tests::test_daemon("doctor-mdns");
        let g = daemon.inner.lock().await;
        let phone = PairedDevice { udid: "AB-CD".into(), name: "Tablet".into(), model: "iPad".into() };
        let other = PairedDevice { udid: "EF".into(), name: "Phone".into(), model: "iPhone".into() };
        let service = |kind, port, paired| RemoteEndpoint {
            kind, instance: "same".into(), identifier: Some("rotating-id".into()),
            addr: ([10, 0, 0, 1], port).into(), paired,
        };
        let android = |port, serial: Option<&str>, live: bool| WirelessDevice {
            addr: ([10, 0, 0, 2], port).into(), serial: serial.map(str::to_owned),
            live_instance: live.then(|| "instance".into()),
        };
        let mut wireless = Wireless {
            mux: None,
            saved: Ok(vec![phone_use_protocol::WifiTarget {
                platform: "android".into(), addr: "10.0.0.2:4100".into(), serial: Some("A".into()),
            }]),
            discovery: Discovery {
                paired: Ok(vec![phone.clone(), other.clone()]),
                ios: Ok(vec![
                    service(ServiceKind::RemotePairing, 1234, Some(phone)),
                    service(ServiceKind::ManualPairing, 1235, Some(other)),
                    service(ServiceKind::RemotePairing, 1236, None),
                ]),
                android: vec![android(4200, Some("A"), true), android(4100, Some("B"), true),
                    android(4300, None, true), android(4400, Some("A"), false)],
            },
        };
        for lang in [Lang::En, Lang::Zh] {
            with_lang(lang, || {
                let (report, _) = wireless.report(&g);
                assert!(report.contains("_remotepairing._tcp 10.0.0.1:1234 [AB-CD]"));
                assert!(report.contains(phone_use_l10n::tr!("EF Phone [未发现]", "EF Phone [not visible]")));
                assert!(!report.contains("1235") && !report.contains("rotating-id"));
                assert!(report.contains("_adb-tls-connect._tcp 10.0.0.2:4200 serial=A"));
                assert!(report.contains(phone_use_l10n::tr!("序列号匹配，已保存 10.0.0.2:4100", "serial match, saved 10.0.0.2:4100")));
                assert!(report.contains(phone_use_l10n::tr!("序列号不匹配", "serial mismatch")));
                assert!(report.contains("4300 serial=?") && !report.contains("_adb-tls-connect._tcp 10.0.0.2:4400"));
                for tip in ["AP", "WLAN", "UDP 5353", "--qr", "--platform ios"] {
                    assert!(report.contains(tip));
                }
            });
        }
        wireless.discovery.ios = Err(phone_use_ios_device::DeviceError::NotConnected);
        wireless.discovery.paired = Err(phone_use_ios_device::DeviceError::NotPaired);
        wireless.discovery.android.clear();
        wireless.saved = Ok(vec![]);
        let (report, issues) = with_lang(Lang::En, || wireless.report(&g));
        assert_eq!(issues, 2);
        assert!(report.contains("Cannot read RemotePairing") && report.contains("browse failed"));
        assert!(report.contains("_adb-tls-connect._tcp: no services"));
        drop(g);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wifi_discovery_skips_physical_usb_check_only_when_present() {
        use phone_use_ios_device::{MuxTransport, UsbDevice};
        let mut devices = vec![UsbDevice::usb("A", 1)];
        assert!(!has_wireless_ios(&[]));
        assert!(!has_wireless_ios(&devices));
        devices[0].transport = MuxTransport::Network { addr: std::net::Ipv4Addr::LOCALHOST.into(), scope_id: None };
        assert!(has_wireless_ios(&devices));
        devices.push(UsbDevice::usb("B", 2));
        assert!(has_wireless_ios(&devices));
    }

    #[test]
    fn ago_rounds_to_minutes_and_hours() {
        phone_use_l10n::with_lang(phone_use_l10n::Lang::Zh, || {
            assert_eq!(ago(Duration::from_secs(5)), "1 分钟");
            assert_eq!(ago(Duration::from_secs(59 * 60)), "59 分钟");
            assert_eq!(ago(Duration::from_secs(25 * 3600)), "25 小时");
        });
    }

    /// On a Mac without ffmpeg, doctor no longer says H.264 needs none: the phone's HEVC (iOS 27) does, for a browser
    /// that can't decode HEVC
    #[test]
    fn a_mac_without_ffmpeg_is_told_hevc_needs_it() {
        for lang in [phone_use_l10n::Lang::Zh, phone_use_l10n::Lang::En] {
            phone_use_l10n::with_lang(lang, || {
                let without = mac_picture(None);
                assert!(without.contains("HEVC") && without.contains("brew install ffmpeg"), "{without}");
                let with = mac_picture(Some("8.0"));
                assert!(with.contains("ffmpeg 8.0") && with.contains("HEVC"), "{with}");
                assert!(!with.contains("brew install"), "{with}");
            });
        }
    }

    #[test]
    fn doctor_warns_about_removed_env_vars_in_both_languages() {
        assert!(format_removed_env_notices(&[]).is_empty());
        let first = &crate::protocol::env::REMOVED[0];
        phone_use_l10n::with_lang(phone_use_l10n::Lang::Zh, || {
            let lines = format_removed_env_notices(&[first]);
            assert_eq!(lines.len(), 1);
            assert!(lines[0].starts_with("⚠️") && lines[0].contains(first.name) && lines[0].contains(first.reason_zh));
        });
        phone_use_l10n::with_lang(phone_use_l10n::Lang::En, || {
            let lines = format_removed_env_notices(&[first]);
            assert_eq!(lines.len(), 1);
            assert!(lines[0].starts_with("⚠️") && lines[0].contains(first.name) && lines[0].contains(first.reason_en));
        });
    }
}
