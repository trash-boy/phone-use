//! Android 11 wireless debugging service discovery. Prefer fresh LAN answers over the ADB cache.
use super::{AdbServer, read_hex_string};
use phone_use_runtime::mdns;
use std::net::SocketAddr;
use std::time::Duration;

const CONNECT: &str = "_adb-tls-connect._tcp";
const PAIR: &str = "_adb-tls-pairing._tcp";
const WINDOW: Duration = Duration::from_millis(600);

#[derive(Debug, PartialEq, Eq)]
pub struct WirelessDevice {
    /// An unknown or disputed identity still blocks a blind retry at this address.
    pub serial: Option<String>,
    pub addr: SocketAddr,
    /// Only a current LAN answer can tie a named ADB transport to this socket.
    pub live_instance: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct Claim {
    addr: SocketAddr,
    id: Option<String>,
    live_instance: Option<String>,
}

pub(super) fn serial(instance: &str) -> Option<&str> {
    let (id, suffix) = instance.strip_prefix("adb-")?.rsplit_once('-')?;
    (!id.is_empty() && !suffix.is_empty() && id.len() <= 128
        && !id.eq_ignore_ascii_case("unknown") && !id.bytes().all(|b| b == b'0')
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && suffix.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')).then_some(id)
}

fn cached<'a>(text: &'a str, service: &str) -> Vec<(&'a str, SocketAddr)> {
    text.lines().filter_map(|line| {
        let mut fields = line.split_whitespace();
        let instance = fields.next()?;
        let kind = fields.next()?.trim_end_matches('.');
        let kind = kind.strip_suffix(".local").unwrap_or(kind);
        if !kind.eq_ignore_ascii_case(service) { return None; }
        let addr: SocketAddr = fields.next()?.parse().ok()?;
        (addr.port() != 0).then_some((instance, addr))
    }).collect()
}

// Live answers supersede cached data for both the instance and the socket. Keep
// all claims from the same source until conflicts have been resolved, regardless
// of response order. Multiple addresses for one identity remain candidates.
fn merge_services(
    service: &str,
    live: Vec<(String, SocketAddr)>,
    cache: &str,
) -> Vec<Claim> {
    let extra = cached(cache, service).into_iter().filter(|(name, addr)| {
        !live.iter().any(|(n, a)| n == *name || a == addr)
    });
    let mut endpoints = Vec::new();
    let mut owners = std::collections::HashMap::new();
    for (name, addr) in live.iter().map(|(n, a)| (n.as_str(), *a)).chain(extra) {
        if addr.ip().is_unspecified() || addr.ip().is_multicast() { continue; }
        let id = if service == CONNECT { serial(name) } else { Some(name) };
        let owner = owners.entry(addr).or_insert_with(|| {
            endpoints.push(addr);
            id
        });
        if *owner != id { *owner = None; }
    }
    endpoints.into_iter().map(|addr| Claim {
        addr,
        id: owners[&addr].map(str::to_owned),
        live_instance: live.iter().find(|(_, a)| *a == addr).map(|(name, _)| name.clone()),
    }).collect()
}

impl AdbServer {
    /// Use a specific DNS-SD responder (also useful for isolated loopback tests).
    pub fn with_mdns(mut self, destination: SocketAddr) -> Self {
        self.mdns = destination;
        self
    }

    async fn wireless_services(&self, service: &str) -> Vec<Claim> {
        let name = format!("{service}.local.");
        let cache = tokio::time::timeout(WINDOW, async {
            let mut stream = self.open("host:mdns:services").await?;
            read_hex_string(&mut stream).await
        });
        let (lan, cache) = tokio::join!(mdns::browse(&name, self.mdns, WINDOW), cache);
        let live = lan.unwrap_or_default().into_iter().map(|s| (s.instance, s.addr)).collect();
        let list = cache.ok().and_then(Result::ok).unwrap_or_default();
        merge_services(service, live, &list)
    }

    pub async fn pairing_endpoint(&self, name: &str) -> Option<SocketAddr> {
        self.wireless_services(PAIR).await.into_iter()
            .find_map(|claim| (claim.id.as_deref() == Some(name)).then_some(claim.addr))
    }

