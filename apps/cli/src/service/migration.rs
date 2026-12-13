//! Explicit, all-or-nothing launchd label migration. Never invoked by installation or update.
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use phone_use_daemon::instance;
use plist::Value;

use super::{LABEL, LEGACY_LABEL, launch_agents, launchd_pid, launchd_print, stable_exe, uid};

pub(super) const BACKUP: &str = ".phone-use-migration";

pub(super) fn require_absent(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
        Ok(_) => bail!("conflicting file or unfinished migration at {}", path.display()),
    }
}

pub(super) struct Definition {
    command: String,
    instance: String,
    viewer: bool,
}

/// The only mutable field is Label. Match complete argument vectors, including both
/// occurrences of the executable in the instance registration guard.
pub(super) fn validate(value: &Value, label: &str, exe: &str) -> Result<Definition> {
    let dict = value.as_dictionary().context("invalid plist")?;
    ensure!(dict.get("Label").and_then(Value::as_string) == Some(label), "incorrect Label");
    ensure!(!dict.contains_key("Program") && !dict.contains_key("BundleProgram"), "program override");
    let args = dict.get("ProgramArguments").and_then(Value::as_array).context("missing ProgramArguments")?;
    let suffix = label.strip_prefix(LEGACY_LABEL).or_else(|| label.strip_prefix(LABEL)).context("unknown label")?;
    // Parse the instance namespace first. In `.instance.viewer`, `viewer`
    // is the legal instance name of a daemon, not the Viewer role.
    let (name, viewer) = match suffix {
        "" | ".viewer" => (instance::DEFAULT, !suffix.is_empty()),
        _ => {
            let tail = suffix.strip_prefix(".instance.").context("invalid instance label")?;
            let (name, viewer) = tail.strip_suffix(".viewer").map_or((tail, false), |n| (n, true));
            ensure!(instance::valid_name(name), "invalid instance label");
            (name, viewer)
        }
    };
    let role = if viewer { "viewer" } else { "daemon" };
    let definition = |command| Definition { command, instance: name.to_owned(), viewer };
    let (command, script) = if name == instance::DEFAULT {
        let command = format!("{exe} {role}");
        if args.iter().map(Value::as_string).eq([Some(exe), Some(role)]) {
            return Ok(definition(command));
        }
        (
            command,
            format!(r#"set -a; f="$HOME/.config/phone-use/env"; [ -f "$f" ] && . "$f"; set +a; exec "{exe}" {role}"#),
        )
    } else {
        (
            format!("{exe} --instance {name} {role}"),
            format!(
                r#""{exe}" instance check {name} >/dev/null 2>&1 || exit 0; exec "{exe}" --instance {name} {role}"#
            ),
        )
    };
    super::check_exe(exe)?;
    ensure!(
        args.iter().map(Value::as_string).eq([Some("/bin/sh"), Some("-c"), Some(&script)]),
        "not managed by this executable"
    );
    Ok(definition(command))
}

/// Capture the endpoints under the registry lock, before changing any label.
#[derive(Clone)]
struct Target {
    name: String,
    id: String,
    socket: PathBuf,
    root: PathBuf,
    port: u16,
}

impl Target {
    fn resolve(name: &str, socket: &Path, root: &Path) -> Result<Self> {
        let (socket, id, port) = if name == instance::DEFAULT {
            let port = std::env::var(phone_use_daemon::protocol::env::VIEWER_PORT)
                .ok()
                .and_then(|p| p.parse().ok())
                .unwrap_or(8200);
            (socket.to_owned(), instance::DEFAULT_ID.to_owned(), port)
        } else {
            let reg = instance::read(&instance::registry_dir()?, name)?.context("unregistered instance")?;
            (reg.managed.socket, reg.managed.id, reg.managed.port)
        };
        Ok(Self { name: name.into(), id, socket, root: root.to_owned(), port })
    }

    fn check_viewer(&self, ctl: &impl Manager) -> Result<()> {
        ensure!(
            ctl.viewer_identity(self.port).is_some_and(|(name, id)| name == self.name && id == self.id),
            "cannot verify Viewer identity for {} on port {}",
            self.name,
            self.port
        );
        Ok(())
    }

    fn check_daemon(&self, snapshot: &phone_use_daemon::Snapshot, pid: Option<u32>) -> Result<()> {
        ensure!(
            snapshot.pid.is_some_and(|p| p > 0 && pid.is_none_or(|expected| expected == p))
                && snapshot.instance.as_ref().is_some_and(|i| {
                    i.name == self.name && i.id == self.id && i.socket == self.socket && i.root == self.root
                }),
            "cannot verify daemon identity for {} on {}",
            self.name,
            self.socket.display()
        );
        Ok(())
    }
}

trait Manager {
    fn snapshot(&self, socket: &Path) -> Result<phone_use_daemon::Snapshot>;
    fn tasks(&self, socket: &Path) -> Result<Vec<phone_use_daemon::protocol::TaskInfo>, String>;
    fn viewer_identity(&self, port: u16) -> Option<(String, String)>;
    fn loaded_labels(&self) -> Result<Vec<String>>;
    fn print(&self, label: &str) -> Result<Option<String>>;
    fn check_enabled(&self, labels: &[&str]) -> Result<()>;
    fn owns_pid(&self, pid: u32, command: &str) -> bool;
    fn bootout(&self, label: &str) -> Result<()>;
    fn bootstrap(&self, path: &Path) -> Result<()>;
    fn exited(&self, pid: u32) -> bool;
    fn pause(&self) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

struct Launchd {
    #[cfg(target_os = "macos")]
    exe: PathBuf,
}
impl Manager for Launchd {
    fn snapshot(&self, socket: &Path) -> Result<phone_use_daemon::Snapshot> {
        tokio::runtime::Handle::current().block_on(async {
            tokio::time::timeout(Duration::from_secs(3), crate::client::snapshot(socket))
                .await
                .with_context(|| format!("no daemon response on {}", socket.display()))?
        })
    }

    fn tasks(&self, socket: &Path) -> Result<Vec<phone_use_daemon::protocol::TaskInfo>, String> {
        tokio::runtime::Handle::current().block_on(phone_use_daemon::protocol::task_list(socket))
    }

    fn viewer_identity(&self, port: u16) -> Option<(String, String)> {
        tokio::runtime::Handle::current().block_on(crate::update::viewer_identity(port))
    }

    fn loaded_labels(&self) -> Result<Vec<String>> {
        let out = Command::new("launchctl").arg("list").env("LC_ALL", "C").output()?;
        let mut lines = std::str::from_utf8(&out.stdout)?.lines();
        ensure!(
            out.status.success() && lines.next().is_some_and(|s| s.split_whitespace().eq(["PID", "Status", "Label"])),
            "cannot list launchd jobs"
        );
        Ok(lines.filter_map(|line| line.split_whitespace().nth(2).map(str::to_owned)).collect())
    }

    fn print(&self, label: &str) -> Result<Option<String>> {
        launchd_print(label)
    }

    fn check_enabled(&self, labels: &[&str]) -> Result<()> {
        let out = Command::new("launchctl")
            .args(["print-disabled", &format!("gui/{}", uid())])
            .env("LC_ALL", "C")
            .output()?;
        let info = std::str::from_utf8(&out.stdout)?;
        ensure!(out.status.success() && info.contains("disabled services = {"), "cannot check launchd overrides");
        for label in labels {
            // Overrides are keyed by label and would silently be lost on rename.
            ensure!(!info.contains(&format!("\"{label}\"")), "launchd override for {label}");
        }
        Ok(())
    }

    fn owns_pid(&self, pid: u32, command: &str) -> bool {
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::ffi::OsStrExt;
            let mut buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
            // argv[0] alone does not prove which executable launchd is running.
            let n = unsafe { libc::proc_pidpath(pid as i32, buf.as_mut_ptr().cast(), buf.len() as u32) };
            if n <= 0 {
                return false;
            }
            let path = Path::new(std::ffi::OsStr::from_bytes(&buf[..n as usize]));
            let (Ok(actual), Ok(expected)) = (path.metadata(), self.exe.metadata()) else { return false };
            if (actual.dev(), actual.ino()) != (expected.dev(), expected.ino()) {
                return false;
            }
        }
        Command::new("/bin/ps")
            .args(["-ww", "-p", &pid.to_string(), "-o", "args="])
            .output()
            .is_ok_and(|out| out.status.success() && String::from_utf8_lossy(&out.stdout).trim_end() == command)
    }

    fn bootout(&self, label: &str) -> Result<()> {
        let status = Command::new("launchctl").args(["bootout", &format!("gui/{}/{label}", uid())]).status()?;
        ensure!(status.success(), "bootout failed for {label}");
        Ok(())
    }

    fn bootstrap(&self, path: &Path) -> Result<()> {
        let status = Command::new("launchctl").args(["bootstrap", &format!("gui/{}", uid())]).arg(path).status()?;
        ensure!(status.success(), "bootstrap failed for {}", path.display());
        Ok(())
    }

    fn exited(&self, pid: u32) -> bool {
        // Signal zero only checks existence. Permission errors are inconclusive.
        unsafe { libc::kill(pid as i32, 0) < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) }
    }
}

