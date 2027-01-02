//! A client of the local adb server (the `adb` that Android Studio and platform-tools run, TCP 5037): it lists the
//! devices and runs shell commands on one of them. Going through the server rather than claiming the USB interface
//! leaves the phone usable by `adb`, Android Studio and scrcpy at the same time.
//!
//! Protocol (`SERVICES.TXT` in AOSP `packages/modules/adb`): every request is its length as four hex digits and the
//! request; the server answers `OKAY`, or `FAIL` with a hex-length message. `host:transport:<serial>` turns the
//! connection into one to that device, after which `exec:<command>` streams the command's raw standard output until
//! the connection closes.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use crate::Shell;
use phone_use_protocol::TransportKind;

use anyhow::{Context, Result, anyhow, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[path = "window_reader.rs"]
mod window_reader;
use window_reader::WindowReader;

#[cfg(target_os = "macos")]
pub mod pattern;

mod wireless;
pub use wireless::WirelessDevice;

/// The adb server's port unless `ANDROID_ADB_SERVER_PORT` says otherwise
pub const DEFAULT_PORT: u16 = 5037;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Standard output larger than this is refused (a full-resolution PNG screenshot is a few MB)
const MAX_OUTPUT: usize = 64 * 1024 * 1024;

/// One device the server lists (`host:devices-l`)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceEntry {
    pub serial: String,
    /// `device` when usable; `unauthorized` (the phone hasn't allowed this computer yet), `offline`, …
    pub state: String,
    pub model: String,
    pub product: String,
    /// Changes when ADB reuses an endpoint for a new connection.
    pub transport_id: Option<u64>,
}

impl DeviceEntry {
    pub fn ready(&self) -> bool {
        self.state == "device"
    }

    pub fn transport(&self) -> TransportKind {
        if valid_endpoint(&self.serial) || self.serial.contains("._adb-tls-connect._tcp") {
            TransportKind::Wifi
        } else {
            TransportKind::Usb
        }
    }
}

