use super::*;

fn turn(text_value: &str) -> Value {
    json!({"content":[text(text_value)]})
}

fn assert_unloaded(bridge: &Bridge, thread: &Value) {
    for method in ["thread/unsubscribe", "thread/archive"] {
        wait_for(&format!("{method} {thread}"), || {
            bridge.events(method).iter().any(|event| event["data"]["threadId"] == *thread)
        });
    }
}

#[test]
fn default_mode_uses_one_server_with_isolated_threads_and_per_turn_models() {
    let bridge = Bridge::new(Backend::App, &["--codex-model", "gpt-6-luna"]);
    let first = bridge.reply(json!({"content":[text("screen"),image()]}));
    assert_codex_args(&first["args"], "app-server");
    let start = &first["start"];
    assert_eq!(start["sandbox"], "read-only");
    assert_eq!(start["approvalPolicy"], "never");
    assert_eq!(start["model"], "gpt-6-luna");
    let instructions = start["developerInstructions"].as_str().unwrap();
    assert!(instructions.starts_with(ROLE));
    assert!(instructions.ends_with(RULES));
    assert_eq!(first["text"], "screen");
    assert_eq!(first["model"], "gpt-6-luna");
    assert_eq!(first["effort"], "low");
    assert_image(&first);
    bridge.assert_clean();
    let second = bridge.reply(json!({"model":"gpt-6-sol","followUp":[text("delta"),image()]}));
    assert_eq!(second["pid"], first["pid"]);
    assert_eq!(second["thread"], first["thread"]);
    assert_eq!(second["text"], format!("{FOLLOW_UP}\n\ndelta"));
    assert_eq!(second["model"], "gpt-6-sol");
    assert_image(&second);
    let other = bridge.reply(json!({"session":"s2"}));
    assert_eq!(other["pid"], first["pid"]);
    assert_ne!(other["thread"], first["thread"]);
    assert_eq!(bridge.events("initialize").len(), 1);
    assert_eq!(bridge.events("initialized").len(), 1);
    assert_eq!(bridge.events("thread/start").len(), 2);
}

#[test]
fn close_eviction_and_sessionless_turns_unload_threads() {
    let bridge = Bridge::new(Backend::App, &["--max-threads", "1"]);
    let first = bridge.reply(json!({}));
    let second = bridge.reply(json!({"session":"s2"}));
    assert_unloaded(&bridge, &first["thread"]);
    let once = bridge.reply(json!({"session":null}));
    assert_unloaded(&bridge, &once["thread"]);
    assert_eq!(bridge.reply(json!({"session":"s2"}))["thread"], second["thread"]);
    bridge.close("s2");
    assert_unloaded(&bridge, &second["thread"]);
    bridge.close("unknown");
    let after = bridge.reply(json!({"session":"s2"}));
    assert_ne!(after["thread"], second["thread"]);
    assert_eq!(after["text"], "full");
}

#[test]
fn rotation_uses_full_history_on_the_new_thread() {
    let bridge = Bridge::new(Backend::App, &["--thread-max-turns", "2"]);
    let fields = json!({"followUp":[text("delta")]});
    let first = bridge.reply(fields.clone());
    assert_eq!(first["text"], "full");
    let second = bridge.reply(fields.clone());
    assert_eq!(second["thread"], first["thread"]);
    assert_eq!(second["text"], format!("{FOLLOW_UP}\n\ndelta"));
    let rotated = bridge.reply(fields);
    assert_ne!(rotated["thread"], first["thread"]);
    assert_eq!(rotated["text"], "full");
    assert_unloaded(&bridge, &first["thread"]);
}

#[test]
fn stale_events_do_not_complete_the_current_turn() {
    let bridge = Bridge::new(Backend::App, &[]);
    let first = bridge.reply(json!({}));
    let next = bridge.reply(turn("STALE"));
    assert_eq!(next["thread"], first["thread"]);
    assert_eq!(next["text"], format!("{FOLLOW_UP}\n\nSTALE"));
}

#[test]
fn failed_or_empty_turns_do_not_leave_a_resumable_thread() {
    let bridge = Bridge::new(Backend::App, &[]);
    for (i, text_value) in ["FAIL", "EMPTY"].into_iter().enumerate() {
        assert_eq!(bridge.error(turn(text_value), 502), json!({"error":"Invalid Codex response"}));
        let request = bridge.event("turn/start", i);
        assert_unloaded(&bridge, &request["data"]["threadId"]);
    }
    assert_eq!(bridge.reply(json!({}))["text"], "full");
}

