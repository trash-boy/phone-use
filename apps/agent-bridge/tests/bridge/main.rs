//! Black-box tests over the production bridge's Unix socket. The only
//! executables available to the bridge are local, scripted Rust fixtures.
#![cfg(unix)]

use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use std::{env, thread};
use tempfile::TempDir;

mod app_server;
mod budgets;
mod claude;
mod exec;
mod fake;
mod work;

const BIN: &str = env!("CARGO_BIN_EXE_phone-use-agent-bridge");
const RULES: &str = "Return a JSON object";
const ROLE: &str = "ROLE: You are the planning brain of an external phone controller.";
const FOLLOW_UP: &str = "Next step of the same phone task. You still have no tools; the controller executes the phone_* action you choose. Follow the rules from the first message of this conversation and reply with exactly one JSON object and nothing else.";
const WAIT: Duration = Duration::from_secs(5);

fn launcher() -> &'static [u8] {
    static LAUNCHER: OnceLock<Vec<u8>> = OnceLock::new();
    LAUNCHER.get_or_init(|| {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("fake-agent");
        let status = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .arg("--edition=2024")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/bridge/launcher.rs"))
            .arg("-o")
            .arg(&bin)
            .env("BRIDGE_TEST_EXE", env::current_exe().unwrap())
            .status()
            .unwrap();
        assert!(status.success());
        fs::read(bin).unwrap()
    })
}

fn wait_for(description: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < WAIT, "timed out waiting for {description}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn assert_gone(pid: &Value) {
    let pid = pid.as_i64().unwrap() as libc::pid_t;
    assert!(pid > 0);
    wait_for(&format!("fixture pid {pid} to exit"), || {
        // SAFETY: signal zero only queries whether the process exists.
        unsafe { libc::kill(pid, 0) == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) }
    });
}

fn plan(fields: Value) -> Value {
    let mut body = json!({"model":"default", "system":RULES,"content":[text("full")],"session":"s1"});
    body.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    body
}

fn text(value: &str) -> Value {
    json!({"type":"text", "text":value})
}

fn image() -> Value {
    json!({"type":"image_url","image_url":{"url":"data:image/png;base64,aGk=","detail":"high"}})
}

fn assert_arg(args: &Value, key: &str, value: &str) {
    assert!(
        args.as_array().unwrap().windows(2).any(|pair| pair[0] == key && pair[1] == value),
        "missing {key} {value:?} in {args}"
    );
}

