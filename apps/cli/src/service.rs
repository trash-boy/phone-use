//! The daemon as a per-user service: a launchd agent on macOS, a systemd user unit on Linux.
//!
//! The same service `install.sh` sets up (launchd label [`LABEL`], unit `phone-use.service` in
//! `~/.config/systemd/user`), and also the ones a package brings: the `.deb`'s unit in `/usr/lib/systemd/user` and
//! the agent or unit `brew services` writes. `install` only writes our own file when none of these exists; the other
//! commands act on whichever is there. The service reads `~/.config/phone-use/env`, starts at login and is
//! restarted after a crash.
//!
//! The control page can be a service of its own too (`phone-use service viewer install`): launchd label
//! [`VIEWER_LABEL`], unit `phone-use-viewer.service`, running `phone-use viewer` with its settings from the
//! same file (`PHONE_USE_VIEWER_PORT`, `_LAN`, `_LAN_HOSTS`). It gets the `PATH` of the shell that installed
//! it, so it finds `claude` and `codex` (a user service's own `PATH` usually lacks `~/.local/bin`, npm's bin…).
//! It is an always-running client: an update stops it first and starts it again afterwards ([`pause_viewer`]).

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, bail, ensure};

use crate::envfile::home;

pub(crate) mod migration;

pub const LABEL: &str = "io.github.trash-boy.phone-use";
const LEGACY_LABEL: &str = "io.github.derrors.phone-use";
const UNIT: &str = "phone-use";
pub const VIEWER_LABEL: &str = "io.github.trash-boy.phone-use.viewer";
const VIEWER_UNIT: &str = "phone-use-viewer";

#[derive(Debug, Clone, PartialEq)]
pub enum Service {
    /// launchd agent: label and plist
    Launchd { label: String, plist: PathBuf, ours: bool },
    /// systemd user unit (name without `.service`)
    Systemd { unit: String, ours: bool },
}

impl Service {
    pub fn describe(&self) -> String {
        match self {
            Self::Launchd { label, plist, ours: true } => format!("launchd {label} ({})", plist.display()),
            Self::Launchd { label, .. } => format!("launchd {label} (brew services)"),
            Self::Systemd { unit, .. } => format!("systemd --user {unit}.service"),
        }
    }
}

/// The program path to put in a service or an MCP registration: one that survives upgrades. Homebrew's real path
/// has the version in it (`…/Cellar/phone-use/0.1.5/bin`); its `opt` link doesn't
pub fn stable_exe() -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe()
        .context(phone_use_l10n::tr!("找不到本程序的路径", "can't find the path of this program"))?;
    Ok(stable_path(&exe))
}

pub(super) fn stable_path(exe: &Path) -> PathBuf {
    let s = exe.to_string_lossy();
    if let Some(i) = s.find("/Cellar/phone-use/") {
        let rest = &s[i + "/Cellar/phone-use/".len()..];
        if let Some(j) = rest.find('/') {
            return PathBuf::from(format!("{}/opt/phone-use{}", &s[..i], &rest[j..]));
        }
    }
    exe.to_owned()
}

fn uid() -> u32 {
    unsafe { libc::getuid() }
}

fn launch_agents() -> PathBuf {
    home().join("Library/LaunchAgents")
}

/// New agents use our own namespace. An existing definition owns its original
/// label until explicitly migrated or uninstalled. Resolve each daemon/viewer separately.
fn launch_agent_in(dir: &Path, current: &str) -> (PathBuf, Service) {
    let mut label = current.to_owned();
    let mut plist = dir.join(format!("{label}.plist"));
    if matches!(plist.try_exists(), Ok(false)) {
        let legacy = current.replacen(LABEL, LEGACY_LABEL, 1);
        let previous = dir.join(format!("{legacy}.plist"));
        if !matches!(previous.try_exists(), Ok(false)) {
            label = legacy;
            plist = previous;
        }
    }
    (plist.clone(), Service::Launchd { label, plist, ours: true })
}

fn launch_agent(label: &str) -> (PathBuf, Service) {
    launch_agent_in(&launch_agents(), label)
}

fn launchd_print(label: &str) -> anyhow::Result<Option<String>> {
    let out =
        Command::new("launchctl").args(["print", &format!("gui/{}/{label}", uid())]).env("LC_ALL", "C").output()?;
    if !out.status.success() {
        ensure!(
            String::from_utf8_lossy(&out.stderr).contains("Could not find service"),
            "cannot query launchd {label}"
        );
        return Ok(None);
    }
    Ok(Some(String::from_utf8(out.stdout)?))
}

