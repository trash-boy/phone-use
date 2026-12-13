use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::os::unix::fs::symlink;

use super::*;
use crate::service::{instance_plist_text, viewer_plist_text};

const EXE: &str = "/custom path/phone-use";

#[derive(Default)]
struct Fake {
    jobs: RefCell<BTreeMap<String, String>>,
    calls: RefCell<Vec<String>>,
    probes: RefCell<Vec<String>>,
    fail_probe: String,
    fail_after: usize,
    delays: Cell<usize>,
    fail_start: String,
    fail_stop: String,
    lingering: bool,
    disabled: bool,
}

fn target(name: &str) -> Result<Target> {
    let (id, port) = match name {
        instance::DEFAULT => (instance::DEFAULT_ID, 9123),
        "ipad" => ("abcd", 9345),
        _ => bail!("unknown instance"),
    };
    Ok(Target { name: name.into(), id: id.into(), socket: format!("/{name}.sock").into(), root: "/r".into(), port })
}

impl Fake {
    fn load(&self, path: &Path) {
        let label = path.file_stem().unwrap().to_str().unwrap();
        let pid = if label.starts_with(LABEL) { 2345 } else { 1234 };
        self.jobs
            .borrow_mut()
            .insert(label.into(), format!("\tpath = {}\n\tstate = running\n\tpid = {pid}\n", path.display()));
    }

    fn prepared(&self, dir: &Path) -> Vec<Change> {
        let mut changes = plan(self, dir, EXE).unwrap();
        preflight(self, &mut changes, target).unwrap();
        changes
    }

    fn answer(&self, suffix: &str) -> Result<u32> {
        let new = format!("{LABEL}{suffix}");
        let (label, pid) =
            if self.jobs.borrow().contains_key(&new) { (new, 2345) } else { (format!("{LEGACY_LABEL}{suffix}"), 1234) };
        let mut probes = self.probes.borrow_mut();
        probes.push(label.clone());
        if pid == 2345 && self.delays.get() > 0 {
            self.delays.set(self.delays.get() - 1);
            bail!("not listening yet");
        }
        if label == self.fail_probe && probes.iter().filter(|l| **l == label).count() > self.fail_after {
            return Ok(999);
        }
        Ok(pid)
    }
}

impl Manager for Fake {
    fn snapshot(&self, socket: &Path) -> Result<phone_use_daemon::Snapshot> {
        let (suffix, name) = match socket.to_str().unwrap() {
            "/default.sock" => ("", instance::DEFAULT),
            "/ipad.sock" => (".instance.ipad", "ipad"),
            _ => panic!("unexpected socket"),
        };
        let pid = self.answer(suffix)?;
        Ok(serde_json::from_value(serde_json::json!({
            "pid": pid, "state": {"state": "ready"}, "device": null, "persisted": {},
            "auto_unlock": false, "unlock_disabled": false, "notify_configured": false, "log_tail": [],
            "instance": {"name": name, "id": target(name)?.id, "data_dir": "/d", "root": "/r", "socket": socket,
                "boot_id": "b", "selection_generation": 0},
        }))?)
    }
    fn tasks(&self, _: &Path) -> Result<Vec<phone_use_daemon::protocol::TaskInfo>, String> {
        Ok(vec![])
    }
    fn viewer_identity(&self, port: u16) -> Option<(String, String)> {
        let (suffix, name) = match port {
            9123 => (".viewer", instance::DEFAULT),
            9345 => (".instance.ipad.viewer", "ipad"),
            _ => panic!("unexpected port"),
        };
        let pid = self.answer(suffix).ok()?;
        let id = if pid == 999 { "other".into() } else { target(name).unwrap().id };
        Some((name.into(), id))
    }
    fn loaded_labels(&self) -> Result<Vec<String>> {
        Ok(self.jobs.borrow().keys().cloned().collect())
    }
    fn print(&self, label: &str) -> Result<Option<String>> {
        Ok(self.jobs.borrow().get(label).cloned())
    }
    fn check_enabled(&self, _: &[&str]) -> Result<()> {
        ensure!(!self.disabled, "disabled");
        Ok(())
    }
    fn owns_pid(&self, pid: u32, _: &str) -> bool {
        matches!(pid, 1234 | 2345)
    }
    fn exited(&self, _: u32) -> bool {
        !self.lingering
    }
    fn pause(&self) {}
    fn bootout(&self, label: &str) -> Result<()> {
        self.calls.borrow_mut().push(format!("stop {label}"));
        ensure!(label != self.fail_stop, "bootout error");
        self.jobs.borrow_mut().remove(label);
        Ok(())
    }
    fn bootstrap(&self, path: &Path) -> Result<()> {
        let label = path.file_stem().unwrap().to_str().unwrap();
        let peer = if label.starts_with(LABEL) {
            label.replacen(LABEL, LEGACY_LABEL, 1)
        } else {
            label.replacen(LEGACY_LABEL, LABEL, 1)
        };
        assert!(!self.jobs.borrow().contains_key(&peer), "two jobs for one service");
        assert!(!path.with_file_name(format!("{peer}.plist")).exists());
        self.calls.borrow_mut().push(format!("start {label}"));
        self.load(path); // a failed bootstrap can still have loaded the job
        ensure!(label != self.fail_start, "bootstrap error");
        Ok(())
    }
}

