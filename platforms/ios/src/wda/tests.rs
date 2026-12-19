//! The WDA executor against phone-use-ios-wda's scripted fake: what it sends to WDA and what it answers

use base64::Engine;
use phone_use_ios_wda::fake::{Reply, ScriptedWda};
use phone_use_protocol::{Data, ElementSelector, Response};
use serde_json::{Value, json};

use super::*;
use crate::NativeCodec;

const W: f64 = 130.0;
const H: f64 = 280.0;

fn xml(rows: &[(&str, &str, i64)]) -> String {
    let rows: String = rows
        .iter()
        .map(|(kind, label, y)| {
            format!(
                r#"<XCUIElementType{kind} type="XCUIElementType{kind}" label="{label}" name="fixture-id:{label}" enabled="true" x="10" y="{y}" width="110" height="30"/>"#
            )
        })
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><XCUIElementTypeApplication type="XCUIElementTypeApplication" name="Settings" label="Settings" x="0" y="0" width="{W}" height="{H}"><XCUIElementTypeWindow type="XCUIElementTypeWindow" x="0" y="0" width="{W}" height="{H}">{rows}</XCUIElementTypeWindow></XCUIElementTypeApplication>"#
    )
}

fn png(w: u32, h: u32) -> String {
    let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x % 256) as u8, (y % 256) as u8, 90, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    base64::engine::general_purpose::STANDARD.encode(out.into_inner())
}

/// A WDA that is up, in Settings, unlocked, portrait, showing two rows
fn wda() -> ScriptedWda {
    let w = ScriptedWda::new();
    w.on("GET", "/status", Reply::Json(200, json!({"value": {"ready": true}, "sessionId": null})));
    w.on("GET", "/wda/activeAppInfo", Reply::value(json!({"bundleId": "com.apple.Preferences"})));
    w.on("GET", "/wda/screen", Reply::value(json!({"screenSize": {"width": W, "height": H}, "scale": 3})));
    w.on("GET", "/orientation", Reply::value(json!("PORTRAIT")));
    w.on("GET", "/rotation", Reply::value(json!({"x": 0, "y": 0, "z": 0})));
    w.on("GET", "/wda/locked", Reply::value(json!(false)));
    w.on("GET", "/appium/settings", Reply::value(json!({"waitForIdleTimeout": 10, "animationCoolOffTimeout": 2})));
    w.on("POST", "/appium/settings", Reply::value(json!({})));
    w.on("POST", "/actions", Reply::value(Value::Null));
    w.on("GET", "/source", Reply::value(json!(xml(&[("Button", "Wi-Fi", 50), ("Button", "Bluetooth", 100)]))));
    w.on("GET", "/screenshot", Reply::value(json!(png(390, 840))));
    w
}

fn info() -> DeviceInfo {
    DeviceInfo {
        udid: "00008101-TEST".into(),
        name: "iPhone".into(),
        product_type: "iPhone13,1".into(),
        product_version: "26.4.1".into(),
    }
}

async fn ready(w: &ScriptedWda) -> WdaExecutor<ScriptedWda> {
    let mut e = WdaExecutor::with_transport(w.clone(), info(), None, Box::new(NativeCodec), WdaOptions::default());
    assert!(e.prepare().await, "{}", e.status());
    e
}

/// A request in English, as the gateway sends it
async fn run<T: Transport + Clone + 'static>(e: &mut WdaExecutor<T>, req: Request) -> Response {
    let mut v = serde_json::to_value(&req).unwrap();
    v["lang"] = "en".into();
    e.handle_json(v).await
}

fn text(r: &Response) -> &str {
    match r {
        Response::Text { text, .. } => text,
        other => panic!("not a text: {other:?}"),
    }
}

fn jpeg_size(b64: &str) -> (u32, u32) {
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
    let img = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg).unwrap();
    (img.width(), img.height())
}

#[tokio::test(start_paused = true)]
async fn ready_state_and_status() {
    let w = wda();
    let mut e = ready(&w).await;
    let s = e.status();
    assert_eq!(
        (s["state"].as_str(), s["deviceState"].as_str(), s["wda"].as_bool()),
        (Some("ready"), Some("ready"), Some(true))
    );
    assert_eq!(s["screen"]["width"], W);
    let r = run(&mut e, Request::Status).await;
    let t = text(&r);
    assert!(t.contains("WDA ready: True") && t.contains("Foreground app: com.apple.Preferences"), "{t}");
    assert!(t.contains("Screen: 130x280 points") && t.contains("Locked: unlocked"), "{t}");
    let Response::Text { data: Some(Data::Status(d)), .. } = &r else { panic!("{r:?}") };
    assert!(d.wda_ready && !d.native && d.locked == Some(false));
}

/// WDA's PNG comes back scaled to points (3 pixels a point here), and a region zoomed
#[tokio::test(start_paused = true)]
async fn screenshots_are_scaled_to_points() {
    let w = wda();
    let mut e = ready(&w).await;
    let r = run(&mut e, Request::Screenshot { region: None }).await;
    let Response::Image { jpeg_base64, caption, geometry: Some(g) } = &r else { panic!("{r:?}") };
    assert_eq!(jpeg_size(jpeg_base64), (130, 280));
    assert!(caption.contains("130x280 points") && caption.contains("via WDA"), "{caption}");
    assert_eq!((g.width, g.height, g.coordinate_scale), (130, 280, 1.0));
    let r = run(&mut e, Request::Screenshot { region: Some((10.0, 10.0, 50.0, 25.0)) }).await;
    let Response::Image { jpeg_base64, geometry: Some(g), .. } = &r else { panic!("{r:?}") };
    assert_eq!(jpeg_size(jpeg_base64), (600, 300));
    assert_eq!(g.region.x, 10.0);
    assert_eq!(w.count("GET", "/screenshot"), 2);
}

#[tokio::test(start_paused = true)]
async fn requests_report_their_timings() {
    let w = wda();
    let mut e = ready(&w).await;
    let _ = e.take_timing();
    run(&mut e, Request::Screenshot { region: None }).await;
    let t = e.take_timing();
    assert!(t.contains("get_screenshot=1x") && t.contains("encode=1x"), "{t}");
    assert_eq!(e.take_timing(), "");
}

#[tokio::test]
async fn elements_are_listed_from_the_source() {
    let w = wda();
    let mut e = ready(&w).await;
    let r = run(&mut e, Request::ListElements { filter: String::new(), limit: 50, max_age_ms: 0, keep_locked: false })
        .await;
    let t = text(&r);
    assert!(t.contains("Wi-Fi") && t.contains("Bluetooth"), "{t}");
    let Response::Text { data: Some(Data::Elements { elements, matched_count, .. }), .. } = &r else { panic!("{r:?}") };
    assert_eq!(*matched_count, Some(2));
    assert_eq!((elements[0].label.as_str(), elements[0].x, elements[0].y), ("Wi-Fi", 10.0, 50.0));
    let r =
        run(&mut e, Request::ListElements { filter: "blue".into(), limit: 50, max_age_ms: 0, keep_locked: true }).await;
    assert!(text(&r).contains("Bluetooth") && !text(&r).contains("Wi-Fi"));
    assert!(w.count("GET", "/source") >= 2);
}

/// Tapping by text taps the element's centre with one W3C gesture; a missing one taps nothing
#[tokio::test(start_paused = true)]
async fn tap_element_taps_the_match() {
    let w = wda();
    let mut e = ready(&w).await;
    let req = |t: &str| Request::TapElement {
        text: t.into(),
        index: 0,
        max_age_ms: 0,
        scroll: None,
        selector: ElementSelector::default(),
    };
    let r = run(&mut e, req("Bluetooth")).await;
    assert!(text(&r).starts_with("Tapped"), "{r:?}");
    assert!(text(&r).contains("Bluetooth"), "{r:?}");
    assert_eq!(w.count("POST", "/actions"), 1);
    let r = run(&mut e, req("Cellular")).await;
    assert!(text(&r).contains("Not found"), "{r:?}");
    let Response::Text { outcome: Some(o), .. } = &r else { panic!() };
    assert!(o.tapped_nothing);
    assert_eq!(w.count("POST", "/actions"), 1, "nothing tapped");
}

#[tokio::test(start_paused = true)]
async fn taps_and_swipes_are_gestures() {
    let w = wda();
    let mut e = ready(&w).await;
    let r = run(&mut e, Request::Tap { x: 20.0, y: 40.0, count: 1 }).await;
    assert_eq!(text(&r), "Tapped (20,40)");
    assert_eq!(phone_use_protocol::DeliveryFacts::from_response(&r).primary, Some(Delivery::Sent));
    let r = run(&mut e, Request::Tap { x: 20.0, y: 40.0, count: 3 }).await;
    assert_eq!(text(&r), "Tapped (20,40), 3 times");
    let r = run(&mut e, Request::Swipe { from: (65.0, 200.0), to: (65.0, 60.0), seconds: 0.3, hold: 0.0 }).await;
    assert_eq!(text(&r), "Swiped (65,200) → (65,60)", "{r:?}");
    assert_eq!(w.count("POST", "/actions"), 3);
    let r = run(&mut e, Request::LongPress { x: 20.0, y: 40.0, seconds: 1.0 }).await;
    assert_eq!(text(&r), "Long-pressed (20,40) for 1 s");
    // the live view's finger can't be followed through WDA: the page sends the whole gesture
    let r = run(&mut e, Request::Touch { phase: TouchPhase::Down, x: 1.0, y: 1.0 }).await;
    assert!(matches!(r, Response::Error { retry_as_gesture: true, .. }), "{r:?}");
}

/// WDA's idle waits are made short once and stay so: no settings round trips around every gesture and settle; the
/// orientation is asked once while it is fresh
#[tokio::test(start_paused = true)]
async fn gestures_keep_wda_quick_and_the_orientation() {
    let w = wda();
    let mut e = ready(&w).await;
    let round = async |e: &mut WdaExecutor<ScriptedWda>| {
        run(e, Request::Tap { x: 20.0, y: 40.0, count: 1 }).await;
        run(e, Request::Swipe { from: (65.0, 200.0), to: (65.0, 60.0), seconds: 0.3, hold: 0.0 }).await;
        run(e, Request::Screenshot { region: None }).await;
    };
    round(&mut e).await;
    let (settings, orientations) = (w.count("POST", "/appium/settings"), w.count("GET", "/orientation"));
    round(&mut e).await;
    round(&mut e).await;
    assert_eq!(w.count("POST", "/actions"), 6);
    assert_eq!(w.count("POST", "/appium/settings"), settings, "set once");
    assert_eq!(w.count("GET", "/appium/settings"), 0, "no baseline to go back to");
    assert_eq!(w.count("GET", "/orientation"), orientations);
    // another app in front may be turned: the next screenshot asks again
    run(&mut e, Request::PressButton { button: "home".into() }).await;
    run(&mut e, Request::Screenshot { region: None }).await;
    assert!(w.count("GET", "/orientation") > orientations);
}

/// Typing: a keyboard first, the keys, then the field read back
#[tokio::test(start_paused = true)]
async fn type_text_reads_the_field_back() {
    let w = wda();
    let mut e = ready(&w).await;
    // no keyboard and no focused input: nothing typed
    w.on("POST", "/elements", Reply::value(json!([])));
    w.on("GET", "/element/active", Reply::Json(404, json!({"value": {"error": "no such element", "message": "none"}})));
    let r = run(&mut e, Request::TypeText { text: "hello".into(), submit: false }).await;
    assert!(matches!(&r, Response::Error { message, .. } if message.contains("No keyboard")), "{r:?}");
    assert_eq!(w.count("POST", "/wda/keys"), 0);

    w.on("POST", "/elements", Reply::value(json!([{"ELEMENT": "K"}])));
    w.on("GET", "/element/active", Reply::value(json!({"ELEMENT": "F"})));
    w.on("GET", "/element/F/attribute/type", Reply::value(json!("XCUIElementTypeTextField")));
    w.on("GET", "/element/F/attribute/placeholderValue", Reply::value(Value::Null));
    w.on("GET", "/element/F/attribute/value", Reply::value(json!("hello")));
    w.once("GET", "/element/F/attribute/value", Reply::value(json!("")));
    w.on("POST", "/wda/keys", Reply::value(Value::Null));
    let r = run(&mut e, Request::TypeText { text: "hello".into(), submit: true }).await;
    assert_eq!(text(&r), "Typed 5 characters and pressed Return", "{r:?}");
    let Response::Text { outcome: Some(o), .. } = &r else { panic!() };
    assert_eq!(o.field_verified, Some(true));
    assert_eq!(w.count("POST", "/wda/keys"), 2, "the text, then Return");
}

