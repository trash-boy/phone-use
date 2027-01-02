//! Optional CoreDeviceService hint. A system pairing does not grant access to its private keys.
use std::net::Ipv6Addr;
use std::time::Duration;
use tokio::process::Command;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct SystemPairing {
    pub tunnel_ip: Option<Ipv6Addr>,
}

pub(super) fn parse(bytes: &[u8], udid: &str) -> Option<SystemPairing> {
    let json: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    json["result"]["devices"].as_array()?.iter().find_map(|device| {
        let connection = &device["connectionProperties"];
        if !device["hardwareProperties"]["udid"].as_str()?.eq_ignore_ascii_case(udid)
            || connection["transportType"] != "localNetwork" || connection["pairingState"] != "paired"
        {
            return None;
        }
        Some(SystemPairing { tunnel_ip: connection["tunnelIPAddress"].as_str().and_then(|s| s.parse().ok()) })
    })
}

#[cfg(target_os = "macos")]
pub(super) async fn probe(udid: &str) -> Option<SystemPairing> {
    let mut command = Command::new("/usr/bin/xcrun");
    command.args(["devicectl", "list", "devices", "--quiet", "--timeout", "2", "--json-output"]);
    run(command, udid, Duration::from_secs(3)).await
}

pub(super) async fn run(mut command: Command, udid: &str, budget: Duration) -> Option<SystemPairing> {
    use std::process::Stdio;
    tokio::time::timeout(budget, async {
        let dir = tempfile::tempdir().ok()?;
        let json = dir.path().join("devices.json");
        let status = command
            .arg(&json)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .ok()?;
        if !status.success() {
            return None;
        }
        parse(&tokio::fs::read(json).await.ok()?, udid)
    })
    .await
    .ok()
    .flatten()
}
