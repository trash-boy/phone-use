#[cfg(feature = "ios-signing")]
use std::io::Write;
use std::process::{Command, Stdio};

#[cfg(feature = "ios-signing")]
#[test]
fn piped_login_does_not_run_terminal_echo_commands() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_phone-use"))
        .arg("login")
        .env("PHONE_USE_LANG", "en")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // End stdin before the password to exercise the prompt without contacting Apple.
    child.stdin.take().unwrap().write_all(b"test@example.invalid\n").unwrap();
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("stdin is closed"), "{stderr}");
    assert!(!stderr.contains("stty"), "piped browser input tried to configure a terminal: {stderr}");
}

#[cfg(not(feature = "ios-signing"))]
#[test]
fn signing_commands_fail_without_prompts_or_a_daemon() {
    let dir = tempfile::tempdir().unwrap();
    for (lang, expected) in [
        ("en", "This build has no iOS signing support (ios-signing feature)"),
        ("zh", "这个版本没有编译 iOS 签名功能（ios-signing）"),
    ] {
        for args in [
            vec!["login"],
            vec!["login", "--reprovision-anisette"],
            vec!["login", "--confirm-anisette-origin"],
            vec!["sign"],
            vec!["resign", "--force"],
        ] {
            let output = Command::new(env!("CARGO_BIN_EXE_phone-use"))
                .arg("--data-dir")
                .arg(dir.path())
                .arg("--socket")
                .arg(dir.path().join("no-daemon.sock"))
                .args(&args)
                .env("PHONE_USE_LANG", lang)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(!output.status.success(), "{args:?}");
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(error.contains(expected), "{args:?}: {error}");
            assert!(output.stdout.is_empty(), "no credential prompts: {args:?}");
        }
    }
    assert!(!dir.path().join("account").exists());
}