/// Require an explicit port. In particular, an empty host:disconnect would drop *all* TCP devices.
pub fn valid_endpoint(addr: &str) -> bool {
    if let Ok(socket) = addr.parse::<SocketAddr>() {
        return socket.port() != 0;
    }
    let Some((host, port)) = addr.split_once(':') else { return false };
    host.len() <= 253
        && host.split('.').all(|part| {
            (1..=63).contains(&part.len())
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p > 0)
}

const WIFI_TIMEOUT: Duration = Duration::from_secs(10);

/// The local adb server
#[derive(Debug, Clone)]
pub struct AdbServer {
    host: String,
    port: u16,
    mdns: SocketAddr,
}

impl Default for AdbServer {
    fn default() -> Self {
        let port = std::env::var("ANDROID_ADB_SERVER_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(DEFAULT_PORT);
        Self::at("127.0.0.1", port)
    }
}

impl AdbServer {
    pub fn at(host: impl Into<String>, port: u16) -> Self {
        Self { host: host.into(), port, mdns: phone_use_runtime::mdns::MULTICAST }
    }

    /// A connection that has sent `service` and got `OKAY`
    async fn open(&self, service: &str) -> Result<TcpStream> {
        let mut stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((self.host.as_str(), self.port)))
            .await
            .map_err(|_| anyhow!("adb server at {}:{} did not answer", self.host, self.port))?
            .with_context(|| {
                format!("No adb server at {}:{} (start one with `adb start-server`)", self.host, self.port)
            })?;
        request(&mut stream, service).await?;
        Ok(stream)
    }

    /// The devices the server sees, ready or not
    pub async fn devices(&self) -> Result<Vec<DeviceEntry>> {
        let mut stream = self.open("host:devices-l").await?;
        let list = read_hex_string(&mut stream).await?;
        Ok(parse_devices(&list))
    }

    // Host services can report a failed operation in the length-prefixed payload *after* OKAY.
    async fn wifi_service(&self, addr: &str, service: String, success: &[&str]) -> Result<String> {
        anyhow::ensure!(valid_endpoint(addr), "Expected host:port");
        let message = tokio::time::timeout(WIFI_TIMEOUT, async {
            let mut stream = self.open(&service).await?;
            read_hex_string(&mut stream).await
        })
        .await
        .context("ADB wireless request timed out")??;
        let message = message.trim();
        anyhow::ensure!(success.iter().any(|p| message.starts_with(p)), "adb: {message}");
        Ok(message.to_owned())
    }

    /// Recent servers return the paired device's mDNS instance as `[guid=...]`.
    pub async fn pair(&self, addr: &str, code: &str) -> Result<Option<String>> {
        anyhow::ensure!(
            (code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()))
                || (code.len() == 32 && code.bytes().all(|b| b.is_ascii_hexdigit())),
            "Expected six pairing digits or a QR password"
        );
        let message = self.wifi_service(addr, format!("host:pair:{code}:{addr}"), &["Successfully paired"])
            .await
            .map_err(|e| anyhow!("{}", e.to_string().replace(code, "******")))?;
        Ok(message.split_once("[guid=").and_then(|(_, rest)| rest.split_once(']'))
            .and_then(|(guid, _)| wireless::serial(guid)).map(str::to_owned))
    }

    pub async fn connect(&self, addr: &str) -> Result<()> {
        self.wifi_service(addr, format!("host:connect:{addr}"), &["connected to ", "already connected to "]).await.map(drop)
    }

    pub async fn disconnect(&self, addr: &str) -> Result<()> {
        self.wifi_service(addr, format!("host:disconnect:{addr}"), &["disconnected"]).await.map(drop)
    }

    pub async fn enable_tcpip(&self, serial: &str, port: u16) -> Result<()> {
        anyhow::ensure!(port != 0, "Invalid TCP port");
        tokio::time::timeout(WIFI_TIMEOUT, async {
            let mut stream = self.open(&format!("host:transport:{serial}")).await?;
            request(&mut stream, &format!("tcpip:{port}")).await?;
            // Unlike host services, adbd sends a plain-text stream before restarting.
            let mut reply = String::new();
            stream.take(4096).read_to_string(&mut reply).await?;
            anyhow::ensure!(reply.starts_with("restarting in TCP mode"), "adb tcpip: {}", reply.trim());
            Ok(())
        })
        .await
        .context("ADB tcpip timed out")?
    }

    pub async fn wlan_ipv4(&self, serial: &str) -> Result<Ipv4Addr> {
        let output = self.shell(serial).exec("ip -4 addr show wlan0", CONNECT_TIMEOUT).await?;
        String::from_utf8_lossy(&output)
            .split_whitespace()
            .skip_while(|s| *s != "inet")
            .nth(1)
            .and_then(|cidr| cidr.split('/').next()?.parse::<Ipv4Addr>().ok())
            .filter(|ip| !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast())
            .context("No IPv4 address on wlan0")
    }

    pub async fn hardware_serial(&self, serial: &str) -> Option<String> {
        let output = self.shell(serial).exec("getprop ro.serialno", Duration::from_secs(1)).await.ok()?;
        let id = std::str::from_utf8(&output).ok()?.trim();
        (!id.is_empty()
            && id.len() <= 128
            && !id.eq_ignore_ascii_case("unknown")
            && !id.bytes().all(|b| b == b'0')
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)))
        .then(|| id.to_owned())
    }

    /// The shell of the device `serial`
    pub fn shell(&self, serial: impl Into<String>) -> AdbShell {
        AdbShell { server: self.clone(), serial: serial.into(), reader: WindowReader::configured() }
    }
}

/// Sends one request and reads the server's `OKAY` or `FAIL`
async fn request(stream: &mut TcpStream, service: &str) -> Result<()> {
    if service.len() > 0xffff {
        bail!("adb request too long");
    }
    stream.write_all(format!("{:04x}{service}", service.len()).as_bytes()).await?;
    let mut status = [0u8; 4];
    stream.read_exact(&mut status).await.context("adb server closed the connection")?;
    match &status {
        b"OKAY" => Ok(()),
        b"FAIL" => {
            let message = read_hex_string(stream).await.unwrap_or_default();
            Err(anyhow!("adb: {}", if message.is_empty() { "request failed" } else { message.trim() }))
        }
        other => Err(anyhow!("adb server answered {:?}", String::from_utf8_lossy(other))),
    }
}

async fn read_hex_string(stream: &mut TcpStream) -> Result<String> {
    let mut len = [0u8; 4];
    stream.read_exact(&mut len).await?;
    let len = usize::from_str_radix(std::str::from_utf8(&len)?, 16)?;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// `serial state key:value …` lines
fn parse_devices(list: &str) -> Vec<DeviceEntry> {
    list.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let serial = parts.next()?.to_owned();
            let state = parts.next()?.to_owned();
            let mut entry =
                DeviceEntry { serial, state, model: String::new(), product: String::new(), transport_id: None };
            for part in parts {
                if let Some(v) = part.strip_prefix("transport_id:") {
                    entry.transport_id = v.parse().ok();
                } else if let Some(v) = part.strip_prefix("model:") {
                    entry.model = v.replace('_', " ");
                } else if let Some(v) = part.strip_prefix("product:") {
                    entry.product = v.to_owned();
                }
            }
            Some(entry)
        })
        .collect()
}