/// Discovery is best effort for display. Before making changes, reject ambiguities,
/// including a job still loaded after its plist was deleted or moved.
fn check_agent(s: &Service) -> anyhow::Result<bool> {
    let Service::Launchd { label, plist, ours } = s else { return Ok(false) };
    if !ours {
        return Ok(launchd_print(label)?.is_some());
    }
    let peer = if let Some(suffix) = label.strip_prefix(LEGACY_LABEL) {
        format!("{LABEL}{suffix}")
    } else {
        label.replacen(LABEL, LEGACY_LABEL, 1)
    };
    migration::require_absent(&plist.with_file_name(migration::BACKUP))?;
    migration::require_absent(&plist.with_file_name(format!("{peer}.plist")))?;
    ensure!(launchd_print(&peer)?.is_none(), "conflicting launchd job {peer}");
    let exists = match plist.symlink_metadata() {
        Ok(meta) => {
            ensure!(meta.is_file() && meta.uid() == uid() && meta.mode() & 0o022 == 0, "untrusted agent {label}");
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    if let Some(info) = launchd_print(label)? {
        ensure!(exists, "launchd job {label} is loaded without its plist");
        launchd_pid(&info, plist, false)?;
        return Ok(true);
    }
    Ok(false)
}

fn our_unit() -> PathBuf {
    crate::envfile::config_dir().parent().unwrap_or(Path::new("/")).join("systemd/user/phone-use.service")
}

fn viewer_unit_file() -> PathBuf {
    our_unit().with_file_name(format!("{VIEWER_UNIT}.service"))
}

fn run(cmd: &mut Command) -> bool {
    cmd.stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

fn systemctl(args: &[&str]) -> bool {
    run(Command::new("systemctl").arg("--user").args(args))
}

fn has_systemd_user() -> bool {
    systemctl(&["show-environment"])
}

/// The service set up for this user, if any (ours first, then a package's)
pub fn find() -> Option<Service> {
    if cfg!(target_os = "macos") {
        let (plist, service) = launch_agent(LABEL);
        if plist.is_file() {
            return Some(service);
        }
        // brew services: homebrew.mxcl.phone-use.plist, or sh.brew.phone-use.plist in newer versions
        let found = std::fs::read_dir(launch_agents()).ok()?.flatten().map(|e| e.path()).find(|p| {
            p.extension().is_some_and(|x| x == "plist")
                && p.file_stem().is_some_and(|s| s.to_string_lossy().ends_with(".phone-use"))
        })?;
        let label = found.file_stem()?.to_string_lossy().into_owned();
        return Some(Service::Launchd { label, plist: found, ours: false });
    }
    if !has_systemd_user() {
        return None;
    }
    for unit in [UNIT, "homebrew.phone-use"] {
        if systemctl(&["cat", unit]) {
            return Some(Service::Systemd { unit: unit.into(), ours: unit == UNIT && our_unit().is_file() });
        }
    }
    None
}

/// Identify the user service recorded by the script installer. Package-managed services have
/// their own upgrade lifecycle, even when they use the same systemd unit name.
pub fn managed(exe: &Path, method: &str) -> anyhow::Result<Service> {
    let (file, service) = match method {
        "launchd" if cfg!(target_os = "macos") => launch_agent(LABEL),
        "systemd" if cfg!(target_os = "linux") => (our_unit(), Service::Systemd { unit: UNIT.into(), ours: true }),
        _ => bail!(
            "{}",
            phone_use_l10n::tr!("需要由安装脚本管理的用户服务", "a script-managed user service is required")
        ),
    };
    check_agent(&service)?;
    let meta = file.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.uid() == uid() && meta.mode() & 0o022 == 0,
        "{}",
        phone_use_l10n::tr!("后台服务文件不可信", "untrusted service file")
    );
    let exe = exe.to_str().context(phone_use_l10n::tr!("程序路径不对", "invalid executable path"))?;
    match &service {
        Service::Launchd { label, .. } => {
            let plist = plist::Value::from_file(&file)?;
            migration::validate(&plist, label, exe).context(phone_use_l10n::tr!(
                "launchd 服务启动的不是记录里的程序",
                "the launch agent does not start the recorded binary"
            ))?;
        }
        Service::Systemd { .. } => {
            let unit = std::fs::read_to_string(&file)?;
            let mut commands = unit.lines().filter_map(|line| line.trim().strip_prefix("ExecStart="));
            let command = commands.next().context(phone_use_l10n::tr!("缺少 ExecStart", "missing ExecStart"))?;
            ensure!(
                commands.next().is_none()
                    && (command == format!(r#""{exe}" daemon"#)
                        || (!exe.contains(char::is_whitespace) && command == format!("{exe} daemon"))),
                "{}",
                phone_use_l10n::tr!(
                    "systemd 服务启动的不是记录里的程序",
                    "the systemd unit does not start the recorded binary"
                )
            );
        }
    }
    Ok(service)
}

/// The effective service owner matters during replacement. A foreground daemon can answer the
/// same socket. Reject transitional manager states and stale/overridden user service definitions.
pub fn managed_pid(service: &Service, stopping: bool) -> anyhow::Result<Option<u32>> {
    match service {
        Service::Launchd { label, plist, .. } => {
            let Some(info) = launchd_print(label)? else { return Ok(None) };
            launchd_pid(&info, plist, stopping)
        }
        Service::Systemd { unit, .. } => {
            let out = Command::new("systemctl")
                .args([
                    "--user",
                    "show",
                    unit,
                    "--all", // include an empty DropInPaths (absence is not proof of ownership)
                    "--property=ActiveState,LoadState,MainPID,FragmentPath,DropInPaths,NeedDaemonReload",
                ])
                .output()?;
            ensure!(
                out.status.success(),
                "{}",
                phone_use_l10n::tr!("查不了 systemd 用户服务", "cannot query systemd user service")
            );
            let info = std::str::from_utf8(&out.stdout)?;
            let field = |key: &str| info.lines().find_map(|line| line.strip_prefix(key));
            ensure!(
                field("LoadState=") == Some("loaded")
                    && field("NeedDaemonReload=") == Some("no")
                    && field("FragmentPath=").map(Path::new) == Some(our_unit().as_path())
                    && field("DropInPaths=") == Some(""),
                "{}",
                phone_use_l10n::tr!("systemd 服务文件过期或被覆盖了", "systemd unit is stale or overridden")
            );
            match (field("ActiveState="), field("MainPID=")) {
                (Some("inactive" | "failed"), Some("0")) => Ok(None),
                (Some("active"), Some(pid)) => Ok(Some(
                    pid.parse::<u32>()
                        .ok()
                        .filter(|p| *p > 0)
                        .context(phone_use_l10n::tr!("缺少 MainPID", "missing MainPID"))?,
                )),
                (_, Some(pid)) if stopping => Ok(pid.parse::<u32>().ok().filter(|p| *p > 0)),
                _ => bail!("{}", phone_use_l10n::tr!("systemd 服务正在启动或停止", "systemd service is transitioning")),
            }
        }
    }
}

/// The daemon's PID from `launchctl print`: `None` when the job is loaded but not running. With
/// `KeepAlive={SuccessfulExit:false}` launchd leaves a daemon that exited cleanly (SIGTERM, `kill`) that way,
/// with no PID, for good: like an inactive systemd unit, it is stopped, not transitioning
fn launchd_pid(info: &str, plist: &Path, stopping: bool) -> anyhow::Result<Option<u32>> {
    let field = |key: &str| info.lines().find_map(|line| line.strip_prefix('\t')?.strip_prefix(key));
    ensure!(
        field("path = ").map(Path::new) == Some(plist),
        "{}",
        phone_use_l10n::tr!("launchd 载入的是另一个 plist", "launchd loaded a different plist")
    );
    let pid = field("pid = ");
    if pid.is_none() && (stopping || field("state = ") == Some("not running")) {
        return Ok(None);
    }
    ensure!(
        stopping || field("state = ") == Some("running"),
        "{}",
        phone_use_l10n::tr!("launchd 服务正在启动或停止", "launchd service is transitioning")
    );
    Ok(Some(pid.context(phone_use_l10n::tr!("launchd 没有给出进程号", "no launchd PID"))?.parse()?))
}

/// Restart exactly the service we stopped without changing the user's enable-at-login setting.
pub fn start_managed(s: &Service) -> anyhow::Result<()> {
    if let Service::Systemd { unit, .. } = s {
        ensure!(
            systemctl(&["start", unit]),
            "{}",
            phone_use_l10n::tr!("启动不了 systemd 用户服务", "could not start systemd user service")
        );
        Ok(())
    } else {
        start(s)
    }
}

pub fn start(s: &Service) -> anyhow::Result<()> {
    let ok = match s {
        Service::Launchd { label, plist, .. } => {
            if check_agent(s)? {
                run(Command::new("launchctl").arg("kickstart").arg(format!("gui/{}/{label}", uid())))
            } else {
                run(Command::new("launchctl").arg("bootstrap").arg(format!("gui/{}", uid())).arg(plist))
            }
        }
        Service::Systemd { unit, .. } => systemctl(&["enable", "--now", unit]),
    };
    if !ok {
        bail!("{}", phone_use_l10n::trf!("启动服务失败：{}", "Starting the service failed: {}", s.describe()));
    }
    Ok(())
}

pub fn stop(s: &Service) -> anyhow::Result<()> {
    let ok = match s {
        Service::Launchd { label, .. } => {
            !check_agent(s)? || run(Command::new("launchctl").arg("bootout").arg(format!("gui/{}/{label}", uid())))
        }
        Service::Systemd { unit, .. } => systemctl(&["stop", unit]),
    };
    if !ok {
        bail!("{}", phone_use_l10n::trf!("停止服务失败：{}", "Stopping the service failed: {}", s.describe()));
    }
    Ok(())
}

/// Restarts it so it reads the settings again (or starts it if it isn't running)
pub fn restart(s: &Service) -> anyhow::Result<()> {
    let ok = match s {
        Service::Launchd { label, .. } if check_agent(s)? => {
            run(Command::new("launchctl").arg("kickstart").arg("-k").arg(format!("gui/{}/{label}", uid())))
        }
        Service::Launchd { .. } => return start(s),
        Service::Systemd { unit, .. } => systemctl(&["restart", unit]),
    };
    if !ok {
        bail!("{}", phone_use_l10n::trf!("重启服务失败：{}", "Restarting the service failed: {}", s.describe()));
    }
    Ok(())
}

/// Sets up our own service for this program, unless one already exists, and starts it
pub fn install() -> anyhow::Result<Service> {
    if let Some(s) = find() {
        start(&s)?;
        return Ok(s);
    }
    let exe = stable_exe()?;
    let exe = exe.to_string_lossy();
    check_exe(&exe)?;
    if cfg!(target_os = "macos") {
        let logs = home().join("Library/Logs/phone-use");
        std::fs::create_dir_all(&logs)?;
        std::fs::create_dir_all(launch_agents())?;
        let log = logs.join("daemon.log");
        let (file, s) = launch_agent(LABEL);
        check_agent(&s)?;
        let Service::Launchd { label, .. } = &s else { unreachable!() };
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>/bin/sh</string>
    <string>-c</string>
    <string>set -a; f="$HOME/.config/phone-use/env"; [ -f "$f" ] &amp;&amp; . "$f"; set +a; exec "{exe}" daemon</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>ExitTimeOut</key><integer>30</integer>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
            log = log.display()
        );
        std::fs::write(file, plist)?;
        start(&s)?;
        return Ok(s);
    }
    if !has_systemd_user() {
        bail!(
            "{}",
            phone_use_l10n::tr!(
                "没有可用的 systemd 用户会话，装不了服务；在另一个终端运行 phone-use daemon",
                "No systemd user session, so no service can be set up; run phone-use daemon in another terminal"
            )
        );
    }
    let unit = our_unit();
    std::fs::create_dir_all(unit.parent().unwrap_or(Path::new("/")))?;
    std::fs::write(
        &unit,
        format!(
            "# Written by phone-use. Settings: ~/.config/phone-use/env\n[Unit]\n\
             Description=phone-use daemon (iPhone/iPad, Android, HarmonyOS NEXT over USB, MCP)\nAfter=network-online.target\n\n[Service]\n\
             ExecStart={} daemon\nEnvironmentFile=-%h/.config/phone-use/env\nEnvironment=MALLOC_ARENA_MAX=2\n\
             Restart=on-failure\nRestartSec=10\nTimeoutStopSec=30\n\n[Install]\nWantedBy=default.target\n",
            exec_path(&exe)
        ),
    )?;
    systemctl(&["daemon-reload"]);
    let s = Service::Systemd { unit: UNIT.into(), ours: true };
    start(&s)?;
    Ok(s)
}

/// Stops and removes our own service. A package's service stays; says how to remove it
pub fn uninstall() -> anyhow::Result<()> {
    let Some(s) = find() else {
        println!("{}", phone_use_l10n::tr!("没有装后台服务", "No service is set up"));
        return Ok(());
    };
    match &s {
        Service::Launchd { plist, ours: true, .. } => {
            stop(&s)?;
            std::fs::remove_file(plist)?;
        }
        Service::Systemd { unit, ours: true } => {
            systemctl(&["disable", "--now", unit]);
            std::fs::remove_file(our_unit())?;
            systemctl(&["daemon-reload"]);
        }
        Service::Launchd { .. } => bail!(
            "{}",
            phone_use_l10n::tr!(
                "这是 brew services 装的服务：brew services stop phone-use",
                "This service belongs to brew services: brew services stop phone-use"
            )
        ),
        Service::Systemd { unit, .. } => {
            systemctl(&["disable", "--now", unit]);
            println!(
                "{}",
                phone_use_l10n::trf!(
                    "已停用 {unit}（服务文件属于安装包，留着）",
                    "Disabled {unit} (its file belongs to the package and stays)"
                )
            );
            return Ok(());
        }
    }
    println!("{}", phone_use_l10n::trf!("已移除后台服务 {}", "Removed the service {}", s.describe()));
    Ok(())
}

/// [`find`], saying when it can't be told: `Ok(None)` only when no service is set up for sure (an update takes
/// "can't tell" for neither set up nor not)
pub fn find_checked() -> Result<Option<Service>, String> {
    let file = |p: &Path| match std::fs::metadata(p) {
        Ok(m) => Ok(m.is_file()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("{}: {e}", p.display())),
    };
    if cfg!(target_os = "macos") {
        let (plist, service) = launch_agent(LABEL);
        check_agent(&service).map_err(|e| e.to_string())?;
        if file(&plist)? {
            return Ok(Some(service));
        }
        let entries = match std::fs::read_dir(launch_agents()) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{}: {e}", launch_agents().display())),
        };
        for e in entries {
            let p = e.map_err(|e| e.to_string())?.path();
            if p.extension().is_some_and(|x| x == "plist")
                && let Some(stem) = p.file_stem().map(|s| s.to_string_lossy().into_owned())
                && stem.ends_with(".phone-use")
            {
                return Ok(Some(Service::Launchd { label: stem, plist: p, ours: false }));
            }
        }
        return Ok(None);
    }
    if !has_systemd_user() {
        // no user manager to run one: none can be set up, unless a unit file says otherwise
        let files = [our_unit(), PathBuf::from("/usr/lib/systemd/user/phone-use.service")];
        for f in &files {
            if file(f)? {
                return Err(
                    phone_use_l10n::tr!("systemd 用户会话不可用", "the systemd user session isn't available").into()
                );
            }
        }
        return Ok(None);
    }
    for unit in [UNIT, "homebrew.phone-use"] {
        let out = Command::new("systemctl")
            .args(["--user", "cat", unit])
            .env("LC_ALL", "C")
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            return Ok(Some(Service::Systemd { unit: unit.into(), ours: unit == UNIT && our_unit().is_file() }));
        }
        if !String::from_utf8_lossy(&out.stderr).contains("No files found") {
            return Err(format!("systemctl --user cat {unit}: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
    }
    Ok(None)
}

/// [`viewer_find`], saying when it can't be told
pub fn viewer_find_checked() -> Result<Option<Service>, String> {
    let (file, s) = if cfg!(target_os = "macos") {
        launch_agent(VIEWER_LABEL)
    } else {
        (viewer_unit_file(), Service::Systemd { unit: VIEWER_UNIT.into(), ours: true })
    };
    check_agent(&s).map_err(|e| e.to_string())?;
    match std::fs::metadata(&file) {
        Ok(m) => Ok(m.is_file().then_some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", file.display())),
    }
}

/// The control page's service, if it is set up (no package brings one: only ours)
pub fn viewer_find() -> Option<Service> {
    if cfg!(target_os = "macos") {
        let (plist, service) = launch_agent(VIEWER_LABEL);
        return plist.is_file().then_some(service);
    }
    viewer_unit_file().is_file().then(|| Service::Systemd { unit: VIEWER_UNIT.into(), ours: true })
}

/// The service's main process, as the service manager reports it (`None`: not running, or it doesn't say)
pub fn main_pid(s: &Service) -> Option<u32> {
    let pid = match s {
        Service::Systemd { unit, .. } => {
            let out = Command::new("systemctl")
                .args(["--user", "show", unit, "-p", "MainPID", "--value"])
                .stderr(Stdio::null())
                .output()
                .ok()?;
            String::from_utf8_lossy(&out.stdout).trim().parse::<u32>().ok()
        }
        Service::Launchd { label, .. } => {
            let out = Command::new("launchctl")
                .arg("print")
                .arg(format!("gui/{}/{label}", uid()))
                .env("LC_ALL", "C")
                .stderr(Stdio::null())
                .output()
                .ok()?;
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .find_map(|l| l.trim().strip_prefix("pid = ").and_then(|p| p.parse::<u32>().ok()))
        }
    };
    pid.filter(|p| *p > 0)
}

/// Whether the service runs now, as its manager says: `None` when that isn't known (the manager can't be asked, or
/// answers with something else than running or stopped). For what must not take "can't tell" for "stopped"
pub fn state(s: &Service) -> Option<bool> {
    match s {
        Service::Systemd { unit, .. } => {
            let out =
                Command::new("systemctl").args(["--user", "is-active", unit]).stderr(Stdio::null()).output().ok()?;
            systemd_state(String::from_utf8_lossy(&out.stdout).trim())
        }
        Service::Launchd { label, .. } => {
            check_agent(s).ok()?;
            let out = Command::new("launchctl")
                .arg("print")
                .arg(format!("gui/{}/{label}", uid()))
                .env("LC_ALL", "C")
                .output()
                .ok()?;
            launchd_state(
                out.status.success(),
                &String::from_utf8_lossy(&out.stdout),
                &String::from_utf8_lossy(&out.stderr),
            )
        }
    }
}

/// `systemctl is-active`'s answer: running, stopped, or not known
fn systemd_state(answer: &str) -> Option<bool> {
    match answer {
        "active" | "activating" | "deactivating" | "reloading" | "refreshing" => Some(true),
        "inactive" | "failed" => Some(false),
        _ => None,
    }
}

/// `launchctl print`'s answer: a job not loaded is stopped; one loaded runs or not by its state; any other failure
/// isn't known
fn launchd_state(ok: bool, out: &str, err: &str) -> Option<bool> {
    if ok {
        // a state this doesn't know (waiting, spawn scheduled…) isn't taken for stopped
        return match out.lines().find_map(|l| l.trim().strip_prefix("state = ")) {
            Some("running") => Some(true),
            Some("not running") => Some(false),
            _ => None,
        };
    }
    (err.contains("Could not find service") || out.contains("Could not find service")).then_some(false)
}

/// The service's process is running now
pub fn running(s: &Service) -> bool {
    match s {
        Service::Systemd { unit, .. } => systemctl(&["is-active", "--quiet", unit]),
        Service::Launchd { label, .. } => Command::new("launchctl")
            .arg("print")
            .arg(format!("gui/{}/{label}", uid()))
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("state = running")),
    }
}

/// `PATH` for the control page's service: the installing shell's, so the agents are found. Characters that can't
/// be written into a unit or a plist safely are refused
fn service_path(path: &str) -> anyhow::Result<&str> {
    ensure!(
        !path.is_empty() && !path.contains(['"', '\\', '\n', '\r', '\'', '`', '$']),
        "{}",
        phone_use_l10n::tr!(
            "PATH 里有服务文件写不了的字符（引号、反斜杠、$、换行），装不了控制台服务",
            "PATH has characters a service file can't hold (quotes, backslashes, $, newlines), so the viewer service can't be set up"
        )
    );
    Ok(path)
}

/// The control page's systemd unit
fn viewer_unit_text(exe: &str, path: &str) -> anyhow::Result<String> {
    // systemd expands %-specifiers in Environment=
    let path = service_path(path)?.replace('%', "%%");
    Ok(format!(
        "# Written by phone-use. Settings: ~/.config/phone-use/env (PHONE_USE_VIEWER_*)\n[Unit]\n\
         Description=phone-use viewer (control page)\nAfter=phone-use.service\n\n[Service]\n\
         ExecStart={} viewer\nEnvironmentFile=-%h/.config/phone-use/env\nEnvironment=\"PATH={path}\"\n\
         Restart=on-failure\nRestartSec=10\n\n[Install]\nWantedBy=default.target\n",
        exec_path(exe)
    ))
}

/// A program path a service can run: none of the characters that systemd (`%` specifiers, `$` variables, quotes,
/// backslashes), the shell line launchd runs (`$`, backquotes, quotes inside `"…"`) or the plist's XML would read
/// as their own. Spaces are fine ([`exec_path`])
fn check_exe(exe: &str) -> anyhow::Result<()> {
    if exe.chars().any(|c| c.is_control() || "\"'\\&<>$`%".contains(c)) {
        bail!(
            "{}",
            phone_use_l10n::trf!(
                "程序路径里有特殊字符，装不了服务：{exe}",
                "The program path has special characters, can't set up a service: {exe}"
            )
        );
    }
    Ok(())
}

/// The path as `ExecStart=` takes it: quoted when it has spaces (a home directory with one), bare otherwise as it
/// always was ([`managed`] knows both)
fn exec_path(exe: &str) -> String {
    if exe.contains(char::is_whitespace) { format!("\"{exe}\"") } else { exe.to_owned() }
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The control page's launch agent
fn viewer_plist_text(label: &str, exe: &str, path: &str, log: &Path) -> anyhow::Result<String> {
    let path = xml(service_path(path)?);
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>/bin/sh</string>
    <string>-c</string>
    <string>set -a; f="$HOME/.config/phone-use/env"; [ -f "$f" ] &amp;&amp; . "$f"; set +a; exec "{exe}" viewer</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict><key>PATH</key><string>{path}</string></dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
        exe = xml(exe),
        log = xml(&log.to_string_lossy())
    ))
}

/// Sets up the control page's service (or rewrites it, e.g. for a new `PATH`) and starts it
pub fn viewer_install() -> anyhow::Result<Service> {
    let exe = stable_exe()?;
    let exe = exe.to_string_lossy();
    check_exe(&exe)?;
    let path = std::env::var("PATH").unwrap_or_default();
    if let Some(s) = viewer_find() {
        // rewritten below with the current PATH and program; stop the old one first
        let result = stop(&s);
        if cfg!(target_os = "macos") {
            result?;
        }
    }
    if cfg!(target_os = "macos") {
        let logs = home().join("Library/Logs/phone-use");
        std::fs::create_dir_all(&logs)?;
        std::fs::create_dir_all(launch_agents())?;
        let (file, s) = launch_agent(VIEWER_LABEL);
        check_agent(&s)?;
        let Service::Launchd { label, .. } = &s else { unreachable!() };
        std::fs::write(file, viewer_plist_text(label, &exe, &path, &logs.join("viewer.log"))?)?;
        start(&s)?;
        return Ok(s);
    }
    if !has_systemd_user() {
        bail!(
            "{}",
            phone_use_l10n::tr!(
                "没有可用的 systemd 用户会话，装不了服务；在另一个终端运行 phone-use viewer",
                "No systemd user session, so no service can be set up; run phone-use viewer in another terminal"
            )
        );
    }
    let unit = viewer_unit_file();
    std::fs::create_dir_all(unit.parent().unwrap_or(Path::new("/")))?;
    std::fs::write(&unit, viewer_unit_text(&exe, &path)?)?;
    systemctl(&["daemon-reload"]);
    let s = Service::Systemd { unit: VIEWER_UNIT.into(), ours: true };
    start(&s)?;
    Ok(s)
}

/// Stops and removes the control page's service
pub fn viewer_uninstall() -> anyhow::Result<()> {
    let Some(s) = viewer_find() else {
        println!("{}", phone_use_l10n::tr!("没有装控制台服务", "No viewer service is set up"));
        return Ok(());
    };
    match &s {
        Service::Launchd { plist, .. } => {
            stop(&s)?;
            std::fs::remove_file(plist)?;
        }
        Service::Systemd { unit, .. } => {
            systemctl(&["disable", "--now", unit]);
            std::fs::remove_file(viewer_unit_file())?;
            systemctl(&["daemon-reload"]);
        }
    }
    println!("{}", phone_use_l10n::trf!("已移除控制台服务 {}", "Removed the viewer service {}", s.describe()));
    Ok(())
}

// ------------------------------------------------------------------ named instances (docs/dev/multi-instance-plan.md 5.1)

/// launchd labels of named instances: a prefix of their own, apart from the two above
pub const INSTANCE_LABEL: &str = "io.github.trash-boy.phone-use.instance.";
const INSTANCE_UNIT: &str = "phone-use@";
const INSTANCE_VIEWER_UNIT: &str = "phone-use-viewer@";

/// A named instance's daemon and control page services
pub fn instance_services(name: &str) -> (Service, Service) {
    if cfg!(target_os = "macos") {
        let label = format!("{INSTANCE_LABEL}{name}");
        let viewer = format!("{label}.viewer");
        (launch_agent(&label).1, launch_agent(&viewer).1)
    } else {
        (
            Service::Systemd { unit: format!("{INSTANCE_UNIT}{name}"), ours: true },
            Service::Systemd { unit: format!("{INSTANCE_VIEWER_UNIT}{name}"), ours: true },
        )
    }
}

/// The template units every named instance shares: started only once `instance check` finds its registration (a
/// program that doesn't know the command, 0.3.2, ends with 2 there: the unit is skipped, not failed), with the
/// instance's settings read by `--instance` itself
fn instance_unit_text(exe: &str) -> String {
    format!(
        "# Written by phone-use instance add: one per named instance (phone-use@<name>).\n\
         # Settings: ~/.config/phone-use/env, then ~/.config/phone-use/instances/<name>.env\n[Unit]\n\
         Description=phone-use daemon, instance %i\nAfter=network-online.target\n\n[Service]\n\
         ExecCondition={exe} instance check %i\nExecStart={exe} --instance %i daemon\nEnvironment=MALLOC_ARENA_MAX=2\n\
         Restart=on-failure\nRestartSec=10\nTimeoutStopSec=30\n\n[Install]\nWantedBy=default.target\n",
        exe = exec_path(exe)
    )
}

fn instance_viewer_unit_text(exe: &str, path: &str) -> anyhow::Result<String> {
    let path = service_path(path)?.replace('%', "%%");
    Ok(format!(
        "# Written by phone-use instance add: the control page of a named instance (phone-use-viewer@<name>)\n\
         [Unit]\nDescription=phone-use viewer, instance %i\nAfter=phone-use@%i.service\n\n[Service]\n\
         ExecCondition={exe} instance check %i\nExecStart={exe} --instance %i viewer\nEnvironment=\"PATH={path}\"\n\
         Restart=on-failure\nRestartSec=10\n\n[Install]\nWantedBy=default.target\n",
        exe = exec_path(exe)
    ))
}

/// A named instance's launch agent: the shell line stops (exit 0, launchd doesn't start it again) unless `instance
/// check` finds the registration
fn instance_plist_text(
    label: &str,
    exe: &str,
    name: &str,
    what: &str,
    path: Option<&str>,
    log: &Path,
) -> anyhow::Result<String> {
    let env = match path {
        Some(p) => format!(
            "\n  <key>EnvironmentVariables</key>\n  <dict><key>PATH</key><string>{}</string></dict>",
            xml(service_path(p)?)
        ),
        None => String::new(),
    };
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>/bin/sh</string>
    <string>-c</string>
    <string>"{exe}" instance check {name} &gt;/dev/null 2&gt;&amp;1 || exit 0; exec "{exe}" --instance {name} {what}</string>
  </array>{env}
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>ExitTimeOut</key><integer>30</integer>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
        exe = xml(exe),
        log = xml(&log.to_string_lossy())
    ))
}