#[test]
fn timeout_interrupts_the_right_turn_and_keeps_a_settled_thread() {
    let bridge = Bridge::new(Backend::App, &["--timeout", "0.8"]);
    let first = bridge.reply(json!({}));
    bridge.error(turn("SLOW"), 504);
    let blocked = bridge.event("blocked", 0);
    assert_eq!(bridge.event("turn/interrupt", 0)["data"], blocked["data"]);
    let next = bridge.reply(json!({}));
    assert_eq!(next["thread"], first["thread"]);
    assert_eq!(next["pid"], first["pid"]);
}

#[test]
fn disconnect_interrupts_only_the_cancelled_turn() {
    let bridge = Bridge::new(Backend::App, &["--timeout", "15"]);
    let first = bridge.reply(json!({}));
    let cancelled = bridge.begin(turn("SLOW"));
    let blocked = bridge.event("blocked", 0);
    let other = bridge.reply(json!({"session":"s2","content":[text("other")]}));
    assert_eq!(other["pid"], first["pid"]);
    assert_eq!(other["text"], "other");
    assert!(bridge.events("turn/interrupt").is_empty());
    drop(cancelled);
    assert_eq!(bridge.event("turn/interrupt", 0)["data"], blocked["data"]);
    assert_eq!(bridge.reply(json!({}))["thread"], first["thread"]);
    assert_eq!(bridge.reply(json!({"session":"s2"}))["thread"], other["thread"]);
}

#[test]
fn unacknowledged_interruption_abandons_the_thread() {
    let bridge = Bridge::new(Backend::App, &["--timeout", "0.8", "--interrupt-grace", "0.2"]);
    let first = bridge.reply(json!({}));
    bridge.error(turn("STUCK"), 504);
    assert_eq!(bridge.event("turn/interrupt", 0)["data"], bridge.event("blocked", 0)["data"]);
    assert_unloaded(&bridge, &first["thread"]);
    assert_gone(&first["pid"]);
    let after = bridge.reply(json!({"followUp":[text("delta")]}));
    assert_ne!(after["pid"], first["pid"]);
    assert_ne!(after["thread"], first["thread"]);
    assert_eq!(after["text"], "full");
    assert!(after["start"].is_object());
}

#[test]
fn timeout_before_start_ack_retires_the_server_even_if_archive_fails() {
    let bridge = Bridge::new(Backend::App, &["--timeout", "0.8", "--interrupt-grace", "0.2"]);
    let first = bridge.reply(json!({}));
    bridge.error(turn("NO_ACK"), 504);
    let blocked = bridge.event("blocked", 0);
    assert_eq!(blocked["data"]["threadId"], first["thread"]);
    assert_unloaded(&bridge, &first["thread"]);
    assert_gone(&first["pid"]);
    assert!(bridge.events("turn/interrupt").is_empty());
    let after = bridge.reply(json!({"followUp":[text("delta")]}));
    assert_ne!(after["pid"], first["pid"]);
    assert_eq!(after["text"], "full");
}

#[test]
fn start_ack_without_id_cannot_retry_on_the_same_server() {
    let bridge = Bridge::new(Backend::App, &[]);
    let first = bridge.reply(json!({}));
    bridge.error(turn("MISSING_ID"), 502);
    assert_gone(&first["pid"]);
    assert_eq!(bridge.events("turn/start").len(), 2);
    assert_ne!(bridge.reply(json!({}))["pid"], first["pid"]);
}

#[test]
fn late_start_ack_after_disconnect_interrupts_the_original_turn() {
    let bridge = Bridge::new(Backend::App, &["--timeout", "15", "--interrupt-grace", "2"]);
    let first = bridge.reply(json!({}));
    let cancelled = bridge.begin(turn("LATE_ACK"));
    let blocked = bridge.event("blocked", 0);
    drop(cancelled);
    File::create(bridge.root.path("ack")).unwrap();
    assert_eq!(bridge.event("turn/interrupt", 0)["data"], blocked["data"]);
    let after = bridge.reply(json!({}));
    assert_eq!(after["pid"], first["pid"]);
    assert_eq!(after["thread"], first["thread"]);
    assert_eq!(bridge.events("turn/start").len(), 3);
}

