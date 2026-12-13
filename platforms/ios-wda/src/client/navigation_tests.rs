use super::*;
use crate::fake::{Reply, ScriptedWda};
use phone_use_execution::{context::CancelHandle, control::InputScope};
use tokio::time::{Instant as Clock, sleep};

const TARGET: &str = "com.example.clock";
const TREE: &str = r#"<XCUIElementTypeApplication x="0" y="0" width="390" height="844"><XCUIElementTypeButton name="Clock" x="1" y="2" width="50" height="40"/></XCUIElementTypeApplication>"#;
const SETTLE: Duration = Duration::from_secs(2);

fn app(id: &str) -> Reply {
    Reply::value(json!({"bundleId":id}))
}

fn fixture() -> (ScriptedWda, WdaClient<ScriptedWda>) {
    let w = ScriptedWda::new();
    w.on("POST", "/wda/apps/launchUnattached", Reply::value(Value::Null));
    w.on("POST", "/wda/performIoHidEvent", Reply::value(Value::Null));
    w.on("POST", "/wda/pressButton", Reply::value(Value::Null));
    w.on("POST", "/actions", Reply::value(Value::Null));
    w.on("GET", "/appium/settings", Reply::value(json!({"waitForIdleTimeout":7,"animationCoolOffTimeout":1})));
    w.on("POST", "/appium/settings", Reply::value(Value::Null));
    w.on("GET", "/source", Reply::value(json!(TREE)));
    w.on("GET", "/wda/activeAppInfo", app(TARGET));
    let client = WdaClient::new(w.clone());
    (w, client)
}

#[tokio::test(start_paused = true)]
async fn reads_overlap_animation_but_input_still_waits_for_the_original_deadline() {
    let (w, mut client) = fixture();
    w.once("GET", "/wda/activeAppInfo", app(SPRINGBOARD));
    let start = Clock::now();
    assert_eq!(client.launch_app(TARGET).await.unwrap(), Launch::Foreground);
    assert_eq!(w.count("GET", "/source"), 2);
    assert_eq!(w.count("GET", "/wda/activeAppInfo"), 3);
    assert_eq!(client.active_app().await.unwrap(), TARGET);
    let read = start.elapsed();
    assert!(read < Duration::from_millis(150), "{read:?}");
    sleep(Duration::from_millis(200)).await;
    client.actions(&tap_steps(12., 15., 50)).await.unwrap();
    assert!(start.elapsed() >= LAUNCH_MIN && start.elapsed() < LAUNCH_MIN + Duration::from_millis(5));
    assert_eq!(w.count("POST", "/actions"), 1);
    println!("simulated foreground+stable read {read:?}, first input {:?}", start.elapsed());
}

#[tokio::test(start_paused = true)]
async fn cancellation_during_launch_guard_prevents_sending_even_after_a_session_change() {
    let (w, mut client) = fixture();
    client.launch_app(TARGET).await.unwrap();
    client.invalidate_session();
    let cancel = CancelHandle::default();
    let scope = InputScope::remote(cancel.clone(), true);
    let (result, ()) = tokio::join!(scope.run(client.press_button("home")), async {
        sleep(Duration::from_millis(50)).await;
        cancel.cancel();
    });
    assert!(result.is_err());
    assert_eq!(w.count("POST", "/wda/pressButton"), 0);
}

