//! Owner-enrolled Android patterns. The protocol never carries a credential,
//! grid, or gesture. All operations are bound to a single local USB transport.
mod grid;
mod vault;
use super::*;
use phone_use_execution::{context::CancelHandle, control::input_boundary};
pub use vault::{Status, clear, save, status};
use zeroize::Zeroizing;

/// Never log or serialize this type. Nodes are numbered 1..9 in row order.
#[derive(PartialEq, Eq)]
pub struct Pattern(Zeroizing<Vec<u8>>);
impl Pattern {
    pub fn new(bytes: &[u8]) -> Result<Self> {
        let mut path = Zeroizing::new(Vec::with_capacity(9));
        let invalid = || {
            anyhow!(phone_use_l10n::tr!(
                "图案需要 4 到 9 个不同的点，按 1 到 9 编号",
                "Use 4 to 9 distinct pattern nodes numbered 1 through 9"
            ))
        };
        for &node in bytes {
            if !(b'1'..=b'9').contains(&node) || path.contains(&node) {
                return Err(invalid());
            }
            if let Some(&last) = path.last() {
                let (x, y) = ((last - b'1') % 3, (last - b'1') / 3);
                let (u, v) = ((node - b'1') % 3, (node - b'1') / 3);
                // Android inserts an unvisited midpoint for an exact two-cell skip.
                if (x + u) % 2 == 0 && (y + v) % 2 == 0 {
                    let mid = (last + node) / 2;
                    if !path.contains(&mid) {
                        path.push(mid);
                    }
                }
            }
            path.push(node);
        }
        if !(4..=9).contains(&path.len()) {
            return Err(invalid());
        }
        Ok(Self(path))
    }
}

const LOCK: &str = concat!(
    "printf 'user='; am get-current-user; ",
    "dumpsys power | grep -E '^[[:space:]]*mWakefulness='; ",
    "dumpsys window policy | grep -E '^[[:space:]]*(showing|secure|occluded)='; ",
    "dumpsys window displays | grep -E '^[[:space:]]*(Display: mDisplayId=|mCurrentFocus=)'; ",
    "dumpsys input | grep 'Viewport INTERNAL'; ",
    "dumpsys activity service com.android.systemui/.SystemUIService | grep -E '^[[:space:]]*mBouncerShowing='"
);
const UI: &str = "shell,v2,pty:uiautomator dump --compressed /dev/tty 2>/dev/null";
const LIMIT: usize = 1024 * 1024;

struct Usb<'a> {
    server: &'a AdbServer,
    transport: u64,
}
impl<'a> Usb<'a> {
    async fn bind(shell: &'a AdbShell) -> Result<Self> {
        anyhow::ensure!(shell.server.host == "127.0.0.1");
        let mut s = shell.server.open("host:devices-l").await?;
        let report = read_hex_string(&mut s).await?;
        let transport = usb_transport(&report, &shell.serial).context("USB device unavailable")?;
        Ok(Self { server: &shell.server, transport })
    }
    async fn open(&self, service: &str) -> Result<TcpStream> {
        let mut s = self.server.open(&format!("host:transport-id:{}", self.transport)).await?;
        request(&mut s, service).await?;
        Ok(s)
    }
    async fn context(&self) -> Result<grid::Context> {
        let mut out = String::new();
        self.open(&format!("exec:{LOCK}")).await?.take(16384).read_to_string(&mut out).await?;
        anyhow::ensure!(out.len() < 16384);
        grid::context(&out).context("Unverified keyguard")
    }
    async fn grid(&self, context: &grid::Context) -> Result<grid::Grid> {
        let mut stream = self.open(UI).await?;
        let mut xml = Zeroizing::new(Vec::new());
        loop {
            let kind = stream.read_u8().await?;
            let len = stream.read_u32_le().await? as usize;
            let start = xml.len();
            anyhow::ensure!(len <= LIMIT - start);
            match kind {
                1 => {
                    xml.resize(start + len, 0);
                    stream.read_exact(&mut xml[start..]).await?;
                }
                3 if len == 1 && stream.read_u8().await? == 0 => break,
                _ => bail!("Incomplete keyguard tree"),
            }
        }
        let xml = std::str::from_utf8(&xml)?;
        let end = xml.find("</hierarchy>").context("No keyguard tree")? + "</hierarchy>".len();
        anyhow::ensure!(!xml[end..].contains('<'));
        grid::locate(&xml[..end], context).context("No unique pattern view")
    }
}
fn usb_transport(report: &str, serial: &str) -> Option<u64> {
    let mut rows = report.lines().map(str::split_whitespace).filter(|r| r.clone().next() == Some(serial));
    let mut row = rows.next()?;
    if rows.next().is_some() || row.nth(1)? != "device" || !row.clone().any(|s| s.starts_with("usb:") && s.len() > 4) {
        return None;
    }
    row.find_map(|s| s.strip_prefix("transport_id:"))?.parse().ok().filter(|n| *n > 0)
}

