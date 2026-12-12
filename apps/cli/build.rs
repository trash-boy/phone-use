//! Optionally carry the Vite dist in release binaries. Source builds need no Node/wasm tools.
use std::path::{Path, PathBuf};

fn collect(root: &Path, dir: &Path, files: &mut Vec<PathBuf>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    for entry in std::fs::read_dir(dir).expect("read console dist") {
        let entry = entry.expect("console dist entry");
        let kind = entry.file_type().expect("console asset type");
        assert!(!kind.is_symlink(), "console dist must not contain symlinks: {}", entry.path().display());
        if kind.is_dir() {
            collect(root, &entry.path(), files);
        } else if kind.is_file() {
            files.push(entry.path().strip_prefix(root).expect("relative asset").to_owned());
        }
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=PHONE_USE_CONSOLE_EMBED");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let mut table = String::from("&[\n");
    let mut embedded = false;
    if std::env::var_os("CARGO_FEATURE_CONSOLE").is_some()
        && let Some(dist) = std::env::var_os("PHONE_USE_CONSOLE_EMBED").filter(|path| !path.is_empty())
    {
        let root = std::fs::canonicalize(dist).expect("PHONE_USE_CONSOLE_EMBED must point to a built dist directory");
        assert!(root.join("index.html").is_file(), "console dist needs index.html; run npm ci && npm run build");
        embedded = true;
        let mut files = Vec::new();
        collect(&root, &root, &mut files);
        files.sort();
        for relative in files {
            let path = root.join(&relative);
            println!("cargo:rerun-if-changed={}", path.display());
            // Snapshot into OUT_DIR: a later Vite rebuild must not remove files rustc is including.
            let embedded = out.join("console").join(&relative);
            std::fs::create_dir_all(embedded.parent().unwrap()).expect("create embedded asset directory");
            std::fs::copy(&path, &embedded).expect("copy console asset");
            let name = relative.to_str().expect("UTF-8 asset name").replace('\\', "/");
            table
                .push_str(&format!("({name:?}, include_bytes!({:?}) as &'static [u8]),\n", embedded.to_str().unwrap()));
        }
    }
    table.push_str("]\n");
    std::fs::write(out.join("console-assets.rs"), table).expect("write console asset table");
    println!("cargo:rustc-env=PHONE_USE_CONSOLE_EMBEDDED={}", u8::from(embedded));
}
