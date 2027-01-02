//! Native USB and TCP HDC connections. Run on a tokio LocalSet without an hdc executable or SDK.
mod host;
mod tcp;
pub use tcp::{TcpTransport, connect_tcp, enable_tcp, Refused};
mod usb;
pub use host::{NativeHost, load_or_create_key};
pub use usb::{DeviceInfo, NativeUsb, NativeUsbProvider, Usb, UsbProvider, discover};

use crate::{Abort, HdcDevice, HdcKeypair, Host, UNAUTHORIZED_STATUS};
use anyhow::{Result, bail};

/// Owns the read pump. Dropping the session cancels pending IN transfers and releases the interface.
pub struct Session<U: crate::Transport, H: Host + 'static> {
    pub device: HdcDevice<U, H>,
    reader: tokio::task::JoinHandle<()>,
}
impl<U: crate::Transport, H: Host + 'static> Drop for Session<U, H> {
    fn drop(&mut self) {
        self.device.fail("HarmonyOS session closed");
        self.reader.abort();
    }
}

pub fn start_reader<U: Usb, H: Host + 'static>(device: HdcDevice<U, H>, usb: U) -> Session<U, H> {
    let dev = device.clone();
    let reader = tokio::task::spawn_local(async move {
        loop {
            if dev.is_closed() {
                break;
            }
            let result = match usb.read().await {
                Ok(bytes) => dev.feed(&bytes).await,
                Err(e) => Err(e),
            };
            if let Err(e) = result {
                let reason = format!("鸿蒙 USB 连接已断开：{e:#}");
                dev.host().trace(&reason);
                dev.fail(&reason);
                break;
            }
        }
    });
    Session { device, reader }
}

#[derive(Clone, Copy)]
pub struct ConnectPolicy {
    pub timeout_ms: u64,
    pub retry_ms: u64,
    pub recovery_ms: u64,
}
impl Default for ConnectPolicy {
    fn default() -> Self {
        Self { timeout_ms: 120_000, retry_ms: 5_000, recovery_ms: 1_000 }
    }
}

/// Mirror the browser's authentication and recovery rules. E000002 waits within connect on the SAME session;
/// only a dropped USB link causes a fresh open. A refusal is always final.
pub async fn connect<P: UsbProvider, H: Host + Clone + 'static>(
    provider: &P,
    serial: &str,
    key: HdcKeypair,
    host: H,
    abort: &Abort,
    policy: ConnectPolicy,
) -> Result<Session<P::Pipe, H>> {
    let deadline = host.now_ms() + policy.timeout_ms as f64;
    let mut asked = false;
    let mut transfer_errors = 0;
    let mut recoveries = 0;
    let mut recovery_window = None;
    loop {
        abort.check()?;
        if host.now_ms() >= deadline {
            bail!("鸿蒙 USB 调试授权超时：请在手机弹窗点击允许后重新连接");
        }
        let mut from_connect = false;
        let opening = tokio::select! {
            biased;
            () = abort.wait() => bail!("连接已取消"),
            () = host.sleep((deadline - host.now_ms()).max(1.0) as u64) => bail!("鸿蒙 USB 连接或调试授权超时"),
            opened = provider.open(serial, transfer_errors >= 2) => opened,
        };
        let reason = match opening {
            Ok(usb) => {
                let device = HdcDevice::new(
                    format!("harmony:{serial}"),
                    usb.packet_size(),
                    key.clone(),
                    usb.clone(),
                    host.clone(),
                );
                let session = start_reader(device, usb);
                let remaining = (deadline - host.now_ms()).max(1.0) as u64;
                match session.device.connect(remaining, abort).await {
                    Ok(()) => {
                        session.device.load_product_name(abort).await;
                        return Ok(session);
                    }
                    Err(e) => {
                        if session.device.was_refused() {
                            return Err(e);
                        }
                        from_connect = true;
                        let unauthorized = session.device.was_unauthorized();
                        asked |= unauthorized;
                        transfer_errors = if unauthorized { 0 } else { transfer_errors + 1 };
                        format!("{e:#}")
                    }
                }
                // session is dropped here, including the reader, before reopening the interface
            }
            Err(e) => format!("{e:#}"),
        };
        abort.check()?;
        let window = if asked {
            host.status(UNAUTHORIZED_STATUS);
            deadline
        } else if from_connect && recoveries < 2 {
            recoveries += 1;
            let window = deadline.min(host.now_ms() + 10_000.0);
            recovery_window = Some(window);
            window
        } else if !from_connect && let Some(window) = recovery_window {
            window
        } else {
            bail!("{reason}");
        };
        host.trace(&format!("HarmonyOS USB reopening by serial {serial}: {reason}"));
        let pause = if asked { policy.retry_ms } else { policy.recovery_ms };
        let wake = host.now_ms() + pause as f64;
        while host.now_ms() < wake.min(window) {
            abort.check()?;
            host.sleep(pause.clamp(1, 250)).await;
        }
        if host.now_ms() >= window {
            bail!("鸿蒙 USB 连接或调试授权超时：{reason}");
        }
        // Poll for the same serial, including across USB function resets, within the recovery window.
        // open errors while rediscovering after an authorization drop are retried until the deadline.
    }
}

#[cfg(test)]
mod tests;