fn fixture(dir: &Path, suffix: &str) -> PathBuf {
    let label = format!("{LEGACY_LABEL}{suffix}");
    let path = dir.join(format!("{label}.plist"));
    let log = Path::new("/tmp/my log & test");
    let text = match suffix {
        "" => format!(
            r#"<plist version="1.0"><dict><key>Label</key><string>{label}</string><key>ProgramArguments</key><array><string>{EXE}</string><string>daemon</string></array><key>Custom</key><string>{label}</string></dict></plist>"#
        ),
        ".viewer" => viewer_plist_text(&label, EXE, "/bin:/custom/path", log).unwrap(),
        _ => instance_plist_text(
            &label,
            EXE,
            "ipad",
            if suffix.ends_with(".viewer") { "viewer" } else { "daemon" },
            Some("/usr/bin"),
            log,
        )
        .unwrap(),
    };
    fs::write(&path, text).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    path
}

#[test]
fn viewer_as_an_instance_name_keeps_distinct_daemon_and_viewer_roles() {
    let tmp = tempfile::tempdir().unwrap();
    let ctl = Fake::default();
    for (suffix, role) in [(".instance.viewer", "daemon"), (".instance.viewer.viewer", "viewer")] {
        let label = format!("{LEGACY_LABEL}{suffix}");
        let path = tmp.path().join(format!("{label}.plist"));
        let text = instance_plist_text(&label, EXE, "viewer", role, Some("/usr/bin"), Path::new("/tmp/log")).unwrap();
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut changes = plan(&ctl, tmp.path(), EXE).unwrap();
    assert_eq!(changes.len(), 2);
    assert!(changes.iter().all(|c| c.definition.instance == "viewer"));
    assert!(!changes[0].definition.viewer);
    assert!(changes[1].definition.viewer);
    apply(&ctl, tmp.path(), &mut changes).unwrap();
    assert!(ctl.calls.borrow().is_empty(), "stopped services must stay stopped");
}

#[test]
fn preview_is_default_and_override_cannot_be_used_to_write() {
    use crate::{Cli, Command, ServiceAction};
    use clap::Parser;
    let mut args = vec!["phone-use", "service", "migrate-launchd"];
    let cli = Cli::try_parse_from(&args).unwrap();
    assert!(matches!(
        cli.command,
        Some(Command::Service { action: ServiceAction::MigrateLaunchd { apply: false, .. } })
    ));
    args.extend(["--installed-binary", EXE]);
    assert!(Cli::try_parse_from(&args).is_ok());
    args.push("--apply");
    assert!(Cli::try_parse_from(&args).is_err());
}

#[test]
fn only_confirmed_idle_services_can_be_interrupted() {
    assert!(check_idle(0, Ok(vec![])).is_ok());
    assert!(check_idle(1, Ok(vec![])).is_err());
    assert!(check_idle(0, Err("timeout".into())).is_err());
    for state in ["running", "paused", "waiting", "takeover", "unknown", "completed"] {
        let task = serde_json::from_value(serde_json::json!({
            "id":"a", "title":"t", "owner":"o", "udid":"u", "state": state, "started":0
        }))
        .unwrap();
        assert_eq!(check_idle(0, Ok(vec![task])).is_ok(), state == "completed");
    }
}

#[test]
fn orphaned_job_and_external_stop_block_changes() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let ctl = Fake::default();
    ctl.load(&fixture(dir, ""));
    let orphan = format!("{LEGACY_LABEL}.instance.missing");
    ctl.load(&dir.join(format!("{orphan}.plist")));
    assert!(plan(&ctl, dir, EXE).is_err());
    ctl.jobs.borrow_mut().remove(&orphan);
    let mut changes = ctl.prepared(dir);
    ctl.jobs.borrow_mut().clear();
    assert!(apply(&ctl, dir, &mut changes).is_err());
    assert!(ctl.calls.borrow().is_empty());
    assert!(!dir.join(BACKUP).exists());
}