include!("../../tests/fixtures/m3-text.rs");

#[tokio::test(start_paused = true)]
async fn m3_text_verified_has_two_value_reads_and_no_source_dumps() {
    for (kind, after, submit, _, keys) in
        text_scenes().into_iter().filter(|(kind, _, _, code, _)| *kind == "TextField" && code.is_none())
    {
        let w = wda();
        text_field(&w, kind, after);
        let mut e = ready(&w).await;
        e.ensure_unlocked().await.unwrap();
        let sources = w.count("GET", "/source");
        let r = run(&mut e, Request::TypeText { text: "hello".into(), submit }).await;
        assert!(matches!(r, Response::Text { outcome: Some(Outcome { field_verified: Some(true), .. }), .. }), "{r:?}");
        assert_eq!(w.count("GET", "/element/F/attribute/value"), 2);
        assert_eq!(
            w.count("GET", "/element/active"),
            if submit { 4 } else { 2 },
            "append uses targeted focus readback"
        );
        assert_eq!(w.count("GET", "/source"), sources);
        assert_eq!(w.count("POST", "/wda/keys"), keys);
    }
}

#[tokio::test(start_paused = true)]
async fn m3_text_unreadable_preflight_and_postflight_never_submit() {
    for (kind, after, _, expected, keys) in text_scenes().into_iter().filter(|(_, _, _, code, _)| code.is_some()) {
        let expected = expected.unwrap();
        let w = wda();
        text_field(&w, kind, after);
        let mut e = ready(&w).await;
        let req = Request::TypeText { text: "hello".into(), submit: true };
        let r = run(&mut e, req.clone()).await;
        assert!(matches!(&r, Response::Error { error: Some(e), .. } if e.code == expected), "{r:?}");
        assert_eq!(w.count("POST", "/wda/keys"), keys);
        assert_eq!(r.delivery(&req), if keys == 0 { Delivery::NotSent } else { Delivery::Sent });
        assert_eq!(
            w.count("GET", "/element/F/attribute/value"),
            if kind == "SecureTextField" {
                0
            } else if expected == phone_use_protocol::ErrorCode::FieldMismatch {
                4
            } else {
                2
            }
        );
    }
}

#[tokio::test(start_paused = true)]
async fn m3_text_unknown_never_replays_or_submits() {
    for reply in [
        Reply::interrupted(),
        Reply::Json(404, json!({"value":{"error":"invalid session id","message":"private-canary"}})),
    ] {
        let w = wda();
        text_field(&w, "TextField", json!("private-canary"));
        w.on("POST", "/wda/keys", reply);
        let mut e = ready(&w).await;
        let req = Request::TypeText { text: "private-canary".into(), submit: true };
        let r = run(&mut e, req.clone()).await;
        assert_eq!(r.delivery(&req), Delivery::Unknown);
        assert_eq!(w.count("POST", "/wda/keys"), 1);
        assert_eq!(w.count("GET", "/element/F/attribute/value"), 1);
        assert!(!serde_json::to_string(&r).unwrap().contains("private-canary"));
        run(&mut e, Request::TypeText { text: "again".into(), submit: false }).await;
        assert_eq!(w.count("POST", "/wda/keys"), 1, "unknown input quarantines on the next request");
    }
}