/// Whether the instance `name`'s services run `exe` (their unit or launch agent names it): an update replaces only
/// that program, and goes through only the services that run it
pub fn instance_runs(name: &str, exe: &Path) -> bool {
    let exe = exe.to_string_lossy();
    if cfg!(target_os = "macos") {
        let (daemon, viewer) = instance_services(name);
        return [(daemon, false), (viewer, true)].into_iter().all(|(s, is_viewer)| {
            let Service::Launchd { label, plist, .. } = s else { return false };
            // Fleet inventory separately rejects a loaded service with a missing file.
            if is_viewer && matches!(plist.try_exists(), Ok(false)) {
                return true;
            }
            plist::Value::from_file(plist).is_ok_and(|value| migration::validate(&value, &label, &exe).is_ok())
        });
    }
    let file = our_unit().parent().unwrap_or(Path::new("/")).join(format!("{INSTANCE_UNIT}.service"));
    std::fs::read_to_string(file).is_ok_and(|text| runs_in(&text, &exe))
}

/// Whether a named instance's unit or launch agent text starts `exe`
fn runs_in(text: &str, exe: &str) -> bool {
    text.lines().any(|l| l.strip_prefix("ExecStart=").is_some_and(|c| c.starts_with(&format!("{} ", exec_path(exe)))))
        || text.contains(&format!("exec \"{}\" --instance", xml(exe)))
}