/// One device's shell through the adb server: a connection per command
#[derive(Debug, Clone)]
pub struct AdbShell {
    server: AdbServer,
    serial: String,
    reader: Option<std::sync::Arc<WindowReader>>,
}

impl AdbShell {
    pub fn serial(&self) -> &str {
        &self.serial
    }
}

impl crate::Shell for AdbShell {
    #[cfg(target_os = "macos")]
    fn pattern_host(&self) -> Option<&AdbShell> {
        Some(self)
    }
    async fn read_windows(&self, timeout: Duration) -> Option<String> {
        self.reader.as_ref()?.read(self, timeout).await
    }

    fn text_paste_available(&self) -> Option<bool> {
        Some(false)
    }
    async fn exec(&self, command: &str, timeout: Duration) -> Result<Vec<u8>> {
        let mut writing = false;
        let run = async {
            let mut stream = self.server.open(&format!("host:transport:{}", self.serial)).await.map_err(|e| {
                phone_use_execution::context::ExecutionError::BeforeSend(Box::new(
                    phone_use_execution::context::ExecutionError::Backend(e.to_string()),
                ))
            })?;
            if phone_use_execution::control::shell_changes_device(command) {
                phone_use_execution::control::shell_input_boundary(command).map_err(|_| {
                    phone_use_execution::context::ExecutionError::BeforeSend(Box::new(
                        phone_use_execution::context::ExecutionError::ContextChanged,
                    ))
                })?;
            }
            writing = true;
            request(&mut stream, &format!("exec:{command}")).await?;
            let mut out = Vec::new();
            (&mut stream).take(MAX_OUTPUT as u64 + 1).read_to_end(&mut out).await?;
            if out.len() > MAX_OUTPUT {
                bail!("adb shell output over {MAX_OUTPUT} bytes");
            }
            Ok(out)
        };
        tokio::time::timeout(timeout, run).await.map_err(|_| {
            if writing {
                anyhow!("adb shell command took longer than {:.0} s", timeout.as_secs_f64())
            } else {
                phone_use_execution::context::ExecutionError::BeforeSend(Box::new(
                    phone_use_execution::context::ExecutionError::Backend("ADB connection timed out".into()),
                ))
                .into()
            }
        })?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Shell;
    use phone_use_execution::context::ExecutionError;
    use tokio::net::TcpListener;

    /// A server that answers each connection from `script`: (expected requests, reply bytes after the last OKAY)
    async fn fake(script: Vec<(Vec<&'static str>, Vec<u8>)>) -> AdbServer {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            for (requests, reply) in script {
                'connection: loop {
                    let (mut s, _) = listener.accept().await.unwrap();
                    for want in &requests {
                        let frame = tokio::time::timeout(Duration::from_millis(500), async {
                            let mut len = [0u8; 4];
                            s.read_exact(&mut len).await.ok()?;
                            if !len.iter().all(u8::is_ascii_hexdigit) {
                                return None;
                            }
                            let len = usize::from_str_radix(std::str::from_utf8(&len).ok()?, 16).ok()?;
                            let mut body = vec![0u8; len];
                            s.read_exact(&mut body).await.ok()?;
                            String::from_utf8(body).ok()
                        })
                        .await
                        .ok()
                        .flatten();
                        let Some(frame) = frame else {
                            continue 'connection;
                        };
                        // Unrelated local probes must not consume the scripted connection.
                        if !frame.starts_with("host:") && !frame.starts_with("exec:") && !frame.starts_with("tcpip:") {
                            continue 'connection;
                        }
                        assert_eq!(frame, *want);
                        if want.contains("missing") {
                            let _ = s.write_all(b"FAIL0010device not found").await;
                            return;
                        }
                        if s.write_all(b"OKAY").await.is_err() {
                            continue 'connection;
                        }
                    }
                    let _ = s.write_all(&reply).await;
                    break;
                }
            }
        });
        AdbServer::at("127.0.0.1", port)
    }

    #[tokio::test]
    async fn scripted_fake_survives_non_adb_tcp_probes() {
        let server = fake(vec![(vec!["host:devices-l"], b"0000".to_vec())]).await;
        for bytes in [b"GET / HTTP/1.1\r\nUser-Agent: persona-ports\r\n\r\n".as_slice(), b"zzzz", b"0002\xff\xff"] {
            let mut stream = TcpStream::connect(("127.0.0.1", server.port)).await.unwrap();
            stream.write_all(bytes).await.unwrap();
            let mut byte = [0];
            let _ = tokio::time::timeout(Duration::from_secs(1), stream.read(&mut byte)).await.unwrap();
        }
        assert!(server.devices().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn lists_devices_and_runs_commands() {
        let list = "R5CT1 device usb:1-1 product:a52q model:SM_A525F device:a52q transport_id:3\nemu unauthorized\n";
        let server = fake(vec![
            (vec!["host:devices-l"], format!("{:04x}{list}", list.len()).into_bytes()),
            (vec!["host:transport:R5CT1", "exec:echo hi"], b"hi\n".to_vec()),
        ])
        .await;
        let devices = server.devices().await.unwrap();
        assert_eq!(devices.len(), 2);
        assert_eq!((devices[0].serial.as_str(), devices[0].model.as_str()), ("R5CT1", "SM A525F"));
        assert!(devices[0].ready() && !devices[1].ready());
        let out = server.shell("R5CT1").exec("echo hi", Duration::from_secs(2)).await.unwrap();
        assert_eq!(out, b"hi\n");
    }

    fn framed(text: &str) -> Vec<u8> {
        format!("{:04x}{text}", text.len()).into_bytes()
    }

    #[tokio::test]
    async fn wifi_host_frames_and_tcpip_device_service() {
        let addr = "10.0.0.5:5555";
        let server = fake(vec![
            (vec!["host:pair:001234:phone.local:34567"], framed("Successfully paired to phone.local:34567")),
            (vec!["host:transport:USB", "exec:ip -4 addr show wlan0"], b"inet 10.0.0.5/24 brd 10.0.0.255\n".to_vec()),
            (vec!["host:transport:USB", "tcpip:5555"], b"restarting in TCP mode port: 5555\n".to_vec()),
            (vec!["host:connect:10.0.0.5:5555"], framed("connected to 10.0.0.5:5555")),
            (vec!["host:connect:10.0.0.5:5555"], framed("already connected to 10.0.0.5:5555")),
            (vec!["host:disconnect:10.0.0.5:5555"], framed("disconnected 10.0.0.5:5555")),
        ]).await;
        server.pair("phone.local:34567", "001234").await.unwrap();
        assert_eq!(server.wlan_ipv4("USB").await.unwrap().to_string(), "10.0.0.5");
        server.enable_tcpip("USB", 5555).await.unwrap();
        server.connect(addr).await.unwrap();
        server.connect(addr).await.unwrap();
        server.disconnect(addr).await.unwrap();
    }

    #[tokio::test]
    async fn wifi_refuses_invalid_inputs_and_failures_after_okay() {
        let server = fake(vec![
            (vec!["host:pair:123456:phone:1"], framed("Failed: 123456")),
            (vec!["host:connect:phone:1"], framed("failed to connect to phone:1")),
            (vec!["host:disconnect:phone:1"], framed("no such device")),
            (vec!["host:transport:USB", "exec:ip -4 addr show wlan0"], b"no wlan0".to_vec()),
            (vec!["host:transport:USB", "tcpip:5555"], b"permission denied".to_vec()),
            (vec!["host:connect:missing:1"], Vec::new()),
        ]).await;
        for bad in ["", ":1", "phone", "phone:0", "phone:65536", "foo:1:2", "a b:1", "foo:5\n"] {
            assert!(!valid_endpoint(bad));
            assert!(server.disconnect(bad).await.is_err());
        }
        assert!(valid_endpoint("[::1]:5555"));
        assert!(server.pair("phone:1", "000:01").await.is_err());
        assert!(!server.pair("phone:1", "123456").await.unwrap_err().to_string().contains("123456"));
        assert!(server.connect("phone:1").await.is_err());
        assert!(server.disconnect("phone:1").await.is_err());
        assert!(server.wlan_ipv4("USB").await.is_err());
        assert!(server.enable_tcpip("USB", 0).await.is_err());
        assert!(server.enable_tcpip("USB", 5555).await.is_err());
        assert!(server.connect("missing:1").await.unwrap_err().to_string().contains("device not found"));
    }

    #[tokio::test]
    async fn a_failure_says_why() {
        let server = fake(vec![(vec!["host:transport:missing"], Vec::new())]).await;
        let e = server.shell("missing").exec("true", Duration::from_secs(2)).await.unwrap_err();
        assert!(matches!(e.downcast_ref::<ExecutionError>(), Some(ExecutionError::BeforeSend(_))), "{e:?}");
        assert!(e.to_string().contains("device not found"), "{e}");
    }

    #[tokio::test]
    async fn no_server_is_a_clear_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let e = AdbServer::at("127.0.0.1", port).devices().await.unwrap_err();
        assert!(format!("{e:#}").contains("adb start-server"), "{e:#}");
    }
}