struct Agent {
    label: String,
    path: PathBuf,
}

impl Agent {
    fn new(dir: &Path, label: String) -> Self {
        Self { path: dir.join(format!("{label}.plist")), label }
    }

    fn absent(&self, ctl: &impl Manager) -> Result<()> {
        require_absent(&self.path)?;
        ensure!(ctl.print(&self.label)?.is_none(), "{} is already loaded", self.label);
        Ok(())
    }

    fn running(&self, ctl: &impl Manager, command: &str) -> Result<Option<u32>> {
        let Some(info) = ctl.print(&self.label)? else { return Ok(None) };
        // Bootstrapping a loaded-but-idle job could start a deliberately stopped service.
        let pid = launchd_pid(&info, &self.path, false)?.context("loaded but idle, unload before migration")?;
        ensure!(pid > 0 && pid <= i32::MAX as u32 && ctl.owns_pid(pid, command), "unexpected service process");
        Ok(Some(pid))
    }

    fn wait_stopped(&self, ctl: &impl Manager, pid: Option<u32>) -> Result<()> {
        for _ in 0..320 {
            if ctl.print(&self.label)?.is_none() && pid.is_none_or(|p| ctl.exited(p)) {
                return Ok(());
            }
            ctl.pause();
        }
        bail!("cannot confirm exit of {}", self.label)
    }

