//! Exercise startup in an isolated process. `mcp-config` only prints the resolved registration.
use std::{fs, process::Command};

#[test]
fn socket_precedence_across_command_line_environment_and_files() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("phone-use");
    fs::create_dir(&config).unwrap();
    let check = |file: &str, vars: &[(&str, &str)], args: &[&str], expected: &str| {
        fs::write(config.join("env"), file).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_phone-use"))
            .env_clear()
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path())
            .envs(vars.iter().copied())
            .args(args)
            .arg("mcp-config")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let out = String::from_utf8(output.stdout).unwrap();
        assert!(out.contains(&format!(" --socket {expected} mcp --local")), "{out}");
    };
    let mixed = "PHONE_USE_SOCKET=/file\nICTL_SOCKET=/stale\n";
    let both = [("PHONE_USE_SOCKET", "/new"), ("ICTL_SOCKET", "/old")];
    check("ICTL_SOCKET=/legacy\n", &[], &[], "/legacy");
    check(mixed, &[], &[], "/file");
    check(mixed, &[("ICTL_SOCKET", "/inherited")], &[], "/inherited");
    check(mixed, &both, &[], "/new");
    check(mixed, &both, &["--socket=/cli"], "/cli");
}