#[test]
fn preview_then_migrate_each_role_preserving_all_settings_and_runtime_state() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let ctl = Fake::default();
    for suffix in ["", ".viewer", ".instance.ipad", ".instance.ipad.viewer"] {
        let old = fixture(dir, suffix);
        if !suffix.ends_with(".viewer") {
            ctl.load(&old);
        }
    }
    let mut changes = plan(&ctl, dir, EXE).unwrap();
    assert_eq!(changes.len(), 4);
    assert!(ctl.calls.borrow().is_empty());
    assert!(ctl.probes.borrow().is_empty());
    assert_eq!(fs::read_dir(dir).unwrap().count(), 4);
    assert!(changes.iter().all(|c| c.old.path.exists() && !c.new.path.exists()));
    preflight(&ctl, &mut changes, target).unwrap();
    apply(&ctl, dir, &mut changes).unwrap();
    assert!(ctl.probes.borrow().iter().all(|l| !l.ends_with(".viewer")));
    for change in &changes {
        let mut before = Value::from_reader_xml(change.original.as_slice()).unwrap();
        before.as_dictionary_mut().unwrap().insert("Label".into(), Value::String(change.new.label.clone()));
        assert_eq!(before, Value::from_file(&change.new.path).unwrap());
        assert_eq!(change.new.path.metadata().unwrap().mode() & 0o777, 0o600);
        assert!(!change.old.path.exists());
        assert_eq!(ctl.jobs.borrow().contains_key(&change.new.label), change.pid.is_some());
    }
    assert_eq!(ctl.calls.borrow().len(), 4);
    assert!(plan(&ctl, dir, EXE).unwrap().is_empty());
}

#[test]
fn a_daemon_snapshot_must_match_every_preflight_field_and_the_current_pid() {
    let ctl = Fake::default();
    let expected = target("ipad").unwrap();
    let snapshot = ctl.snapshot(&expected.socket).unwrap();
    expected.check_daemon(&snapshot, Some(1234)).unwrap();
    assert!(expected.check_daemon(&snapshot, Some(2345)).is_err());
    for field in ["pid", "instance", "name", "id", "socket", "root"] {
        let mut wrong = snapshot.clone();
        let identity = wrong.instance.as_mut().unwrap();
        match field {
            "pid" => wrong.pid = None,
            "instance" => wrong.instance = None,
            "name" => identity.name = "other".into(),
            "id" => identity.id = "other".into(),
            "socket" => identity.socket = "/other.sock".into(),
            "root" => identity.root = "/other".into(),
            _ => unreachable!(),
        }
        assert!(expected.check_daemon(&wrong, Some(1234)).is_err(), "{field}");
    }
}