/// Sets up and starts a named instance's daemon and control page (`instance add`). `name` is a valid instance name
/// ([`phone_use_daemon::instance::valid_name`]): nothing in it a unit or a shell line reads as its own
pub fn instance_install(name: &str) -> anyhow::Result<(Service, Service)> {
    ensure!(phone_use_daemon::instance::valid_name(name), "invalid instance name");
    let exe = stable_exe()?;
    let exe = exe.to_string_lossy();
    check_exe(&exe)?;
    let path = std::env::var("PATH").unwrap_or_default();
    let (daemon, viewer) = instance_services(name);
    if cfg!(target_os = "macos") {
        let logs = home().join("Library/Logs/phone-use");
        std::fs::create_dir_all(&logs)?;
        std::fs::create_dir_all(launch_agents())?;
        check_agent(&daemon)?;
        check_agent(&viewer)?;
        for (s, what, p) in [(&daemon, "daemon", None), (&viewer, "viewer", Some(path.as_str()))] {
            let Service::Launchd { label, plist, .. } = s else { unreachable!("launchd") };
            let log = logs.join(format!("{name}-{what}.log"));
            std::fs::write(plist, instance_plist_text(label, &exe, name, what, p, &log)?)?;
        }
    } else {
        ensure!(
            has_systemd_user(),
            "{}",
            phone_use_l10n::tr!(
                "没有可用的 systemd 用户会话，装不了实例的服务",
                "No systemd user session, so the instance's services can't be set up"
            )
        );
        let dir = our_unit().parent().unwrap_or(Path::new("/")).to_owned();
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join(format!("{INSTANCE_UNIT}.service")), instance_unit_text(&exe))?;
        std::fs::write(dir.join(format!("{INSTANCE_VIEWER_UNIT}.service")), instance_viewer_unit_text(&exe, &path)?)?;
        systemctl(&["daemon-reload"]);
    }
    start(&daemon)?;
    start(&viewer)?;
    Ok((daemon, viewer))
}