#[test]
fn disconnect_before_start_ack_retires_only_the_cancelled_generation() {
    let bridge = Bridge::new(Backend::App, &["--timeout", "15", "--interrupt-grace", "0.2"]);
    let active = bridge.begin(json!({"session":"other","content":[text("HOLD")]}));
    let held = bridge.event("held", 0);
    let cancelled = bridge.begin(turn("NO_ACK"));
    let blocked = bridge.event("blocked", 0);
    assert_eq!(blocked["pid"], held["pid"]);
    drop(cancelled);
    assert_unloaded(&bridge, &blocked["data"]["threadId"]);
    let replacement = bridge.reply(json!({}));
    assert_ne!(replacement["pid"], held["pid"]);
    File::create(bridge.root.path("release")).unwrap();
    let completed = response(active, 200);
    assert_eq!(completed["reply"]["pid"], held["pid"]);
    assert_eq!(completed["reply"]["text"], "HOLD");
    assert_gone(&held["pid"]);
    let next = bridge.reply(json!({"session":"other","followUp":[text("delta")]}));
    assert_eq!(next["pid"], replacement["pid"]);
    assert_eq!(next["text"], "full");
}

#[test]
fn disconnect_with_a_hung_interrupt_terminates_the_process() {
    let bridge = Bridge::new(Backend::App, &["--timeout", "15", "--interrupt-grace", "0.2"]);
    let cancelled = bridge.begin(turn("HANG_INTERRUPT"));
    let blocked = bridge.event("blocked", 0);
    drop(cancelled);
    assert_eq!(bridge.event("turn/interrupt", 0)["data"], blocked["data"]);
    assert_unloaded(&bridge, &blocked["data"]["threadId"]);
    assert_gone(&blocked["pid"]);
    assert_ne!(bridge.reply(json!({}))["pid"], blocked["pid"]);
}

#[test]
fn crash_invalidates_threads_of_every_session() {
    let bridge = Bridge::new(Backend::App, &["--timeout", "3"]);
    let first = bridge.reply(json!({}));
    let other = bridge.reply(json!({"session":"s2"}));
    bridge.error(turn("CRASH"), 502);
    assert_gone(&first["pid"]);
    let after = bridge.reply(json!({"session":"s2","followUp":[text("delta")]}));
    assert_ne!(after["pid"], other["pid"]);
    assert_ne!(after["thread"], other["thread"]);
    assert!(after["start"].is_object());
    assert_eq!(after["text"], "full");
    assert_eq!(bridge.reply(json!({}))["text"], "full");
}

#[test]
fn initialize_timeout_discards_the_uninitialized_process() {
    let root = Runtime::new();
    File::create(root.path("hang-once")).unwrap();
    let bridge = root.start(Backend::App, &["--timeout", "0.8"]);
    bridge.error(json!({}), 504);
    let failed = bridge.event("initialize", 0);
    assert_gone(&failed["pid"]);
    let after = bridge.reply(json!({}));
    assert_ne!(after["pid"], failed["pid"]);
    assert_eq!(bridge.events("initialize").len(), 2);
}

#[test]
fn worn_and_idle_servers_are_recycled() {
    let bridge = Bridge::new(Backend::App, &["--app-server-max-threads", "1", "--app-server-idle", "0.35"]);
    let first = bridge.reply(json!({}));
    let second = bridge.reply(json!({"session":"s2"}));
    assert_ne!(second["pid"], first["pid"]);
    assert_gone(&first["pid"]);
    assert_gone(&second["pid"]);
    let third = bridge.reply(json!({"session":"s2"}));
    assert_ne!(third["pid"], second["pid"]);
    assert_eq!(third["text"], "full");
    assert!(third["start"].is_object());
}

#[test]
fn gateway_deadline_bounds_a_slow_turn() {
    let bridge = Bridge::new(Backend::App, &["--timeout", "30"]);
    let start = Instant::now();
    bridge.error(json!({"content":[text("SLOW")],"deadlineMs":3000}), 504);
    assert!(start.elapsed() < Duration::from_secs(3));
    assert_eq!(bridge.event("turn/interrupt", 0)["data"], bridge.event("blocked", 0)["data"]);
}
