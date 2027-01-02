//! Talking to the daemon from this program: the CLI's commands, the setup guide, the viewer and the updater ask
//! through these, not through the CLI's entry point

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};
use phone_use_daemon::config::env as env_nonempty;
use phone_use_daemon::protocol::{self, Request, Response};

pub async fn ask(socket: &Path, req: Request) -> anyhow::Result<Response> {
    #[cfg(not(feature = "ios-signing"))]
    if matches!(req, Request::Resign { .. }) {
        return Ok(Response::error(phone_use_l10n::ios_signing_unavailable())
            .with_failure(protocol::Delivery::NotSent, protocol::FailureStage::Preflight));
    }
    // 签名要等装完，不设时限；其余命令守护进程忙也最多等 3 分钟
    let timeout = match req {
        Request::Resign { .. } => None,
        Request::WifiPairQr { timeout, .. } => Some(Duration::from_secs(u64::from(timeout) + 5)),
        _ => Some(Duration::from_secs(180)),
    };
    protocol::call(socket, &req, timeout).await.with_context(|| {
        phone_use_l10n::trf!("连不上守护进程（{}）：先启动它（phone-use service start；没装后台服务的，运行 phone-use 按引导装，或在另一个终端运行 phone-use daemon）；\
             守护进程以别的用户运行时，用 --socket 或 PHONE_USE_SOCKET 指到它的控制接口", "Can't reach the daemon ({}): start it first (phone-use service start; without a background service, run phone-use and let the guide set one up, or run phone-use daemon in another terminal); if the daemon runs as another user, point --socket or PHONE_USE_SOCKET at its control socket",
            socket.display()
        )
    })
}

pub async fn print_text(socket: &Path, req: Request) -> anyhow::Result<()> {
    let interactive = matches!(req, Request::WifiIosPair { code: None, .. });
    let mut response = ask(socket, req).await?;
    if interactive && let Response::Text { data: Some(protocol::Data::WifiIosChallenge { session }), .. } = response {
        eprintln!("{}", phone_use_l10n::tr!("请输入 iPhone 显示的 6 位信任码", "Enter the six-digit trust code shown on the iPhone"));
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        response = ask(socket, Request::WifiIosPin { session, code: line.trim().to_owned() }).await?;
    }
    match response {
        Response::Text { text, .. } => {
            println!("{text}");
            Ok(())
        }
        Response::Error { message, .. } => bail!("{message}"),
        Response::Image { caption, .. } => {
            println!("{caption}");
            Ok(())
        }
    }
}

/// Carry task identity through to the daemon: an agent subprocess cannot use the human channel.
pub async fn human_maintenance(socket: &Path, action: &str, generation: u64) -> anyhow::Result<()> {
    let request = Request::TaskControl {
        id: "current".into(),
        action: action.into(),
        step: Some(generation),
        approve: true,
        by: Some("cli".into()),
        for_pid: Some(std::process::id()),
    };
    let token = std::env::var(protocol::TASK_TOKEN_ENV).ok().filter(|token| !token.is_empty());
    protocol::as_task(token, None, print_text(socket, request)).await
}

pub async fn snapshot(socket: &Path) -> anyhow::Result<phone_use_daemon::Snapshot> {
    match ask(socket, Request::Daemon).await? {
        Response::Text { text, .. } => Ok(serde_json::from_str(&text)?),
        Response::Error { message, .. } => bail!("{message}"),
        Response::Image { .. } => {
            bail!("{}", phone_use_l10n::tr!("守护进程返回了意外的响应", "The daemon sent an unexpected response"))
        }
    }
}

/// 账号目录和 anisette 地址：与守护进程同一份配置（路径、环境变量的读法都在 Config 里）
#[cfg(feature = "ios-signing")]
pub fn account_dir(data_dir: &Path) -> phone_use_ios_sign::AccountDir {
    let cfg = phone_use_daemon::Config::from_env(data_dir);
    cfg.account()
}

/// The data directory this command was started with (`--data-dir`, `PHONE_USE_DATA_DIR`, a named instance's), set once
/// clap has read the command line ([`set_data_dir`])
static DATA_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Records the data directory clap worked out, for whatever works with a device directly ([`devices_dir`])
pub fn set_data_dir(dir: &Path) {
    let _ = DATA_DIR.set(dir.to_owned());
}

/// The device leases' directory, as the daemon of this command's instance and data directory sees it: the one a
/// daemon started with the same `--data-dir` locks
pub fn devices_dir() -> std::path::PathBuf {
    let data = DATA_DIR.get().cloned().unwrap_or_else(|| {
        env_nonempty(phone_use_daemon::protocol::env::DATA_DIR)
            .map(std::path::PathBuf::from)
            .unwrap_or_else(protocol::default_data_dir)
    });
    phone_use_daemon::Config::from_env(&data).devices_dir()
}

/// 命令要针对哪台设备：`IPHONE_UDID` > 守护进程正在控制的（或选定的）> USB 上唯一的一台。
/// 给了 `query`（UDID 或设备名）就在接着的设备里找
pub async fn target_device(socket: &Path, query: Option<&str>) -> anyhow::Result<phone_use_ios_device::DeviceInfo> {
    let snap = snapshot(socket).await.ok();
    let mut infos = snap.as_ref().map(|s| s.devices.clone()).unwrap_or_default();
    if infos.is_empty() {
        let dir = devices_dir();
        for d in phone_use_ios_device::list_devices().await.unwrap_or_default() {
            // a device another instance controls isn't read: its lease says what it is
            let i = match phone_use_daemon::lease::holder(&dir, &d.udid) {
                Some(h) => phone_use_ios_device::DeviceInfo {
                    name: h.name,
                    product_type: h.model,
                    product_version: h.ios,
                    ..Default::default()
                },
                None => phone_use_ios_device::Device::from_usb(&d).info().await.unwrap_or_default(),
            };
            infos.push(phone_use_ios_device::DeviceInfo { udid: d.udid, ..i });
        }
    }
    let pick = |u: &str| {
        infos
            .iter()
            .find(|d| d.udid.eq_ignore_ascii_case(u))
            .cloned()
            .unwrap_or_else(|| phone_use_ios_device::DeviceInfo { udid: u.to_owned(), ..Default::default() })
    };
    if let Some(q) = query {
        let i = phone_use_daemon::devices::resolve_device(&infos, q).map_err(anyhow::Error::msg)?;
        return Ok(infos[i].clone());
    }
    if let Some(u) = env_nonempty(phone_use_daemon::protocol::env::UDID) {
        return Ok(pick(&u));
    }
    if let Some(s) = &snap {
        if let Some(d) = &s.device {
            return Ok(d.clone());
        }
        if let Some(p) = &s.pinned {
            return Ok(pick(p));
        }
    }
    match &infos[..] {
        [one] => Ok(one.clone()),
        [] => bail!(
            "{}",
            phone_use_l10n::tr!(
                "没接设备：用数据线接好并解锁",
                "No device connected: plug it in with a data cable and unlock it"
            )
        ),
        _ => bail!(
            "{}",
            phone_use_l10n::trf!(
                "接着 {} 台设备，不知道是哪台：先用 phone-use select 选一台，或加 --device 指定",
                "{} devices connected, not sure which one: choose one with phone-use select, or pass --device",
                infos.len()
            )
        ),
    }
}
