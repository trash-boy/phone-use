use super::*;

impl Bridge {
    fn crash(&mut self) {
        self.child.kill().unwrap();
        assert!(!self.child.wait().unwrap().success());
    }

    fn restart(&mut self, backend: Backend) {
        self.child = self.root.command(backend).spawn().unwrap();
        self.wait_ready();
    }

    fn prompt(&self, session: &str) -> PathBuf {
        let reply = self.reply(json!({"session":session,"system":session.repeat(40000)}));
        PathBuf::from(reply["system_file"].as_str().unwrap())
    }
}

#[test]
fn process_lock_precedes_recovery_and_crashed_prompt_sessions_are_not_reused() {
    let mut bridge = Bridge::new(Backend::Claude, &[]);
    let first = bridge.prompt("a");
    let second = bridge.prompt("b");
    assert_ne!(first.parent(), second.parent());
    assert_eq!(first.parent().unwrap().metadata().unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(first.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    assert_start_rejected(bridge.root.command_at(Backend::Exec, "other.sock"));
    assert_eq!(fs::read_to_string(&first).unwrap(), "a".repeat(40000));
    bridge.close("a");
    assert!(!first.exists());
    assert!(second.exists());
    bridge.crash();
    assert!(second.exists());
    bridge.restart(Backend::Claude);
    bridge.assert_clean();
    assert_ne!(bridge.prompt("b"), second);
}

#[test]
fn interrupted_screenshot_request_is_recovered_before_accepting_requests() {
    let mut bridge = Bridge::new(Backend::App, &[]);
    let _pending = bridge.begin(json!({"content":[text("SLOW"),image()]}));
    bridge.event("blocked", 0);
    let turn = bridge.event("turn/start", 0);
    let path = Path::new(turn["data"]["input"][1]["path"].as_str().unwrap());
    bridge.crash();
    assert_eq!(fs::read(path).unwrap(), b"hi");
    bridge.restart(Backend::App);
    bridge.assert_clean();
    assert_image(&bridge.reply(json!({"content":[text("new"),image()]})));
}

#[test]
fn no_cleanup_of_unrecorded_or_replaced_files_even_in_a_managed_directory() {
    let mut bridge = Bridge::new(Backend::Claude, &[]);
    let original = bridge.prompt("a");
    let dir = original.parent().unwrap();
    let outside = bridge.root.path("saved");
    let extra = dir.join("unknown");
    fs::write(&extra, "keep").unwrap();
    bridge.close("a");
    assert_eq!(fs::read_to_string(&extra).unwrap(), "keep");
    assert!(original.exists());
    assert!(bridge.stop().success());
    let rejected = || assert_start_rejected(bridge.root.command(Backend::Claude));
    rejected();
    assert_eq!(fs::read_to_string(&extra).unwrap(), "keep");
    fs::remove_file(extra).unwrap();
    fs::rename(&original, &outside).unwrap();
    symlink(&outside, &original).unwrap();
    rejected();
    assert!(original.is_symlink());
    fs::remove_file(&original).unwrap();
    fs::hard_link(&outside, &original).unwrap();
    rejected();
    fs::remove_file(&original).unwrap();
    fs::copy(&outside, &original).unwrap();
    rejected();
    assert_eq!(fs::read_to_string(&original).unwrap(), "a".repeat(40000));
    fs::rename(&outside, &original).unwrap();
    let record = dir.join(".owner");
    fs::rename(&record, &outside).unwrap();
    fs::copy(&outside, &record).unwrap();
    rejected();
    assert!(original.exists());
    fs::rename(&outside, record).unwrap();
    bridge.restart(Backend::Claude);
    bridge.assert_clean();
}

#[test]
fn interrupted_setup_leaves_unverified_empty_files_in_place() {
    let mut bridge = Bridge::new(Backend::Claude, &[]);
    let input = bridge.prompt("a");
    bridge.crash();
    let pending = input.with_file_name("f0.png");
    File::create(&pending).unwrap().set_permissions(fs::Permissions::from_mode(0o600)).unwrap();
    let unfinished = bridge.root.path("work/.phone-use-Xy1234");
    fs::create_dir(&unfinished).unwrap();
    fs::set_permissions(&unfinished, fs::Permissions::from_mode(0o700)).unwrap();
    let record = unfinished.join(".owner");
    File::create(&record).unwrap().set_permissions(fs::Permissions::from_mode(0o600)).unwrap();
    bridge.restart(Backend::Claude);
    assert!(!input.exists());
    assert!(pending.exists());
    assert!(record.exists());
    bridge.health();
}

#[test]
fn recognizable_legacy_inputs_are_preserved_not_claimed() {
    let root = Runtime::new();
    let work = root.path("work");
    let prompt = tempfile::Builder::new().prefix(".system-").suffix(".txt").tempfile_in(&work).unwrap();
    fs::write(prompt.path(), "private").unwrap();
    let request = tempfile::Builder::new()
        .prefix(".request-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(&work)
        .unwrap();
    let image = request.path().join("f2.jpg");
    fs::write(&image, "keep").unwrap();
    fs::set_permissions(&image, fs::Permissions::from_mode(0o600)).unwrap();
    let mut bridge = root.start(Backend::Claude, &[]);
    let fresh = bridge.prompt("a");
    assert_ne!(fresh.parent().unwrap(), request.path());
    assert!(bridge.stop().success());
    assert_eq!(fs::read_to_string(prompt.path()).unwrap(), "private");
    assert_eq!(fs::read_to_string(image).unwrap(), "keep");
}

#[test]
fn legacy_lookalikes_and_symlinked_roots_do_not_bypass_the_empty_directory_guard() {
    let root = Runtime::new();
    let rejected = || assert_start_rejected(root.command(Backend::Claude));
    let work = root.path("work");
    let target = root.path("outside");
    fs::write(&target, "keep").unwrap();
    let system = work.join(".system-abcdef.txt");
    symlink(&target, &system).unwrap();
    rejected();
    assert!(system.is_symlink());
    fs::remove_file(&system).unwrap();
    fs::write(&system, "keep").unwrap();
    fs::set_permissions(&system, fs::Permissions::from_mode(0o644)).unwrap();
    rejected();
    assert_eq!(fs::read_to_string(&system).unwrap(), "keep");
    fs::remove_file(system).unwrap();
    let request = work.join(".request-abc123");
    fs::create_dir(&request).unwrap();
    symlink(&target, request.join("c0.png")).unwrap();
    rejected();
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
    fs::rename(request, root.path("old")).unwrap();
    fs::rename(&work, root.path("empty")).unwrap();
    symlink(root.path("empty"), &work).unwrap();
    rejected();
    assert!(work.is_symlink());
}
