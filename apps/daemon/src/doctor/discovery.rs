//! A bounded, read-only browse. Never start pairing or connect to an advertised port.
use phone_use_android::server::WirelessDevice;
use phone_use_ios_device::remote_pairing::{PairedDevice, RemoteEndpoint, ServiceKind};
use phone_use_protocol::WifiTarget;

pub(super) struct Discovery {
    pub paired: phone_use_ios_device::Result<Vec<PairedDevice>>,
    pub ios: phone_use_ios_device::Result<Vec<RemoteEndpoint>>,
    pub android: Vec<WirelessDevice>,
}

impl Discovery {
    pub(super) fn report(&self, lines: &mut Vec<String>, saved: &[WifiTarget]) -> u32 {
        let mut issues = 0;
        let regular = self.ios.as_deref().unwrap_or_default().iter().filter(|e| e.kind == ServiceKind::RemotePairing);
        match &self.paired {
            Err(e) => {
                lines.push(phone_use_l10n::trf!("❌ 无法读取 RemotePairing 配对记录：{e}", "❌ Cannot read RemotePairing records: {e}"));
                issues += 1;
            }
            Ok(peers) if peers.is_empty() => lines.push(phone_use_l10n::tr!(
                "RemotePairing：没有已保存的配对记录", "RemotePairing: no saved pairings"
            ).into()),
            Ok(peers) => {
                for peer in peers {
                    let state = if self.ios.is_err() {
                        phone_use_l10n::tr!("未知", "unknown")
                    } else if regular.clone().any(|e| e.paired.as_ref().is_some_and(|p| p.udid == peer.udid)) {
                        phone_use_l10n::tr!("可见", "visible")
                    } else {
                        phone_use_l10n::tr!("未发现", "not visible")
                    };
                    let name: String = peer.name.chars().filter(|c| !c.is_control()).collect();
                    lines.push(phone_use_l10n::trf!(
                        "RemotePairing 已配对 {} {name} [{state}]", "RemotePairing saved {} {name} [{state}]", peer.udid
                    ));
                }
            }
        }
        match &self.ios {
            Err(e) => {
                lines.push(phone_use_l10n::trf!("_remotepairing._tcp 查询失败：{e}", "_remotepairing._tcp browse failed: {e}"));
                issues += 1;
            }
            Ok(_) if regular.clone().next().is_none() => lines.push(phone_use_l10n::tr!(
                "_remotepairing._tcp：本次未发现服务", "_remotepairing._tcp: no services seen on this scan"
            ).into()),
            Ok(_) => {
                for e in regular {
                    // Never identify a phone by its instance name or rotating TXT identifier.
                    let id = e.paired.as_ref().map_or(phone_use_l10n::tr!("未匹配", "unmatched"), |p| &p.udid);
                    lines.push(format!("_remotepairing._tcp {} [{id}]", e.addr));
                }
            }
        }
        let mut live = false;
        for e in &self.android {
            if e.live_instance.is_none() {
                lines.push(phone_use_l10n::trf!("ADB 缓存 {}（本次未发现）", "ADB cache {} (not seen on this scan)", e.addr));
                continue;
            }
            live = true;
            let addr = e.addr.to_string();
            let targets = saved.iter().filter(|t| t.platform == "android");
            let status = match e.serial.as_deref() {
                None => phone_use_l10n::tr!("序列号未知或冲突", "unknown or conflicting serial").to_owned(),
                Some(id) => {
                    let same_addr = targets.clone().find(|t| t.addr == addr);
                    if let Some(other) = same_addr.and_then(|t| t.serial.as_deref()).filter(|other| *other != id) {
                        phone_use_l10n::trf!("序列号不匹配，已保存 {other}", "serial mismatch, saved {other}")
                    } else if let Some(t) = targets.clone().find(|t| t.serial.as_deref() == Some(id)) {
                        phone_use_l10n::trf!("序列号匹配，已保存 {}", "serial match, saved {}", t.addr)
                    } else {
                        phone_use_l10n::tr!("无匹配的已保存序列号", "no matching saved serial").to_owned()
                    }
                }
            };
            let id = e.serial.as_deref().unwrap_or("?");
            lines.push(format!("_adb-tls-connect._tcp {addr} serial={id} [{status}]"));
        }
        if !live {
            lines.push(phone_use_l10n::tr!(
                "_adb-tls-connect._tcp：本次未发现服务", "_adb-tls-connect._tcp: no services seen on this scan"
            ).into());
        }
        issues
    }
}
