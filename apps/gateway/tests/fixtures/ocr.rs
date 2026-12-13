//! Standalone Rust test double for the gateway's persistent JSONL subprocess.
use std::{
    fs,
    io::{self, BufRead, Write},
    process,
    time::Duration,
};

fn main() {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap();
    let record = |event: &str| {
        let mut log = fs::OpenOptions::new().create(true).append(true).open(dir.join("events")).unwrap();
        writeln!(log, "{} {event}", process::id()).unwrap();
    };
    record("start");
    fs::write(exe.with_extension("started"), "").unwrap();
    let mut calls = fs::OpenOptions::new().create(true).append(true).open(exe.with_extension("calls")).unwrap();
    for line in io::stdin().lock().lines() {
        let input = line.unwrap();
        // The request id in the gateway's compact JSON is always a UUID.
        let id = input.split_once("\"id\":\"").unwrap().1.split_once('"').unwrap().0;
        record("request");
        writeln!(calls, "request").unwrap();
        // A deterministic gate for the slow-start test. The parent removes
        // the marker once it has observed the in-progress readiness state.
        while dir.join("hold").exists() {
            std::thread::sleep(Duration::from_millis(5));
        }
        if dir.join("delay").exists() {
            std::thread::sleep(Duration::from_secs(2));
        }
        let id = if dir.join("invalid").exists() { "wrong" } else { id };
        if dir.join("oversized").exists() {
            println!("{}", "x".repeat(1024 * 1024 + 1));
        } else if dir.join("error").exists() {
            println!(r#"{{"id":"{id}","error":"PRIVATE WORKER DETAIL"}}"#);
        } else {
            let text = fs::read_to_string(dir.join("text")).unwrap();
            println!(
                r#"{{"id":"{id}","width":20,"height":10,"lines":[{{"text":"{text}","confidence":0.9,"polygon":[[1,2],[10,2],[10,8],[1,8]]}}],"truncated":false}}"#
            );
        }
    }
}
