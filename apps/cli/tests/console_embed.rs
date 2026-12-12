//! Reuse one compiled build script while changing its runtime environment, as Cargo's cache does.
use std::{path::Path, process::Command};

#[test]
fn cached_build_script_reads_current_embed_path_and_tracks_directory_entries() {
    let temp = tempfile::tempdir().unwrap();
    let script = temp.path().join(format!("console-build{}", std::env::consts::EXE_SUFFIX));
    let output = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .args(["--edition=2024", "build.rs", "-o"])
        .arg(&script)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("PHONE_USE_CONSOLE_EMBED")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let out = temp.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let run = |path: Option<&Path>| {
        let mut command = Command::new(&script);
        command.env("OUT_DIR", &out).env("CARGO_FEATURE_CONSOLE", "1").env_remove("PHONE_USE_CONSOLE_EMBED");
        if let Some(path) = path {
            command.env("PHONE_USE_CONSOLE_EMBED", path);
        }
        command.output().unwrap()
    };
    let table = || std::fs::read_to_string(out.join("console-assets.rs")).unwrap();
    for input in [None, Some(Path::new(""))] {
        let output = run(input);
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("cargo:rustc-env=PHONE_USE_CONSOLE_EMBEDDED=0"));
        assert_eq!(table(), "&[\n]\n");
    }
    for name in ["first", "second"] {
        let dist = temp.path().join(name);
        std::fs::create_dir(&dist).unwrap();
        std::fs::write(dist.join("index.html"), name).unwrap();
        let output = run(Some(&dist));
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("cargo:rustc-env=PHONE_USE_CONSOLE_EMBEDDED=1"));
        let canonical_dist = std::fs::canonicalize(&dist).unwrap();
        assert!(stdout.lines().any(|l| l == format!("cargo:rerun-if-changed={}", canonical_dist.display())));
        assert_eq!(std::fs::read_to_string(out.join("console/index.html")).unwrap(), name);
        std::fs::write(dist.join("new.js"), "new asset").unwrap();
        assert!(run(Some(&dist)).status.success());
        assert!(table().contains("new.js"));
    }
    let output = run(None);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("cargo:rustc-env=PHONE_USE_CONSOLE_EMBEDDED=0"));
    assert_eq!(table(), "&[\n]\n", "unsetting the path must remove the embedded table");
    assert!(!run(Some(&temp.path().join("missing"))).status.success());
    let no_index = temp.path().join("no-index");
    std::fs::create_dir(&no_index).unwrap();
    assert!(!run(Some(&no_index)).status.success());
}