    pub async fn wireless_devices(&self) -> Vec<WirelessDevice> {
        self.wireless_services(CONNECT).await.into_iter()
            .map(|claim| WirelessDevice { serial: claim.id, addr: claim.addr, live_instance: claim.live_instance })
            .collect()
    }

    /// A connect acknowledgement can precede authorization or refer to an offline transport.
    /// Callers budget the entire attempt, including this wait, across the remaining candidates.
    pub async fn connect_ready(&self, addr: &str, expected: Option<&str>, live_instance: Option<&str>) -> anyhow::Result<()> {
        self.connect(addr).await?;
        let alias = live_instance.map(|name| format!("{name}.{CONNECT}"));
        let wait = async {
            loop {
                let entries = self.devices().await?;
                // Never substitute a different transport for an explicitly offline socket.
                let entry = entries.iter().find(|e| e.serial == addr).or_else(|| {
                    let alias = alias.as_deref()?;
                    entries.iter().find(|e| {
                        let name = e.serial.trim_end_matches('.');
                        name.strip_suffix(".local").unwrap_or(name) == alias
                    })
                });
                if let Some(entry) = entry.filter(|e| e.ready()) {
                    return Ok::<_, anyhow::Error>(entry.serial.clone());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        let transport = tokio::time::timeout(Duration::from_secs(1), wait).await??;
        if let Some(id) = expected {
            anyhow::ensure!(self.hardware_serial(&transport).await.as_deref() == Some(id),
                "Cannot confirm wireless identity at {addr}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wifi_mdns_live_claims_win_and_conflicts_stay_blocked() {
        let x = "10.0.0.1:31001".parse().unwrap();
        let y = "10.0.0.1:31002".parse().unwrap();
        let live = vec![("adb-B-fresh".into(), x), ("adb-B-other".into(), x)];
        let cache = "adb-A-old _adb-tls-connect._tcp. 10.0.0.1:31001\n\
            adb-B-fresh _adb-tls-connect._tcp. 10.0.0.1:31002";
        let claim = |addr, id: Option<&str>, instance: Option<&str>| Claim {
            addr, id: id.map(str::to_owned), live_instance: instance.map(str::to_owned),
        };
        assert_eq!(merge_services(CONNECT, live, cache), [claim(x, Some("B"), Some("adb-B-fresh"))]);
        assert_eq!(merge_services(CONNECT, vec![], cache), [claim(x, Some("A"), None), claim(y, Some("B"), None)]);
        let live = vec![("adb-A-one".into(), x), ("adb-B-two".into(), x),
            ("adb-A-three".into(), x), ("adb-A-four".into(), y)];
        assert_eq!(merge_services(CONNECT, live, ""), [claim(x, None, Some("adb-A-one")), claim(y, Some("A"), Some("adb-A-four"))]);
        let pair = "studio-a _adb-tls-pairing._tcp. 10.0.0.1:31001";
        assert_eq!(merge_services(PAIR, vec![("studio-b".into(), x)], pair), [claim(x, Some("studio-b"), Some("studio-b"))]);
        assert_eq!(merge_services(PAIR, vec![("studio-a".into(), x), ("studio-b".into(), x)], pair), [claim(x, None, Some("studio-a"))]);
    }

    #[test]
    fn wifi_mdns_serial_and_adb_listing_are_strict() {
        assert_eq!(serial("adb-HW-123-abc"), Some("HW-123"));
        for bad in ["adb-noSuffix", "adb--abc", "adb-X-", "adb-unknown-abc", "studio-123", "adb-X:2-Y"] {
            assert_eq!(serial(bad), None);
        }
        let list = "List of discovered mdns services\nadb-HW-x\t_adb-tls-connect._tcp.\t10.0.0.2:33333\n\
            studio-a _adb-tls-pairing._tcp.local. [::1]:2222\nadb-Y-y _adb-tls-connect._tcp bad\n\
            adb-X-x _adb-tls-connect._tcp 10.0.0.2:0";
        assert_eq!(cached(list, CONNECT), [("adb-HW-x", "10.0.0.2:33333".parse().unwrap())]);
        assert_eq!(cached(list, PAIR), [("studio-a", "[::1]:2222".parse().unwrap())]);
    }
}
