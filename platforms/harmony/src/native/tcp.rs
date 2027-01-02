use super::{ConnectPolicy, Session};
use crate::{Abort, HdcDevice, HdcKeypair, Host, Transport};
use anyhow::{Context, Result, bail, ensure};
use std::{net::Ipv4Addr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, tcp::OwnedWriteHalf},
    sync::{Mutex, oneshot},
};

struct Writer {
    socket: OwnedWriteHalf,
    // Dropping the writer also wakes the read pump, even if the peer ignores FIN.
    _alive: oneshot::Sender<()>,
}

pub struct TcpTransport(Mutex<Option<Writer>>);

impl Transport for TcpTransport {
    const TCP: bool = true;

    async fn write(&self, frame: Vec<u8>) -> Result<()> {
        // A cancelled partial frame must close the stream, never splice into the next command.
        let mut slot = self.0.lock().await;
        let mut writer = slot.take().context("HDC TCP writer closed")?;
        tokio::time::timeout(Duration::from_secs(10), writer.socket.write_all(&frame)).await??;
        *slot = Some(writer);
        Ok(())
    }
}

#[derive(Debug)]
pub struct Refused;
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HDC authorization refused")
    }
}

/// One TCP attempt. The daemon owns retries, including after a previously healthy session dies.
pub async fn connect_tcp<H: Host + Clone + 'static>(
    addr: &str,
    key: HdcKeypair,
    host: H,
    abort: &Abort,
    policy: ConnectPolicy,
) -> Result<Session<TcpTransport, H>> {
    let connect = async {
        let socket = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addr))
            .await.context("HDC TCP connect timed out")??;
        socket.set_nodelay(true)?;
        let (mut reader, socket) = socket.into_split();
        let (alive, writer_closed) = oneshot::channel();
        let writer = Writer { socket, _alive: alive };
        let device = HdcDevice::new(format!("harmony:{addr}"), 0, key, TcpTransport(Mutex::new(Some(writer))), host.clone());
        let dev = device.clone();
        let reader = tokio::task::spawn_local(async move {
            let read = async {
                let mut buf = vec![0; 32 * 1024];
                loop {
                    let n = reader.read(&mut buf).await?;
                    ensure!(n != 0, "HDC TCP EOF");
                    dev.feed(&buf[..n]).await?;
                }
            };
            let result: Result<()> = tokio::select! {
                biased;
                _ = writer_closed => Err(anyhow::anyhow!("HDC TCP write failed or cancelled")),
                result = read => result,
            };
            if let Err(e) = result {
                dev.fail(&format!("HDC TCP disconnected: {e:#}"));
            }
        });
        let session = Session { device, reader };
        if let Err(e) = session.device.connect(policy.timeout_ms, abort).await {
            return Err(if session.device.was_refused() { e.context(Refused) } else { e });
        }
        // Some daemons echo host:port instead of supplying a hardware key.
        if session.device.device_id() == format!("harmony:{addr}")
            && let Ok(sn) = session.device.exec_shell_text("param get ohos.boot.sn", 3000, abort).await
        {
            session.device.note_serial(&sn);
        }
        session.device.load_product_name(abort).await;
        abort.check()?;
        ensure!(session.device.is_ready(), "{}", session.device.status_message());
        Ok(session)
    };
    tokio::select! {
        biased;
        () = abort.wait() => bail!("HDC TCP connection cancelled"),
        () = host.sleep(policy.timeout_ms) => bail!("HDC TCP connection or authorization timed out"),
        result = connect => result,
    }
}

fn wlan_ipv4(text: &str) -> Result<Ipv4Addr> {
    text.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let addr = fields.find(|s| *s == "inet").and_then(|_| fields.next())?;
        let ip = addr.split('/').next()?.parse::<Ipv4Addr>().ok()?;
        (!ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast()).then_some(ip)
    }).context("No IPv4 address on wlan0")
}

/// Read the address before tmode can restart hdcd and disconnect USB.
pub async fn enable_tcp<T: Transport, H: Host>(device: &HdcDevice<T, H>, port: u16, abort: &Abort) -> Result<String> {
    ensure!(!T::TCP && device.is_ready(), "Select an authorized USB HarmonyOS device first");
    ensure!(port != 0, "Invalid TCP port");
    let ip = wlan_ipv4(&device.exec_shell_text("ip -4 addr show wlan0", 5000, abort).await?)?;
    tokio::select! {
        biased;
        () = abort.wait() => bail!("HDC tmode cancelled"),
        result = tokio::time::timeout(Duration::from_secs(5), device.switch_port(port)) => result.context("HDC tmode timed out")??,
    }
    Ok(format!("{ip}:{port}"))
}

#[cfg(test)]
mod tests;
