//! Run the CLI against an isolated local socket. Never touch the user's daemon.
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixListener,
    process::Command,
    time::{Duration, timeout},
};

async fn exercise(task: bool, reply: &str, expected: bool) {
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let socket = temp.path().join("control");
    let server = UnixListener::bind(&socket).unwrap();
    let mut cli = Command::new(env!("CARGO_BIN_EXE_phone-use"));
    cli.env_clear()
        .env("HOME", temp.path())
        .env("PATH", "/usr/bin:/bin")
        .arg("--socket")
        .arg(&socket)
        .arg("--data-dir")
        .arg(temp.path());
    if task {
        cli.args(["task", "run", "--android-unlock", "--", "/usr/bin/printf", "child-ran"]);
    } else {
        cli.args(["android-unlock", "--wait", "0"]);
    }
    let run = cli.kill_on_drop(true).output();
    tokio::pin!(run);
    let mut lease = None;
    let mut attempts = 0;
    let mut finished = false;
    let serve = async {
        loop {
            let (mut conn, _) = tokio::select! {
                r = &mut run => break r.unwrap(),
                s = server.accept() => s.unwrap(),
            };
            let mut line = String::new();
            BufReader::new(&mut conn).read_line(&mut line).await.unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            let op = req["op"].as_str().unwrap();
            let text = match op {
                "daemon" => json!({
                    "state": {"state":"ready"}, "persisted": {},
                    "device": {"udid":"android:PAD", "name":"Test", "product_type":"pad", "product_version":"14"},
                    "auto_unlock":false, "unlock_disabled":false, "notify_configured":false, "log_tail":[]
                })
                .to_string(),
                "task_open" => {
                    assert_eq!(req["expect_udid"], "android:PAD");
                    json!({"id":"fixture", "token":"local-test"}).to_string()
                }
                "android_unlock" => {
                    assert_eq!(req["expect_udid"], "android:PAD");
                    if task {
                        assert_eq!(req["task"], "local-test");
                    }
                    assert_eq!(req["check_only"], attempts > 0);
                    attempts += 1;
                    if attempts == 1 { reply.to_string() } else { "unlocked".into() }
                }
                "task_check" | "task_agent" => {
                    assert!(expected && attempts > 0);
                    "fixture".into()
                }
                "task_finish" => {
                    assert_eq!(req["ok"], expected);
                    finished = true;
                    "done".into()
                }
                "task_list" => "[]".into(),
                _ => panic!("Unexpected operation {op}"),
            };
            let response = json!({"kind":"text", "text":text});
            conn.write_all(format!("{response}\n").as_bytes()).await.unwrap();
            if op == "task_open" {
                lease = Some(conn);
            }
        }
    };
    let result = timeout(Duration::from_secs(10), serve).await.expect("CLI hung");
    drop(lease);
    assert_eq!(result.status.success(), expected, "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(attempts, if task && reply == "authentication_required" { 2 } else { 1 });
    assert_eq!(finished, task);
    assert_eq!(String::from_utf8_lossy(&result.stdout).contains("child-ran"), task && expected);
}

#[tokio::test]
async fn android_unlock_task_starts_only_after_verification() {
    exercise(true, "authentication_required", true).await;
    exercise(true, "unrecognized", false).await;
}
#[tokio::test]
async fn android_unlock_noninteractive_exit_tracks_device_state() {
    exercise(false, "unlocked", true).await;
    exercise(false, "authentication_required", false).await;
}