    fn start(&self, ctl: &impl Manager, command: &str) -> Result<u32> {
        ctl.bootstrap(&self.path)?;
        for _ in 0..100 {
            if let Ok(Some(pid)) = self.running(ctl, command) {
                ctl.pause();
                ensure!(self.running(ctl, command)? == Some(pid), "{} restarted or exited", self.label);
                return Ok(pid);
            }
            ctl.pause();
        }
        bail!("cannot confirm startup of {}", self.label)
    }
}

struct Change {
    old: Agent,
    new: Agent,
    definition: Definition,
    pid: Option<u32>,
    target: Option<Target>,
    original: Vec<u8>,
    replacement: Vec<u8>,
    mode: u32,
    stopping: bool,
    removed: bool,
    published: bool,
    starting: bool,
    new_pid: Option<u32>,
}

fn trusted(meta: &fs::Metadata) -> bool {
    meta.uid() == uid() && meta.mode() & 0o022 == 0
}

fn plan(ctl: &impl Manager, dir: &Path, exe: &str) -> Result<Vec<Change>> {
    require_absent(&dir.join(BACKUP))?;
    let meta = match dir.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vec![]),
        result => result?,
    };
    ensure!(meta.is_dir() && trusted(&meta), "untrusted LaunchAgents directory");
    let mut changes = vec![];
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let Some(label) = path.file_name().and_then(|s| s.to_str()).and_then(|s| s.strip_suffix(".plist")) else {
            continue;
        };
        if label != LEGACY_LABEL && !label.starts_with(&format!("{LEGACY_LABEL}.")) {
            continue;
        }
        let old = Agent::new(dir, label.into());
        let new = Agent::new(dir, label.replacen(LEGACY_LABEL, LABEL, 1));
        new.absent(ctl)?;
        if label == LEGACY_LABEL {
            for brew in ["homebrew.mxcl.phone-use", "sh.brew.phone-use"] {
                Agent::new(dir, brew.into()).absent(ctl)?;
            }
        }
        let meta = path.symlink_metadata()?;
        ensure!(meta.is_file() && trusted(&meta) && meta.nlink() == 1, "untrusted agent {label}");
        let original = fs::read(&path)?;
        let mut value = Value::from_reader(std::io::Cursor::new(&original)).with_context(|| label.to_owned())?;
        let definition = validate(&value, label, exe).with_context(|| label.to_owned())?;
        let pid = old.running(ctl, &definition.command).with_context(|| label.to_owned())?;
        value.as_dictionary_mut().unwrap().insert("Label".into(), Value::String(new.label.clone()));
        let mut replacement = vec![];
        value.to_writer_xml(&mut replacement)?;
        ensure!(Value::from_reader_xml(replacement.as_slice())? == value, "cannot preserve settings of {label}");
        changes.push(Change {
            old,
            new,
            pid,
            target: None,
            definition,
            original,
            replacement,
            mode: meta.mode() & 0o777,
            stopping: false,
            removed: false,
            published: false,
            starting: false,
            new_pid: None,
        });
    }
    // A removed plist may still have a running job. Enumerate to catch orphaned
    // named instances, whose names cannot be inferred from the remaining files.
    for label in ctl.loaded_labels()? {
        if label == LEGACY_LABEL || label.starts_with(&format!("{LEGACY_LABEL}.")) {
            ensure!(changes.iter().any(|c| c.old.label == label && c.pid.is_some()), "unaccounted launchd job {label}");
        }
    }
    changes.sort_by(|a, b| a.old.label.cmp(&b.old.label));
    if !changes.is_empty() {
        let labels = changes.iter().flat_map(|c| [c.old.label.as_str(), c.new.label.as_str()]).collect::<Vec<_>>();
        ctl.check_enabled(&labels)?;
    }
    Ok(changes)
}