/// Stops a named instance's services and disables them; `true` once both are confirmed stopped. Their files (the
/// plists, not the templates) are removed only then
pub fn instance_stop(name: &str) -> bool {
    let (daemon, viewer) = instance_services(name);
    if check_agent(&daemon).is_err() || check_agent(&viewer).is_err() {
        return false;
    }
    for s in [&viewer, &daemon] {
        match s {
            Service::Systemd { unit, .. } => {
                systemctl(&["disable", "--now", unit]);
            }
            Service::Launchd { .. } => {
                if stop(s).is_err() {
                    return false;
                }
            }
        }
    }
    for _ in 0..50 {
        if !running(&daemon) && !running(&viewer) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    false
}

/// A named instance's service files removed, once [`instance_stop`] confirmed them stopped. The systemd templates
/// stay while other instances use them
pub fn instance_remove_files(name: &str, others_left: bool) -> anyhow::Result<()> {
    if cfg!(target_os = "macos") {
        let (daemon, viewer) = instance_services(name);
        check_agent(&daemon)?;
        check_agent(&viewer)?;
        for s in [daemon, viewer] {
            if let Service::Launchd { plist, .. } = s {
                match std::fs::remove_file(&plist) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                    _ => {}
                }
            }
        }
    } else if !others_left {
        let dir = our_unit().parent().unwrap_or(Path::new("/")).to_owned();
        for u in [INSTANCE_UNIT, INSTANCE_VIEWER_UNIT] {
            let _ = std::fs::remove_file(dir.join(format!("{u}.service")));
        }
        systemctl(&["daemon-reload"]);
    }
    Ok(())
}