#[tokio::test]
async fn viewer_probe_checks_the_http_identity_on_the_configured_port() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let mut expected = target("ipad").unwrap();
    expected.port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        for identity in ["other abcd", "ipad old", "ipad abcd"] {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut lines = BufReader::new(&mut stream).lines();
            assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("GET / HTTP/1.1"));
            while let Some(line) = lines.next_line().await.unwrap() {
                if line.is_empty() {
                    break;
                }
                assert!(!line.to_ascii_lowercase().starts_with("authorization:"));
            }
            let reply =
                format!("HTTP/1.1 401 Unauthorized\r\nX-Phone-Use: viewer\r\nX-Phone-Use-Instance: {identity}\r\n\r\n");
            stream.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    tokio::task::spawn_blocking(move || {
        let ctl = Launchd {
            #[cfg(target_os = "macos")]
            exe: EXE.into(),
        };
        assert!(expected.check_viewer(&ctl).is_err());
        assert!(expected.check_viewer(&ctl).is_err());
        expected.check_viewer(&ctl).unwrap();
    })
    .await
    .unwrap();
    server.await.unwrap();
}

#[test]
fn delayed_endpoints_are_retried_and_checked_again_before_cleanup() {
    for suffix in ["", ".viewer", ".instance.ipad", ".instance.ipad.viewer"] {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let ctl = Fake { delays: Cell::new(2), ..Fake::default() };
        ctl.load(&fixture(dir, suffix));
        let mut changes = ctl.prepared(dir);
        apply(&ctl, dir, &mut changes).unwrap();
        let label = format!("{LABEL}{suffix}");
        assert_eq!(ctl.probes.borrow().iter().filter(|l| **l == label).count(), 4);
        assert!(!dir.join(BACKUP).exists());
    }
}

#[test]
fn wrong_daemon_pid_or_viewer_id_with_stable_jobs_rolls_back_the_batch() {
    for (suffix, fail_after) in [("", 1), (".viewer", 0), (".instance.ipad", 0), (".instance.ipad.viewer", 1)] {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let ctl = Fake { fail_probe: format!("{LABEL}{suffix}"), fail_after, ..Fake::default() };
        for role in ["", ".viewer", ".instance.ipad", ".instance.ipad.viewer"] {
            ctl.load(&fixture(dir, role));
        }
        let initial = ctl.jobs.borrow().clone();
        let mut changes = ctl.prepared(dir);
        let error = apply(&ctl, dir, &mut changes).unwrap_err();
        assert!(error.to_string().contains("rolled back"), "{error:#}");
        assert!(format!("{error:#}").contains("did not become ready"));
        assert_eq!(*ctl.jobs.borrow(), initial);
        assert!(!dir.join(BACKUP).exists());
        for change in changes {
            assert_eq!(fs::read(&change.old.path).unwrap(), change.original);
            assert!(!change.new.path.exists());
        }
    }
}

#[test]
fn rollback_retains_originals_when_restored_job_is_running_but_unready() {
    for suffix in ["", ".instance.ipad.viewer"] {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let ctl = Fake {
            fail_start: format!("{LABEL}.viewer"),
            fail_probe: format!("{LEGACY_LABEL}{suffix}"),
            fail_after: 1, // Preflight succeeds, the restored endpoint answers incorrectly.
            ..Fake::default()
        };
        for role in ["", ".instance.ipad.viewer", ".viewer"] {
            ctl.load(&fixture(dir, role));
        }
        let initial = ctl.jobs.borrow().clone();
        let mut changes = ctl.prepared(dir);
        let error = apply(&ctl, dir, &mut changes).unwrap_err().to_string();
        assert!(error.contains("Rollback incomplete") && error.contains("did not become ready"), "{error}");
        assert_eq!(*ctl.jobs.borrow(), initial);
        for change in changes {
            assert_eq!(fs::read(dir.join(BACKUP).join(change.old.label)).unwrap(), change.original);
        }
        assert!(plan(&ctl, dir, EXE).is_err());
    }
}