/// ADB may split stdout. Accept only the exact completion line followed by
/// a successful shell-v2 exit. Never log or retain unexpected device output.
async fn stroke_receipt(stream: &mut (impl tokio::io::AsyncRead + Unpin)) -> Result<bool> {
    const ACK: &[u8] = b"OK\n";
    let mut read = 0;
    loop {
        let kind = stream.read_u8().await?;
        let len = stream.read_u32_le().await? as usize;
        match kind {
            1 if len > 0 && len <= ACK.len() - read => {
                for expected in &ACK[read..read + len] {
                    if stream.read_u8().await? != *expected {
                        return Ok(false);
                    }
                }
                read += len;
            }
            3 if len == 1 => return Ok(read == ACK.len() && stream.read_u8().await? == 0),
            _ => return Ok(false),
        }
    }
}

pub(crate) enum Attempt {
    Manual,
    Sent { transport: u64, generation: u64 },
    Suspended,
    Unknown,
}

impl AdbShell {
    pub(crate) async fn unlock_pattern(&self, cancel: &CancelHandle) -> Attempt {
        let device = format!("android:{}", self.serial);
        let id = device.clone();
        match tokio::task::spawn_blocking(move || status(&id)).await {
            Ok(Ok(Status::Missing)) => return Attempt::Manual,
            Ok(Ok(Status::Enabled)) => {}
            _ => return Attempt::Suspended,
        }
        let check = || -> Result<()> {
            anyhow::ensure!(!cancel.is_cancelled());
            input_boundary()?;
            Ok(())
        };
        let prepare = async {
            check()?;
            let usb = Usb::bind(self).await?;
            // Dismissal can return before System UI has finished opening the challenge.
            tokio::time::sleep(Duration::from_millis(300)).await;
            check()?;
            let before = usb.context().await?;
            let grid = usb.grid(&before).await?;
            check()?;
            anyhow::ensure!(usb.context().await? == before);
            Ok::<_, anyhow::Error>((usb, before, grid))
        };
        let Ok(Ok((usb, before, grid))) = tokio::time::timeout(Duration::from_secs(6), prepare).await else {
            return Attempt::Manual;
        };
        let id = device.clone();
        let Ok(Ok((secret, generation))) = tokio::task::spawn_blocking(move || vault::claim(&id)).await else {
            return Attempt::Suspended;
        };
        let confirm = async {
            check()?;
            // Keychain access may have prompted the owner. Recheck position,
            // window identity, rotation and prompt before starting contact.
            anyhow::ensure!(usb.context().await? == before);
            anyhow::ensure!(usb.grid(&before).await? == grid);
            tokio::task::spawn_blocking(move || vault::check_claim(&device, generation, false)).await??;
            // Some Android builds attach a PTY to exec:sh, echoing the
            // entire input back before the acknowledgment. Never use a PTY
            // for the credential, even when the tree probe requires one.
            let stream = usb.open("shell,v2,raw:sh -s").await?;
            anyhow::ensure!(usb.context().await? == before);
            Ok::<_, anyhow::Error>(stream)
        };
        let Ok(Ok(mut stream)) = tokio::time::timeout(Duration::from_secs(6), confirm).await else {
            return Attempt::Suspended;
        };
        let script = grid.stroke(&secret);
        let mut frame = Zeroizing::new(Vec::with_capacity(5 + script.len()));
        frame.push(0); // ADB shell v2 stdin
        frame.extend_from_slice(&(script.len() as u32).to_le_bytes());
        frame.extend_from_slice(script.as_bytes());
        drop(script);
        drop(secret);
        if check().is_err() {
            return Attempt::Suspended;
        }
        // One atomic stroke on stdin. No host process arguments or ADB service
        // names contain the secret. Never retry an interrupted transmission.
        let send = async {
            stream.write_all(&frame).await?;
            drop(frame);
            stroke_receipt(&mut stream).await
        };
        if matches!(tokio::time::timeout(Duration::from_secs(3), send).await, Ok(Ok(true))) {
            Attempt::Sent { transport: usb.transport, generation }
        } else {
            Attempt::Unknown
        }
    }
    pub(crate) async fn pattern_verified(&self, transport: u64, generation: u64) -> bool {
        if !matches!(tokio::time::timeout(Duration::from_secs(2),Usb::bind(self)).await,Ok(Ok(usb)) if usb.transport==transport)
        {
            return false;
        }
        let device = format!("android:{}", self.serial);
        matches!(tokio::task::spawn_blocking(move || vault::check_claim(&device, generation, true)).await, Ok(Ok(())))
    }
}

#[cfg(test)]
mod tests;
