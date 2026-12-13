//! Standalone, std-only adapter. A real CLI invocation has arguments libtest
//! won't accept, and libtest writes its own status to stdout. Preserve the
//! agent's protocol pipe and argv across exec, without introducing a proxy PID.
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::{env, thread, time::Duration};

unsafe extern "C" {
    fn dup(fd: i32) -> i32;
}

fn main() {
    if env::args().nth(1).as_deref() == Some("descendant") {
        thread::sleep(Duration::from_secs(20));
        return;
    }
    // SAFETY: dup creates a new inheritable descriptor for the agent's stdout.
    let output = unsafe { dup(1) };
    assert!(output >= 0);
    let mut test = Command::new(env!("BRIDGE_TEST_EXE"));
    test.args(["--ignored", "--exact", "fake::run", "--nocapture"])
        .stdout(Stdio::null())
        .env("FAKE_OUTPUT", output.to_string());
    for (i, arg) in env::args().enumerate() {
        test.env(format!("FAKE_ARG_{i}"), arg);
    }
    panic!("exec failed: {}", test.exec());
}