impl Change {
    // The endpoint can come up after launchd reports a running process. Never
    // accept an answer if that process changed while the probe was in flight.
    fn wait_ready(&self, ctl: &impl Manager, agent: &Agent, pid: Option<u32>) -> Result<()> {
        let unchanged = || {
            ensure!(agent.running(ctl, &self.definition.command)? == pid, "{} changed during migration", agent.label);
            Ok(())
        };
        let Some(pid) = pid else { return unchanged() };
        let target = self.target.as_ref().context("missing preflight identity")?;
        let probe = || {
            if self.definition.viewer {
                target.check_viewer(ctl)
            } else {
                target.check_daemon(&ctl.snapshot(&target.socket)?, Some(pid))
            }
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut attempts = 0;
        loop {
            unchanged()?;
            attempts += 1;
            match probe() {
                Ok(()) => return unchanged(),
                Err(e) if attempts >= 100 || Instant::now() >= deadline => {
                    return Err(e).with_context(|| format!("{} did not become ready", agent.label));
                }
                Err(_) => ctl.pause(),
            }
        }
    }

    fn stage(&self, backup: &Path) -> Result<()> {
        fs::hard_link(&self.old.path, backup.join(&self.old.label))?;
        let mut file = File::create_new(backup.join(&self.new.label))?;
        file.write_all(&self.replacement)?;
        file.set_permissions(fs::Permissions::from_mode(self.mode))?;
        file.sync_all()?;
        Ok(())
    }

    fn verify(&self, agent: &Agent, backup: &Path, bytes: &[u8]) -> Result<()> {
        let m = agent.path.symlink_metadata()?;
        let staged = backup.join(&agent.label).symlink_metadata()?;
        ensure!(
            m.is_file()
                && m.dev() == staged.dev()
                && m.ino() == staged.ino()
                && m.uid() == uid()
                && m.mode() & 0o777 == self.mode
                && fs::read(&agent.path)? == bytes,
            "{} changed during migration",
            agent.label
        );
        Ok(())
    }

    fn apply(&mut self, ctl: &impl Manager, backup: &Path) -> Result<()> {
        self.verify(&self.old, backup, &self.original)?;
        self.new.absent(ctl)?;
        ensure!(self.old.running(ctl, &self.definition.command)? == self.pid, "service state changed");
        if self.pid.is_some() {
            self.stopping = true;
            ctl.bootout(&self.old.label)?;
            self.old.wait_stopped(ctl, self.pid)?;
        }
        self.verify(&self.old, backup, &self.original)?;
        fs::remove_file(&self.old.path)?;
        self.removed = true;
        // Atomic no-clobber publication. Only one .plist exists at a time.
        fs::hard_link(backup.join(&self.new.label), &self.new.path)?;
        self.published = true;
        self.verify(&self.new, backup, &self.replacement)?;
        self.old.absent(ctl)?;
        ensure!(ctl.print(&self.new.label)?.is_none(), "new label appeared during migration");
        if self.pid.is_some() {
            self.starting = true;
            self.new_pid = Some(self.new.start(ctl, &self.definition.command)?);
            self.wait_ready(ctl, &self.new, self.new_pid)?;
        }
        Ok(())
    }

    fn rollback(&self, ctl: &impl Manager, backup: &Path) -> Result<Option<u32>> {
        if self.published {
            self.verify(&self.new, backup, &self.replacement)?;
            if let Some(info) = ctl.print(&self.new.label)? {
                ensure!(self.starting, "unexpected new job");
                let pid = launchd_pid(&info, &self.new.path, true)?;
                ensure!(
                    pid.is_none_or(|p| p > 0 && p <= i32::MAX as u32 && ctl.owns_pid(p, &self.definition.command)),
                    "unexpected new process"
                );
                ctl.bootout(&self.new.label)?;
                self.new.wait_stopped(ctl, pid)?;
            }
            if self.new_pid.is_some() {
                self.new.wait_stopped(ctl, self.new_pid)?;
            }
            self.verify(&self.new, backup, &self.replacement)?;
            fs::remove_file(&self.new.path)?;
        }
        self.new.absent(ctl)?;
        if self.removed {
            fs::hard_link(backup.join(&self.old.label), &self.old.path)?;
        }
        self.verify(&self.old, backup, &self.original)?;
        if self.pid.is_some() && self.old.running(ctl, &self.definition.command)?.is_none() {
            self.old.wait_stopped(ctl, self.pid)?;
            return self.old.start(ctl, &self.definition.command).map(Some);
        }
        Ok(self.pid)
    }
}

fn apply(ctl: &impl Manager, dir: &Path, changes: &mut [Change]) -> Result<()> {
    ensure!(changes.iter().all(|c| c.pid.is_none() || c.target.is_some()), "missing preflight identity");
    let backup = tempfile::Builder::new()
        .prefix(BACKUP)
        .rand_bytes(0)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(dir)?;
    for change in changes.iter() {
        change.stage(backup.path())?;
    }
    let result = changes.iter_mut().try_for_each(|c| c.apply(ctl, backup.path())).and_then(|()| {
        for change in changes.iter() {
            change.old.absent(ctl)?;
            change.verify(&change.new, backup.path(), &change.replacement)?;
            change.wait_ready(ctl, &change.new, change.new_pid)?;
        }
        Ok(())
    });
    if let Err(error) = result {
        let mut failures = vec![];
        let mut restored = vec![];
        // Leave jobs untouched if an external change raced with preflight.
        for change in changes.iter().rev().filter(|c| c.stopping || c.removed) {
            match change.rollback(ctl, backup.path()) {
                Ok(pid) => restored.push((change, pid)),
                Err(e) => failures.push(format!("{}: {e:#}", change.old.label)),
            }
        }
        // Reverse order can bring a Viewer back before its daemon. Check the
        // restored endpoints only once all the original jobs are back in place.
        for (change, pid) in restored {
            if let Err(e) = change.wait_ready(ctl, &change.old, pid) {
                failures.push(format!("{}: {e:#}", change.old.label));
            }
        }
        if !failures.is_empty() {
            bail!(
                "{error:#}. Rollback incomplete ({}). Originals retained at {}",
                failures.join(", "),
                backup.keep().display()
            );
        }
        return Err(error.context("launchd migration rolled back"));
    }
    backup.close()?;
    Ok(())
}

fn check_idle(opening: usize, tasks: Result<Vec<phone_use_daemon::protocol::TaskInfo>, String>) -> Result<()> {
    ensure!(opening == 0, "a task is being opened");
    let tasks = tasks.map_err(anyhow::Error::msg).context("cannot list tasks")?;
    ensure!(
        tasks.iter().all(|task| matches!(
            task.state.as_str(),
            "completed" | "failed" | "cancelled" | "rejected" | "abandoned" | "interrupted"
        )),
        "active task or unknown task state"
    );
    Ok(())
}

/// The registry lock excludes the updater. Use the daemon's existing admission
/// barrier before reading task_opening and the task list. Never replace another intent.
fn hold_tasks(
    ctl: &impl Manager,
    changes: &mut [Change],
    socket: &Path,
    data_dir: &Path,
) -> Result<Option<tempfile::NamedTempFile>> {
    if changes.iter().all(|c| c.pid.is_none()) {
        return Ok(None);
    }
    let cfg = phone_use_daemon::Config::from_env(data_dir);
    instance::check_anchor(&cfg.root).map_err(anyhow::Error::msg)?;
    let barrier = tempfile::Builder::new()
        .prefix("update-intent")
        .rand_bytes(0)
        .tempfile_in(&cfg.root)
        .context("cannot block new tasks, check for pending updates")?;
    preflight(ctl, changes, |name| Target::resolve(name, socket, &cfg.root))?;
    Ok(Some(barrier))
}

fn preflight(ctl: &impl Manager, changes: &mut [Change], resolve: impl Fn(&str) -> Result<Target>) -> Result<()> {
    let mut affected = std::collections::BTreeMap::new();
    for change in changes.iter_mut().filter(|c| c.pid.is_some()) {
        affected.entry(change.definition.instance.clone()).or_insert_with(Vec::new).push(change);
    }
    for (name, roles) in affected {
        let target = resolve(&name)?;
        let mut daemon_pid = None;
        for change in roles {
            change.target = Some(target.clone());
            if change.definition.viewer {
                target.check_viewer(ctl)?;
            } else {
                daemon_pid = change.pid;
            }
        }
        // A Viewer can be the only legacy job. Still check the daemon for active tasks.
        let snapshot = ctl.snapshot(&target.socket)?;
        target.check_daemon(&snapshot, daemon_pid)?;
        check_idle(snapshot.task_opening, ctl.tasks(&target.socket))
            .with_context(|| format!("cannot confirm {name} is idle"))?;
    }
    Ok(())
}

pub(crate) async fn run(
    execute: bool,
    installed_binary: Option<PathBuf>,
    socket: &Path,
    data_dir: &Path,
) -> Result<()> {
    ensure!(cfg!(target_os = "macos"), "launchd migration requires macOS");
    // Keep launchctl, filesystem operations, polling and the lifetime of both
    // locks on one blocking worker. Only socket/HTTP I/O re-enters the runtime.
    let (socket, data_dir) = (socket.to_owned(), data_dir.to_owned());
    tokio::task::spawn_blocking(move || migrate(execute, installed_binary, &socket, &data_dir)).await?
}

fn migrate(execute: bool, installed_binary: Option<PathBuf>, socket: &Path, data_dir: &Path) -> Result<()> {
    let dir = launch_agents();
    let exe = match installed_binary {
        Some(path) => {
            ensure!(
                !execute && path.is_absolute() && path.is_file(),
                "--installed-binary requires an absolute file path and preview mode"
            );
            path
        }
        None => stable_exe()?,
    };
    let _locks = if execute {
        let parent = exe.parent().context("invalid executable path")?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(parent.join(".phone-use-update.lock"))?;
        let meta = lock.metadata()?;
        ensure!(trusted(&meta) && meta.is_file() && meta.mode() & 0o077 == 0, "invalid update lock");
        lock.try_lock().context("installation or update in progress")?;
        require_absent(&parent.join(".phone-use-update/transaction.json"))?;
        Some((lock, instance::lock_registry(&instance::registry_dir()?, Duration::ZERO)?))
    } else {
        None
    };
    let ctl = Launchd {
        #[cfg(target_os = "macos")]
        exe: exe.clone(),
    };
    let mut changes = plan(&ctl, &dir, exe.to_str().context("invalid executable path")?)?;
    if changes.is_empty() {
        println!("{}", phone_use_l10n::tr!("没有需要迁移的旧标签", "No legacy launch agents to migrate"));
        return Ok(());
    }
    for change in &changes {
        let action = if change.pid.is_some() {
            phone_use_l10n::tr!("重启", "restart")
        } else {
            phone_use_l10n::tr!("保持停止", "keep stopped")
        };
        println!("{} -> {} ({action})", change.old.label, change.new.label);
    }
    if execute {
        let _barrier = hold_tasks(&ctl, &mut changes, socket, data_dir)?;
        apply(&ctl, &dir, &mut changes)?;
        println!("{}", phone_use_l10n::tr!("launchd 标签已迁移", "Migrated launchd labels"));
    } else {
        println!(
            "{}",
            phone_use_l10n::tr!(
                "仅预览。执行迁移请运行 phone-use service migrate-launchd --apply",
                "Preview only. Run phone-use service migrate-launchd --apply to migrate"
            )
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