#[tokio::test(start_paused = true)]
async fn empty_loading_partial_and_slow_sources_cannot_release_early() {
    for source in [
        Reply::value(json!("")),
        Reply::value(json!(TREE.replace("Button", "ActivityIndicator"))),
        Reply::value(json!(TREE.replace("</XCUIElementTypeApplication>", ""))),
        Reply::Hang,
    ] {
        let (w, mut client) = fixture();
        w.on("GET", "/source", source);
        let start = Clock::now();
        assert_eq!(client.launch_app(TARGET).await.unwrap(), Launch::Foreground);
        assert!(start.elapsed() >= LAUNCH_MIN && start.elapsed() <= Duration::from_millis(1002));
        assert_eq!(w.count("POST", "/wda/apps/launchUnattached"), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn foreground_lost_during_settle_does_not_relaunch_or_claim_success() {
    let (w, mut client) = fixture();
    w.once("GET", "/wda/activeAppInfo", app(TARGET));
    w.on("GET", "/wda/activeAppInfo", app(PRIVACY_SHEET));
    assert!(matches!(client.launch_app(TARGET).await.unwrap(), Launch::Blocked(_)));
    assert_eq!(w.count("POST", "/wda/apps/launchUnattached"), 1);
}

#[tokio::test(start_paused = true)]
async fn home_confirms_springboard_and_restores_the_original_idle_settings() {
    let (w, mut client) = fixture();
    w.once("GET", "/wda/activeAppInfo", app(TARGET));
    w.on("GET", "/wda/activeAppInfo", app(SPRINGBOARD));
    let start = Clock::now();
    assert_eq!(client.home_confirmed(false, SETTLE).await.unwrap(), Home::Confirmed { via_xctest: false });
    assert!(start.elapsed() < Duration::from_millis(100));
    assert_eq!(w.count("POST", "/wda/performIoHidEvent"), 1);
    assert_eq!(w.count("POST", "/wda/pressButton"), 0);
    assert_eq!(w.count("POST", "/appium/settings"), 2);
    assert_eq!(client.idle_current, Some(IdleSettings { wait_for_idle_timeout: 7., animation_cool_off_timeout: 1. }));
}

#[tokio::test(start_paused = true)]
async fn missing_foreground_never_causes_a_second_home() {
    for missing in [Reply::Hang, Reply::unavailable(), app("")] {
        let (w, mut client) = fixture();
        w.on("GET", "/wda/activeAppInfo", missing);
        let start = Clock::now();
        assert_eq!(client.home_confirmed(true, SETTLE).await.unwrap(), Home::Unconfirmed);
        assert!(start.elapsed() <= SETTLE + Duration::from_millis(1));
        assert_eq!(w.count("POST", "/wda/pressButton"), 1);
        assert_eq!(w.count("POST", "/wda/performIoHidEvent"), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn home_completed_during_last_sleep_is_not_repeated() {
    let (w, mut client) = fixture();
    w.once("GET", "/wda/activeAppInfo", app(TARGET));
    w.on("GET", "/wda/activeAppInfo", app(SPRINGBOARD));
    assert_eq!(
        client.home_confirmed(false, Duration::from_millis(30)).await.unwrap(),
        Home::Confirmed { via_xctest: false }
    );
    assert_eq!(w.count("POST", "/wda/pressButton"), 0);
}

#[tokio::test(start_paused = true)]
async fn interrupted_settings_change_never_sends_home() {
    let (w, mut client) = fixture();
    w.on("POST", "/appium/settings", Reply::interrupted());
    assert!(matches!(client.home_confirmed(false, SETTLE).await, Err(WdaError::BeforeInput(_))));
    assert_eq!(w.count("POST", "/wda/performIoHidEvent"), 0);
    assert_eq!(w.count("POST", "/wda/pressButton"), 0);
}

#[tokio::test(start_paused = true)]
async fn ignored_home_can_switch_mechanisms_after_a_confirmed_unchanged_app() {
    let (w, mut client) = fixture();
    w.once("GET", "/wda/activeAppInfo", app(TARGET));
    w.once("GET", "/wda/activeAppInfo", app(TARGET));
    w.on("GET", "/wda/activeAppInfo", app(SPRINGBOARD));
    let result = client.home_confirmed(false, Duration::from_millis(30)).await.unwrap();
    assert_eq!(result, Home::Confirmed { via_xctest: true });
    assert_eq!(w.count("POST", "/wda/performIoHidEvent"), 1);
    assert_eq!(w.count("POST", "/wda/pressButton"), 1);
}