#[tokio::test(start_paused = true)]
async fn m3_text_errors_and_logs_redact_input_readback_and_sdk_content() {
    #[derive(Clone)]
    struct Log(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Log {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let output = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let writer = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .without_time()
        .with_writer(move || Log(writer.clone()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    for sdk_failure in [false, true] {
        let w = wda();
        text_field(&w, "TextField", json!("readback-canary"));
        if sdk_failure {
            w.on(
                "POST",
                "/wda/keys",
                Reply::Json(500, json!({"value":{"error":"unknown error","message":"sdk-canary input-canary"}})),
            );
        }
        let mut e = ready(&w).await;
        let r = run(&mut e, Request::TypeText { text: "input-canary".into(), submit: true }).await;
        let error = serde_json::to_string(&r).unwrap();
        for secret in ["input-canary", "readback-canary", "sdk-canary"] {
            assert!(!error.contains(secret), "{error}");
        }
    }
    let logs = String::from_utf8(output.lock().unwrap().clone()).unwrap();
    for secret in ["input-canary", "readback-canary", "sdk-canary"] {
        assert!(!logs.contains(secret), "{logs}");
    }
}

#[tokio::test(start_paused = true)]
async fn m3_text_focus_loss_and_read_deadline_never_send_return() {
    for cancel in [false, true] {
        let w = wda();
        text_field(&w, "TextField", json!("hello"));
        let mut e = ready(&w).await;
        e.ensure_unlocked().await.unwrap();
        w.on("GET", "/element/F/attribute/value", Reply::Hang);
        let abort = crate::Abort::new();
        let signal = abort.clone();
        let req = Request::TypeText { text: "hello".into(), submit: true };
        let started = phone_use_runtime::Instant::now();
        let (r, ()) = tokio::join!(e.handle_with_abort(req.clone(), crate::Meta::default(), abort), async move {
            if cancel {
                phone_use_runtime::time::sleep(Duration::from_millis(50)).await;
                signal.cancel();
            }
        });
        assert_eq!(r.delivery(&req), Delivery::Sent, "{r:?}");
        assert_eq!(w.count("POST", "/wda/keys"), 1);
        assert_eq!(w.count("GET", "/element/F/attribute/value"), 2);
        assert!(started.elapsed() <= Duration::from_millis(if cancel { 50 } else { 8000 }));
        assert!(matches!(r, Response::Error { error: Some(_), .. }));
    }
    let w = wda();
    text_field(&w, "TextField", json!("hello"));
    // Two preflight focus checks see F; postflight sees no field. Exact text in F is insufficient.
    w.on("GET", "/element/active", Reply::value(Value::Null));
    w.once("GET", "/element/active", Reply::value(json!({"ELEMENT":"F"})));
    w.once("GET", "/element/active", Reply::value(json!({"ELEMENT":"F"})));
    let mut e = ready(&w).await;
    let r = run(&mut e, Request::TypeText { text: "hello".into(), submit: true }).await;
    assert!(
        matches!(r, Response::Error { error: Some(e), .. } if e.code == phone_use_protocol::ErrorCode::ContextChanged)
    );
    assert_eq!(w.count("POST", "/wda/keys"), 1);
    assert_eq!(w.count("GET", "/element/F/attribute/value"), 1);
}

#[tokio::test(start_paused = true)]
async fn buttons_go_through_wda() {
    let w = wda();
    let mut e = ready(&w).await;
    w.on("POST", "/wda/pressButton", Reply::value(Value::Null));
    w.on("POST", "/wda/performIoHidEvent", Reply::value(Value::Null));
    let r = run(&mut e, Request::PressButton { button: "volume_up".into() }).await;
    assert_eq!(text(&r), "Pressed volume_up");
    assert_eq!(w.count("POST", "/wda/pressButton"), 1);
    // Home: through IOHID first, confirmed by SpringBoard coming to the front
    w.on("GET", "/wda/activeAppInfo", Reply::value(json!({"bundleId": SPRINGBOARD})));
    let r = run(&mut e, Request::PressButton { button: "home".into() }).await;
    assert_eq!(text(&r), "Pressed home", "{r:?}");
    assert_eq!(w.count("POST", "/wda/performIoHidEvent"), 1);
    // an alert in the way: Home isn't pressed
    w.on("GET", "/alert/text", Reply::value(json!("Allow “Maps” to use your location?")));
    let r = run(&mut e, Request::PressButton { button: "home".into() }).await;
    assert!(text(&r).contains("not pressed"), "{r:?}");
    let Response::Text { outcome: Some(o), .. } = &r else { panic!() };
    assert!(o.alert_reported);
    assert_eq!(w.count("POST", "/wda/performIoHidEvent"), 1);
}

use phone_use_ios_wda::client::SPRINGBOARD;

#[tokio::test(start_paused = true)]
async fn guarded_wda_launch_releases_reads_early_but_not_input_preflight() {
    let w = wda();
    let mut e = ready(&w).await;
    w.on("POST", "/wda/apps/launchUnattached", Reply::value(Value::Null));
    w.on("GET", "/alert/text", Reply::value(Value::Null));
    let started = tokio::time::Instant::now();
    let r = run(&mut e, Request::LaunchApp { app: "com.apple.Preferences".into() }).await;
    assert_eq!(text(&r), "Launched com.apple.Preferences");
    let initial = e.observation_context().await.unwrap();
    let image = run(&mut e, Request::Observe { limit: 0, snapshot_timeout_ms: 0 }).await;
    assert!(matches!(image, Response::Text { .. }));
    assert_eq!(e.observed_app(&initial).await.as_deref(), Some("com.apple.Preferences"));
    assert!(started.elapsed() < Duration::from_millis(800), "early read consumed input barrier");
    let prior = w.count("GET", "/rotation");
    assert_eq!(e.frame_guard_context().await.as_deref(), Some(initial.as_str()));
    assert!(started.elapsed() >= Duration::from_millis(800));
    assert_eq!(w.count("GET", "/rotation"), prior + 1);
    assert_eq!(w.count("POST", "/wda/apps/launchUnattached"), 1);
    assert_eq!(w.count("POST", "/actions"), 0);
}

#[tokio::test(start_paused = true)]
async fn apps_launch_and_terminate() {
    let w = wda();
    let mut e = ready(&w).await;
    w.on("POST", "/wda/apps/launchUnattached", Reply::value(Value::Null));
    w.on("POST", "/wda/apps/terminate", Reply::value(json!(true)));
    w.on("GET", "/wda/activeAppInfo", Reply::value(json!({"bundleId": "com.example.app"})));
    let r = run(&mut e, Request::LaunchApp { app: "com.example.app".into() }).await;
    assert_eq!(text(&r), "Launched com.example.app", "{r:?}");
    let r = run(&mut e, Request::TerminateApp { app: "com.example.app".into() }).await;
    assert_eq!(text(&r), "Terminated com.example.app");
    // names need the app list, which comes from the device (none here)
    let r = run(&mut e, Request::LaunchApp { app: "Maps".into() }).await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    // links outside the allowed schemes aren't opened
    let r = run(&mut e, Request::OpenUrl { url: "prefs:root=WIFI".into() }).await;
    assert!(matches!(r, Response::Error { .. }));
}

#[tokio::test(start_paused = true)]
async fn a_locked_phone_is_said_before_acting() {
    let w = wda();
    let mut e = ready(&w).await;
    w.on("GET", "/wda/locked", Reply::value(json!(true)));
    w.on("GET", "/wda/activeAppInfo", Reply::value(json!({"bundleId": SPRINGBOARD})));
    w.on("GET", "/source", Reply::value(json!(xml(&[("Other", "UIA.SleepLockScreen", 50)]))));
    let r = run(&mut e, Request::Tap { x: 1.0, y: 1.0, count: 1 }).await;
    assert!(matches!(&r, Response::Error { message, .. } if message.contains("locked")), "{r:?}");
    assert_eq!(w.count("POST", "/actions"), 0);
}

/// WDA not answering: `error`/`unreachable`, requests refused as not sent; the passcode prompt told apart; a WDA
/// that comes up is found by the next request
#[tokio::test(start_paused = true)]
async fn state_tells_unreachable_passcode_and_recovery() {
    let w = ScriptedWda::new();
    w.on("GET", "/status", Reply::unavailable());
    let mut e = WdaExecutor::with_transport(w.clone(), info(), None, Box::new(NativeCodec), WdaOptions::default());
    assert!(!e.wait_ready(Duration::from_secs(1)).await);
    let s = e.status();
    assert_eq!((s["state"].as_str(), s["problem"].as_str()), (Some("error"), Some("unreachable")), "{s}");
    assert_eq!(s["deviceState"], "wda_starting");
    let r = run(&mut e, Request::Tap { x: 1.0, y: 1.0, count: 1 }).await;
    assert_eq!(r.failure_stage(), Some(FailureStage::Connect), "{r:?}");
    // testmanagerd began enabling automation mode a while ago and didn't finish: the passcode prompt
    lock(&e.automation).waiting_since = Some(Instant::now() - phone_use_ios_wda::automation::PROMPT_AFTER);
    assert!(!e.prepare().await);
    let s = e.status();
    assert_eq!(
        (s["problem"].as_str(), s["deviceState"].as_str()),
        (Some("automation_passcode"), Some("needs_automation_pin"))
    );
    assert!(s["error"].as_str().unwrap().contains("Enable UI Automation"));
    let snapshot = run(&mut e, Request::Daemon).await;
    assert!(text(&snapshot).contains("needs_automation_pin"));
    // WDA comes up: the next request finds it
    let up = wda();
    for (m, p, r) in [
        ("GET", "/status", Reply::Json(200, json!({"value": {"ready": true}}))),
        ("GET", "/wda/activeAppInfo", Reply::value(json!({"bundleId": "com.apple.Preferences"}))),
        ("GET", "/wda/screen", Reply::value(json!({"screenSize": {"width": W, "height": H}}))),
        ("GET", "/orientation", Reply::value(json!("PORTRAIT"))),
        ("GET", "/wda/locked", Reply::value(json!(false))),
        ("GET", "/appium/settings", Reply::value(json!({}))),
        ("POST", "/appium/settings", Reply::value(json!({}))),
        ("POST", "/actions", Reply::value(Value::Null)),
    ] {
        w.on(m, p, r);
    }
    drop(up);
    let r = run(&mut e, Request::Tap { x: 1.0, y: 1.0, count: 1 }).await;
    assert_eq!(text(&r), "Tapped (1,1)", "{r:?}");
    assert_eq!(e.status()["state"], "ready");
    assert!(lock(&e.automation).waiting_since.is_none(), "forgotten once ready");
}

/// Requests that go unanswered make WDA count as stuck: said in the status, requests no longer sent
#[tokio::test(start_paused = true)]
async fn an_unanswering_wda_is_stuck() {
    let w = wda();
    let mut e = ready(&w).await;
    w.on("GET", "/wda/activeAppInfo", Reply::timeout());
    w.on("GET", "/wda/locked", Reply::timeout());
    w.on("POST", "/actions", Reply::timeout());
    for _ in 0..3 {
        let r = run(&mut e, Request::Tap { x: 1.0, y: 1.0, count: 1 }).await;
        assert!(matches!(r, Response::Error { .. }), "{r:?}");
        if e.status()["problem"] == "stuck" {
            break;
        }
    }
    let s = e.status();
    assert_eq!((s["state"].as_str(), s["problem"].as_str()), (Some("error"), Some("stuck")), "{s}");
    assert_eq!(s["deviceState"], "wda_starting");
}

#[tokio::test(start_paused = true)]
async fn wda_only_requests_are_refused_without_wda() {
    let w = wda();
    let mut e = ready(&w).await;
    let r = run(&mut e, Request::MjpegStream).await;
    assert!(matches!(&r, Response::Error { message, .. } if message.contains("not supported")), "{r:?}");
    let r = run(&mut e, Request::ListDevices).await;
    assert!(text(&r).contains("00008101-TEST"));
}

/// An agent's swipes some seconds apart don't each ask WDA whether the phone locked: a touch keeps it awake. The
/// ask comes back once the touches stop a while, and at the latest a minute after WDA last answered
#[tokio::test(start_paused = true)]
async fn gestures_in_a_row_stand_in_for_the_lock_check() {
    use std::time::Duration;
    let w = wda();
    let mut e = ready(&w).await;
    let swipe = Request::Swipe { from: (65.0, 200.0), to: (65.0, 60.0), seconds: 0.3, hold: 0.0 };
    run(&mut e, swipe.clone()).await;
    let asked = w.count("GET", "/wda/locked");
    // asked 40 s ago, touched 12 s ago
    let ago = |s: u64| Some(Instant::now() - Duration::from_secs(s));
    (e.lock_checked_at, e.unlocked_at) = (ago(40), ago(12));
    run(&mut e, swipe.clone()).await;
    assert_eq!(w.count("GET", "/wda/locked"), asked, "touched 12 s ago: no ask");
    assert!(e.unlocked_at.is_some_and(|t| t.elapsed() < Duration::from_secs(1)), "the swipe counts as a touch");
    // asked over a minute ago
    (e.lock_checked_at, e.unlocked_at) = (ago(61), ago(5));
    run(&mut e, swipe.clone()).await;
    let asked_again = w.count("GET", "/wda/locked");
    assert!(asked_again > asked, "a minute since WDA last said: asked again");
    // untouched 30 s
    (e.lock_checked_at, e.unlocked_at) = (ago(30), ago(30));
    run(&mut e, swipe).await;
    assert!(w.count("GET", "/wda/locked") > asked_again, "untouched 30 s: asked again");
}

/// An observation right after a swipe lists the elements from the swipe's read of the list at rest: no second read
#[tokio::test(start_paused = true)]
async fn observing_after_a_swipe_reuses_its_read_of_the_stopped_list() {
    let w = wda();
    let labels: Vec<String> = (0..14).map(|i| format!("Row {i}")).collect();
    let rows: Vec<(&str, &str, i64)> =
        labels.iter().enumerate().map(|(i, l)| ("Cell", l.as_str(), 10 + 18 * i as i64)).collect();
    w.on("GET", "/source", Reply::value(json!(xml(&rows))));
    let mut e = ready(&w).await;
    run(&mut e, Request::Swipe { from: (65.0, 400.0), to: (65.0, 100.0), seconds: 0.3, hold: 0.0 }).await;
    let reads = w.count("GET", "/source");
    let r = run(&mut e, Request::Observe { limit: 50, snapshot_timeout_ms: 5000 }).await;
    assert!(text(&r).contains("Row 5"), "{r:?}");
    assert_eq!(w.count("GET", "/source"), reads, "the swipe's read was used");
    // later than that, the observation reads again
    e.core.stopped.as_mut().unwrap().0 = Instant::now() - std::time::Duration::from_secs(2);
    run(&mut e, Request::Observe { limit: 50, snapshot_timeout_ms: 5000 }).await;
    assert!(w.count("GET", "/source") > reads);
}

/// A scripted device that cancels at the actual send boundary, without timers or polling races.
#[derive(Clone)]
struct CancelAfterInputs {
    wda: ScriptedWda,
    abort: crate::Abort,
    inputs: Arc<std::sync::atomic::AtomicUsize>,
    after: usize,
}

impl Transport for CancelAfterInputs {
    async fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<Vec<u8>>,
        timeout: Duration,
    ) -> std::io::Result<(u16, Vec<u8>)> {
        if method == "POST"
            && (path.ends_with("/actions") || path.ends_with("/wda/keys"))
            && self.inputs.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 == self.after
        {
            self.abort.cancel();
        }
        if method == "GET" && path.contains("/source") {
            let n = self.inputs.load(std::sync::atomic::Ordering::SeqCst);
            return Ok((200, json!({"value":xml(&[("Button", &format!("Page {n}"), 50)])}).to_string().into_bytes()));
        }
        self.wda.send(method, path, body, timeout).await
    }
}

#[tokio::test(start_paused = true)]
async fn cancelled_scroll_search_sends_no_more_swipes_or_target_tap() {
    // Missing target would cause another swipe; a newly visible target would cause a tap.
    for wanted in ["Never shown", "Page 2"] {
        let abort = crate::Abort::new();
        let transport = CancelAfterInputs { wda: wda(), abort: abort.clone(), inputs: Arc::default(), after: 2 };
        let mut e =
            WdaExecutor::with_transport(transport.clone(), info(), None, Box::new(NativeCodec), WdaOptions::default());
        assert!(e.prepare().await);
        let req = Request::TapElement {
            text: wanted.into(),
            index: 0,
            max_age_ms: 0,
            scroll: Some(phone_use_protocol::ScrollSearch { down: true, max: 5 }),
            selector: ElementSelector::default(),
        };
        let response = e.handle_with_abort(req.clone(), crate::Meta::default(), abort).await;
        assert!(matches!(response, Response::Error { .. }), "{response:?}");
        assert_eq!(response.delivery(&req), Delivery::Sent);
        assert_eq!(transport.inputs.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(transport.wda.count("POST", "/actions"), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn m3_pixel_settle_does_not_read_source_and_reuses_its_last_screenshot() {
    let w = wda();
    let mut e = ready(&w).await;
    w.on("GET", "/source", Reply::Hang);
    let start = phone_use_runtime::time::Instant::now();
    let r = run(&mut e, Request::Settle { max_ms: 400, automatic: false, scope: None }).await;
    assert_eq!(serde_json::to_value(&r).unwrap()["outcome"]["settle"]["status"], "stable");
    assert_eq!(serde_json::to_value(&r).unwrap()["outcome"]["settle"]["scope"], "pixels");
    assert_eq!(text(&r), "The picture has stopped changing");
    assert!(start.elapsed() <= Duration::from_millis(400));
    assert_eq!(w.count("GET", "/source"), 0);
    assert_eq!(w.count("GET", "/screenshot"), 2);
    assert!(matches!(run(&mut e, Request::Screenshot { region: None }).await, Response::Image { .. }));
    assert_eq!(w.count("GET", "/screenshot"), 2, "reuse decoded pixels; no third screenshot");
}

#[tokio::test(start_paused = true)]
async fn m3_slow_screenshots_fall_back_to_stopped_tree_and_observe_reuses_it() {
    let w = wda();
    let mut e = ready(&w).await;
    w.on("GET", "/screenshot", Reply::Hang);
    let start = phone_use_runtime::time::Instant::now();
    let r = run(&mut e, Request::Swipe { from: (65., 200.), to: (65., 60.), seconds: 0.3, hold: 0. }).await;
    assert_eq!(text(&r), "Swiped (65,200) → (65,60)");
    let value = serde_json::to_value(&r).unwrap();
    assert_eq!(value["outcome"]["settle"]["status"], "stable");
    assert_eq!(value["outcome"]["settle"]["scope"], "tree");
    assert!(!e.client.stalled(), "a local screenshot budget must not poison source/input health");
    assert_eq!(e.client.unanswered(), 0);
    assert!(start.elapsed() <= Duration::from_millis(2900));
    let reads = w.count("GET", "/source");
    assert_eq!(reads, 2);
    run(&mut e, Request::Observe { limit: 50, snapshot_timeout_ms: 5000 }).await;
    assert_eq!(w.count("GET", "/source"), reads, "the fallback's stopped list was reused");
}

#[tokio::test(start_paused = true)]
async fn m3_unverified_is_structured_and_localized_when_both_evidence_paths_time_out() {
    for lang in ["en", "zh"] {
        let w = wda();
        let mut e = ready(&w).await;
        w.on("GET", "/screenshot", Reply::Hang);
        w.on("GET", "/source", Reply::Hang);
        let start = phone_use_runtime::time::Instant::now();
        let r = e
            .handle_json(json!({"op":"swipe","from":[65.,200.],"to":[65.,60.],"seconds":0.3,"hold":0.,"lang":lang}))
            .await;
        let value = serde_json::to_value(&r).unwrap();
        assert_eq!(value["outcome"]["settle"]["status"], "unverified");
        assert_eq!(value["outcome"]["settle"]["reason"], "no_cheap_evidence");
        let t = text(&r);
        assert!(!t.contains("Unverified") && !t.contains("BudgetExceeded"), "{t}");
        assert!(t.contains(if lang == "en" { "not been confirmed at rest" } else { "尚未确认列表停止" }), "{t}");
        assert!(start.elapsed() <= Duration::from_millis(2900));
        assert_eq!(w.count("GET", "/source"), 1);
        assert_eq!(w.count("POST", "/actions"), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn m3_stopped_tree_is_reused_by_explicit_settle_without_extra_io() {
    let w = wda();
    let mut e = ready(&w).await;
    run(&mut e, Request::Swipe { from: (65., 200.), to: (65., 60.), seconds: 0.3, hold: 0. }).await;
    let sources = w.count("GET", "/source");
    let captures = w.count("GET", "/screenshot");
    let r = run(&mut e, Request::Settle { max_ms: 400, automatic: false, scope: None }).await;
    assert_eq!(serde_json::to_value(&r).unwrap()["outcome"]["settle"]["status"], "stable");
    assert_eq!(w.count("GET", "/source"), sources);
    assert_eq!(w.count("GET", "/screenshot"), captures);
}

#[tokio::test(start_paused = true)]
async fn m3_default_then_budget_is_400ms_while_explicit_settle_keeps_its_maximum() {
    for automatic in [false, true] {
        let w = wda();
        let mut e = ready(&w).await;
        w.on("GET", "/screenshot", Reply::Hang);
        let start = phone_use_runtime::time::Instant::now();
        let r = run(&mut e, Request::Settle { max_ms: 5000, automatic, scope: None }).await;
        assert_eq!(start.elapsed(), Duration::from_millis(if automatic { 0 } else { 5000 }));
        assert_eq!(
            serde_json::to_value(&r).unwrap()["outcome"]["settle"]["status"],
            if automatic { "unverified" } else { "timed_out" }
        );
        assert_eq!(w.count("GET", "/source"), 0, "then readback owns its own necessary source read");
    }
}

#[tokio::test(start_paused = true)]
async fn m3_wait_source_timeout_is_inside_budget_and_cancellation_wakes_hanging_read() {
    for cancel in [false, true] {
        let w = wda();
        let mut e = ready(&w).await;
        w.on("GET", "/source", Reply::Hang);
        e.state = State::Error(WdaProblem::Stuck, "source unavailable".into());
        let statuses = w.count("GET", "/status");
        w.on("GET", "/status", Reply::Hang);
        let abort = crate::Abort::new();
        let signal = abort.clone();
        let req = Request::WaitFor { text: "Absent".into(), timeout_ms: 500, selector: ElementSelector::default() };
        let start = phone_use_runtime::time::Instant::now();
        let work = e.handle_with_abort(req.clone(), crate::Meta::default(), abort);
        let trigger = async move {
            if cancel {
                phone_use_runtime::time::sleep(Duration::from_millis(50)).await;
                signal.cancel();
            }
        };
        let (r, ()) = tokio::join!(work, trigger);
        assert!(matches!(r, Response::Error { .. }));
        assert_eq!(r.delivery(&req), Delivery::NotSent);
        assert!(start.elapsed() <= Duration::from_millis(if cancel { 50 } else { 500 }));
        assert_eq!(w.count("GET", "/source"), 1);
        assert_eq!(w.count("POST", "/actions"), 0);
        assert_eq!(w.count("GET", "/status"), statuses, "no unbudgeted readiness probe before wait");
    }
}

#[tokio::test(start_paused = true)]
async fn m3_cancelled_atomic_wda_scroll_awaits_up_and_never_sends_next_input() {
    let abort = crate::Abort::new();
    let transport = CancelAfterInputs { wda: wda(), abort: abort.clone(), inputs: Arc::default(), after: 1 };
    let mut e =
        WdaExecutor::with_transport(transport.clone(), info(), None, Box::new(NativeCodec), WdaOptions::default());
    assert!(e.prepare().await);
    let req = Request::TapElement {
        text: "Absent".into(),
        index: 0,
        max_age_ms: 0,
        scroll: Some(phone_use_protocol::ScrollSearch { down: true, max: 5 }),
        selector: ElementSelector::default(),
    };
    let r = e.handle_with_abort(req.clone(), crate::Meta::default(), abort).await;
    assert!(matches!(r, Response::Error { .. }));
    assert_eq!(r.delivery(&req), Delivery::Sent);
    assert_eq!(transport.wda.count("POST", "/actions"), 1);
    assert!(!e.core.release_unknown, "the acknowledged atomic body includes pointerUp");
}

#[tokio::test(start_paused = true)]
async fn m3_unknown_wda_scroll_is_not_retried_and_blocks_further_input() {
    let w = wda();
    let mut e = ready(&w).await;
    w.on("POST", "/actions", Reply::interrupted());
    let req = Request::TapElement {
        text: "Absent".into(),
        index: 0,
        max_age_ms: 0,
        scroll: Some(phone_use_protocol::ScrollSearch { down: true, max: 5 }),
        selector: ElementSelector::default(),
    };
    let r = run(&mut e, req.clone()).await;
    assert!(matches!(r, Response::Error { .. }));
    assert_eq!(r.delivery(&req), Delivery::Unknown);
    assert_eq!(w.count("POST", "/actions"), 1);
    let req = Request::Tap { x: 1., y: 1., count: 1 };
    let r = run(&mut e, req.clone()).await;
    assert_eq!(r.delivery(&req), Delivery::Unknown);
    assert_eq!(w.count("POST", "/actions"), 1);
}

#[tokio::test(start_paused = true)]
async fn x1_shared_wda_cancellation_fixture() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../../../core/execution/tests/fixtures/x1.json")).unwrap();
    for case in fixture["cancellation"].as_array().unwrap() {
        let fault = case["fault"].as_str().unwrap();
        let abort = crate::Abort::new();
        let transport = CancelAfterInputs { wda: wda(), abort: abort.clone(), inputs: Arc::default(), after: 1 };
        let mut e =
            WdaExecutor::with_transport(transport.clone(), info(), None, Box::new(NativeCodec), WdaOptions::default());
        assert!(e.prepare().await);
        if fault == "before" {
            abort.cancel();
        }
        if matches!(fault, "lost" | "late" | "timeout") {
            transport.wda.on("POST", "/actions", if fault == "lost" { Reply::interrupted() } else { Reply::Hang });
        }
        let req = Request::TapElement {
            text: "Absent".into(),
            index: 0,
            max_age_ms: 0,
            scroll: Some(phone_use_protocol::ScrollSearch { down: true, max: 3 }),
            selector: Default::default(),
        };
        let r = e.handle_with_abort(req.clone(), crate::Meta::default(), abort.clone()).await;
        if fault == "duplicate" {
            abort.cancel();
        }
        assert_eq!(serde_json::to_value(r.delivery(&req)).unwrap(), case["delivery"], "{case}: {r:?}");
        assert_eq!(transport.wda.count("POST", "/actions") as u64, case["writes"].as_u64().unwrap());
        assert_eq!(e.core.release_unknown, case["blocked"] == true, "{case}");
        if case["blocked"] == true {
            // A late success on the retired request cannot authorize another Down.
            transport.wda.on("POST", "/actions", Reply::value(json!({})));
            let next = run(&mut e, Request::Tap { x: 1., y: 1., count: 1 }).await;
            assert!(matches!(next, Response::Error { .. }));
            assert_eq!(transport.wda.count("POST", "/actions"), 1);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn cancelled_typing_does_not_send_return_and_reports_sent() {
    let abort = crate::Abort::new();
    let w = wda();
    w.on("POST", "/elements", Reply::value(json!([{"ELEMENT":"keyboard"}])));
    w.on("POST", "/wda/keys", Reply::value(Value::Null));
    // A readable focus authorizes the text on either path; cancellation follows its acknowledgement.
    w.on("GET", "/element/active", Reply::value(json!({"ELEMENT":"F"})));
    w.on("GET", "/element/F/attribute/type", Reply::value(json!("XCUIElementTypeTextField")));
    w.on("GET", "/element/F/attribute/placeholderValue", Reply::value(Value::Null));
    w.on("GET", "/element/F/attribute/value", Reply::value(json!("")));
    let transport = CancelAfterInputs { wda: w, abort: abort.clone(), inputs: Arc::default(), after: 1 };
    let mut e =
        WdaExecutor::with_transport(transport.clone(), info(), None, Box::new(NativeCodec), WdaOptions::default());
    assert!(e.prepare().await);
    let req = Request::TypeText { text: "draft".into(), submit: true };
    let response = e.handle_with_abort(req.clone(), crate::Meta::default(), abort).await;
    assert!(matches!(response, Response::Error { .. }), "{response:?}");
    assert_eq!(response.delivery(&req), Delivery::Sent);
    assert_eq!(transport.inputs.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn cancelled_before_start_sends_nothing_and_reports_not_sent() {
    let w = wda();
    let mut e = ready(&w).await;
    let before = w.requests().len();
    let abort = crate::Abort::new();
    abort.cancel();
    let req = Request::Tap { x: 10.0, y: 20.0, count: 1 };
    let response = e.handle_with_abort(req.clone(), crate::Meta::default(), abort).await;
    assert_eq!(response.delivery(&req), Delivery::NotSent);
    assert_eq!(w.requests().len(), before);
}

#[tokio::test(start_paused = true)]
async fn cancelled_input_with_lost_reply_reports_unknown_without_retry() {
    let abort = crate::Abort::new();
    let w = wda();
    w.on("POST", "/actions", Reply::interrupted());
    let transport = CancelAfterInputs { wda: w, abort: abort.clone(), inputs: Arc::default(), after: 1 };
    let mut e =
        WdaExecutor::with_transport(transport.clone(), info(), None, Box::new(NativeCodec), WdaOptions::default());
    assert!(e.prepare().await);
    let req = Request::Tap { x: 10.0, y: 20.0, count: 1 };
    let response = e.handle_with_abort(req.clone(), crate::Meta::default(), abort).await;
    assert_eq!(response.delivery(&req), Delivery::Unknown, "{response:?}");
    assert_eq!(transport.inputs.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn supervisor_exit_backoff_no_replay_and_fresh_observation() {
    use std::{cell::Cell, rc::Rc};
    let w = wda();
    let mut e = ready(&w).await;
    let launches = Rc::new(Cell::new(0));
    let calls = launches.clone();
    e.set_restart(Box::new(move || {
        calls.set(calls.get() + 1);
        Box::pin(async { Ok(()) })
    }));
    let old_generation = e.client.session_generation();
    w.on("GET", "/status", Reply::unavailable());
    e.checked_at = None;
    e.maintain().await;
    assert_eq!(e.status()["supervisor"]["phase"], "recovering");
    assert_eq!(e.status()["health"]["capabilities"]["entries"]["screenshot"]["availability"], "unavailable");
    assert_eq!(launches.get(), 0);
    let inputs = w.count("POST", "/actions");
    let rejected = run(&mut e, Request::Tap { x: 2., y: 3., count: 1 }).await;
    assert_eq!(rejected.delivery(&Request::Tap { x: 2., y: 3., count: 1 }), Delivery::NotSent);
    assert!(matches!(run(&mut e, Request::Daemon).await, Response::Text { .. }));
    tokio::time::advance(Duration::from_secs(1)).await;
    e.maintain().await;
    assert_eq!(launches.get(), 1);
    e.maintain().await;
    assert_eq!(e.status()["supervisor"]["phase"], "launching", "launch acknowledgement is not readiness");
    e.maintain().await;
    assert_eq!(launches.get(), 1, "probe wait must not create another worker");
    w.on("GET", "/status", Reply::Json(200, json!({"value":{"ready":true}})));
    tokio::time::advance(Duration::from_millis(500)).await;
    e.maintain().await;
    assert_eq!(e.status()["supervisor"]["phase"], "ready");
    assert!(e.client.session_generation() > old_generation);
    assert!(e.cache.is_none());
    let blocked = run(&mut e, Request::Tap { x: 2., y: 3., count: 1 }).await;
    assert!(matches!(blocked, Response::Error { .. }), "Ready is not fresh observation");
    assert_eq!(w.count("POST", "/actions"), inputs);
    assert!(matches!(run(&mut e, Request::Screenshot { region: None }).await, Response::Image { .. }));
    assert!(matches!(run(&mut e, Request::Tap { x: 2., y: 3., count: 1 }).await, Response::Text { .. }));
    assert_eq!(w.count("POST", "/actions"), inputs + 1);
}

#[tokio::test(start_paused = true)]
async fn supervisor_exhaustion_requires_explicit_retry_and_cannot_probe_ready() {
    use std::{cell::Cell, rc::Rc};
    let w = wda();
    let mut e = ready(&w).await;
    let launches = Rc::new(Cell::new(0));
    let calls = launches.clone();
    e.set_restart(Box::new(move || {
        calls.set(calls.get() + 1);
        Box::pin(async { Err("launch failed".into()) })
    }));
    w.on("GET", "/status", Reply::unavailable());
    e.checked_at = None;
    e.maintain().await;
    for delay in [1, 2, 4] {
        tokio::time::advance(Duration::from_secs(delay)).await;
        e.maintain().await;
        e.maintain().await;
    }
    assert_eq!(launches.get(), 3);
    assert_eq!(e.status()["supervisor"]["phase"], "failed");
    w.on("GET", "/status", Reply::Json(200, json!({"value":{"ready":true}})));
    assert!(!e.prepare().await);
    tokio::time::advance(Duration::from_secs(3600)).await;
    e.maintain().await;
    assert_eq!(launches.get(), 3);
    assert!(e.retry_wda());
    e.set_restart(Box::new(|| Box::pin(async { Ok(()) })));
    e.maintain().await;
    e.maintain().await;
    assert_eq!(e.status()["supervisor"]["phase"], "ready");
}

#[tokio::test(start_paused = true)]
async fn supervisor_unknown_input_is_not_replayed_and_survives_ready() {
    let w = wda();
    let mut e = ready(&w).await;
    e.set_restart(Box::new(|| Box::pin(async { Ok(()) })));
    let before = e.core.text_epoch();
    let request = Request::Tap { x: 2., y: 3., count: 1 };
    w.once("POST", "/actions", Reply::interrupted());
    let response = run(&mut e, request.clone()).await;
    assert_eq!(response.delivery(&request), Delivery::Unknown);
    assert_eq!(w.count("POST", "/actions"), 1);
    w.on("GET", "/status", Reply::unavailable());
    e.maintain().await;
    assert_eq!(e.status()["supervisor"]["phase"], "recovering");
    assert!(e.core.text_epoch() > before);
    tokio::time::advance(Duration::from_secs(1)).await;
    e.maintain().await;
    w.on("GET", "/status", Reply::Json(200, json!({"value":{"ready":true}})));
    e.maintain().await;
    assert_eq!(e.status()["supervisor"]["phase"], "ready");
    assert!(matches!(run(&mut e, request.clone()).await, Response::Error { .. }));
    assert_eq!(w.count("POST", "/actions"), 1);
    assert!(matches!(run(&mut e, Request::Screenshot { region: None }).await, Response::Image { .. }));
    assert!(matches!(run(&mut e, request).await, Response::Text { .. }));
    assert_eq!(w.count("POST", "/actions"), 2);
}

#[tokio::test(start_paused = true)]
async fn supervisor_invalid_session_input_is_unknown_and_retires_cached_elements() {
    let w = wda();
    let mut e = ready(&w).await;
    e.set_restart(Box::new(|| Box::pin(async { Ok(()) })));
    e.tree(Duration::ZERO).await.unwrap();
    assert!(e.cache.is_some());
    let epoch = e.core.text_epoch();
    w.once(
        "POST",
        "/actions",
        Reply::Json(404, json!({"value":{"error":"invalid session id","message":"runner restarted"}})),
    );
    let request = Request::Tap { x: 2., y: 3., count: 1 };
    let response = run(&mut e, request).await;
    assert_eq!(response.delivery(&Request::Tap { x: 2., y: 3., count: 1 }), Delivery::Unknown);
    assert_eq!(w.count("POST", "/actions"), 1);
    assert!(e.core.text_epoch() > epoch);
    assert!(e.cache.is_none());
    assert!(e.fence.lease(Owner::Actor).is_err());
}

#[tokio::test(start_paused = true)]
async fn supervisor_hung_worker_has_one_slot_and_a_bounded_deadline() {
    use std::{cell::Cell, rc::Rc};
    let w = wda();
    let mut e = ready(&w).await;
    let count = Rc::new(Cell::new(0));
    let calls = count.clone();
    e.set_restart(Box::new(move || {
        calls.set(calls.get() + 1);
        Box::pin(std::future::pending())
    }));
    w.on("GET", "/status", Reply::unavailable());
    e.checked_at = None;
    e.maintain().await;
    tokio::time::advance(Duration::from_secs(1)).await;
    e.maintain().await;
    for _ in 0..4 {
        e.maintain().await;
    }
    assert_eq!(count.get(), 1);
    let response = run(&mut e, Request::Tap { x: 2., y: 3., count: 1 }).await;
    assert_eq!(response.failure_stage(), Some(FailureStage::Connect));
    assert_eq!(w.count("POST", "/actions"), 0);
    tokio::time::advance(phone_use_execution::wda_supervisor::LAUNCH_TIMEOUT).await;
    e.maintain().await;
    assert_eq!(e.status()["supervisor"]["phase"], "recovering");
    assert!(e.status()["supervisor"]["reason"].as_str().unwrap().contains("timed out"));
    assert_eq!(count.get(), 1);
}

#[tokio::test(start_paused = true)]
async fn supervisor_session_change_during_preparation_rejects_old_input_before_send() {
    let w = wda();
    let mut e = ready(&w).await;
    e.set_restart(Box::new(|| Box::pin(async { Ok(()) })));
    e.tree(Duration::ZERO).await.unwrap();
    assert!(e.client.session_generation() > 0);
    e.client.set_idle_settings(phone_use_ios_wda::IdleSettings::DEFAULT).await.unwrap();
    w.once(
        "POST",
        "/appium/settings",
        Reply::Json(404, json!({"value":{"error":"invalid session id","message":"runner restarted"}})),
    );
    let request = Request::Tap { x: 2., y: 3., count: 1 };
    let response = run(&mut e, request.clone()).await;
    assert_eq!(response.delivery(&request), Delivery::NotSent);
    assert_eq!(w.count("POST", "/actions"), 0);
    assert_eq!(e.status()["supervisor"]["phase"], "recovering");
}

#[tokio::test(start_paused = true)]
async fn p0b_initial_probe_wait_preserves_runner_and_restart_budget() {
    let w = wda();
    w.on("GET", "/status", Reply::unavailable());
    let mut e = WdaExecutor::with_transport(w.clone(), info(), None, Box::new(NativeCodec), WdaOptions::default());
    assert!(!e.wait_ready(Duration::from_secs(20)).await);
    e.set_restart(Box::new(|| panic!("initial runner must not be killed")));
    assert_eq!(e.status()["supervisor"]["phase"], "launching");
    assert_eq!(e.status()["supervisor"]["attempt"], 0);
    for _ in 0..4 {
        let due = e.next_maintenance().unwrap();
        assert!(due > Instant::now(), "bounded probe interval");
        tokio::time::advance(Duration::from_millis(500)).await;
        e.maintain().await;
    }
    w.on("GET", "/status", Reply::Json(200, json!({"value":{"ready":true}})));
    tokio::time::advance(Duration::from_millis(500)).await;
    e.maintain().await;
    assert_eq!(e.status()["supervisor"]["phase"], "ready");
    assert_eq!(e.status()["supervisor"]["attempt"], 0);
}

#[tokio::test(start_paused = true)]
async fn p1a_wda_readable_mask_symbol_is_verified() {
    let w = wda();
    text_field(&w, "TextField", json!("*"));
    let mut e = ready(&w).await;
    let r = run(&mut e, Request::TypeText { text: "*".into(), submit: true }).await;
    assert!(matches!(r, Response::Text { .. }), "{r:?}");
    assert_eq!(w.count("POST", "/wda/keys"), 2);
}

#[tokio::test(start_paused = true)]
async fn p1a_wda_scroll_target_ignores_unrelated_duplicates_with_one_refresh() {
    let w = wda();
    let mut e = ready(&w).await;
    let source = |label: &str| {
        format!(
            r#"<App><XCUIElementTypeButton type="XCUIElementTypeButton" name="target" label="{label}" x="10" y="100" width="80" height="30"/><XCUIElementTypeButton type="XCUIElementTypeButton" label="Close" x="10" y="150" width="80" height="30"/><XCUIElementTypeButton type="XCUIElementTypeButton" label="Close" x="10" y="200" width="80" height="30"/></App>"#
        )
    };
    w.on("GET", "/source", Reply::value(json!(source("Target"))));
    w.once("GET", "/source", Reply::value(json!(source("Other"))));
    let reads = w.count("GET", "/source");
    let r = run(
        &mut e,
        Request::TapElement {
            text: "Target".into(),
            index: 0,
            max_age_ms: 0,
            scroll: Some(phone_use_protocol::ScrollSearch { down: true, max: 1 }),
            selector: Default::default(),
        },
    )
    .await;
    assert!(matches!(r, Response::Text { .. }), "{r:?}");
    assert_eq!(w.count("GET", "/source") - reads, 4);
    assert_eq!(w.count("POST", "/actions"), 2);
}

#[tokio::test(start_paused = true)]
async fn p1a_wda_refresh_drift_waits_within_remaining_budget() {
    let w = wda();
    let mut e = ready(&w).await;
    let source = |label: &str, y| {
        format!(
            r#"<App><XCUIElementTypeButton type="XCUIElementTypeButton" name="target" label="{label}" x="10" y="{y}" width="80" height="30"/></App>"#
        )
    };
    w.on("GET", "/source", Reply::value(json!(source("Target", 130))));
    for (label, y) in [("Other", 100), ("Target", 100), ("Target", 100), ("Target", 120)].into_iter().rev() {
        w.once("GET", "/source", Reply::value(json!(source(label, y))));
    }
    let reads = w.count("GET", "/source");
    let r = run(
        &mut e,
        Request::TapElement {
            text: "Target".into(),
            index: 0,
            max_age_ms: 0,
            scroll: Some(phone_use_protocol::ScrollSearch { down: true, max: 1 }),
            selector: Default::default(),
        },
    )
    .await;
    assert!(matches!(r, Response::Text { .. }), "{r:?}");
    assert_eq!(w.count("GET", "/source") - reads, 6);
    assert_eq!(w.count("POST", "/actions"), 2);
}

#[tokio::test(start_paused = true)]
async fn p1b_text_errors_have_no_contact_quarantine_and_connect_is_not_sent() {
    for reply in [
        Reply::unavailable(),
        Reply::timeout(),
        Reply::Json(500, json!({"value":{"error":"unknown error","message":"private-canary"}})),
    ] {
        let connect = matches!(reply, Reply::Fail(std::io::ErrorKind::NotConnected));
        let w = wda();
        let mut e = ready(&w).await;
        text_field(&w, "TextField", json!("hello"));
        w.on("POST", "/wda/keys", reply);
        let r =
            serde_json::to_value(run(&mut e, Request::TypeText { text: "hello".into(), submit: false }).await).unwrap();
        assert_eq!(r["failure"]["delivery"], if connect { "not_sent" } else { "unknown" }, "{r}");
        if connect {
            assert_eq!(r["failure"]["stage"], "connect", "{r}");
        }
        assert!(!e.core.release_unknown, "keys cannot hold a screen contact: {r}");
        assert_ne!(r["error"]["reason"], "contact_release_unknown");
        assert!(!r.to_string().contains("canary"));
        assert_eq!(w.count("POST", "/wda/keys"), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn p1b_automatic_settle_uses_mjpeg_or_immediately_reports_no_cheap_evidence() {
    for cheap in [false, true] {
        let w = wda();
        let mut e = ready(&w).await;
        e.client.capture_policy(cheap, false);
        if cheap {
            let img = image::RgbImage::from_pixel(130, 280, image::Rgb([12, 34, 56]));
            let mut out = std::io::Cursor::new(vec![]);
            image::DynamicImage::ImageRgb8(img).write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
            w.set_jpeg(Some(Ok(out.into_inner())));
        }
        let r = serde_json::to_value(run(&mut e, Request::Settle { max_ms: 400, automatic: true, scope: None }).await)
            .unwrap();
        assert_eq!(w.count("GET", "/screenshot"), 0, "automatic probe occupied WDA with PNG: {r}");
        assert_eq!(r["outcome"]["settle"]["status"], if cheap { "stable" } else { "unverified" }, "{r}");
        if !cheap {
            assert_eq!(r["outcome"]["settle"]["reason"], "no_cheap_evidence");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn p1b_append_caches_geometry_and_rotation_unsupported_is_optional() {
    let w = wda();
    let mut e = ready(&w).await;
    text_field(&w, "TextField", json!("hello"));
    w.on("GET", "/rotation", Reply::Json(404, json!({"value":{"error":"unknown command"}})));
    let screens = w.count("GET", "/wda/screen");
    let r = run(&mut e, Request::TypeText { text: "hello".into(), submit: false }).await;
    assert!(matches!(r, Response::Text { .. }), "{r:?}");
    assert_eq!(w.count("GET", "/wda/screen"), screens);
    assert!(w.count("GET", "/element/active") <= 2, "ordinary append repeated heavy focus queries");
}

#[tokio::test(start_paused = true)]
async fn p1b_keyboard_focus_can_arrive_after_the_tap() {
    let w = wda();
    let mut e = ready(&w).await;
    text_field(&w, "TextField", json!("hello"));
    w.once("GET", "/element/active", Reply::value(Value::Null));
    let r = run(&mut e, Request::TypeText { text: "hello".into(), submit: false }).await;
    assert!(matches!(r, Response::Text { .. }), "{r:?}");
    assert_eq!(w.count("POST", "/wda/keys"), 1);
}

#[tokio::test(start_paused = true)]
async fn p1b_unknown_home_and_lock_never_try_another_mechanism() {
    for button in ["home", "lock"] {
        let w = wda();
        let mut e = ready(&w).await;
        w.on("GET", "/alert/text", Reply::value(Value::Null));
        w.on("POST", "/wda/pressButton", Reply::timeout());
        w.on("POST", "/wda/performIoHidEvent", Reply::timeout());
        w.on("POST", "/wda/lock", Reply::timeout());
        let r = run(&mut e, Request::PressButton { button: button.into() }).await;
        let v = serde_json::to_value(r).unwrap();
        assert_eq!(v["failure"]["delivery"], "unknown", "{v}");
        let writes = w
            .requests()
            .iter()
            .filter(|(m, p)| {
                m == "POST" && (p.contains("pressButton") || p.contains("performIoHidEvent") || p == "/wda/lock")
            })
            .count();
        assert_eq!(writes, 1, "{button}: {v}");
    }
}

#[tokio::test(start_paused = true)]
async fn p1b_replace_uses_shared_verification_and_redacts_mismatch() {
    let w = wda();
    let mut e = ready(&w).await;
    text_field(&w, "TextField", json!("private-readback"));
    w.on("GET", "/element/F/attribute/value", Reply::value(json!("private-old")));
    w.on("POST", "/element/F/clear", Reply::value(Value::Null));
    let r = serde_json::to_value(run(&mut e, Request::ReplaceText { text: "private-new".into(), submit: false }).await)
        .unwrap();
    assert_eq!(r["kind"], "error", "{r}");
    for secret in ["private-old", "private-new", "private-readback"] {
        assert!(!r.to_string().contains(secret), "{r}");
    }
    assert_eq!(w.count("POST", "/wda/keys"), 0, "failed clear must not insert or repair");
}

#[tokio::test(start_paused = true)]
async fn p1b_kind_only_taps_unlabelled_text_field_with_or_without_scroll() {
    for scroll in [None, Some(phone_use_protocol::ScrollSearch { down: true, max: 1 })] {
        let w = wda();
        let mut e = ready(&w).await;
        w.on("GET", "/source", Reply::value(json!(xml(&[("TextField", "", 50)]).replace("name=\"fixture-id:\"", ""))));
        let r = run(
            &mut e,
            Request::TapElement {
                text: String::new(),
                index: 0,
                max_age_ms: 0,
                scroll,
                selector: ElementSelector { kind: Some("TextField".into()), ..Default::default() },
            },
        )
        .await;
        assert_eq!(w.count("POST", "/actions"), 1, "{r:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn p1b_missing_mjpeg_source_stops_without_png_or_polling() {
    let w = wda();
    w.set_jpeg(Some(Err(std::io::ErrorKind::NotConnected)));
    let mut e = ready(&w).await;
    let at = phone_use_runtime::time::Instant::now();
    let r =
        serde_json::to_value(run(&mut e, Request::Settle { max_ms: 400, automatic: true, scope: None }).await).unwrap();
    assert_eq!(r["outcome"]["settle"]["reason"], "no_cheap_evidence", "{r}");
    assert_eq!(at.elapsed(), Duration::ZERO);
    assert_eq!(w.count("GET", "/screenshot"), 0);
}

#[tokio::test(start_paused = true)]
async fn p1b_wda_gesture_connect_failure_has_no_unknown_contact() {
    let w = wda();
    let mut e = ready(&w).await;
    w.on("POST", "/actions", Reply::unavailable());
    let r = run(
        &mut e,
        Request::TapElement {
            text: "Missing".into(),
            index: 0,
            max_age_ms: 0,
            scroll: Some(phone_use_protocol::ScrollSearch { down: true, max: 1 }),
            selector: Default::default(),
        },
    )
    .await;
    assert_eq!(r.delivery(&Request::Tap { x: 0., y: 0., count: 1 }), phone_use_protocol::Delivery::NotSent, "{r:?}");
    assert!(!e.core.release_unknown, "a connect failure never held a contact");
}

#[tokio::test(start_paused = true)]
async fn p1b_wda_reconcile_resets_both_contact_and_local_fence() {
    let w = wda();
    let mut e = ready(&w).await;
    e.core.release_unknown = true;
    let lease = e.fence.lease(Owner::Actor).unwrap();
    e.fence
        .start(&lease)
        .unwrap()
        .finish(phone_use_protocol::Delivery::Unknown, phone_use_execution::control::ContactRelease::Unknown);
    assert!(e.reconcile_input());
    run(&mut e, Request::ListElements { filter: String::new(), limit: 20, max_age_ms: 0, keep_locked: false }).await;
    let r = run(&mut e, Request::Tap { x: 10., y: 10., count: 1 }).await;
    assert!(matches!(r, Response::Text { .. }), "local fence remains blocked after human reconciliation: {r:?}");
}

#[tokio::test(start_paused = true)]
async fn p1b_wda_lock_500_rechecks_state_without_second_power_press() {
    for locked in [false, true] {
        let w = wda();
        let mut e = ready(&w).await;
        e.lock_via_wda = true;
        w.on("GET", "/alert/text", Reply::value(Value::Null));
        w.on("GET", "/wda/locked", Reply::value(json!(locked)));
        w.once("GET", "/wda/locked", Reply::value(json!(false)));
        w.on(
            "POST",
            "/wda/lock",
            Reply::Json(500, json!({"value": {"error": "unknown error", "message": "lock timed out"}})),
        );
        let before = w.count("GET", "/wda/locked");
        let r = run(&mut e, Request::PressButton { button: "lock".into() }).await;
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(w.count("POST", "/wda/lock"), 1, "{v}");
        assert_eq!(w.count("POST", "/wda/performIoHidEvent"), 0, "{v}");
        assert_eq!(w.count("POST", "/wda/pressButton"), 0, "{v}");
        assert_eq!(w.count("GET", "/wda/locked") - before, 2, "must verify after HTTP 500: {v}");
        if locked {
            assert!(matches!(r, Response::Text { .. }), "{v}");
        } else {
            assert_eq!(v["failure"]["delivery"], "unknown", "{v}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn settle_cached_text_matches_evidence_scope() {
    for (lang, scope, expected) in [
        ("en", phone_use_protocol::SettleScope::Tree, "The element tree is stable (the picture may still be moving)"),
        ("zh", phone_use_protocol::SettleScope::Tree, "元素树已稳定（画面可能仍在播放或变化）"),
        ("en", phone_use_protocol::SettleScope::Pixels, "The picture has stopped changing"),
        ("zh", phone_use_protocol::SettleScope::Pixels, "画面已停止变化"),
    ] {
        let w = wda();
        let mut e = ready(&w).await;
        let tree = e.client.tree().await.unwrap();
        e.core.stopped = Some((
            phone_use_runtime::Instant::now(),
            tree,
            phone_use_protocol::SettleOutcome {
                status: phone_use_protocol::SettleStatus::Stable,
                scope: Some(scope),
                reason: None,
                samples: 2,
            },
        ));
        let r = e.handle_json(json!({"op":"settle", "max_ms":400, "lang":lang})).await;
        let value = serde_json::to_value(&r).unwrap();
        assert_eq!(value["outcome"]["settle"], json!({"status":"stable", "scope":scope, "samples":2}));
        assert_eq!(text(&r), expected);
    }
}

#[tokio::test(start_paused = true)]
async fn explicit_settle_prefers_one_mjpeg_connection_over_png() {
    let w = wda();
    w.set_jpeg(Some(Ok(base64::engine::general_purpose::STANDARD.decode(png(2, 2)).unwrap())));
    let mut e = ready(&w).await;
    let r = run(&mut e, Request::Settle { max_ms: 400, automatic: false, scope: None }).await;
    assert_eq!(serde_json::to_value(&r).unwrap()["outcome"]["settle"]["scope"], "pixels");
    assert_eq!(w.count("GET", "/screenshot"), 0);
    assert_eq!(w.jpeg_reads(), 1, "one MJPEG connection per settle, reading successive frames");
}

#[derive(Clone)]
struct TimedMjpeg {
    wda: ScriptedWda,
    first_ms: u64,
    changing: bool,
    metadata: &'static str,
    connects: Arc<std::sync::atomic::AtomicUsize>,
    closed: Arc<std::sync::atomic::AtomicUsize>,
}
struct TrackedFrames {
    inner: phone_use_ios_wda::MjpegStream<tokio::io::DuplexStream>,
    metadata: &'static str,
    closed: Arc<std::sync::atomic::AtomicUsize>,
}
impl Drop for TrackedFrames {
    fn drop(&mut self) {
        self.closed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}
impl phone_use_ios_wda::mjpeg::FrameStream for TrackedFrames {
    fn next(
        &mut self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = std::io::Result<phone_use_ios_wda::mjpeg::Frame>> + Send + '_>,
    > {
        Box::pin(async move {
            let mut frame = self.inner.next().await?;
            if self.metadata == "duplicate" {
                frame.sequence = 1;
            }
            if self.metadata == "old" {
                frame.arrived_at -= Duration::from_secs(10);
            }
            Ok(frame)
        })
    }
}
impl Transport for TimedMjpeg {
    fn has_cheap_capture(&self) -> bool {
        true
    }
    async fn open_mjpeg(&self) -> std::io::Result<Option<Box<dyn phone_use_ios_wda::mjpeg::FrameStream>>> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        self.connects.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (client, mut server) = tokio::io::duplex(65536);
        let first_ms = self.first_ms;
        let changing = self.changing;
        tokio::spawn(async move {
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(server.read_u8().await.unwrap());
            }
            server
                .write_all(b"HTTP/1.0 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=frame\r\n\r\n")
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(first_ms)).await;
            for i in 0..100u8 {
                let shade = if changing { i.wrapping_mul(30) } else { 40 };
                let image = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
                    2,
                    2,
                    image::Rgb([shade, shade, shade]),
                ));
                let mut bytes = std::io::Cursor::new(Vec::new());
                image.write_to(&mut bytes, image::ImageFormat::Jpeg).unwrap();
                let bytes = bytes.into_inner();
                let header = format!("\r\n--frame\r\nContent-Length: {}\r\n\r\n", bytes.len());
                if server.write_all(header.as_bytes()).await.is_err() || server.write_all(&bytes).await.is_err() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(33)).await;
            }
        });
        let inner = phone_use_ios_wda::MjpegStream::open(client).await?;
        Ok(Some(Box::new(TrackedFrames { inner, metadata: self.metadata, closed: self.closed.clone() })))
    }
    async fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<Vec<u8>>,
        timeout: Duration,
    ) -> std::io::Result<(u16, Vec<u8>)> {
        self.wda.send(method, path, body, timeout).await
    }
}

#[tokio::test(start_paused = true)]
async fn mjpeg_settle_uses_one_stream_and_real_arrival_window() {
    use std::sync::atomic::Ordering::SeqCst;
    // 180+250 > 400: retain the evidence window and deadline, never invent an early capture.
    for (first_ms, max_ms, automatic, changing, expected) in [
        (180, 400, true, false, "unverified"),
        (66, 400, true, false, "stable"),
        (66, 400, true, true, "unverified"),
        (180, 500, false, false, "stable"),
        (180, 400, false, false, "timed_out"),
        (180, 500, false, true, "timed_out"),
    ] {
        let transport = TimedMjpeg {
            wda: wda(),
            first_ms,
            changing,
            metadata: "fresh",
            connects: Arc::default(),
            closed: Arc::default(),
        };
        let mut e =
            WdaExecutor::with_transport(transport.clone(), info(), None, Box::new(NativeCodec), WdaOptions::default());
        assert!(e.prepare().await);
        let start = phone_use_runtime::Instant::now();
        let r = run(&mut e, Request::Settle { max_ms, automatic, scope: None }).await;
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["outcome"]["settle"]["status"], expected, "{v}");
        assert_eq!(v["outcome"]["settle"]["scope"], "pixels", "{v}");
        assert!(v["outcome"]["settle"]["samples"].as_u64().unwrap() >= 2, "{v}");
        assert!(start.elapsed() <= Duration::from_millis(max_ms));
        assert_eq!(transport.connects.load(SeqCst), 1);
        assert_eq!(transport.closed.load(SeqCst), 1, "settle must drop its stream on every result");
        assert_eq!(transport.wda.count("GET", "/screenshot"), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn mjpeg_settle_cancellation_closes_stream_without_reconnect() {
    use std::sync::atomic::Ordering::SeqCst;
    let transport = TimedMjpeg {
        wda: wda(),
        first_ms: 180,
        changing: false,
        metadata: "fresh",
        connects: Arc::default(),
        closed: Arc::default(),
    };
    let mut e =
        WdaExecutor::with_transport(transport.clone(), info(), None, Box::new(NativeCodec), WdaOptions::default());
    assert!(e.prepare().await);
    let abort = crate::Abort::new();
    let signal = abort.clone();
    let (r, ()) = tokio::join!(
        e.handle_with_abort(
            Request::Settle { max_ms: 400, automatic: true, scope: None },
            crate::Meta::default(),
            abort
        ),
        async move {
            tokio::time::sleep(Duration::from_millis(190)).await;
            signal.cancel();
        }
    );
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    assert_eq!(transport.connects.load(SeqCst), 1);
    assert_eq!(transport.closed.load(SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn wait_absence_keeps_complete_nonempty_and_cover_evidence() {
    for source in [
        String::new(),
        xml(&[("Button", "other", 50)]).replace("</XCUIElementTypeApplication>", ""),
        xml(&[("Other", "lockscreen-date-view", 50)]).replace("name=\"Settings\"", "name=\"SpringBoard\""),
        xml(&[("Button", "flashlight-orb-button", 50)])
            .replace("fixture-id:flashlight-orb-button", "flashlight-orb-button"),
    ] {
        let w = wda();
        let mut e = ready(&w).await;
        w.on("GET", "/source", Reply::value(json!(source)));
        let r = run(
            &mut e,
            Request::WaitForDisappearance { text: "absent".into(), timeout_ms: 400, selector: Default::default() },
        )
        .await;
        assert!(matches!(r, Response::Error { .. }), "absence needs Complete/nonempty/no cover: {r:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn mjpeg_settle_rejects_pre_action_frames_and_repeated_collection_sequence() {
    for metadata in ["old", "duplicate"] {
        let transport = TimedMjpeg {
            wda: wda(),
            first_ms: 33,
            changing: false,
            metadata,
            connects: Arc::default(),
            closed: Arc::default(),
        };
        let mut e =
            WdaExecutor::with_transport(transport.clone(), info(), None, Box::new(NativeCodec), WdaOptions::default());
        assert!(e.prepare().await);
        let r = run(&mut e, Request::Settle { max_ms: 400, automatic: true, scope: None }).await;
        let v = serde_json::to_value(r).unwrap();
        assert_eq!(v["outcome"]["settle"]["status"], "unverified", "{v}");
        if metadata == "old" {
            assert_eq!(v["outcome"]["settle"]["samples"], 0);
        }
        assert_eq!(transport.connects.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(transport.closed.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}

include!("regression_tests.rs");

/// iPhone 13 / iOS 26.3.1 Settings includes anonymous structure and repeated toggle children.
#[tokio::test(start_paused = true)]
async fn settings_collection_survives_repeated_children_across_scroll() {
    #[derive(Clone)]
    struct SettingsPages(ScriptedWda);
    impl Transport for SettingsPages {
        async fn send(
            &self,
            method: &str,
            path: &str,
            body: Option<Vec<u8>>,
            timeout: Duration,
        ) -> std::io::Result<(u16, Vec<u8>)> {
            if method == "GET" && path.contains("/source") {
                let page = self.0.count("POST", "/actions").min(2);
                let labels: &[&str] = match page {
                    0 => &["飞行模式", "VPN", "通用", "显示与亮度"],
                    1 => &["VPN", "通用", "显示与亮度", "辅助功能"],
                    _ => &["显示与亮度", "辅助功能", "电池", "隐私与安全性"],
                };
                let mut rows = String::new();
                for (i, label) in labels.iter().enumerate() {
                    let y = 35 + i * 45;
                    rows += &format!(r#"<Button label="{label}" x="10" y="{y}" width="119" height="30"/>"#);
                    if matches!(*label, "飞行模式" | "VPN") {
                        rows += &format!(r#"<Switch label="0" value="0" x="112" y="{y}" width="12" height="30"/>"#);
                    }
                    rows += &format!(r#"<Button label="chevron" x="125" y="{y}" width="4" height="30"/>"#);
                    // Dozens of structural nodes, interspersed within and between content rows.
                    for offset in 0..10 {
                        rows += &format!(r#"<Other label="" x="5" y="{}" width="1" height="1"/>"#, y + offset);
                    }
                }
                let source = format!(
                    r#"<Application name="Settings" x="0" y="0" width="130" height="280"><Table x="0" y="20" width="130" height="250">{rows}</Table></Application>"#
                );
                return Ok((200, json!({"value":source}).to_string().into_bytes()));
            }
            self.0.send(method, path, body, timeout).await
        }
    }
    for filter in ["", "Button"] {
        let w = wda();
        let mut e = WdaExecutor::with_transport(
            SettingsPages(w.clone()),
            info(),
            None,
            Box::new(NativeCodec),
            WdaOptions::default(),
        );
        assert!(e.prepare().await);
        let r = run(
            &mut e,
            Request::ScrollCollect(phone_use_protocol::ScrollCollect {
                down: true,
                max_scrolls: 8,
                limit: 150,
                filter: filter.into(),
                until: "隐私与安全性".into(),
                x: None,
            }),
        )
        .await;
        let Response::Text { data: Some(Data::ScrollCollection { stop_reason, scrolls, rows, .. }), .. } = r else {
            panic!("{r:?}")
        };
        assert_eq!(stop_reason, phone_use_protocol::ScrollStop::Found);
        assert_eq!(scrolls, 2);
        assert!(!rows.iter().any(|r| r.kind == "Other" && r.label.is_empty()));
        let content: Vec<_> =
            rows.iter().filter(|r| r.label != "0" && r.label != "chevron").map(|r| r.label.as_str()).collect();
        assert_eq!(content, ["飞行模式", "VPN", "通用", "显示与亮度", "辅助功能", "电池", "隐私与安全性"]);
        // Legacy text-bearing Button chevrons remain, once per collected content row.
        assert_eq!(rows.iter().filter(|r| r.label == "chevron").count(), 7);
        if filter.is_empty() {
            assert_eq!(rows.iter().filter(|r| r.kind == "Switch" && r.label == "0").count(), 2);
            assert_eq!(rows.len(), 16);
        } else {
            assert!(rows.iter().all(|r| r.kind == "Button"));
            assert_eq!(rows.len(), 14);
        }
        assert_eq!(w.count("POST", "/actions"), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn elements_settle_uses_tree_and_keeps_changing_tree_unverified() {
    for changing in [false, true] {
        let w = wda();
        let mut e = ready(&w).await;
        if changing {
            for i in 0..10 {
                w.once("GET", "/source", Reply::value(json!(xml(&[("Button", &format!("Page {i}"), 50)]))));
            }
        }
        // No visual evidence is available: a stable tree must suffice even with a blinking caret.
        w.on("GET", "/screenshot", Reply::Json(500, json!({"value":{"error":"no pixels"}})));
        let r = run(
            &mut e,
            Request::Settle { max_ms: 1000, automatic: true, scope: Some(phone_use_protocol::SettleScope::Tree) },
        )
        .await;
        let value = serde_json::to_value(&r).unwrap();
        assert_eq!(value["outcome"]["settle"]["scope"], "tree", "{r:?}");
        assert_eq!(value["outcome"]["settle"]["status"], if changing { "unverified" } else { "stable" }, "{r:?}");
        assert_eq!(w.count("GET", "/screenshot"), 0);
        assert_eq!(w.jpeg_reads(), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn screenshot_settle_tolerates_local_animation_but_rejects_transitions() {
    for local in [false, true] {
        let w = wda();
        let mut e = ready(&w).await;
        for i in 0..8 {
            let img = image::RgbaImage::from_fn(130, 280, |x, y| {
                let changed = i % 2 == 1 && (!local || (x < 3 && y < 30));
                image::Rgba([if changed { 0 } else { 255 }; 4])
            });
            let mut out = std::io::Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Png).unwrap();
            w.once(
                "GET",
                "/screenshot",
                Reply::value(json!(base64::engine::general_purpose::STANDARD.encode(out.into_inner()))),
            );
        }
        let r = run(
            &mut e,
            Request::Settle { max_ms: 800, automatic: false, scope: Some(phone_use_protocol::SettleScope::Pixels) },
        )
        .await;
        assert_eq!(
            serde_json::to_value(&r).unwrap()["outcome"]["settle"]["status"],
            if local { "stable" } else { "timed_out" },
            "{r:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn elements_settle_allows_source_reads_longer_than_pixel_probe_budget() {
    #[derive(Clone)]
    struct SlowSource(ScriptedWda);
    impl Transport for SlowSource {
        async fn send(
            &self,
            method: &str,
            path: &str,
            body: Option<Vec<u8>>,
            timeout: Duration,
        ) -> std::io::Result<(u16, Vec<u8>)> {
            if method == "GET" && path.ends_with("/source") {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            self.0.send(method, path, body, timeout).await
        }
    }
    let w = wda();
    let mut e =
        WdaExecutor::with_transport(SlowSource(w.clone()), info(), None, Box::new(NativeCodec), WdaOptions::default());
    assert!(e.prepare().await);
    let r = run(
        &mut e,
        Request::Settle { max_ms: 1500, automatic: true, scope: Some(phone_use_protocol::SettleScope::Tree) },
    )
    .await;
    let value = serde_json::to_value(&r).unwrap();
    assert_eq!(value["outcome"]["settle"], json!({"status":"stable", "scope":"tree", "samples":2}), "{r:?}");
    assert_eq!(w.count("GET", "/source"), 2);
    assert_eq!(w.count("GET", "/screenshot"), 0);
}

#[tokio::test(start_paused = true)]
async fn semantic_target_uses_fresh_unique_wda_controls_not_plain_text() {
    let w = wda();
    let mut e = ready(&w).await;
    for (rows, expected) in [
        (vec![("Button", "General", 50)], true),
        (vec![("Button", "General", 50), ("Button", "General", 100)], false),
        (vec![("StaticText", "General", 50)], false),
        (vec![("Button", "General", 50), ("Alert", "Allow", 100)], false),
    ] {
        w.on("GET", "/source", Reply::value(json!(xml(&rows))));
        let (_, target) = phone_use_execution::context::with_navigation_target(
            "General".into(),
            run(&mut e, Request::Observe { limit: 80, snapshot_timeout_ms: 1000 }),
        )
        .await;
        assert_eq!(target.is_some(), expected, "{rows:?}");
    }
    assert_eq!(w.count("POST", "/actions"), 0);
}

#[tokio::test(start_paused = true)]
async fn calculator_panel_requires_fresh_uncovered_wda_controls() {
    let w = wda();
    w.on("GET", "/wda/activeAppInfo", Reply::value(json!({"bundleId":"com.apple.calculator"})));
    w.on("GET", "/alert/text", Reply::value(Value::Null));
    let mut e = ready(&w).await;
    let mut keys = String::new();
    for (i, label) in ["AC", "7", "8", "9", "×", "4", "5", "6", "1", "2", "3", "0", "="].iter().enumerate() {
        let (x, y) = (5 + (i % 4) * 30, 60 + (i / 4) * 45);
        keys.push_str(&format!(r#"<XCUIElementTypeButton type="XCUIElementTypeButton" label="{label}" enabled="true" x="{x}" y="{y}" width="25" height="34"/>"#));
    }
    let source =
        xml(&[("StaticText", "42", 5)]).replace("</XCUIElementTypeWindow>", &format!("{keys}</XCUIElementTypeWindow>"));
    for (xml, expected) in [
        (source.clone(), true),
        (source.replace("label=\"7\"", "label=\"8\""), false),
        (source.replace("XCUIElementTypeStaticText", "XCUIElementTypeAlert"), false),
    ] {
        w.on("GET", "/source", Reply::value(json!(xml)));
        let before = e.frame_guard_context().await.unwrap();
        let (_, panel) = phone_use_execution::calculator::with_panel(run(
            &mut e,
            Request::Observe { limit: 80, snapshot_timeout_ms: 1000 },
        ))
        .await;
        assert_eq!(panel.is_some(), expected);
        if let Some(panel) = panel {
            assert_eq!(panel.keys.len(), 13);
            assert_eq!(panel.display.label, "42");
            assert_eq!(e.observed_app(&before).await.as_deref(), Some("com.apple.calculator"));
        }
    }
    assert_eq!(w.count("POST", "/actions"), 0);
}

#[tokio::test(start_paused = true)]
async fn navigation_verification_needs_matching_unlocked_foreground_without_an_alert() {
    let w = wda();
    w.on("GET", "/alert/text", Reply::value(Value::Null));
    let mut e = ready(&w).await;
    let before = e.frame_guard_context().await.unwrap();
    assert_eq!(e.observed_app(&before).await.as_deref(), Some("com.apple.Preferences"));
    w.once("GET", "/alert/text", Reply::value(json!("Allow?")));
    assert!(e.observed_app(&before).await.is_none());
    w.once("GET", "/wda/activeAppInfo", Reply::value(json!({"bundleId":"com.apple.springboard"})));
    assert!(e.observed_app(&before).await.is_none());
    w.once("GET", "/wda/locked", Reply::value(json!(true)));
    assert!(e.observed_app(&before).await.is_none());
    w.once("GET", "/wda/locked", Reply::value(Value::Null));
    assert!(e.observed_app(&before).await.is_none());
    w.once("GET", "/alert/text", Reply::Json(404, json!({"value":{"error":"no such alert"}})));
    assert!(e.observed_app(&before).await.is_some());
    for reply in [Reply::Json(200, json!({})), Reply::Json(500, json!({"value":{"error":"unexpected alert open"}}))] {
        w.once("GET", "/alert/text", reply);
        assert!(e.observed_app(&before).await.is_none());
    }
    let sessions = w.count("POST", "/session");
    w.once("GET", "/alert/text", Reply::Json(404, json!({"value":{"error":"invalid session id"}})));
    assert!(e.observed_app(&before).await.is_none());
    assert_eq!(w.count("POST", "/session"), sessions);
    assert_eq!(w.count("POST", "/actions"), 0);
}

#[tokio::test(start_paused = true)]
async fn guarded_rotation_recovery_discards_the_old_foreground_reply() {
    let w = wda();
    let mut e = ready(&w).await;
    let before = e.frame_guard_context().await.unwrap();
    let apps = w.count("GET", "/wda/activeAppInfo");
    let sessions = w.count("POST", "/session");
    w.once("GET", "/wda/activeAppInfo", Reply::value(json!({"bundleId":"previous.app"})));
    w.once("GET", "/rotation", Reply::Json(404, json!({"value":{"error":"invalid session id"}})));
    let after = e.frame_guard_context().await.unwrap();
    assert_ne!(before, after);
    assert!(after.ends_with(":com.apple.Preferences"));
    assert_eq!(w.count("GET", "/wda/activeAppInfo"), apps + 2);
    assert_eq!(w.count("POST", "/session"), sessions + 1);
    w.once("GET", "/rotation", Reply::value(json!({"z":37})));
    assert!(e.frame_guard_context().await.is_none(), "no cached or approximate rotation");
    assert_eq!(w.count("POST", "/actions"), 0);
}

#[tokio::test(start_paused = true)]
async fn guarded_observation_overlaps_encoding_with_source_and_reuses_exact_rotation() {
    #[derive(Clone)]
    struct Delayed(ScriptedWda);
    impl Transport for Delayed {
        async fn send(
            &self,
            method: &str,
            path: &str,
            body: Option<Vec<u8>>,
            timeout: Duration,
        ) -> std::io::Result<(u16, Vec<u8>)> {
            let ms = if path.contains("/source") {
                200
            } else if path.ends_with("/orientation") {
                120
            } else {
                40
            };
            tokio::time::sleep(Duration::from_millis(ms)).await;
            self.0.send(method, path, body, timeout).await
        }
    }
    struct Codec;
    impl ImageCodec for Codec {
        fn decode_png<'a>(
            &'a self,
            bytes: &'a [u8],
        ) -> crate::LocalFuture<'a, std::result::Result<crate::Bitmap, String>> {
            NativeCodec.decode_png(bytes)
        }
        fn encode_jpeg<'a>(
            &'a self,
            image: &'a crate::Bitmap,
            crop: crate::codec::Crop,
            size: (u32, u32),
            quality: u8,
        ) -> crate::LocalFuture<'a, std::result::Result<Vec<u8>, String>> {
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(80)).await;
                NativeCodec.encode_jpeg(image, crop, size, quality).await
            })
        }
    }
    let w = wda();
    let mut e = WdaExecutor::with_transport(Delayed(w.clone()), info(), None, Box::new(Codec), WdaOptions::default());
    assert!(e.prepare().await);
    let _ = run(&mut e, Request::Observe { limit: 80, snapshot_timeout_ms: 1000 }).await;
    let orientations = w.count("GET", "/orientation");
    let rotations = w.count("GET", "/rotation");
    let sources = w.count("GET", "/source");
    let t = tokio::time::Instant::now();
    let context = e.frame_guard_context().await.unwrap();
    let obs = run(&mut e, Request::Observe { limit: 80, snapshot_timeout_ms: 1000 }).await;
    let first = t.elapsed();
    let obs: Value = serde_json::from_str(text(&obs)).unwrap();
    assert!(obs["elementsText"].as_str().unwrap().contains("Bluetooth"));
    assert_eq!(e.frame_guard_context().await.as_ref(), Some(&context));
    let read = run(&mut e, Request::Observe { limit: 0, snapshot_timeout_ms: 0 }).await;
    let read: Value = serde_json::from_str(text(&read)).unwrap();
    assert!(obs["imageBase64"] == read["imageBase64"]);
    assert_eq!(e.frame_guard_context().await.as_ref(), Some(&context));
    let tap = run(&mut e, Request::Tap { x: 20., y: 40., count: 1 }).await;
    assert_eq!(text(&tap), "Tapped (20,40)");
    println!(
        "scripted WDA observe={first:?} guarded cycle={:?} orientation={} rotation={}",
        t.elapsed(),
        w.count("GET", "/orientation") - orientations,
        w.count("GET", "/rotation") - rotations
    );
    assert_eq!(w.count("POST", "/actions"), 1);
    assert_eq!(w.count("GET", "/source"), sources + 1);
    assert_eq!(w.count("GET", "/rotation"), rotations + 3);
    assert_eq!(w.count("GET", "/orientation"), orientations);
    assert!(first < Duration::from_millis(320), "{first:?}");
    assert!(t.elapsed() < Duration::from_millis(600), "{:?}", t.elapsed());

    // Time the separate proof used for guarded navigation and keypad reads.
    w.on("GET", "/alert/text", Reply::value(Value::Null));
    assert!(!e.client.locked().await.unwrap());
    let t = tokio::time::Instant::now();
    assert_eq!(e.observed_app(&context).await.as_deref(), Some("com.apple.Preferences"));
    println!("scripted WDA foreground proof={:?}", t.elapsed());
    assert!(t.elapsed() < Duration::from_millis(120));
}

#[tokio::test(start_paused = true)]
async fn frame_guard_binds_the_frontmost_app_and_wda_generation_without_input() {
    let w = wda();
    let mut e = ready(&w).await;
    let original = e.frame_guard_context().await.unwrap();
    let partial = std::rc::Rc::new(std::cell::OnceCell::new());
    let sent = partial.clone();
    let initial = phone_use_execution::context::with_observation_image(
        move |image| assert!(sent.set(image.clone()).is_ok()),
        run(&mut e, Request::Observe { limit: 80, snapshot_timeout_ms: 1000 }),
    )
    .await;
    let initial: Value = serde_json::from_str(text(&initial)).unwrap();
    let partial = partial.get().unwrap();
    assert_eq!(partial["elementsText"], "");
    for key in ["imageBase64", "geometry", "coordinateMapping", "caption", "deviceId"] {
        assert!(partial[key] == initial[key], "mismatched early {key}");
    }
    // A stale settle image must never stand in for a fresh local comparison.
    let dummy = crate::Bitmap { width: 130, height: 280, rgba: vec![0; 130 * 280 * 4] };
    e.look.settled_frame = Some((Instant::now(), dummy));
    assert_eq!(e.frame_guard_context().await.as_deref(), Some(original.as_str()));
    let before = w.count("GET", "/screenshot");
    let verified = run(&mut e, Request::Observe { limit: 0, snapshot_timeout_ms: 0 }).await;
    let verified: Value = serde_json::from_str(text(&verified)).unwrap();
    assert_eq!(w.count("GET", "/screenshot"), before + 1);
    assert!(initial["imageBase64"].as_str().is_some_and(|v| !v.is_empty()));
    for key in ["imageBase64", "geometry", "coordinateMapping", "caption", "deviceId"] {
        assert!(initial[key] == verified[key], "changed evidence for {key}");
    }
    assert_eq!(verified["elementsText"], "");
    assert_eq!(e.frame_guard_context().await.as_deref(), Some(original.as_str()));
    w.once("GET", "/rotation", Reply::value(json!({"z":180})));
    assert_ne!(e.frame_guard_context().await.unwrap(), original);
    w.once("GET", "/wda/activeAppInfo", Reply::value(json!({"bundleId":"com.apple.springboard"})));
    assert_ne!(e.frame_guard_context().await.unwrap(), original);
    e.client.invalidate_session();
    assert_ne!(e.frame_guard_context().await.unwrap(), original);
    assert_eq!(w.count("POST", "/actions"), 0);
}
