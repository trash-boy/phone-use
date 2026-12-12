// Real-device regression scenes, executed through the sole browser/daemon WDA text policy.
#[derive(Clone)]
struct RegressionWire {
    wda: ScriptedWda,
    start: tokio::time::Instant,
    events: Arc<std::sync::Mutex<Vec<(std::time::Duration, String)>>>,
}
impl RegressionWire {
    fn keys(&self) -> Vec<String> {
        self.events.lock().unwrap().iter().filter_map(|(_, e)| e.strip_prefix("keys:").map(str::to_owned)).collect()
    }
}
impl Transport for RegressionWire {
    async fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<Vec<u8>>,
        timeout: std::time::Duration,
    ) -> std::io::Result<(u16, Vec<u8>)> {
        let event = if path.ends_with("/wda/keys") {
            let value: Value = serde_json::from_slice(body.as_ref().unwrap()).unwrap();
            let typed: String = value["value"].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect();
            format!("keys:{typed}")
        } else if path.ends_with("/actions") && method == "POST" {
            format!("actions:{}", String::from_utf8(body.clone().unwrap()).unwrap())
        } else {
            format!("{method} {path}")
        };
        self.events.lock().unwrap().push((self.start.elapsed(), event));
        self.wda.send(method, path, body, timeout).await
    }
}
async fn regression_executor(w: &ScriptedWda) -> (WdaExecutor<RegressionWire>, RegressionWire) {
    let wire = RegressionWire { wda: w.clone(), start: tokio::time::Instant::now(), events: Default::default() };
    let mut e = WdaExecutor::with_transport(wire.clone(), info(), None, Box::new(NativeCodec), Default::default());
    assert!(e.prepare().await);
    wire.events.lock().unwrap().clear();
    (e, wire)
}
fn regression_field(w: &ScriptedWda, kind: &str, after: Value) {
    w.on("POST", "/elements", Reply::value(json!([{"ELEMENT":"K"}])));
    w.on("GET", "/element/active", Reply::value(json!({"ELEMENT":"F"})));
    w.on("GET", "/element/F/attribute/type", Reply::value(json!(format!("XCUIElementType{kind}"))));
    w.on("GET", "/element/F/attribute/placeholderValue", Reply::value(Value::Null));
    w.on("GET", "/element/F/attribute/value", Reply::value(after));
    w.on("POST", "/wda/keys", Reply::value(Value::Null));
}
fn field_values(w: &ScriptedWda, values: &[&str]) {
    w.on("GET", "/element/F/attribute/value", Reply::value(json!(values.last().unwrap())));
    for value in values[..values.len() - 1].iter().rev() {
        w.once("GET", "/element/F/attribute/value", Reply::value(json!(value)));
    }
}