fn assert_codex_args(args: &Value, mode: &str) {
    assert_eq!(args[0], mode);
    assert_arg(args, "-c", r#"sandbox_mode="read-only""#);
    assert_arg(args, "-c", r#"approval_policy="never""#);
    for feature in ["code_mode_host", "shell_tool", "multi_agent", "computer_use"] {
        assert_arg(args, "--disable", feature);
    }
}

fn assert_image(reply: &Value) {
    let images = reply["images"].as_array().unwrap();
    assert_eq!(images.len(), 1);
    assert_eq!(images[0]["bytes"], json!(b"hi"));
    let path = Path::new(images[0]["path"].as_str().unwrap());
    assert_eq!(path.extension().unwrap(), "png");
    assert!(!path.exists(), "request image leaked at {path:?}");
}

#[derive(Clone, Copy)]
enum Backend {
    Claude,
    Exec,
    App,
}

struct Runtime(TempDir);

impl Runtime {
    fn new() -> Self {
        // Keep the path short enough for sockaddr_un even on macOS.
        let root = Self(tempfile::tempdir_in("/tmp").unwrap());
        let agent = root.path("agent");
        fs::write(&agent, launcher()).unwrap();
        fs::set_permissions(agent, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(root.path("work")).unwrap();
        fs::set_permissions(root.path("work"), fs::Permissions::from_mode(0o700)).unwrap();
        root
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn command(&self, backend: Backend) -> Command {
        self.command_at(backend, "bridge.sock")
    }

    fn command_at(&self, backend: Backend, socket: &str) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.env_clear()
            .env("PATH", self.0.path())
            .env("CLAUDECODE", "nested")
            .env("CLAUDE_CODE_ENTRYPOINT", "sdk")
            .env("BRIDGE_TEST_AUTH", "preserved")
            .arg("--socket")
            .arg(self.path(socket))
            .arg("--work-dir")
            .arg(self.path("work"))
            .stdin(Stdio::null())
            .stderr(File::create(self.path("stderr")).unwrap());
        match backend {
            Backend::Claude => {
                cmd.arg("--claude-bin").arg(self.path("agent"));
            }
            Backend::Exec | Backend::App => {
                cmd.arg("--codex-bin").arg(self.path("agent"));
                if matches!(backend, Backend::Exec) {
                    cmd.args(["--codex-mode", "exec"]);
                }
            }
        }
        cmd
    }

    fn start(self, backend: Backend, args: &[&str]) -> Bridge {
        let child = self.command(backend).args(args).spawn().unwrap();
        let mut bridge = Bridge { root: self, child };
        bridge.wait_ready();
        bridge
    }
}

struct Bridge {
    root: Runtime,
    child: Child,
}

impl Bridge {
    fn new(backend: Backend, args: &[&str]) -> Self {
        Runtime::new().start(backend, args)
    }

    fn wait_ready(&mut self) {
        wait_for("bridge startup", || {
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!("bridge exited with {status}: {}", self.logs());
            }
            UnixStream::connect(self.root.path("bridge.sock")).is_ok()
        });
    }

    fn logs(&self) -> String {
        fs::read_to_string(self.root.path("stderr")).unwrap()
    }

    fn events(&self, name: &str) -> Vec<Value> {
        let log = fs::read_to_string(self.root.path("events")).unwrap_or_default();
        log.split_inclusive('\n')
            .filter(|line| line.ends_with('\n'))
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|event| event["name"] == name)
            .collect()
    }

    fn event(&self, name: &str, index: usize) -> Value {
        wait_for(name, || self.events(name).len() > index);
        self.events(name).swap_remove(index)
    }

    fn assert_clean(&self) {
        wait_for("request cleanup", || self.root.path("work").read_dir().unwrap().next().is_none());
    }

    fn send(&self, raw: &str) -> UnixStream {
        let mut socket = UnixStream::connect(self.root.path("bridge.sock")).unwrap();
        socket.set_read_timeout(Some(WAIT)).unwrap();
        socket.set_write_timeout(Some(WAIT)).unwrap();
        socket.write_all(raw.as_bytes()).unwrap();
        socket
    }

    fn post(&self, path: &str, body: &str) -> UnixStream {
        self.send(&format!("POST {path} HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}", body.len()))
    }

    fn begin(&self, fields: Value) -> UnixStream {
        self.post("/plan", &plan(fields).to_string())
    }

    fn reply(&self, fields: Value) -> Value {
        let body = response(self.begin(fields), 200);
        assert!(body["reply"].is_object(), "{body}");
        body["reply"].clone()
    }

    fn error(&self, fields: Value, status: u16) -> Value {
        response(self.begin(fields), status)
    }

    fn close(&self, session: &str) {
        let request = json!({"session":session}).to_string();
        assert_eq!(response(self.post("/session/close", &request), 200), json!({"ok":true}));
    }

    fn health(&self) {
        assert_eq!(response(self.send("GET /health HTTP/1.1\r\n\r\n"), 200), json!({"ok":true}));
    }

    fn stop(&mut self) -> ExitStatus {
        if let Some(status) = self.child.try_wait().unwrap() {
            return status;
        }
        // SAFETY: this is our own child, which has not been reaped.
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
        }
        let start = Instant::now();
        while start.elapsed() < WAIT {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        self.child.wait().unwrap()
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop();
        if thread::panicking() {
            eprintln!("bridge stderr: {}", self.logs());
        }
    }
}

fn response(mut socket: UnixStream, expected: u16) -> Value {
    let mut raw = String::new();
    socket.read_to_string(&mut raw).unwrap();
    let (header, body) = raw.split_once("\r\n\r\n").expect("missing HTTP response");
    assert!(header.starts_with(&format!("HTTP/1.1 {expected} ")), "expected {expected}, got {raw}");
    let headers = header.to_ascii_lowercase();
    assert!(headers.contains("content-type: application/json"));
    assert!(headers.lines().any(|h| h == format!("content-length: {}", body.len())));
    let value: Value = serde_json::from_str(body).unwrap();
    if expected >= 400 {
        assert!(value["error"].is_string(), "{value}");
        assert!(!body.contains("SECRET"), "leaked fixture data: {body}");
    }
    value
}

#[tokio::test]
async fn gateway_client_drives_every_planner_over_its_actual_socket_protocol() {
    use base64::Engine;
    use phone_use_gateway::model::{FollowUp, Model, Observation, PlanRequest};
    use tokio_util::sync::CancellationToken;
    let image = include_bytes!("../../../gateway/tests/fixtures/ocr-bilingual.png");
    let obs = Observation::from_value(json!({
        "imageBase64":base64::engine::general_purpose::STANDARD.encode(image),
        "caption":"synthetic image", "observationId":"test-1"
    }));
    for backend in [Backend::Claude, Backend::Exec, Backend::App] {
        let bridge = Bridge::new(backend, &[]);
        let provider = if matches!(backend, Backend::Claude) { "cc" } else { "codex" };
        let prefix = provider.to_ascii_uppercase();
        let model = Model::new(&std::collections::HashMap::from([
            ("LLM_BACKEND".into(), provider.into()),
            (format!("{prefix}_SOCKET"), bridge.root.path("bridge.sock").to_str().unwrap().into()),
            (format!("{prefix}_MODELS"), "contract".into()),
            (format!("{prefix}_MODEL"), "contract".into()),
        ]))
        .unwrap();
        assert_eq!(model.configuration().await["aiReady"], true);
        for follow_up in [None, Some(FollowUp::default())] {
            let request = PlanRequest {
                instruction: "Inspect the test fixture",
                observation: &obs,
                history: vec![],
                follow_up,
                images: &[],
                session: Some("gateway-contract"),
            };
            let reply = model.plan(request, CancellationToken::new()).await.unwrap();
            assert_eq!(reply["message"], "fixture completed");
        }
        model.close_session("gateway-contract");
    }
}

#[test]
fn unavailable_work_directory_returns_every_admission_slot() {
    for backend in [Backend::Claude, Backend::Exec, Backend::App] {
        let bridge = Bridge::new(backend, &[]);
        let work = bridge.root.path("work");
        let moved = bridge.root.path("moved");
        fs::rename(&work, &moved).unwrap();
        // More failures than either backend's capacity. Each must report the
        // setup error, never 503 or a closed connection without a response.
        for i in 0..6 {
            bridge.error(json!({"session":format!("failed-{i}"),"system":"x".repeat(40000)}), 502);
        }
        fs::rename(moved, work).unwrap();
        bridge.health();
        bridge.reply(json!({}));
    }
}

#[test]
fn socket_health_check_mode_and_shutdown() {
    let mut bridge = Bridge::new(Backend::Claude, &[]);
    let socket = bridge.root.path("bridge.sock");
    assert_eq!(socket.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    bridge.health();
    response(bridge.send("GET /other HTTP/1.1\r\n\r\n"), 404);
    let check = || Command::new(BIN).arg("--check").arg("--socket").arg(&socket).output().unwrap();
    let output = check();
    assert!(output.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&output.stdout).unwrap(), json!({"ok":true}));
    let idle = bridge.reply(json!({}));
    let _active = bridge.begin(json!({"session":"active","model":"sleep"}));
    let active = bridge.event("blocked", 0);
    assert!(bridge.stop().success());
    assert!(!socket.exists());
    assert!(!check().status.success());
    assert_gone(&idle["pid"]);
    assert_gone(&active["pid"]);
}

fn assert_start_rejected(mut cmd: Command) {
    let mut child = cmd.spawn().unwrap();
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > WAIT {
            let _ = child.kill();
            let _ = child.wait();
            panic!("accepted invalid path");
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!child.wait().unwrap().success());
}

#[test]
fn extended_context_suffix_is_valid_for_models_but_not_reasoning_effort() {
    let bridge = Bridge::new(Backend::Exec, &["--codex-model", "vendor/model[1m]"]);
    assert_arg(&bridge.reply(json!({}))["args"], "-m", "vendor/model[1m]");
    for (flag, value) in [("--reasoning-effort", "low[1m]"), ("--codex-model", "vendor/model[other]")] {
        let mut cmd = bridge.root.command(Backend::Exec);
        cmd.args([flag, value]);
        assert_eq!(cmd.status().unwrap().code(), Some(2));
    }
}

#[test]
fn socket_path_guards_and_stale_socket_recovery() {
    let root = Runtime::new();
    let socket = root.path("bridge.sock");
    let rejected = || assert_start_rejected(root.command(Backend::Claude));
    fs::write(&socket, "keep").unwrap();
    rejected();
    assert_eq!(fs::read_to_string(&socket).unwrap(), "keep");
    fs::remove_file(&socket).unwrap();
    symlink(root.path("missing"), &socket).unwrap();
    rejected();
    assert!(socket.is_symlink());
    fs::remove_file(&socket).unwrap();
    fs::write(root.path("work/keep"), "keep").unwrap();
    rejected();
    fs::remove_file(root.path("work/keep")).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    rejected();
    assert!(socket.exists());
    drop(listener);
    let bridge = root.start(Backend::Claude, &[]);
    bridge.health();
}

#[test]
fn rejects_invalid_http_framing_and_enforces_limits() {
    let bridge = Bridge::new(Backend::Claude, &[]);
    let oversize = format!("Content-Length: {}\r\n", phone_use_protocol::planner::MAX_BRIDGE_BODY + 1);
    for (headers, status) in [
        ("", 411),
        (oversize.as_str(), 413),
        ("Content-Length: 2\r\ncontent-length: 2\r\n", 400),
        ("Transfer-Encoding: chunked\r\n", 400),
        ("Expect: 100-continue\r\n", 400),
        ("Content-Length: -1\r\n", 400),
        ("Content-Length: 00000000000\r\n", 400),
    ] {
        response(bridge.send(&format!("POST /plan HTTP/1.1\r\n{headers}\r\n")), status);
    }
    let partial = bridge.send("POST /plan HTTP/1.1\r\nContent-Length: 5\r\n\r\n{}");
    partial.shutdown(Shutdown::Write).unwrap();
    response(partial, 400);
    response(bridge.send(&format!("GET /health HTTP/1.1\r\nX: {}\r\n\r\n", "x".repeat(16384))), 431);
    bridge.health();
}

#[test]
fn validates_plan_and_session_close_before_invoking_agents() {
    let bridge = Bridge::new(Backend::Claude, &[]);
    for body in ["", "[]", "{}", "bad json", r#"{"session":5}"#, r#"{"session":"a b"}"#] {
        response(bridge.post("/session/close", body), 400);
        response(bridge.post("/plan", body), 400);
    }
    for invalid in [
        json!({"model":""}),
        json!({"model":"-x"}),
        json!({"model":"x".repeat(201)}),
        json!({"system":null}),
        json!({"system":"bad\0value"}),
        json!({"content":[]}),
        json!({"content":[{"type":"text","text":5}]}),
        json!({"content":[null]}),
        json!({"session":""}),
        json!({"session":"a b"}),
        json!({"session":5}),
        json!({"session":"x".repeat(129)}),
        json!({"deadlineMs":true}),
        json!({"deadlineMs":-1}),
        json!({"deadlineMs":"5"}),
        json!({"followUp":[]}),
        json!({"followUp":[{"type":"image_url","image_url":{"url":"x"}}]}),
    ] {
        bridge.error(invalid, 400);
    }
    for url in [
        "https://example.invalid/image.png",
        "data:image/svg+xml;base64,aGk=",
        "data:image/png;base64,a",
        "data:image/png;base64,",
    ] {
        bridge.error(json!({"content":[{"type":"image_url","image_url":{"url":url}}]}), 400);
    }
    assert_eq!(bridge.error(json!({"deadlineMs":2500}), 504), json!({"error":"Planning deadline exceeded"}));
    assert!(bridge.events("spawn").is_empty());
}