#[test]
fn reject_conflicts_foreign_jobs_and_uncertainty_before_stopping_anything() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut ctl = Fake::default();
    let old = fixture(dir, "");
    ctl.load(&old);
    let viewer = fixture(dir, ".viewer");
    assert!(plan(&ctl, dir, "/other/phone-use").is_err());
    ctl.disabled = true;
    assert!(plan(&ctl, dir, EXE).is_err());
    ctl.disabled = false;
    let new = dir.join(format!("{LABEL}.viewer.plist"));
    ctl.load(&new);
    assert!(plan(&ctl, dir, EXE).is_err());
    ctl.jobs.borrow_mut().remove(&format!("{LABEL}.viewer"));
    symlink("missing", &new).unwrap();
    assert!(plan(&ctl, dir, EXE).is_err());
    fs::remove_file(new).unwrap();
    for (state, pid) in [("spawn scheduled", ""), ("not running", ""), ("running", "\tpid = 999\n")] {
        ctl.jobs
            .borrow_mut()
            .insert(LEGACY_LABEL.into(), format!("\tpath = {}\n\tstate = {state}\n{pid}", old.display()));
        assert!(plan(&ctl, dir, EXE).is_err());
    }
    ctl.load(&old);
    fs::set_permissions(&viewer, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(plan(&ctl, dir, EXE).is_err());
    fs::remove_file(&viewer).unwrap();
    symlink(&old, &viewer).unwrap();
    assert!(plan(&ctl, dir, EXE).is_err());
    fs::remove_file(&viewer).unwrap();
    let malformed = fixture(dir, ".instance.invalid.name");
    assert!(plan(&ctl, dir, EXE).is_err());
    fs::remove_file(malformed).unwrap();
    let mut value = Value::from_file(&old).unwrap();
    value.as_dictionary_mut().unwrap().insert("Program".into(), Value::String("/bin/other".into()));
    value.to_file_xml(&old).unwrap();
    assert!(plan(&ctl, dir, EXE).is_err());
    assert!(ctl.calls.borrow().is_empty());
}

#[test]
fn later_bootstrap_failure_undoes_the_whole_batch_in_reverse_order() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let ctl = Fake { fail_start: format!("{LABEL}.viewer"), ..Fake::default() };
    for suffix in ["", ".instance.ipad", ".viewer"] {
        let old = fixture(dir, suffix);
        if suffix != ".instance.ipad" {
            ctl.load(&old);
        }
    }
    let initial = ctl.jobs.borrow().clone();
    let mut changes = ctl.prepared(dir);
    assert!(apply(&ctl, dir, &mut changes).unwrap_err().to_string().contains("rolled back"));
    assert_eq!(*ctl.jobs.borrow(), initial);
    for change in changes {
        assert_eq!(fs::read(&change.old.path).unwrap(), change.original);
        assert!(!change.new.path.exists());
    }
    assert!(!dir.join(BACKUP).exists());
    assert_eq!(ctl.calls.borrow().last().unwrap(), &format!("start {LEGACY_LABEL}"));
}

#[test]
fn uncertain_exit_or_failed_rollback_never_starts_a_second_copy() {
    for lingering in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let ctl = Fake { lingering, fail_start: LABEL.into(), fail_stop: LABEL.into(), ..Fake::default() };
        ctl.load(&fixture(dir, ""));
        let mut changes = ctl.prepared(dir);
        assert!(apply(&ctl, dir, &mut changes).unwrap_err().to_string().contains("Rollback incomplete"));
        assert!(dir.join(BACKUP).join(LEGACY_LABEL).is_file());
        assert!(plan(&ctl, dir, EXE).is_err());
        assert!(!ctl.calls.borrow().contains(&format!("start {LEGACY_LABEL}")));
        assert_eq!(ctl.jobs.borrow().contains_key(LABEL), !lingering);
    }
}