#[tokio::test(start_paused = true)]
async fn core_wda_keyboard_polls_1500ms_then_checks_actual_focus() {
    use std::time::Duration;
    for mode in 0..4 {
        let w = wda();
        regression_field(&w, if mode == 3 { "Button" } else { "TextField" }, json!("hello"));
        if mode == 0 {
            w.once("POST", "/elements", Reply::value(json!([])));
        } else {
            w.on("POST", "/elements", Reply::value(json!([])));
        }
        if mode == 2 {
            w.on("GET", "/element/active", Reply::value(Value::Null));
        }
        let (mut e, wire) = regression_executor(&w).await;
        let req = Request::TypeText { text: "hello".into(), submit: false };
        let r = run(&mut e, req.clone()).await;
        let events = wire.events.lock().unwrap();
        let active = events.iter().find(|(_, e)| e.ends_with("/element/active")).unwrap().0;
        assert_eq!(active, Duration::from_millis(if mode == 0 { 300 } else { 1500 }));
        assert_eq!(w.count("POST", "/elements"), if mode == 0 { 2 } else { 6 });
        drop(events);
        if mode <= 1 {
            assert!(matches!(r, Response::Text { .. }), "{r:?}");
            assert_eq!(wire.keys(), ["hello"]);
        } else {
            assert_eq!(r.delivery(&req), Delivery::NotSent, "{r:?}");
            assert!(wire.keys().is_empty());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn core_wda_replace_verifies_the_entire_same_field_before_return() {
    let w = wda();
    regression_field(&w, "SearchField", json!("蓝牙"));
    w.on("POST", "/element/F/clear", Reply::value(Value::Null));
    field_values(&w, &["wifi", "", "蓝牙"]);
    let (mut e, wire) = regression_executor(&w).await;
    let r = run(&mut e, Request::ReplaceText { text: "蓝牙".into(), submit: true }).await;
    assert!(matches!(r, Response::Text { outcome: Some(Outcome { field_verified: Some(true), .. }), .. }), "{r:?}");
    assert_eq!(wire.keys(), ["蓝牙", "\n"]);
    assert_eq!(w.count("POST", "/element/F/clear"), 1);
    assert_eq!(w.count("GET", "/element/F/attribute/value"), 3);
    let events = wire.events.lock().unwrap();
    let last_value = events.iter().rposition(|(_, e)| e.ends_with("/attribute/value")).unwrap();
    let enter = events.iter().position(|(_, e)| e == "keys:\n").unwrap();
    assert!(last_value < enter, "Return preceded full readback");
}

#[tokio::test(start_paused = true)]
async fn core_wda_replace_rejects_unreadable_secure_and_mismatched_fields_without_return() {
    for (kind, initial, final_value) in [
        ("TextField", Value::Null, Value::Null),
        ("SecureTextField", json!("secret"), json!("secret")),
        ("Button", json!("wifi"), json!("wifi")),
        ("TextField", json!("wifi"), json!("BLUETOOTH")),
    ] {
        let w = wda();
        regression_field(&w, kind, final_value.clone());
        w.on("GET", "/element/F/attribute/value", Reply::value(final_value));
        if !initial.is_null() && kind == "TextField" {
            w.once("GET", "/element/F/attribute/value", Reply::value(json!("")));
            w.once("GET", "/element/F/attribute/value", Reply::value(initial));
        }
        w.on("POST", "/element/F/clear", Reply::value(Value::Null));
        let (mut e, wire) = regression_executor(&w).await;
        let req = Request::ReplaceText { text: "bluetooth".into(), submit: true };
        let r = run(&mut e, req.clone()).await;
        assert!(matches!(r, Response::Error { .. }), "{r:?}");
        assert!(!wire.keys().contains(&"\n".to_owned()));
        if wire.keys().is_empty() {
            assert_eq!(r.delivery(&req), Delivery::NotSent);
            assert_eq!(w.count("POST", "/element/F/clear"), 0);
        } else {
            assert_eq!(wire.keys(), ["bluetooth"]);
            assert_eq!(r.delivery(&req), Delivery::Sent);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn core_wda_suffix_completion_requires_a_stable_new_prefix_and_never_replays_return() {
    for (before, first, second, input, suffix) in [
        ("abc", "abc故宫", "abc故宫", "故宫博物院", Some("博物院")),
        ("abc故宫", "abc故宫", "abc故宫", "故宫博物院", None),
        ("", "138 0013 8", "13800138", "13800138000", Some("000")),
        ("", "138 00", "138001", "13800138", None),
        ("138 00", "138 0013 8", "13800138", "138000", Some("000")),
        ("", "故", "故宫", "故宫博物院", None),
        ("abc", "def故宫", "def故宫", "故宫博物院", None),
        ("", "hi", "hi", "hi ", None),
    ] {
        let w = wda();
        regression_field(&w, "TextField", json!(""));
        let final_value = format!("{before}{input}");
        field_values(&w, &[before, first, second, &final_value]);
        let (mut e, wire) = regression_executor(&w).await;
        let r = run(&mut e, Request::TypeText { text: input.into(), submit: false }).await;
        let mut expected = vec![input.to_owned()];
        if let Some(suffix) = suffix {
            expected.push(suffix.into());
        }
        assert_eq!(wire.keys(), expected, "{r:?}");
        if suffix.is_some() {
            assert!(
                matches!(r, Response::Text { outcome: Some(Outcome { field_verified: Some(true), .. }), .. }),
                "{r:?}"
            );
        }
    }
    // Literal Return/Tab are sent once; transformed whitespace never authorizes repair or submit.
    for input in ["hi\n", "hi\t", "hi\nmore"] {
        let w = wda();
        regression_field(&w, "TextField", json!("hi"));
        let (mut e, wire) = regression_executor(&w).await;
        let req = Request::TypeText { text: input.into(), submit: false };
        assert_eq!(run(&mut e, req.clone()).await.delivery(&req), Delivery::Sent);
        assert_eq!(wire.keys(), [input]);
    }
}

#[tokio::test(start_paused = true)]
async fn core_wda_replace_completes_only_the_missing_suffix_then_submits_once() {
    let w = wda();
    regression_field(&w, "SearchField", json!("故宫博物院"));
    w.on("POST", "/element/F/clear", Reply::value(Value::Null));
    field_values(&w, &["wifi", "", "故宫", "故宫", "故宫博物院"]);
    let (mut e, wire) = regression_executor(&w).await;
    let r = run(&mut e, Request::ReplaceText { text: "故宫博物院".into(), submit: true }).await;
    assert!(matches!(r, Response::Text { .. }), "{r:?}");
    assert_eq!(wire.keys(), ["故宫博物院", "博物院", "\n"]);
}

#[tokio::test(start_paused = true)]
async fn core_wda_selection_replacement_needs_only_one_targeted_reread() {
    for old in ["设置", "wifi"] {
        let w = wda();
        regression_field(&w, "SearchField", json!("设置"));
        field_values(&w, &[old, "设置"]);
        let (mut e, wire) = regression_executor(&w).await;
        let start = tokio::time::Instant::now();
        let r = run(&mut e, Request::TypeText { text: "设置".into(), submit: false }).await;
        assert!(
            matches!(r, Response::Text { outcome: Some(Outcome { field_verified: Some(false), .. }), .. }),
            "{r:?}"
        );
        assert_eq!(start.elapsed(), std::time::Duration::ZERO);
        assert_eq!(wire.keys(), ["设置"]);
        assert_eq!(w.count("GET", "/element/F/attribute/value"), 2);
        assert_eq!(w.count("GET", "/element/F/attribute/type"), 1);
        assert_eq!(w.count("GET", "/element/active"), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn core_wda_unknown_suffix_receipt_never_replays_or_sends_return() {
    let w = wda();
    regression_field(&w, "TextField", json!("故宫"));
    field_values(&w, &["", "故宫", "故宫"]);
    w.on("POST", "/wda/keys", Reply::interrupted());
    w.once("POST", "/wda/keys", Reply::value(Value::Null));
    let (mut e, wire) = regression_executor(&w).await;
    let req = Request::TypeText { text: "故宫博物院".into(), submit: true };
    let r = run(&mut e, req.clone()).await;
    assert_eq!(r.delivery(&req), Delivery::Unknown, "{r:?}");
    assert_eq!(wire.keys(), ["故宫博物院", "博物院"]);
    run(&mut e, Request::TypeText { text: "again".into(), submit: false }).await;
    assert_eq!(wire.keys(), ["故宫博物院", "博物院"]);
}

fn resting_source(label: &str, y: i64) -> String {
    let row = |label: &str, y: i64| {
        format!(
            r#"<XCUIElementTypeButton type="XCUIElementTypeButton" name="{label}" label="{label}" x="20" y="{}" width="400" height="50"/>"#,
            y - 25
        )
    };
    format!(
        r#"<XCUIElementTypeApplication type="XCUIElementTypeApplication" name="Settings" x="0" y="0" width="440" height="956"><XCUIElementTypeTable type="XCUIElementTypeTable" x="0" y="0" width="440" height="956">{}{}</XCUIElementTypeTable></XCUIElementTypeApplication>"#,
        row(label, y),
        row("anchor", 100)
    )
}
async fn resting_executor(samples: &[(&str, i64)]) -> (WdaExecutor<RegressionWire>, RegressionWire) {
    let w = wda();
    w.on("GET", "/wda/screen", Reply::value(json!({"screenSize":{"width":440,"height":956},"scale":3})));
    let (e, wire) = regression_executor(&w).await;
    w.on("GET", "/source", Reply::value(json!(resting_source(samples.last().unwrap().0, samples.last().unwrap().1))));
    for (label, y) in samples[..samples.len() - 1].iter().rev() {
        w.once("GET", "/source", Reply::value(json!(resting_source(label, *y))));
    }
    (e, wire)
}
fn resting_request() -> Request {
    Request::TapElement {
        text: "隐私与安全".into(),
        index: 0,
        max_age_ms: 0,
        scroll: Some(phone_use_protocol::ScrollSearch { down: true, max: 1 }),
        selector: Default::default(),
    }
}
fn final_tap_point(wire: &RegressionWire) -> (i64, i64) {
    let events = wire.events.lock().unwrap();
    let body = events.iter().rev().find_map(|(_, e)| e.strip_prefix("actions:")).unwrap();
    let value: Value = serde_json::from_str(body).unwrap();
    let step = value["actions"][0]["actions"].as_array().unwrap().iter().find(|s| s["type"] == "pointerMove").unwrap();
    (step["x"].as_f64().unwrap() as i64, step["y"].as_f64().unwrap() as i64)
}
#[tokio::test(start_paused = true)]
async fn core_scroll_target_waits_for_two_exact_positions_then_taps_the_last_sample() {
    let target = "隐私与安全";
    let samples = [
        ("other", 850),
        (target, 850),
        (target, 850),
        (target, 846),
        (target, 840),
        (target, 836),
        (target, 833),
        (target, 831),
        (target, 831),
    ];
    let (mut e, wire) = resting_executor(&samples).await;
    let r = run(&mut e, resting_request()).await;
    assert!(matches!(r, Response::Text { .. }), "{r:?}");
    assert_eq!(wire.wda.count("GET", "/source"), samples.len());
    assert_eq!(wire.wda.count("POST", "/actions"), 2);
    assert_eq!(final_tap_point(&wire), (220, 831));
    let events = wire.events.lock().unwrap();
    let reads: Vec<_> = events.iter().filter(|(_, e)| e.contains("/source")).map(|(t, _)| *t).collect();
    assert!(reads[3..].windows(2).all(|p| p[1] - p[0] == std::time::Duration::from_millis(250)));
    assert_eq!(reads[reads.len() - 1] - reads[reads.len() - 2], std::time::Duration::from_millis(250));
}
#[tokio::test(start_paused = true)]
async fn core_scroll_moving_target_stops_waiting_within_two_seconds() {
    let target = "隐私与安全";
    let mut samples = vec![("other", 801), (target, 801), (target, 801)];
    samples.extend((0..100).map(|i| (target, 800 - i)));
    let (mut e, wire) = resting_executor(&samples).await;
    let r = run(&mut e, resting_request()).await;
    assert!(matches!(r, Response::Text { .. }), "{r:?}");
    let reads = wire.wda.count("GET", "/source");
    assert!((5..=11).contains(&reads), "target was not bounded: {reads}");
    assert_eq!(final_tap_point(&wire), (220, samples[reads - 1].1));
    let events = wire.events.lock().unwrap();
    let reads: Vec<_> = events.iter().filter(|(_, e)| e.contains("/source")).map(|(t, _)| *t).collect();
    let last_action = events.iter().rev().find(|(_, e)| e.starts_with("actions:")).unwrap().0;
    assert!(last_action - reads[2] <= std::time::Duration::from_secs(2));
}
#[tokio::test(start_paused = true)]
async fn core_scroll_missing_or_unreadable_final_target_never_taps_a_stale_position() {
    let target = "隐私与安全";
    for lost in [false, true] {
        let (mut e, wire) = resting_executor(&[("other", 801), (target, 801), (target, 801), (target, 801)]).await;
        // Final independent refresh fails or shows that the target left the screen.
        let reply = if lost { Reply::unavailable() } else { Reply::value(json!(resting_source(target, -200))) };
        wire.wda.on("GET", "/source", reply);
        let r = run(&mut e, resting_request()).await;
        assert!(matches!(r, Response::Error { .. }), "{r:?}");
        assert_eq!(wire.wda.count("POST", "/actions"), 1, "stale target was tapped");
    }
}

#[tokio::test(start_paused = true)]
async fn core_wda_multiline_and_tab_are_literal_and_transformed_whitespace_is_unverified() {
    for (input, after, verified) in [
        ("北京\n上海", "北京\n上海", true),
        ("北京\n上海", "北京 上海", false),
        ("line\n", "line", false),
        ("line\n", "line ", false),
        ("hi\t", "hi", false),
        ("hi\nmore", "hi", false),
    ] {
        for submit in [false, true] {
            let w = wda();
            regression_field(&w, "TextView", json!(after));
            field_values(&w, &["", after]);
            let (mut e, wire) = regression_executor(&w).await;
            let req = Request::TypeText { text: input.into(), submit };
            let r = run(&mut e, req.clone()).await;
            assert_eq!(r.delivery(&req), Delivery::Sent, "{r:?}");
            let expected = if submit && verified { vec![input, "\n"] } else { vec![input] };
            assert_eq!(wire.keys(), expected, "literal controls must never be repaired/replayed");
            if !submit && after != "hi" {
                assert!(
                    matches!(r, Response::Text { outcome: Some(Outcome { field_verified: Some(v), .. }), .. } if v == verified),
                    "{r:?}"
                );
            }
            if submit && !verified {
                assert!(matches!(r, Response::Error { .. }), "unverified Return: {r:?}");
            }
        }
    }
    // An unchanged selection or a literal Return cannot prove readback, but is not a preflight refusal.
    for (before, input, after) in [("line", "line\n", "line"), ("line", "\n", "line")] {
        let w = wda();
        regression_field(&w, "TextField", json!(after));
        field_values(&w, &[before, after]);
        let (mut e, wire) = regression_executor(&w).await;
        let r = run(&mut e, Request::TypeText { text: input.into(), submit: false }).await;
        assert!(
            matches!(
                r,
                Response::Text {
                    outcome: Some(Outcome { delivery: Some(Delivery::Sent), field_verified: Some(false), .. }),
                    ..
                }
            ),
            "{r:?}"
        );
        assert_eq!(wire.keys(), [input]);
    }
    // Full replacement in a readable multiline TextView remains supported and verified before Return.
    let w = wda();
    regression_field(&w, "TextView", json!("北京\n上海"));
    w.on("POST", "/element/F/clear", Reply::value(Value::Null));
    field_values(&w, &["old", "", "北京\n上海"]);
    let (mut e, wire) = regression_executor(&w).await;
    let r = run(&mut e, Request::ReplaceText { text: "北京\n上海".into(), submit: true }).await;
    assert!(matches!(r, Response::Text { outcome: Some(Outcome { field_verified: Some(true), .. }), .. }), "{r:?}");
    assert_eq!(wire.keys(), ["北京\n上海", "\n"]);
}

#[tokio::test(start_paused = true)]
async fn core_wda_connection_evidence_distinguishes_untouched_from_partial_text() {
    // Initial read unavailable, keys cannot connect, clear cannot connect, clear succeeded then keys cannot connect,
    // insertion acknowledged then read failed, and unknown key receipt, respectively.
    for scene in 0..6 {
        let w = wda();
        regression_field(&w, "TextField", json!("hello"));
        w.on("POST", "/element/F/clear", Reply::value(Value::Null));
        field_values(&w, if scene >= 2 { &["old", "", "hello"] } else { &["", "hello"] });
        let (mut e, wire) = regression_executor(&w).await;
        match scene {
            0 => w.on("POST", "/elements", Reply::unavailable()),
            1 | 3 => w.on("POST", "/wda/keys", Reply::unavailable()),
            2 => w.on("POST", "/element/F/clear", Reply::unavailable()),
            4 => {
                w.on("GET", "/element/active", Reply::unavailable());
                w.once("GET", "/element/active", Reply::value(json!({"ELEMENT":"F"})))
            }
            _ => w.on("POST", "/wda/keys", Reply::interrupted()),
        };
        let attempt = crate::wda_text::attempt(&mut e, "hello", false, scene == 2 || scene == 3).await;
        assert_eq!(attempt.untouched_unavailable, scene <= 2, "scene {scene}: {:?}", attempt.response);
        assert!(wire.keys().len() <= 1, "no internal replay");
        if scene == 3 {
            assert_eq!(w.count("POST", "/element/F/clear"), 1);
        }
        if scene == 5 {
            assert_eq!(
                attempt.response.delivery(&Request::TypeText { text: "hello".into(), submit: false }),
                Delivery::Unknown
            );
        }
    }
}
