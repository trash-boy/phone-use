use super::*;

fn assert_fresh(reply: &Value) {
    let args = reply["args"].as_array().unwrap();
    assert!(!args.contains(&json!("resume")));
    let prompt = reply["prompt"].as_str().unwrap();
    assert!(prompt.starts_with(ROLE));
    assert!(prompt.contains(RULES));
    assert!(prompt.ends_with("full"));
}

#[test]
fn read_only_exec_uses_stdin_and_cleans_decoded_images() {
    let bridge = Bridge::new(Backend::Exec, &[]);
    let first = bridge.reply(json!({"content":[text("full"),image()]}));
    assert_fresh(&first);
    let args = &first["args"];
    assert_codex_args(args, "exec");
    assert_arg(args, "-c", r#"model_reasoning_effort="low""#);
    let args = args.as_array().unwrap();
    assert!(args.contains(&json!("--skip-git-repo-check")));
    assert!(args.contains(&json!("--json")));
    assert!(!args.contains(&json!("-m")));
    assert_image(&first);
    bridge.assert_clean();
}

#[test]
fn resume_is_per_session_and_stops_on_rotation_or_close() {
    let bridge = Bridge::new(Backend::Exec, &["--thread-max-turns", "2"]);
    let fields = json!({"followUp":[text("delta"),image()]});
    let first = bridge.reply(fields.clone());
    assert_fresh(&first);
    assert_eq!(first["images"], json!([]));
    assert_fresh(&bridge.reply(json!({"session":"other"})));
    let second = bridge.reply(fields.clone());
    assert_eq!(&second["args"].as_array().unwrap()[..3], &[json!("exec"), json!("resume"), first["thread"].clone()]);
    assert_eq!(second["prompt"], format!("{FOLLOW_UP}\n\ndelta"));
    assert_image(&second);
    assert_fresh(&bridge.reply(fields.clone()));
    bridge.close("s1");
    assert_fresh(&bridge.reply(fields));
}

#[test]
fn lost_thread_retries_full_history_and_remembers_the_replacement() {
    let bridge = Bridge::new(Backend::Exec, &[]);
    let fields = json!({"model":"flaky","content":[text("full"),image()],"followUp":[text("delta")]});
    let first = bridge.reply(fields.clone());
    let after = bridge.reply(fields);
    assert_fresh(&after);
    assert_ne!(after["thread"], first["thread"]);
    assert_arg(&after["args"], "-m", "flaky");
    assert_image(&after);
    let calls = bridge.events("exec");
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[1]["data"]["args"][2], first["thread"]);
    assert_eq!(calls[1]["data"]["prompt"], format!("{FOLLOW_UP}\n\ndelta"));
    assert_eq!(bridge.reply(json!({}))["thread"], after["thread"]);
    bridge.assert_clean();
}

#[test]
fn insufficient_deadline_drops_lost_thread_without_retry() {
    let bridge = Bridge::new(Backend::Exec, &[]);
    bridge.reply(json!({"model":"flaky"}));
    bridge.error(json!({"model":"flaky","deadlineMs":10000}), 502);
    assert_eq!(bridge.events("exec").len(), 2);
    assert_fresh(&bridge.reply(json!({})));
}

#[test]
fn configurable_defaults_and_explicit_model_override() {
    let bridge = Bridge::new(Backend::Exec, &["--codex-model", "gpt-6-luna", "--reasoning-effort", "minimal"]);
    let reply = bridge.reply(json!({}));
    assert_arg(&reply["args"], "-m", "gpt-6-luna");
    assert_arg(&reply["args"], "-c", r#"model_reasoning_effort="minimal""#);
    let bridge = Bridge::new(Backend::Exec, &["--codex-model", "gpt-6-luna", "--reasoning-effort", ""]);
    let reply = bridge.reply(json!({"model":"gpt-6-sol"}));
    assert_arg(&reply["args"], "-m", "gpt-6-sol");
    assert!(!reply["args"].to_string().contains("model_reasoning_effort"));
}

#[test]
fn accepts_prose_but_rejects_failed_missing_oversized_and_invalid_replies() {
    let bridge = Bridge::new(Backend::Exec, &[]);
    assert_fresh(&bridge.reply(json!({"model":"prose"})));
    for model in ["failed", "empty", "invalid", "failure", "overflow", "stderr-overflow"] {
        bridge.error(json!({"model":model,"session":null,"content":[text("full"),image()]}), 502);
        bridge.assert_clean();
    }
}

#[test]
fn disconnects_free_all_four_slots_and_clean_up_images() {
    let bridge = Bridge::new(Backend::Exec, &["--timeout", "15"]);
    let sockets: Vec<_> =
        (0..4).map(|_| bridge.begin(json!({"model":"sleep","session":null,"content":[image()]}))).collect();
    bridge.event("blocked", 3);
    bridge.error(json!({}), 503);
    bridge.health();
    drop(sockets);
    for event in bridge.events("blocked") {
        assert_gone(&event["pid"]);
    }
    bridge.assert_clean();
    assert_fresh(&bridge.reply(json!({})));
}
