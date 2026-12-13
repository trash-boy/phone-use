use super::*;

fn translated_image() -> Value {
    json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"aGk="}})
}

#[test]
fn stream_json_cli_flags_environment_working_directory_and_image_translation() {
    let bridge = Bridge::new(Backend::Claude, &[]);
    let reply = bridge.reply(json!({"model":"sonnet","content":[text("look"),image()]}));
    let args = &reply["args"];
    for (flag, value) in [
        ("--input-format", "stream-json"),
        ("--output-format", "stream-json"),
        ("--tools", ""),
        ("--mcp-config", r#"{"mcpServers":{}}"#),
        ("--setting-sources", ""),
        ("--permission-mode", "dontAsk"),
        ("--settings", r#"{"disableAllHooks":true}"#),
        ("--system-prompt", RULES),
        ("--model", "sonnet"),
        ("--effort", "low"),
    ] {
        assert_arg(args, flag, value);
    }
    for flag in [
        "-p",
        "--verbose",
        "--strict-mcp-config",
        "--disable-slash-commands",
        "--no-session-persistence",
        "--safe-mode",
    ] {
        assert!(args.as_array().unwrap().contains(&json!(flag)), "missing {flag}");
    }
    assert_eq!(reply["nested"], json!([null, null]));
    assert_eq!(reply["auth"], "preserved");
    assert_eq!(reply["cwd"], json!(bridge.root.path("work").canonicalize().unwrap()));
    assert_eq!(
        reply["message"],
        json!({"type":"user","message":{"role":"user","content":[text("look"),translated_image()]}})
    );
}

#[test]
fn large_system_prompt_lives_only_as_long_as_the_process() {
    let bridge = Bridge::new(Backend::Claude, &[]);
    let system = "rule ".repeat(8192);
    let reply = bridge.reply(json!({"system":system,"session":null}));
    assert_eq!(reply["system"], system);
    assert!(!reply["args"].as_array().unwrap().contains(&json!("--system-prompt")));
    let file = Path::new(reply["system_file"].as_str().unwrap());
    assert!(file.starts_with(bridge.root.path("work")));
    assert!(!file.exists());
    assert_gone(&reply["pid"]);
    bridge.assert_clean();
}

#[test]
fn session_reuses_the_process_and_close_forces_full_history() {
    let bridge = Bridge::new(Backend::Claude, &[]);
    let fields = json!({"followUp":[text("delta")]});
    let first = bridge.reply(fields.clone());
    assert_eq!(first["message"]["message"]["content"], json!([text("full")]));
    let other = bridge.reply(json!({"session":"s2"}));
    assert_ne!(first["pid"], other["pid"]);
    let next = bridge.reply(fields.clone());
    assert_eq!(next["pid"], first["pid"]);
    assert_eq!(next["message"]["message"]["content"], json!([text(FOLLOW_UP), text("delta")]));
    bridge.close("s1");
    assert_gone(&first["pid"]);
    bridge.close("s1");
    assert_eq!(bridge.reply(json!({"session":"s2"}))["pid"], other["pid"]);
    let rebuilt = bridge.reply(fields);
    assert_ne!(rebuilt["pid"], first["pid"]);
    assert_eq!(rebuilt["message"]["message"]["content"], json!([text("full")]));
}

#[test]
fn model_system_and_step_limit_each_rebuild_the_conversation() {
    let bridge = Bridge::new(Backend::Claude, &["--max-session-steps", "2"]);
    let first = bridge.reply(json!({}));
    let changed = bridge.reply(json!({"model":"haiku"}));
    assert_ne!(first["pid"], changed["pid"]);
    assert_gone(&first["pid"]);
    let fields = json!({"model":"haiku","system":"new rules","followUp":[text("delta")]});
    let updated = bridge.reply(fields.clone());
    assert_ne!(updated["pid"], changed["pid"]);
    assert_gone(&changed["pid"]);
    assert_eq!(bridge.reply(fields.clone())["pid"], updated["pid"]);
    let rebuilt = bridge.reply(fields);
    assert_ne!(rebuilt["pid"], updated["pid"]);
    assert_eq!(rebuilt["message"]["message"]["content"], json!([text("full")]));
}

#[test]
fn cache_evicts_the_least_recently_used_idle_session() {
    let bridge = Bridge::new(Backend::Claude, &["--max-threads", "2"]);
    let first = bridge.reply(json!({}));
    let second = bridge.reply(json!({"session":"s2"}));
    assert_eq!(bridge.reply(json!({}))["pid"], first["pid"]);
    bridge.reply(json!({"session":"s3"}));
    assert_gone(&second["pid"]);
    assert_eq!(bridge.reply(json!({}))["pid"], first["pid"]);
}

#[test]
fn idle_session_expires_without_another_request() {
    let bridge = Bridge::new(Backend::Claude, &["--session-idle", "0.2"]);
    let first = bridge.reply(json!({}));
    assert_gone(&first["pid"]);
    assert_ne!(bridge.reply(json!({}))["pid"], first["pid"]);
}

#[test]
fn session_capacity_never_evicts_an_inflight_turn() {
    let bridge = Bridge::new(Backend::Claude, &["--max-threads", "1", "--timeout", "15"]);
    let active = bridge.begin(json!({"model":"sleep"}));
    let blocked = bridge.event("blocked", 0);
    assert_eq!(bridge.error(json!({"session":"s2"}), 503), json!({"error":"Bridge session limit reached"}));
    assert_eq!(bridge.events("spawn").len(), 1);
    bridge.health();
    drop(active);
    assert_gone(&blocked["pid"]);
    bridge.reply(json!({"session":"s2"}));
}

#[test]
fn two_active_turns_reject_a_third_without_blocking_health() {
    let bridge = Bridge::new(Backend::Claude, &["--timeout", "15"]);
    let first = bridge.begin(json!({"model":"sleep"}));
    let second = bridge.begin(json!({"model":"sleep","session":"s2"}));
    bridge.event("blocked", 1);
    assert_eq!(bridge.error(json!({"session":"s3"}), 503), json!({"error":"Bridge is busy"}));
    bridge.health();
    drop((first, second));
    for event in bridge.events("blocked") {
        assert_gone(&event["pid"]);
    }
}

#[test]
fn disconnect_during_reuse_discards_the_conversation() {
    let bridge = Bridge::new(Backend::Claude, &["--timeout", "15"]);
    let first = bridge.reply(json!({}));
    let socket = bridge.begin(json!({"followUp":[text("BLOCK")]}));
    assert_eq!(bridge.event("blocked", 0)["pid"], first["pid"]);
    drop(socket);
    assert_gone(&first["pid"]);
    let after = bridge.reply(json!({"followUp":[text("delta")]}));
    assert_ne!(after["pid"], first["pid"]);
    assert_eq!(after["message"]["message"]["content"], json!([text("full")]));
}

#[test]
fn disconnect_terminates_the_entire_process_group() {
    let bridge = Bridge::new(Backend::Claude, &["--timeout", "15"]);
    let listener = UnixListener::bind(bridge.root.path("child.sock")).unwrap();
    let socket = bridge.begin(json!({"model":"descendant"}));
    let leader = bridge.event("blocked", 0);
    let (mut observer, _) = listener.accept().unwrap();
    observer.set_read_timeout(Some(WAIT)).unwrap();
    drop(socket);
    assert_gone(&leader["pid"]);
    assert_eq!(observer.read(&mut [0]).unwrap(), 0, "descendant still alive");
}

#[test]
fn configured_timeout_and_gateway_deadline_both_terminate_slow_processes() {
    for (timeout, deadline) in [("0.8", Value::Null), ("30", json!(3500))] {
        let bridge = Bridge::new(Backend::Claude, &["--timeout", timeout]);
        // Establish the process before timing the blocked turn. Under load a
        // cold test executable can be killed before it logs the first event.
        let pid = bridge.reply(json!({}))["pid"].clone();
        let start = Instant::now();
        bridge.error(json!({"followUp":[text("BLOCK")],"deadlineMs":deadline}), 504);
        assert!(start.elapsed() < Duration::from_secs(3));
        assert_eq!(bridge.event("blocked", 0)["pid"], pid);
        assert_gone(&pid);
        assert_ne!(bridge.reply(json!({}))["pid"], pid);
    }
}

#[test]
fn accepts_prose_and_fences_and_corrects_bad_json_once_in_the_same_process() {
    let bridge = Bridge::new(Backend::Claude, &[]);
    for model in ["prose", "fence"] {
        bridge.reply(json!({"model":model}));
    }
    let retry = bridge.reply(json!({"model":"retry"}));
    let messages = bridge.events("message");
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[2]["pid"], messages[3]["pid"]);
    assert_eq!(
        retry["message"]["message"]["content"],
        json!([text(
            "Your previous reply was not a single valid JSON object. Reply again with exactly one JSON object that follows the rules and schema from the start of this conversation, with no prose, comments or code fences around it."
        )])
    );
    assert!(bridge.logs().contains("event=claude_invalid_reply attempt=1"));
    assert!(!bridge.logs().contains("attempt=2"));
}

#[test]
fn invalid_second_reply_is_sanitized_and_log_excerpts_are_bounded() {
    let bridge = Bridge::new(Backend::Claude, &[]);
    for model in ["never", "array"] {
        assert_eq!(bridge.error(json!({"model":model}), 502), json!({"error":"Invalid Claude response"}));
    }
    assert_eq!(bridge.events("message").len(), 4);
    let logs = bridge.logs();
    assert_eq!(logs.matches("claude_invalid_reply attempt=1").count(), 2);
    assert_eq!(logs.matches("claude_invalid_reply attempt=2").count(), 2);
    for line in logs.lines() {
        assert!(line.len() <= 520, "unbounded log line");
    }
}

#[test]
fn cli_errors_and_output_limits_do_not_leak_or_retry() {
    let bridge = Bridge::new(Backend::Claude, &["--max-threads", "1"]);
    for model in ["error-result", "error-subtype", "overflow", "stderr-overflow", "failure"] {
        let error = bridge.error(json!({"model":model}), 502);
        if model.starts_with("error-") {
            assert_eq!(error, json!({"error":"Claude returned an error"}));
        }
    }
    assert_eq!(bridge.events("message").len(), 5);
    assert!(!bridge.logs().contains("claude_session_retry"));
    assert!(!bridge.logs().contains("claude_invalid_reply"));
    bridge.reply(json!({}));
}

#[test]
fn quota_retry_uses_one_new_process_and_the_original_message() {
    let bridge = Bridge::new(Backend::Claude, &["--max-threads", "1"]);
    let reply = bridge.reply(json!({"model":"quota-once"}));
    let attempts = bridge.events("message");
    assert_eq!(attempts.len(), 2);
    assert_ne!(attempts[0]["pid"], attempts[1]["pid"]);
    assert_eq!(attempts[0]["data"], attempts[1]["data"]);
    assert_eq!(reply["pid"], attempts[1]["pid"]);
    assert_gone(&attempts[0]["pid"]);
    assert_eq!(bridge.logs().matches("event=claude_session_retry").count(), 1);
}

#[test]
fn quota_retry_on_reuse_restores_full_history_and_images() {
    let bridge = Bridge::new(Backend::Claude, &[]);
    let first = bridge.reply(json!({"model":"quota-followup"}));
    let next =
        bridge.reply(json!({"model":"quota-followup","content":[text("history"),image()],"followUp":[text("delta")]}));
    let attempts = bridge.events("message");
    assert_eq!(attempts.len(), 3);
    assert_eq!(attempts[1]["pid"], first["pid"]);
    assert_eq!(attempts[1]["data"]["message"]["content"], json!([text(FOLLOW_UP), text("delta")]));
    assert_ne!(next["pid"], first["pid"]);
    assert_eq!(next["message"]["message"]["content"], json!([text("history"), translated_image()]));
    assert_gone(&first["pid"]);
}

#[test]
fn repeated_quota_failure_releases_both_processes_and_their_capacity() {
    let bridge = Bridge::new(Backend::Claude, &["--max-threads", "1"]);
    let error = bridge.error(json!({"model":"quota-always"}), 502);
    assert!(error["error"].as_str().unwrap().contains("quota or rate limit exhausted after a fresh session retry"));
    let attempts = bridge.events("message");
    assert_eq!(attempts.len(), 2);
    for attempt in attempts {
        assert_gone(&attempt["pid"]);
    }
    assert_eq!(bridge.logs().matches("event=claude_session_retry").count(), 1);
    bridge.reply(json!({}));
}