/// For an update: stops the control page's service if it is running (it is an `phone-use` process holding a
/// client lease, so the update would wait for it forever) and waits until it is gone. `Some` to start it again
/// with [`resume_viewer`]
pub fn pause_viewer() -> anyhow::Result<Option<Service>> {
    let Some(s) = viewer_find_checked().map_err(anyhow::Error::msg)?.filter(running) else { return Ok(None) };
    stop(&s)?;
    for _ in 0..50 {
        if !running(&s) {
            return Ok(Some(s));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let _ = start_managed(&s);
    bail!("{}", phone_use_l10n::tr!("正忙：控制台服务没有停下", "busy: the viewer service didn't stop"))
}

/// Starts the control page's service again after [`pause_viewer`]; a failure is only reported
pub fn resume_viewer(paused: Option<Service>) {
    // started as it was, not enabled: a service the user keeps from starting at login stays that way
    if let Some(s) = paused
        && let Err(e) = start_managed(&s)
    {
        eprintln!("{e:#}");
    }
}

/// After a package manager replaced the program: a running control page service runs the new one
pub fn restart_viewer_if_running() {
    if let Some(s) = viewer_find().filter(running) {
        match restart(&s) {
            Ok(()) => println!("{}", phone_use_l10n::tr!("控制台服务已重启。", "The viewer service was restarted.")),
            Err(e) => eprintln!("{e:#}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_agents_use_our_namespace_and_upgrades_keep_the_installed_label() {
        let dir = tempfile::tempdir().unwrap();
        for suffix in ["", ".viewer", ".instance.ipad", ".instance.ipad.viewer"] {
            let current = format!("{LABEL}{suffix}");
            let legacy = format!("io.github.derrors.phone-use{suffix}");
            let resolve = || {
                let (file, service) = launch_agent_in(dir.path(), &current);
                let Service::Launchd { label, plist, ours: true } = service else { panic!() };
                assert_eq!(file, plist);
                assert_eq!(file.file_stem().unwrap(), label.as_str());
                label
            };
            assert_eq!(resolve(), current);
            std::fs::write(dir.path().join(format!("{legacy}.plist")), "").unwrap();
            assert_eq!(resolve(), legacy);
            std::fs::write(dir.path().join(format!("{current}.plist")), "").unwrap();
            assert_eq!(resolve(), current);
        }
    }

    /// `launchctl print` as macOS 27 shows it for a job with KeepAlive={SuccessfulExit:false}: running, and
    /// after the program exited with status 0 (loaded, not running, no PID)
    #[test]
    fn launchd_job_that_exited_cleanly_is_stopped() {
        let plist = Path::new("/Users/u/Library/LaunchAgents/io.github.trash-boy.phone-use.plist");
        let print = |state: &str, pid: Option<u32>| {
            let pid = pid.map(|p| format!("\tpid = {p}\n")).unwrap_or_default();
            format!(
                "gui/501/io.github.trash-boy.phone-use = {{\n\tpath = {}\n\tstate = {state}\n{pid}\tlast exit code = 0\n}}\n",
                plist.display()
            )
        };
        assert_eq!(launchd_pid(&print("running", Some(4242)), plist, false).unwrap(), Some(4242));
        assert_eq!(launchd_pid(&print("not running", None), plist, false).unwrap(), None, "exited cleanly");
        assert_eq!(launchd_pid(&print("not running", None), plist, true).unwrap(), None);
        assert!(launchd_pid(&print("spawn scheduled", None), plist, false).is_err(), "really transitioning");
        assert!(launchd_pid(&print("running", Some(1)), Path::new("/elsewhere.plist"), false).is_err());
    }

    /// A path with a space runs (quoted for systemd); one with characters systemd or the shell would read is refused
    #[test]
    fn service_program_paths() {
        assert!(check_exe("/home/u/.local/bin/phone-use").is_ok());
        assert!(check_exe("/Users/Jo Smith/.local/bin/phone-use").is_ok());
        for bad in ["/opt/$HOME/x", "/opt/`id`/x", "/opt/50%/x", "/opt/a\"b/x", "/opt/a\nb/x", "/opt/a&b/x"] {
            assert!(check_exe(bad).is_err(), "{bad:?}");
        }
        assert_eq!(exec_path("/usr/bin/x"), "/usr/bin/x");
        assert_eq!(exec_path("/Users/Jo Smith/x"), "\"/Users/Jo Smith/x\"");
        let unit = viewer_unit_text("/Users/Jo Smith/x", "/usr/bin").unwrap();
        assert!(unit.contains("ExecStart=\"/Users/Jo Smith/x\" viewer\n"), "{unit}");
    }

    #[test]
    fn the_viewer_service_runs_the_viewer_with_this_path() {
        let path = "/home/u/.local/bin:/home/u/.npm-global/bin:/usr/bin";
        let unit = viewer_unit_text("/home/u/.local/bin/phone-use", path).unwrap();
        assert!(unit.contains("ExecStart=/home/u/.local/bin/phone-use viewer\n"), "{unit}");
        assert!(unit.contains(&format!("Environment=\"PATH={path}\"\n")));
        assert!(unit.contains("EnvironmentFile=-%h/.config/phone-use/env"));
        assert!(unit.contains("After=phone-use.service"));
        assert!(
            viewer_unit_text("x", "/odd%dir:/usr/bin").unwrap().contains("PATH=/odd%%dir:/usr/bin"),
            "not a specifier"
        );
        for bad in ["/a\"b", "/a\\b", "/a$HOME", "/a\nb", "/a`b`", ""] {
            assert!(viewer_unit_text("x", bad).is_err(), "{bad:?}");
        }
        let plist = viewer_plist_text(
            VIEWER_LABEL,
            "/opt/homebrew/opt/phone-use/bin/phone-use",
            "/a&b:/usr/bin",
            Path::new("/L/viewer.log"),
        )
        .unwrap();
        assert!(plist.contains(r#"exec "/opt/homebrew/opt/phone-use/bin/phone-use" viewer</string>"#));
        assert!(plist.contains("<key>PATH</key><string>/a&amp;b:/usr/bin</string>"));
        assert!(plist.contains(&format!("<string>{VIEWER_LABEL}</string>")));
        assert!(plist::Value::from_reader_xml(plist.as_bytes()).is_ok(), "a valid plist");
    }

    /// What the service managers answer, read as running, stopped or not known
    #[test]
    fn a_manager_that_can_t_tell_isn_t_taken_for_stopped() {
        assert_eq!(systemd_state("active"), Some(true));
        assert_eq!(systemd_state("inactive"), Some(false));
        assert_eq!(systemd_state("failed"), Some(false));
        assert_eq!(systemd_state(""), None, "systemctl didn't answer");
        assert_eq!(systemd_state("unknown"), None);
        assert_eq!(launchd_state(true, "\tstate = running\n", ""), Some(true));
        assert_eq!(launchd_state(true, "\tstate = not running\n", ""), Some(false));
        assert_eq!(launchd_state(false, "", "Could not find service \"x\" in domain"), Some(false));
        assert_eq!(launchd_state(false, "", "Bootstrap failed: 5: Input/output error"), None);
        assert_eq!(launchd_state(true, "\tstate = spawn scheduled\n", ""), None, "a state not known");
        assert_eq!(launchd_state(true, "no state here", ""), None);
    }

    /// A named instance's units and agents: started only once `instance check` passes, as that instance, with the
    /// labels apart from the default instance's
    #[test]
    fn a_named_instance_s_services() {
        let unit = instance_unit_text("/usr/bin/phone-use");
        assert!(unit.contains("ExecCondition=/usr/bin/phone-use instance check %i\n"), "{unit}");
        assert!(unit.contains("ExecStart=/usr/bin/phone-use --instance %i daemon\n"), "{unit}");
        assert!(!unit.contains("EnvironmentFile"), "the instance's own settings are read by --instance");
        let viewer = instance_viewer_unit_text("/opt/i c/phone-use", "/usr/bin:/x%y").unwrap();
        assert!(viewer.contains("ExecStart=\"/opt/i c/phone-use\" --instance %i viewer\n"), "{viewer}");
        assert!(viewer.contains("PATH=/usr/bin:/x%%y"), "{viewer}");
        let plist = instance_plist_text(
            &format!("{INSTANCE_LABEL}ipad"),
            "/b/phone-use",
            "ipad",
            "daemon",
            None,
            Path::new("/l/ipad.log"),
        )
        .unwrap();
        assert!(plist.contains("<string>io.github.trash-boy.phone-use.instance.ipad</string>"));
        assert!(plist.contains(r#""/b/phone-use" instance check ipad &gt;/dev/null 2&gt;&amp;1 || exit 0; exec "/b/phone-use" --instance ipad daemon"#), "{plist}");
        let v = instance_plist_text(
            &format!("{INSTANCE_LABEL}ipad.viewer"),
            "/b/phone-use",
            "ipad",
            "viewer",
            Some("/usr/bin"),
            Path::new("/l/v.log"),
        )
        .unwrap();
        assert!(v.contains("instance.ipad.viewer</string>") && v.contains("<key>PATH</key>"));
        plist::Value::from_reader_xml(plist.as_bytes()).unwrap();
        // which program they run: what an update goes by
        assert!(runs_in(&unit, "/usr/bin/phone-use") && !runs_in(&unit, "/opt/other/phone-use"));
        assert!(runs_in(&viewer, "/opt/i c/phone-use"));
        assert!(runs_in(&plist, "/b/phone-use") && !runs_in(&plist, "/b/iphone"));
    }

    #[test]
    fn homebrew_paths_use_the_opt_link() {
        assert_eq!(
            stable_path(Path::new("/opt/homebrew/Cellar/phone-use/0.1.5/bin/phone-use")),
            PathBuf::from("/opt/homebrew/opt/phone-use/bin/phone-use")
        );
        assert_eq!(
            stable_path(Path::new("/home/linuxbrew/.linuxbrew/Cellar/phone-use/0.2.0/bin/phone-use")),
            PathBuf::from("/home/linuxbrew/.linuxbrew/opt/phone-use/bin/phone-use")
        );
        assert_eq!(stable_path(Path::new("/usr/bin/phone-use")), PathBuf::from("/usr/bin/phone-use"));
    }
}
