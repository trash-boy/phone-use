use super::*;
use crate::core::tests::test_daemon;
use idevice::{Idevice, IdeviceError, pairing_file::PairingFile, provider::IdeviceProvider};
use phone_use_ios_wda::{
    WdaClient, WdaRunner,
    fake::{FakeLockScreen, Reply, ScriptedWda},
    http::{DeviceTransport, Transport},
};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin, sync::Arc};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

mod wifi;

#[derive(Clone)]
enum Phone {
    Scene(ScriptedWda, bool),
    Locked(Arc<FakeLockScreen>),
    Reconnected(Arc<FakeLockScreen>, ScriptedWda),
    UnlockText(Arc<FakeLockScreen>, ScriptedWda, Arc<std::sync::atomic::AtomicBool>),
    SlowUnlockText(Arc<FakeLockScreen>, ScriptedWda, Arc<std::sync::atomic::AtomicBool>),
}
struct Provider(Phone);
impl std::fmt::Debug for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("M4 fixture")
    }
}
impl IdeviceProvider for Provider {
    fn connect(&self, port: u16) -> Pin<Box<dyn Future<Output = Result<Idevice, IdeviceError>> + Send>> {
        if port != 8100 {
            return Box::pin(async {
                Err(IdeviceError::UnexpectedResponse("No lockdown service in WDA fixture".into()))
            });
        }
        let (client, mut peer) = tokio::io::duplex(65536);
        let phone = self.0.clone();
        tokio::spawn(async move {
            loop {
                let mut header = Vec::new();
                while !header.ends_with(b"\r\n\r\n") {
                    let Ok(byte) = peer.read_u8().await else { return };
                    header.push(byte);
                }
                let text = String::from_utf8(header).unwrap();
                let mut words = text.split_whitespace();
                let (method, path) = (words.next().unwrap(), words.next().unwrap());
                let length = text
                    .lines()
                    .find_map(|line| {
                        line.to_lowercase().strip_prefix("content-length:").map(|s| s.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                let mut body = vec![0; length];
                if peer.read_exact(&mut body).await.is_err() {
                    return;
                }
                let body = (length > 0).then_some(body);
                let result = match &phone {
                    Phone::Scene(w, dynamic) => {
                        if *dynamic && path.contains("/source") {
                            w.on(
                                "GET",
                                "/source",
                                Reply::value(json!(xml(&[(
                                    "Button",
                                    &format!("Page {}", w.count("POST", "/actions")),
                                    50
                                )]))),
                            );
                        }
                        w.send(method, path, body, Duration::from_secs(60)).await
                    }
                    Phone::UnlockText(lock, w, typing) | Phone::SlowUnlockText(lock, w, typing) => {
                        if !lock.state().locked && path.ends_with("/element/active") {
                            typing.store(true, std::sync::atomic::Ordering::SeqCst);
                        }
                        if typing.load(std::sync::atomic::Ordering::SeqCst) {
                            w.send(method, path, body, Duration::from_secs(60)).await
                        } else {
                            let was_locked = lock.state().locked;
                            let result = (&**lock).send(method, path, body, Duration::from_secs(60)).await;
                            if matches!(phone, Phone::SlowUnlockText(..)) && was_locked && !lock.state().locked {
                                tokio::time::sleep(Duration::from_secs(9)).await;
                            }
                            result
                        }
                    }
                    Phone::Reconnected(lock, w) if !lock.state().locked => {
                        w.send(method, path, body, Duration::from_secs(60)).await
                    }
                    Phone::Locked(lock) | Phone::Reconnected(lock, _) => {
                        (&**lock).send(method, path, body, Duration::from_secs(60)).await
                    }
                };
                let Ok((status, bytes)) = result else { return };
                let header = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                    bytes.len()
                );
                if peer.write_all(header.as_bytes()).await.is_err() || peer.write_all(&bytes).await.is_err() {
                    return;
                }
            }
        });
        Box::pin(async { Ok(Idevice::new(Box::new(client), "m4")) })
    }
    fn label(&self) -> &str {
        "m4"
    }
    fn get_pairing_file(&self) -> Pin<Box<dyn Future<Output = Result<PairingFile, IdeviceError>> + Send>> {
        Box::pin(async { Err(IdeviceError::UnexpectedResponse("HTTP fixture has no pairing".into())) })
    }
}
fn xml(rows: &[(&str, &str, i64)]) -> String {
    let rows: String = rows.iter().map(|(kind, label, y)| format!(r#"<XCUIElementType{kind} type="XCUIElementType{kind}" label="{label}" name="fixture-id:{label}" enabled="true" x="10" y="{y}" width="110" height="30"/>"#)).collect();
    format!(
        r#"<XCUIElementTypeApplication type="XCUIElementTypeApplication" name="Settings" label="Settings" x="0" y="0" width="130" height="280"><XCUIElementTypeWindow type="XCUIElementTypeWindow" x="0" y="0" width="130" height="280">{rows}</XCUIElementTypeWindow></XCUIElementTypeApplication>"#
    )
}
fn scripted() -> ScriptedWda {
    let w = ScriptedWda::new();
    for (method, path, value) in [
        ("GET", "/status", json!({"ready":true})),
        ("GET", "/wda/activeAppInfo", json!({"bundleId":"com.apple.Preferences"})),
        ("GET", "/wda/screen", json!({"screenSize":{"width":130,"height":280},"scale":3})),
        ("GET", "/orientation", json!("PORTRAIT")),
        ("GET", "/rotation", json!({"x":0,"y":0,"z":0})),
        ("GET", "/wda/locked", json!(false)),
        ("GET", "/appium/settings", json!({"waitForIdleTimeout":10,"animationCoolOffTimeout":2})),
        ("POST", "/appium/settings", json!({})),
        ("POST", "/actions", Value::Null),
        ("GET", "/source", json!(xml(&[("Button", "Wi-Fi", 50), ("Button", "Bluetooth", 100)]))),
    ] {
        w.on(method, path, Reply::value(value));
    }
    // Pixels are an independent cheap source: no /source is needed by settle.
    use base64::Engine;
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(2, 2, image::Rgba([4, 5, 6, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    w.on("GET", "/screenshot", Reply::value(json!(base64::engine::general_purpose::STANDARD.encode(png.into_inner()))));
    w
}
fn info() -> phone_use_ios_device::DeviceInfo {
    phone_use_ios_device::DeviceInfo {
        udid: "M4".into(),
        name: "iPhone".into(),
        product_type: "iPhone13,1".into(),
        product_version: "26.4.1".into(),
    }
}
async fn connect(d: &Daemon, g: &mut Inner, phone: Phone, warm: bool) {
    let provider = Arc::new(Provider(phone));
    g.ios.device = Some(phone_use_ios_device::Device::with_provider("M4", provider.clone()));
    g.info = Some(info());
    let crate::lease::Claim::Got(lease) =
        crate::lease::try_claim(&d.cfg.devices_dir(), "M4", crate::lease::Holder::instance("m4")).unwrap()
    else {
        panic!("fixture lease")
    };
    g.lease = Some(lease);
    g.ios.runner = Some(WdaRunner::fake_alive());
    let mut client = WdaClient::new(DeviceTransport::new(provider, 8100));
    client.stay_quick();
    if warm {
        assert!(!client.locked().await.unwrap());
    }
    g.ios.wda = Some(client);
    d.tasks.device_is(Some("M4"));
}
fn facts(response: Response) -> Value {
    let mut value = serde_json::to_value(response).unwrap();
    if let Some(text) = value.get_mut("text") {
        // Elapsed time belongs to the host transport, not the device fact.
        if let Some(s) = text.as_str()
            && (s.starts_with("Appeared:") || s.starts_with("Disappeared:"))
        {
            *text = s.rsplit_once(" (").map_or(s, |(s, _)| s).into();
        }
    }
    value
}

#[tokio::test(start_paused = true)]
async fn m4_wda_uses_m3_scenes_facts_and_source_counts() {
    let scenes: Vec<Value> =
        serde_json::from_str(include_str!("../../../../../platforms/ios/tests/fixtures/m3-scenes.json")).unwrap();
    for (index, scene) in scenes.iter().enumerate() {
        let req: Request = serde_json::from_value(scene["request"].clone()).unwrap();
        let dynamic = index >= 4;
        let browser_wda = scripted();
        let transport = DeviceTransport::new(Arc::new(Provider(Phone::Scene(browser_wda.clone(), dynamic))), 8100);
        let mut browser = phone_use_ios::WdaExecutor::with_transport(
            transport,
            info(),
            None,
            Box::new(NativeCodec),
            Default::default(),
        );
        assert!(browser.prepare().await);
        let before = browser_wda.count("GET", "/source");
        let browser_response = phone_use_l10n::scope(phone_use_l10n::Lang::En, browser.handle(req.clone())).await;
        let browser_reads = browser_wda.count("GET", "/source") - before;
        assert_eq!(browser_reads, scene["source_reads"].as_u64().unwrap() as usize);
        assert_eq!(browser_wda.count("POST", "/actions"), scene["actions"].as_u64().unwrap() as usize);
        let (d, dir) = test_daemon(&format!("m4-scene-{index}"));
        let mut g = d.inner.lock().await;
        let w = scripted();
        connect(&d, &mut g, Phone::Scene(w.clone(), dynamic), true).await;
        let before = w.count("GET", "/source");
        let response = phone_use_l10n::scope(
            phone_use_l10n::Lang::En,
            d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true),
        )
        .await;
        assert_eq!(facts(response), facts(browser_response), "{}", scene["name"]);
        assert_eq!(w.count("GET", "/source") - before, browser_reads, "{} added a tree read", scene["name"]);
        assert_eq!(w.count("POST", "/actions"), browser_wda.count("POST", "/actions"));
        drop(g);
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn m4_auto_unlock_uses_daemon_passcode_and_retains_unlock_note() {
    let (d, dir) = test_daemon("m4-unlock");
    let lock = Arc::new(FakeLockScreen::new("1234"));
    let mut g = d.inner.lock().await;
    connect(&d, &mut g, Phone::Locked(lock.clone()), false).await;
    let code = d.cfg.passcode_file_for("M4");
    std::fs::create_dir_all(code.parent().unwrap()).unwrap();
    std::fs::write(code, "1234").unwrap();
    let req = Request::WaitFor { text: "不存在".into(), timeout_ms: 30000, selector: Default::default() };
    let response =
        d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true).await;
    assert!(!lock.state().locked, "{response:?}");
    assert_eq!(lock.state().digits_typed, 4);
    let text = match response {
        Response::Text { text, .. } => text,
        Response::Error { message, .. } => message,
        _ => panic!(),
    };
    assert!(text.contains("自动解锁") || text.contains("unlocked first"), "{text}");
    drop(g);
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn m4_missing_lease_refuses_before_unlock_or_device_reads() {
    let (d, dir) = test_daemon("m4-lease");
    let mut g = d.inner.lock().await;
    let w = scripted();
    connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
    g.lease = None;
    let crate::lease::Claim::Got(_other) =
        crate::lease::try_claim(&d.cfg.devices_dir(), "M4", crate::lease::Holder::instance("other")).unwrap()
    else {
        panic!()
    };
    let before = w.requests().len();
    let req = Request::WaitFor { text: "Wi-Fi".into(), timeout_ms: 1000, selector: Default::default() };
    let response =
        d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true).await;
    assert!(matches!(response, Response::Error {failure:Some(f),..} if f.delivery == Delivery::NotSent));
    assert_eq!(w.requests().len(), before);
    drop(g);
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn m4_scope_change_during_scroll_refuses_target_tap() {
    let (d, dir) = test_daemon("m4-scope");
    let mut g = d.inner.lock().await;
    let w = scripted();
    connect(&d, &mut g, Phone::Scene(w.clone(), true), true).await;
    let task = d.tasks.open("m4", "test", Some("M4"), vec!["com.apple.Preferences".into()], None).unwrap();
    let admission = crate::tasks::Admission::Actor(task);
    let req = Request::TapElement {
        text: "Page 1".into(),
        index: 0,
        max_age_ms: 0,
        scroll: Some(phone_use_protocol::ScrollSearch { down: true, max: 3 }),
        selector: Default::default(),
    };
    let w2 = w.clone();
    let response = d
        .dispatch_ios_core(&mut g, &req, &admission, Default::default(), &mut |_| {
            if w2.count("POST", "/actions") > 0 {
                w2.on("GET", "/wda/activeAppInfo", Reply::value(json!({"bundleId":"outside.scope"})));
            }
            true
        })
        .await;
    assert!(matches!(response, Response::Error { .. }), "{response:?}");
    assert_eq!(w.count("POST", "/actions"), 1, "no target tap after scope changed");
    drop(g);
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn m4_routes_core_owned_requests() {
    assert!(selected(&Request::Settle { max_ms: 400, automatic: true, scope: None }));
    let text = Request::TypeText { text: "x".into(), submit: false };
    assert!(selected(&text));
    assert!(selected(&Request::ReplaceText { text: "x".into(), submit: false }));
    for req in [Request::Daemon, Request::ListDevices] {
        assert!(!selected(&req));
    }
}

#[tokio::test(start_paused = true)]
async fn m4_settle_has_browser_evidence_and_zero_extra_sources() {
    for automatic in [false, true] {
        let (d, dir) = test_daemon(&format!("m4-settle-{automatic}"));
        let mut g = d.inner.lock().await;
        let w = scripted();
        connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
        let req = Request::Settle { max_ms: 400, automatic, scope: None };
        let locks = w.count("GET", "/wda/locked");
        let before = w.count("GET", "/source");
        let response = phone_use_l10n::scope(
            phone_use_l10n::Lang::En,
            d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true),
        )
        .await;
        assert_eq!(
            w.count("GET", "/wda/locked"),
            locks,
            "settle retains the daemon's read-only behavior without extra unlock I/O"
        );
        assert_eq!(w.count("GET", "/source"), before);
        let browser_wda = scripted();
        let mut browser = phone_use_ios::WdaExecutor::with_transport(
            DeviceTransport::new(Arc::new(Provider(Phone::Scene(browser_wda.clone(), false))), 8100),
            info(),
            None,
            Box::new(NativeCodec),
            Default::default(),
        );
        assert!(browser.prepare().await);
        let before = browser_wda.count("GET", "/source");
        let expected = phone_use_l10n::scope(phone_use_l10n::Lang::En, browser.handle(req)).await;
        assert_eq!(browser_wda.count("GET", "/source"), before);
        assert_eq!(facts(response), facts(expected));
        assert_eq!(w.count("GET", "/screenshot"), if automatic { 0 } else { 2 });
        drop(g);
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn m4_cancel_waits_for_atomic_up_and_sends_no_target_or_restore_swipe() {
    let (d, dir) = test_daemon("m4-cancel");
    let mut g = d.inner.lock().await;
    let w = scripted();
    connect(&d, &mut g, Phone::Scene(w.clone(), true), true).await;
    let req = Request::TapElement {
        text: "Page 1".into(),
        index: 0,
        max_age_ms: 0,
        scroll: Some(phone_use_protocol::ScrollSearch { down: true, max: 3 }),
        selector: Default::default(),
    };
    let response = d
        .dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| {
            w.count("POST", "/actions") == 0
        })
        .await;
    assert!(matches!(response, Response::Error { .. }), "{response:?}");
    assert_eq!(response.delivery(&req), Delivery::Sent);
    assert_eq!(w.count("POST", "/actions"), 1);
    assert!(!g.ios.dev.core.release_unknown, "the atomic actions reply confirmed Up");
    drop(g);
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn m4_unknown_release_blocks_text_and_touch_too() {
    let (d, dir) = test_daemon("m4-unknown");
    let mut g = d.inner.lock().await;
    let w = scripted();
    connect(&d, &mut g, Phone::Scene(w.clone(), true), true).await;
    w.on("POST", "/actions", Reply::timeout());
    d.wda(&mut g).unwrap().begin_polling().await.unwrap();
    let sessions = w.count("POST", "/session");
    assert_eq!(sessions, 1, "fixture starts with one prepared session");
    let req = Request::ScrollCollect(phone_use_protocol::ScrollCollect {
        down: true,
        max_scrolls: 3,
        limit: 50,
        filter: String::new(),
        until: "Page 1".into(),
        x: None,
    });
    let response =
        d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true).await;
    assert_eq!(response.delivery(&req), Delivery::Unknown);
    assert!(g.ios.dev.core.release_unknown);
    assert_eq!(w.count("POST", "/session"), sessions, "Unknown must not recreate a session to restore settings");
    let before = w.requests().len();
    drop(g);
    for (index, req) in [
        Request::TypeText { text: "Never sent".into(), submit: false },
        Request::Touch { phase: phone_use_protocol::TouchPhase::Down, x: 10., y: 10. },
    ]
    .into_iter()
    .enumerate()
    {
        let response = d.handle(req.clone(), Instant::now(), Default::default()).await;
        // This fixture bypassed dispatch for the original unknown gesture. The first
        // request publishes that quarantine; the next is refused by the control fence.
        assert_eq!(
            response.delivery(&req),
            if index == 0 { Delivery::Unknown } else { Delivery::NotSent },
            "{response:?}"
        );
    }
    assert_eq!(w.requests().len(), before, "quarantine also applies to requests outside the M4 slice");
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

include!("../../../../../platforms/ios/tests/fixtures/m3-native.rs");

#[tokio::test(start_paused = true)]
async fn x1_shared_daemon_wda_cancellation_fixture() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../../../../core/execution/tests/fixtures/x1.json")).unwrap();
    for case in fixture["cancellation"].as_array().unwrap() {
        let (d, dir) = test_daemon(case["name"].as_str().unwrap());
        let mut g = d.inner.lock().await;
        let w = scripted();
        connect(&d, &mut g, Phone::Scene(w.clone(), true), true).await;
        let fault = case["fault"].as_str().unwrap();
        if matches!(fault, "lost" | "late" | "timeout") {
            w.on("POST", "/actions", if fault == "lost" { Reply::interrupted() } else { Reply::Hang });
        }
        let req = Request::TapElement {
            text: "Absent".into(),
            index: 0,
            max_age_ms: 0,
            scroll: Some(phone_use_protocol::ScrollSearch { down: true, max: 3 }),
            selector: Default::default(),
        };
        let r = d
            .dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| {
                fault != "before" && w.count("POST", "/actions") == 0
            })
            .await;
        assert_eq!(serde_json::to_value(r.delivery(&req)).unwrap(), case["delivery"], "{case}: {r:?}");
        assert_eq!(w.count("POST", "/actions") as u64, case["writes"].as_u64().unwrap());
        assert_eq!(g.ios.dev.core.release_unknown, case["blocked"] == true, "{case}");
        if case["blocked"] == true {
            w.on("POST", "/actions", Reply::value(json!({})));
            drop(g);
            assert!(matches!(
                d.handle(Request::Tap { x: 1., y: 1., count: 1 }, Instant::now(), Default::default()).await,
                Response::Error { .. }
            ));
            assert_eq!(w.count("POST", "/actions"), 1);
        } else {
            drop(g);
        }
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

struct Native {
    core: CoreState,
    input: InputContext,
    reads: usize,
    scrolls: usize,
}
impl Host for Native {
    fn cheap_stability_sources(&self) -> Vec<phone_use_execution::settle::EvidenceSource> {
        vec![phone_use_execution::settle::EvidenceSource::Frame]
    }
    fn probe_cheap_image<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Bitmap, ExecutionError>> {
        self.probe_image(cx)
    }
    fn input(&self) -> &InputContext {
        &self.input
    }
    fn state(&mut self) -> &mut CoreState {
        &mut self.core
    }
    fn read_page<'a>(
        &'a mut self,
        _: bool,
        _: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Page, ExecutionError>> {
        Box::pin(async move {
            self.reads += 1;
            let sample = ax_sample(if self.scrolls == 0 { &["Wi-Fi", "Bluetooth"] } else { &["Page 1"] });
            let source = phone_use_ios_ax::node::to_node(&sample.app, &[], 430., 932., &Default::default(), false);
            Ok(execution::native_page(
                &mut self.core,
                &source,
                phone_use_ios_device::ScreenSize { width: 430., height: 932. },
                &sample,
                Knowledge::Known(false),
            ))
        })
    }
    fn search_input<'a>(
        &'a mut self,
        _: bool,
        _: Option<f64>,
        _: bool,
        _: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move {
            self.scrolls += 1;
            Ok(())
        })
    }
    fn capture<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Bitmap, ExecutionError>> {
        self.probe_image(cx)
    }
    fn probe_image<'a>(&'a mut self, _: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Bitmap, ExecutionError>> {
        Box::pin(async { Ok(Bitmap { width: 1, height: 1, rgba: vec![0, 0, 0, 255] }) })
    }
    fn keep_stopped(&mut self, _: phone_use_ui::Tree, _: phone_use_protocol::SettleOutcome) {}
}
#[tokio::test(start_paused = true)]
async fn m4_native_shared_backend_uses_m3_ax_and_scroll_expectations() {
    let scenes: Vec<Value> =
        serde_json::from_str(include_str!("../../../../../platforms/ios/tests/fixtures/m3-scenes.json")).unwrap();
    for (i, scene) in scenes.iter().enumerate() {
        let req: Request = serde_json::from_value(scene["request"].clone()).unwrap();
        let mut host = Native { core: Default::default(), input: Default::default(), reads: 0, scrolls: 0 };
        match req {
            Request::WaitFor { text, timeout_ms, selector } => {
                execution::wait(&mut host, &text, &selector, Duration::from_millis(timeout_ms), false).await.unwrap();
            }
            Request::WaitForDisappearance { text, timeout_ms, selector } => {
                execution::wait(&mut host, &text, &selector, Duration::from_millis(timeout_ms), true).await.unwrap();
            }
            Request::TapElement { text, index, selector, scroll: Some(search), .. } => {
                let report = execution::find(&mut host, &text, &selector, index, search).await.unwrap();
                let matches = phone_use_ui::find_matching(
                    &report.page.tree.elements,
                    phone_use_perception::observe::ui_selector(&text, &selector),
                );
                assert_eq!(matches[index].label, text);
                assert_eq!(report.scrolls, if i == 2 { 0 } else { 1 });
            }
            Request::ScrollCollect(scan) => {
                if i == 3 {
                    assert!(phone_use_ios::check_request(&Request::ScrollCollect(scan)).is_err());
                    continue;
                }
                let (_, data) = execution::collect(&mut host, &scan).await.unwrap();
                assert!(matches!(
                    data,
                    phone_use_protocol::Data::ScrollCollection {
                        stop_reason: phone_use_protocol::ScrollStop::Found,
                        scrolls: 1,
                        ..
                    }
                ));
            }
            _ => unreachable!(),
        }
        assert_eq!(
            host.reads,
            match i {
                0..=2 => 1,
                4 => 4,
                5 => 3,
                _ => unreachable!(),
            },
            "{} added an AX read",
            scene["name"]
        );
    }
    let mut host = Native { core: Default::default(), input: Default::default(), reads: 0, scrolls: 0 };
    execution::settle_automatic(&mut host, Duration::from_millis(400)).await.unwrap();
    assert_eq!(host.reads, 0);
    assert_eq!(host.core.settle.unwrap().status, phone_use_protocol::SettleStatus::Stable);
}

#[tokio::test(start_paused = true)]
async fn m4_valid_initial_collection_is_one_source_and_no_gesture() {
    let (d, dir) = test_daemon("m4-initial-collection");
    let mut g = d.inner.lock().await;
    let w = scripted();
    connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
    let before = w.count("GET", "/source");
    let req = Request::ScrollCollect(phone_use_protocol::ScrollCollect {
        down: true,
        max_scrolls: 3,
        limit: 50,
        filter: String::new(),
        until: "Wi-Fi".into(),
        x: None,
    });
    let response =
        d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true).await;
    assert!(
        matches!(
            response,
            Response::Text {
                data: Some(phone_use_protocol::Data::ScrollCollection {
                    stop_reason: phone_use_protocol::ScrollStop::Found,
                    scrolls: 0,
                    ..
                }),
                ..
            }
        ),
        "{response:?}"
    );
    assert_eq!(w.count("GET", "/source") - before, 1);
    assert_eq!(w.count("POST", "/actions"), 0);
    drop(g);
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn m4_connection_replacement_invalidates_the_admitted_host() {
    let (d, dir) = test_daemon("m4-generation");
    let mut g = d.inner.lock().await;
    let w = scripted();
    connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
    let req = Request::TapElement {
        text: "Bluetooth".into(),
        index: 0,
        max_age_ms: 0,
        scroll: Some(phone_use_protocol::ScrollSearch { down: true, max: 3 }),
        selector: Default::default(),
    };
    let admission = crate::tasks::Admission::Free;
    let scope = Scope {
        d: &d,
        admission: &admission,
        request: &req,
        unknown_approved: false,
        connection_generation: g.ios.dev.connection_generation,
        view: None,
        watched: false,
    };
    scope.recheck(&mut g).await.unwrap();
    super::super::drop_tunnel(&mut g).await;
    let before = w.requests().len();
    assert_eq!(scope.recheck(&mut g).await, Err(ExecutionError::ContextChanged));
    assert_eq!(w.requests().len(), before);
    drop(g);
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn m4_settle_reuses_last_png_for_then_screenshot() {
    let (d, dir) = test_daemon("m4-frame");
    let mut g = d.inner.lock().await;
    let w = scripted();
    connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
    let req = Request::Settle { max_ms: 400, automatic: false, scope: None };
    d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true).await;
    assert_eq!(w.count("GET", "/screenshot"), 2);
    assert!(matches!(d.screenshot(&mut g, None).await, Ok(Response::Image { .. })));
    assert_eq!(w.count("GET", "/screenshot"), 2, "then uses the already collected evidence frame");
    drop(g);
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn m4_bounded_remote_settle_never_requests_full_resolution_or_fallback() {
    let dir = std::env::temp_dir().join(format!("m4-bounded-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = crate::config::Config::from_env(&dir);
    cfg.capture_policy = crate::config::CapturePolicy::BoundedRemote;
    let d = Daemon::new(cfg);
    let mut g = d.inner.lock().await;
    let w = scripted();
    connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
    let before = w.count("GET", "/source");
    let req = Request::Settle { max_ms: 400, automatic: true, scope: None };
    let response =
        d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true).await;
    assert!(
        matches!(
            response,
            Response::Text {
                outcome: Some(Outcome {
                    settle: Some(phone_use_protocol::SettleOutcome {
                        status: phone_use_protocol::SettleStatus::Unverified,
                        ..
                    }),
                    ..
                }),
                ..
            }
        ),
        "{response:?}"
    );
    assert_eq!(w.count("GET", "/screenshot"), 0);
    assert_eq!(w.count("GET", "/source"), before);
    assert!(g.ios.tunnel.is_none());
    drop(g);
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

include!("../../../../../platforms/ios/tests/fixtures/m3-text.rs");

#[tokio::test(start_paused = true)]
async fn m4_text_uses_m3_backend_fixtures_and_facts() {
    for (index, (kind, after, submit, code, keys)) in text_scenes().into_iter().enumerate() {
        let (d, dir) = test_daemon(&format!("m4-text-{index}"));
        let mut g = d.inner.lock().await;
        let w = scripted();
        text_field(&w, kind, after.clone());
        connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
        let req = Request::TypeText { text: "hello".into(), submit };
        let source_reads = w.count("GET", "/source");
        let response = phone_use_l10n::scope(
            phone_use_l10n::Lang::En,
            d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true),
        )
        .await;
        assert_eq!(w.count("GET", "/source"), source_reads, "text must not dump the tree");
        assert_eq!(
            w.count("GET", "/element/active"),
            if submit {
                if keys == 0 {
                    2
                } else if code == Some(phone_use_protocol::ErrorCode::FieldMismatch) {
                    8
                } else {
                    4
                }
            } else {
                2
            }
        );
        let browser = scripted();
        text_field(&browser, kind, after);
        let mut e = phone_use_ios::WdaExecutor::with_transport(
            browser.clone(),
            info(),
            None,
            Box::new(NativeCodec),
            Default::default(),
        );
        let expected = phone_use_l10n::scope(phone_use_l10n::Lang::En, e.handle(req.clone())).await;
        for (r, fixture) in [(&response, &w), (&expected, &browser)] {
            assert_eq!(fixture.count("POST", "/wda/keys"), keys, "{r:?}");
            assert_eq!(r.delivery(&req), if keys == 0 { Delivery::NotSent } else { Delivery::Sent });
            assert_eq!(
                fixture.count("GET", "/element/F/attribute/value"),
                if kind == "SecureTextField" {
                    0
                } else if code == Some(phone_use_protocol::ErrorCode::FieldMismatch) {
                    4
                } else {
                    2
                }
            );
            if let Some(code) = code {
                assert!(matches!(r, Response::Error {error:Some(e),..} if e.code == code), "{r:?}");
            }
        }
        let mut actual = facts(response);
        let mut expected = facts(expected);
        // Host-generated correlation IDs are distinct; all result facts must agree.
        if let Some(e) = actual.get_mut("error") {
            e.as_object_mut().unwrap().remove("operationId");
            e.as_object_mut().unwrap().remove("traceId");
        }
        if let Some(e) = expected.get_mut("error") {
            e.as_object_mut().unwrap().remove("operationId");
            e.as_object_mut().unwrap().remove("traceId");
        }
        assert_eq!(actual, expected);
        drop(g);
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn m4_text_auto_unlock_finishes_before_verified_input() {
    let (d, dir) = test_daemon("m4-text-unlock");
    let lock = Arc::new(FakeLockScreen::new("1234"));
    let w = scripted();
    text_field(&w, "TextField", json!("hello"));
    let mut g = d.inner.lock().await;
    connect(&d, &mut g, Phone::UnlockText(lock.clone(), w.clone(), Arc::default()), false).await;
    let code = d.cfg.passcode_file_for("M4");
    std::fs::create_dir_all(code.parent().unwrap()).unwrap();
    std::fs::write(code, "1234").unwrap();
    let req = Request::TypeText { text: "hello".into(), submit: true };
    let r = d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true).await;
    assert!(!lock.state().locked);
    assert_eq!(lock.state().digits_typed, 4);
    assert!(
        matches!(&r, Response::Text {outcome:Some(o), text,..} if o.field_verified == Some(true) && (text.contains("自动解锁") || text.contains("unlocked first"))),
        "{r:?}"
    );
    assert_eq!(w.count("POST", "/wda/keys"), 2);
    drop(g);
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn m4_text_scope_changes_refuse_insert_and_submit() {
    for (good, after_input) in [(5, false), (7, true), (12, true)] {
        let (d, dir) = test_daemon(&format!("m4-text-scope-{good}"));
        let mut g = d.inner.lock().await;
        let w = scripted();
        text_field(&w, "TextField", json!("hello"));
        connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
        let task = d.tasks.open("m4", "text", Some("M4"), vec!["com.apple.Preferences".into()], None).unwrap();
        let admission = crate::tasks::Admission::Actor(task);
        let req = Request::TypeText { text: "hello".into(), submit: true };
        // Change scope at the first post-read recheck or the post-input recheck, without relying on timing.
        w.on("GET", "/wda/activeAppInfo", Reply::value(json!({"bundleId":"outside.scope"})));
        for _ in 0..good {
            w.once("GET", "/wda/activeAppInfo", Reply::value(json!({"bundleId":"com.apple.Preferences"})));
        }
        let r = d.dispatch_ios_core(&mut g, &req, &admission, Default::default(), &mut |_| true).await;
        assert!(matches!(r, Response::Error { .. }), "{r:?}");
        assert_eq!(w.count("POST", "/wda/keys"), usize::from(after_input));
        assert_eq!(r.delivery(&req), if after_input { Delivery::Sent } else { Delivery::NotSent });
        drop(g);
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn m4_text_unknown_never_replays_and_quarantines_both_routes() {
    for (index, reply) in
        [Reply::interrupted(), Reply::Json(404, json!({"value":{"error":"invalid session id","message":"sdk-canary"}}))]
            .into_iter()
            .enumerate()
    {
        let (d, dir) = test_daemon(&format!("m4-text-unknown-{index}"));
        let w = scripted();
        text_field(&w, "TextField", json!("input-canary"));
        w.on("POST", "/wda/keys", reply);
        let mut g = d.inner.lock().await;
        connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
        let req = Request::TypeText { text: "input-canary".into(), submit: true };
        d.wda(&mut g).unwrap().active_element().await.unwrap();
        let sessions = w.count("POST", "/session");
        let r =
            d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true).await;
        assert_eq!(r.delivery(&req), Delivery::Unknown, "{r:?}");
        assert!(!g.ios.dev.core.release_unknown, "text keys never hold a screen contact");
        assert_eq!(w.count("POST", "/wda/keys"), 1);
        assert_eq!(w.count("GET", "/element/F/attribute/value"), 1);
        assert_eq!(w.count("POST", "/session"), sessions);
        for secret in ["input-canary", "sdk-canary"] {
            assert!(!serde_json::to_string(&r).unwrap().contains(secret));
        }
        let before = w.requests().len();
        // Services is tested directly above; reproduce the public actor's operation fence on its report.
        let lease = d.tasks.fence.lease(phone_use_execution::control::Owner::Actor).unwrap();
        let (delivery, release) = phone_use_execution::control::response_facts(&req, &r);
        d.tasks.fence.start(&lease).unwrap().finish(delivery, release);
        drop(g);
        let again = d.handle(req, Instant::now(), Default::default()).await;
        assert!(matches!(again, Response::Error { .. }));
        assert_eq!(w.requests().len(), before);
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

include!("../../../../../platforms/ios/tests/fixtures/m3-native-text.rs");
#[test]
fn m4_native_text_projects_m3_ax_fixtures_with_the_same_guarantees() {
    use phone_use_execution::text::Unavailable;
    let mut screen = text_screen();
    let tree = phone_use_ui::Tree::default();
    let project =
        |screen: &phone_use_ios_device::ax::AxScreen| phone_use_ios::text_execution::native_field(screen, &tree, 1);
    assert_eq!(project(&screen).unwrap().value.unwrap().expose(), "canary");
    screen.app[0].value_readable = false;
    assert!(project(&screen).unwrap().value.is_none());
    screen.app[0].value_readable = true;
    screen.app_complete = false;
    assert_eq!(project(&screen).unwrap().unavailable, Unavailable::Incomplete);
    screen.app_complete = true;
    screen.app[0].xc_type = 50;
    assert_eq!(project(&screen).unwrap().unavailable, Unavailable::Secure);
    screen.app.push(screen.app[0].clone());
    assert!(project(&screen).is_none());
}

#[tokio::test(start_paused = true)]
async fn m4_text_cancel_and_deadline_await_input_without_return() {
    for cancel in [false, true] {
        let (d, dir) = test_daemon(&format!("m4-text-cancel-{cancel}"));
        let w = scripted();
        text_field(&w, "TextField", json!("hello"));
        w.on("GET", "/element/F/attribute/value", Reply::Hang);
        let mut g = d.inner.lock().await;
        connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
        let req = Request::TypeText { text: "hello".into(), submit: true };
        let start = tokio::time::Instant::now();
        let r = d
            .dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| {
                !cancel || w.count("POST", "/wda/keys") == 0
            })
            .await;
        assert_eq!(r.delivery(&req), Delivery::Sent, "{r:?}");
        assert_eq!(w.count("POST", "/wda/keys"), 1);
        assert!(
            matches!(r, Response::Error {error: Some(e),..} if e.code == if cancel {phone_use_protocol::ErrorCode::Cancelled} else {phone_use_protocol::ErrorCode::DeadlineExceeded})
        );
        assert!(start.elapsed() <= Duration::from_millis(if cancel { 40 } else { 8040 }));
        drop(g);
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn m4_text_trace_and_errors_exclude_input_readback_and_sdk_content() {
    #[derive(Clone)]
    struct Log(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Log {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let output = Arc::new(std::sync::Mutex::new(Vec::new()));
    let writer = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .without_time()
        .with_writer(move || Log(writer.clone()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    for sdk_failure in [false, true] {
        let (d, dir) = test_daemon(&format!("m4-text-redact-{sdk_failure}"));
        let w = scripted();
        text_field(&w, "TextField", json!("readback-canary"));
        if sdk_failure {
            w.on(
                "POST",
                "/wda/keys",
                Reply::Json(500, json!({"value":{"error":"unknown error","message":"sdk-canary input-canary"}})),
            );
        }
        let mut g = d.inner.lock().await;
        connect(&d, &mut g, Phone::Scene(w, false), true).await;
        let req = Request::TypeText { text: "input-canary".into(), submit: true };
        let r =
            d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true).await;
        assert!(matches!(r, Response::Error { .. }));
        let response = serde_json::to_string(&r).unwrap();
        for secret in ["input-canary", "readback-canary", "sdk-canary"] {
            assert!(!response.contains(secret));
        }
        drop(g);
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }
    let logs = String::from_utf8(output.lock().unwrap().clone()).unwrap();
    for secret in ["input-canary", "readback-canary", "sdk-canary"] {
        assert!(!logs.contains(secret), "{logs}");
    }
}

#[tokio::test(start_paused = true)]
async fn m4_native_text_readback_reuses_then_tree_and_expires_on_fresh_read() {
    let (d, dir) = test_daemon("m4-text-readback");
    let w = scripted();
    let mut g = d.inner.lock().await;
    connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
    let sample = ax_sample(&["Cached text field"]);
    let source = phone_use_ios_ax::node::to_node(&sample.app, &[], 430., 932., &Default::default(), false);
    let tree = phone_use_ui::Tree::of(&source, phone_use_ios_device::ScreenSize { width: 430., height: 932. });
    g.ios.dev.core.text_readback = Some((Instant::now(), tree.clone()));
    let before = w.count("GET", "/source");
    let (text, _) = d.list_elements(&mut g, "Cached", 50, Duration::from_millis(1000), false).await.unwrap();
    assert!(text.contains("Cached text field"));
    assert_eq!(w.count("GET", "/source"), before);
    // Expired and keep_locked reads require a fresh tree.
    for (age, keep_locked) in [(2, false), (0, true)] {
        g.ios.dev.core.text_readback = Some((Instant::now() - Duration::from_secs(age), tree.clone()));
        let before = w.count("GET", "/source");
        let (text, _) = d.list_elements(&mut g, "", 50, Duration::ZERO, keep_locked).await.unwrap();
        assert!(text.contains("Wi-Fi"));
        assert_eq!(w.count("GET", "/source"), before + 1);
        assert!(g.ios.dev.core.text_readback.is_none());
    }
    drop(g);
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn m4_text_focus_loss_never_replays_or_submits() {
    let (d, dir) = test_daemon("m4-text-focus-loss");
    let w = scripted();
    text_field(&w, "TextField", json!("hello"));
    w.on("GET", "/element/active", Reply::value(Value::Null));
    for _ in 0..2 {
        w.once("GET", "/element/active", Reply::value(json!({"ELEMENT":"F"})));
    }
    let mut g = d.inner.lock().await;
    connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
    let req = Request::TypeText { text: "hello".into(), submit: true };
    let r = d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true).await;
    assert!(
        matches!(r, Response::Error { error: Some(ref e), .. } if e.code == phone_use_protocol::ErrorCode::ContextChanged),
        "{r:?}"
    );
    assert_eq!(r.delivery(&req), Delivery::Sent);
    assert_eq!(w.count("POST", "/wda/keys"), 1);
    assert_eq!(w.count("GET", "/element/F/attribute/value"), 1);
    drop(g);
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn p0a_fresh_daemon_observation_reconciles_returned_unknown_and_ignores_cache() {
    for age in [1000, 0] {
        let (d, dir) = test_daemon("fresh-fence");
        let mut g = d.inner.lock().await;
        connect(&d, &mut g, Phone::Scene(scripted(), false), true).await;
        let lease = d.tasks.fence.lease(phone_use_execution::control::Owner::Actor).unwrap();
        d.tasks
            .fence
            .start(&lease)
            .unwrap()
            .finish(Delivery::Unknown, phone_use_execution::control::ContactRelease::Released);
        drop(g);
        let req = Request::ListElements { filter: String::new(), limit: 20, max_age_ms: age, keep_locked: false };
        let response = d.handle(req, Instant::now(), Default::default()).await;
        assert!(matches!(response, Response::Text { .. }), "{response:?}");
        assert_eq!(
            d.tasks.fence.snapshot().phase,
            if age == 0 {
                phone_use_execution::control::ControlPhase::ActorOwned
            } else {
                phone_use_execution::control::ControlPhase::NeedsReconciliation
            }
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn p0a_zero_age_elements_bypass_text_readback_cache() {
    let (d, dir) = test_daemon("zero-age-cache");
    let mut g = d.inner.lock().await;
    let w = scripted();
    connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
    w.on("GET", "/source", Reply::value(json!(xml(&[("Button", "OLD-CACHE", 50)]))));
    let old = g.ios.wda.as_mut().unwrap().tree().await.unwrap();
    w.on("GET", "/source", Reply::value(json!(xml(&[("Button", "NEW", 50)]))));
    g.ios.dev.core.text_readback = Some((Instant::now(), old));
    let before = w.count("GET", "/source");
    let (text, _) = d.list_elements(&mut g, "", 20, Duration::ZERO, false).await.unwrap();
    assert!(!text.contains("OLD-CACHE"));
    assert_eq!(w.count("GET", "/source"), before + 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn p0a_wait_timeout_and_missing_app_are_not_sent() {
    let (d, dir) = test_daemon("readonly-preflight");
    let mut g = d.inner.lock().await;
    connect(&d, &mut g, Phone::Scene(scripted(), false), true).await;
    let req = Request::WaitFor { text: "MISSING".into(), timeout_ms: 1, selector: Default::default() };
    let error =
        d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true).await;
    assert_eq!(error.delivery(&req), Delivery::NotSent);
    assert_eq!(error.failure_stage(), Some(FailureStage::Readback));
    for system in [false, true] {
        g.ios.dev.apps.insert(system, vec![]);
    }
    // A fresh empty app list is enough to prove that the name doesn't resolve.
    let error = d.resolve_app(&mut g, "Missing App").await.unwrap_err().response();
    assert_eq!(error.delivery(&Request::LaunchApp { app: "Missing App".into() }), Delivery::NotSent);
    assert_eq!(error.failure_stage(), Some(FailureStage::Preflight));
    std::fs::remove_dir_all(dir).unwrap();
}

async fn reconnected_wda(d: &Daemon, lock: Arc<FakeLockScreen>, scene: ScriptedWda) {
    let mut g = d.inner.lock().await;
    connect(d, &mut g, Phone::Reconnected(lock, scene), false).await;
    d.cfg.write_passcode("M4", "1234").unwrap();
    g.ios.wda_supervisor.ready(tokio::time::Instant::now());
    d.wda_replaced(&mut g);
    g.ios.wda_supervisor.ready(tokio::time::Instant::now());
    d.set_state(&mut g, crate::machine::DeviceState::Ready);
    d.publish(&g);
}

#[tokio::test(start_paused = true)]
async fn reconnect_unlock_requires_a_fresh_read_before_restoring_control() {
    use phone_use_execution::control::{ControlPhase, Owner};
    for request in [
        Request::Screenshot { region: None },
        Request::ListElements { filter: String::new(), limit: 20, max_age_ms: 0, keep_locked: false },
        Request::Observe { limit: 20, snapshot_timeout_ms: 1000 },
    ] {
        let (d, dir) = test_daemon("reconnect-read");
        let lock = Arc::new(FakeLockScreen::new("1234"));
        let scene = scripted();
        let old = d.tasks.fence.lease(Owner::Actor).unwrap();
        reconnected_wda(&d, lock.clone(), scene.clone()).await;
        assert_eq!(d.tasks.fence.snapshot().phase, ControlPhase::Reobserving);
        let tap = Request::Tap { x: 10., y: 10., count: 1 };
        let blocked = d.handle(tap.clone(), Instant::now(), Default::default()).await;
        assert_eq!(blocked.delivery(&tap), Delivery::NotSent);
        assert_eq!(lock.state().digits_typed, 0);
        let ctx = crate::core::CallCtx {
            expect_udid: Some("M4".into()),
            relay_input_blocked: Some(false),
            ..Default::default()
        };
        let result = d.handle(request.clone(), Instant::now(), ctx).await;
        assert!(!lock.state().locked, "{request:?}: {result:?}");
        assert_eq!(lock.state().digits_typed, 4);
        assert!(!matches!(result, Response::Error { .. }), "{result:?}");
        assert_eq!(d.tasks.fence.snapshot().phase, ControlPhase::ActorOwned);
        assert_eq!(d.tasks.fence.snapshot().in_flight, 0);
        assert!(old.check().is_err());
        assert_eq!(scene.count("POST", "/actions"), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn reconnect_after_usb_loss_rechecks_the_tree_even_when_the_lock_bit_is_stale() {
    use phone_use_execution::control::ControlPhase;
    let (d, dir) = test_daemon("reconnect-usb-loss");
    let lock = Arc::new(FakeLockScreen::new("1234"));
    lock.stale_wda_lock();
    {
        let mut g = d.inner.lock().await;
        connect(&d, &mut g, Phone::Scene(scripted(), false), false).await;
        d.cfg.write_passcode("M4", "1234").unwrap();
        g.ios.wda_supervisor.ready(tokio::time::Instant::now());
        d.wda_lost(&mut g, "USB disconnected");
        g.ios.device = None;
        g.info = None;
        d.forget_device(&mut g).await;
        g.lease = None;
        d.publish(&g);
        connect(&d, &mut g, Phone::Reconnected(lock.clone(), scripted()), false).await;
        g.ios.wda_supervisor.ready(tokio::time::Instant::now());
        d.set_state(&mut g, crate::machine::DeviceState::Ready);
        d.publish(&g);
    }
    let status = d.handle(Request::Status, Instant::now(), Default::default()).await;
    assert!(matches!(status, Response::Text { .. }));
    assert_eq!(lock.state().requests_to_actions, 0);
    assert_eq!(d.tasks.fence.snapshot().phase, ControlPhase::Reobserving);
    let req = Request::ListElements { filter: String::new(), limit: 20, max_age_ms: 0, keep_locked: false };
    let result = d.handle(req, Instant::now(), Default::default()).await;
    assert!(matches!(result, Response::Text { .. }), "{result:?}");
    assert_eq!(lock.state().digits_typed, 4);
    assert!(!lock.state().locked);
    assert_eq!(d.tasks.fence.snapshot().phase, ControlPhase::ActorOwned);
    let next = d.handle(Request::Screenshot { region: None }, Instant::now(), Default::default()).await;
    assert!(matches!(next, Response::Image { .. }));
    assert_eq!(lock.state().digits_typed, 4, "subsequent reads must not repeat unlock");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn wda_reconnect_does_not_unlock_for_read_only_or_unverified_requests() {
    use phone_use_execution::control::ControlPhase;
    for mode in [
        "blocked relay",
        "watched",
        "background",
        "keep locked",
        "cached",
        "foreign",
        "no lease",
        "takeover",
        "handback",
        "revoked",
        "unknown contact",
        "active task",
        "cancelled",
        "stale",
        "not ready",
        "different loss",
    ] {
        let (d, dir) = test_daemon("reconnect-guard");
        let lock = Arc::new(FakeLockScreen::new("1234"));
        reconnected_wda(&d, lock.clone(), scripted()).await;
        let mut ctx = crate::core::CallCtx::default();
        let mut req = Request::Screenshot { region: None };
        let mut queued = Instant::now();
        match mode {
            "blocked relay" => ctx.relay_input_blocked = Some(true),
            "watched" => ctx.watched = true,
            "background" => ctx.background = true,
            "keep locked" | "cached" => {
                req = Request::ListElements {
                    filter: String::new(),
                    limit: 20,
                    max_age_ms: if mode == "cached" { 500 } else { 0 },
                    keep_locked: mode == "keep locked",
                }
            }
            "foreign" => ctx.expect_udid = Some("different".into()),
            "no lease" => d.inner.lock().await.lease = None,
            "takeover" => d.tasks.fence.request_takeover().unwrap(),
            "handback" => {
                d.tasks.fence.request_takeover().unwrap();
                d.tasks.fence.return_control().unwrap();
            }
            "revoked" => d.tasks.fence.revoke(),
            "unknown contact" => d.inner.lock().await.ios.dev.core.release_unknown = true,
            "active task" => {
                d.tasks.open("task", "test", Some("M4"), vec![], None).unwrap();
            }
            "cancelled" => {
                let (tx, rx) = tokio::sync::oneshot::channel();
                tx.send(()).unwrap();
                ctx.gone = Some(rx);
            }
            "stale" => queued -= Duration::from_secs(31),
            "not ready" => d.inner.lock().await.ios.wda_supervisor.replaced(),
            "different loss" => d.inner.lock().await.ios.pending_wda_read = Some(("another".into(), 0)),
            _ => unreachable!(),
        }
        let r = d.handle(req, queued, ctx).await;
        assert!(matches!(r, Response::Error { .. }), "{mode}: {r:?}");
        assert!(lock.state().locked, "{mode}");
        assert_eq!(lock.state().requests_to_actions, 0, "{mode}");
        assert_eq!(lock.state().digits_typed, 0, "{mode}");
        assert_ne!(d.tasks.fence.snapshot().phase, ControlPhase::ActorOwned, "{mode}");
        assert_eq!(d.tasks.fence.snapshot().in_flight, 0, "{mode}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn reconnect_requires_lock_screen_evidence_not_just_ready_or_locked_status() {
    let (d, dir) = test_daemon("reconnect-proof");
    let w = scripted();
    w.on("GET", "/wda/activeAppInfo", Reply::value(json!({"bundleId":"com.apple.springboard"})));
    w.on("GET", "/wda/locked", Reply::value(json!(true)));
    w.on("GET", "/source", Reply::value(json!("")));
    {
        let mut g = d.inner.lock().await;
        connect(&d, &mut g, Phone::Scene(w.clone(), false), false).await;
        d.cfg.write_passcode("M4", "1234").unwrap();
        g.ios.wda_supervisor.ready(tokio::time::Instant::now());
        d.wda_lost(&mut g, "fixture");
        g.ios.wda_supervisor.ready(tokio::time::Instant::now());
        d.set_state(&mut g, crate::machine::DeviceState::Ready);
        d.publish(&g);
    }
    let req = Request::Screenshot { region: None };
    let result = d.handle(req.clone(), Instant::now(), Default::default()).await;
    assert_eq!(result.delivery(&req), Delivery::NotSent);
    assert_eq!(result.failure_stage(), Some(FailureStage::Preflight));
    let Response::Error { message, .. } = result else { panic!("missing manual unlock notice") };
    assert!(message.contains("需要人工解锁") || message.contains("unlock it by hand"));
    assert_eq!(w.count("GET", "/source"), 1);
    assert_eq!(w.count("POST", "/wda/pressButton"), 0);
    assert_eq!(w.count("POST", "/actions"), 0);
    assert_eq!(d.tasks.fence.snapshot().phase, phone_use_execution::control::ControlPhase::Reobserving);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn reconnect_unlock_failure_retains_existing_quarantine() {
    use phone_use_execution::control::ControlPhase;
    let (d, dir) = test_daemon("reconnect-interrupted");
    let lock = Arc::new(FakeLockScreen::new("1234"));
    reconnected_wda(&d, lock.clone(), scripted()).await;
    lock.broken_after_press(2);
    let request = Request::Screenshot { region: None };
    let r = d.handle(request.clone(), Instant::now(), Default::default()).await;
    assert_eq!(r.delivery(&request), Delivery::Unknown);
    assert!(d.unlock_cfg(Some("M4")).disabled_by_failure());
    assert_eq!(d.tasks.fence.snapshot().phase, ControlPhase::NeedsReconciliation);
    let n = lock.state().digits_typed;
    let _ = d.handle(request, Instant::now(), Default::default()).await;
    assert_eq!(n, lock.state().digits_typed);
    assert_eq!(d.tasks.fence.snapshot().phase, ControlPhase::NeedsReconciliation);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn failed_implicit_unlock_keeps_screenshot_and_wait_for_behind_reconciliation_fence() {
    for request in [
        Request::Screenshot { region: None },
        Request::WaitFor { text: "MISSING".into(), timeout_ms: 30000, selector: Default::default() },
    ] {
        for partial in [false, true] {
            let (d, dir) = test_daemon("failed-implicit-unlock");
            let lock = Arc::new(FakeLockScreen::new("1234"));
            {
                let mut g = d.inner.lock().await;
                connect(&d, &mut g, Phone::Locked(lock.clone()), false).await;
                if partial {
                    d.cfg.write_passcode("M4", "9999").unwrap();
                }
            }
            let old = d.tasks.fence.lease(phone_use_execution::control::Owner::Actor).unwrap();
            let response = d.handle(request.clone(), Instant::now(), Default::default()).await;
            assert_eq!(lock.state().digits_typed > 0, partial, "fixture must distinguish rejection from actual input");
            assert_eq!(
                response.delivery(&request),
                if partial { Delivery::Unknown } else { Delivery::NotSent },
                "{response:?}"
            );
            assert_eq!(
                response.failure_stage(),
                Some(if partial { FailureStage::Send } else { FailureStage::Preflight })
            );
            assert_eq!(
                d.tasks.fence.snapshot().phase,
                if partial {
                    phone_use_execution::control::ControlPhase::NeedsReconciliation
                } else {
                    phone_use_execution::control::ControlPhase::ActorOwned
                }
            );
            assert_eq!(d.tasks.fence.snapshot().in_flight, 0);
            assert_eq!(old.check().is_err(), partial);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[tokio::test(start_paused = true)]
async fn p1b_human_reconcile_clears_executor_contact_quarantine() {
    let (d, dir) = test_daemon("p1b-reconcile");
    let mut g = d.inner.lock().await;
    connect(&d, &mut g, Phone::Scene(scripted(), false), true).await;
    g.ios.dev.core.release_unknown = true;
    let lease = d.tasks.fence.lease(phone_use_execution::control::Owner::Actor).unwrap();
    d.tasks.fence.start(&lease).unwrap().finish(Delivery::Unknown, ContactRelease::Unknown);
    drop(g);
    let req = Request::TaskControl {
        id: "current".into(),
        action: "reconcile".into(),
        step: Some(d.tasks.fence.snapshot().generation),
        approve: true,
        by: None,
        for_pid: None,
    };
    let r = d.handle(req, Instant::now(), Default::default()).await;
    assert!(matches!(r, Response::Text { .. }), "{r:?}");
    assert!(
        !d.inner.lock().await.ios.dev.core.release_unknown,
        "fence cleared but executor remains permanently blocked"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn p1b_daemon_unknown_buttons_never_fall_back() {
    for button in ["home", "lock"] {
        let (d, dir) = test_daemon(&format!("p1b-button-{button}"));
        let w = scripted();
        let mut g = d.inner.lock().await;
        connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
        w.on("GET", "/alert/text", Reply::value(Value::Null));
        w.on("POST", "/wda/performIoHidEvent", Reply::interrupted());
        w.on("POST", "/wda/pressButton", Reply::interrupted());
        w.on("POST", "/wda/lock", Reply::interrupted());
        let req = Request::PressButton { button: button.into() };
        let r = d.press_button(&mut g, button, false).await.unwrap_err().response();
        assert_eq!(r.delivery(&req), Delivery::Unknown, "{r:?}");
        assert_eq!(
            w.requests()
                .iter()
                .filter(|(m, p)| m == "POST" && (p.contains("IoHid") || p.contains("pressButton") || p == "/wda/lock"))
                .count(),
            1
        );
        drop(g);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn p1b_slow_unlock_finishes_before_the_eight_second_text_budget() {
    let (d, dir) = test_daemon("p1b-slow-text-unlock");
    let lock = Arc::new(FakeLockScreen::new("1234"));
    let w = scripted();
    text_field(&w, "TextField", json!("hello"));
    let mut g = d.inner.lock().await;
    connect(&d, &mut g, Phone::SlowUnlockText(lock.clone(), w.clone(), Arc::default()), false).await;
    let code = d.cfg.passcode_file_for("M4");
    std::fs::create_dir_all(code.parent().unwrap()).unwrap();
    std::fs::write(code, "1234").unwrap();
    let req = Request::TypeText { text: "hello".into(), submit: true };
    let r = d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true).await;
    assert!(!lock.state().locked);
    assert_eq!(lock.state().digits_typed, 4);
    assert!(
        matches!(&r, Response::Text {outcome:Some(o), text,..} if o.field_verified == Some(true) && (text.contains("自动解锁") || text.contains("unlocked first"))),
        "{r:?}"
    );
    assert_eq!(w.count("POST", "/wda/keys"), 2);
    drop(g);
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn p1b_settle_reuses_swipe_tree_and_retains_alert_note() {
    let (d, dir) = test_daemon("p1b-stopped-alert");
    let mut g = d.inner.lock().await;
    let w = scripted();
    connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
    let source = phone_use_ui::Source::from_xml(&xml(&[("Alert", "Allow access?", 50), ("Button", "Allow", 100)]));
    let tree = phone_use_ui::Tree::of(&source, phone_use_ios_device::ScreenSize { width: 130., height: 280. });
    g.ios.dev.core.stopped = Some((
        Instant::now(),
        tree,
        phone_use_protocol::SettleOutcome {
            status: phone_use_protocol::SettleStatus::Stable,
            scope: Some(phone_use_protocol::SettleScope::Tree),
            reason: None,
            samples: 2,
        },
    ));
    let before = w.requests().len();
    let r = d
        .dispatch_ios_core(
            &mut g,
            &Request::Settle { max_ms: 400, automatic: true, scope: None },
            &crate::tasks::Admission::Free,
            Default::default(),
            &mut |_| true,
        )
        .await;
    assert!(matches!(&r,Response::Text{text,..} if text.contains("Allow access?")), "{r:?}");
    let value = serde_json::to_value(&r).unwrap();
    assert_eq!(value["outcome"]["settle"]["scope"], "tree");
    assert_eq!(value["outcome"]["settle"]["samples"], 2);
    assert!(!value["text"].as_str().unwrap().contains("picture has stopped"));
    assert_eq!(w.requests().len(), before, "cached stopped tree should avoid new probes");
    drop(g);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn p1b_daemon_automatic_settle_never_uses_full_png() {
    let (d, dir) = test_daemon("p1b-no-auto-png");
    let mut g = d.inner.lock().await;
    let w = scripted();
    connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
    let r = d
        .dispatch_ios_core(
            &mut g,
            &Request::Settle { max_ms: 400, automatic: true, scope: None },
            &crate::tasks::Admission::Free,
            Default::default(),
            &mut |_| true,
        )
        .await;
    assert_eq!(w.count("GET", "/screenshot"), 0, "{r:?}");
    drop(g);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn p1b_daemon_lock_500_rechecks_state_without_second_power_press() {
    for locked in [false, true] {
        let (d, dir) = test_daemon(&format!("p1b-lock-500-{locked}"));
        let w = scripted();
        let mut g = d.inner.lock().await;
        connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
        g.persisted.record_ways("M4", |ways| ways.lock_via_wda = true);
        w.on("GET", "/alert/text", Reply::value(Value::Null));
        w.on("GET", "/wda/locked", Reply::value(json!(locked)));
        w.once("GET", "/wda/locked", Reply::value(json!(false)));
        w.on(
            "POST",
            "/wda/lock",
            Reply::Json(500, json!({"value": {"error": "unknown error", "message": "lock timed out"}})),
        );
        let before = w.count("GET", "/wda/locked");
        let r = d.press_button(&mut g, "lock", false).await;
        assert_eq!(w.count("POST", "/wda/lock"), 1, "{r:?}");
        assert_eq!(w.count("POST", "/wda/performIoHidEvent"), 0, "{r:?}");
        assert_eq!(w.count("POST", "/wda/pressButton"), 0, "{r:?}");
        assert_eq!(w.count("GET", "/wda/locked") - before, 2, "must verify after HTTP 500: {r:?}");
        if locked {
            assert!(r.is_ok(), "{r:?}");
        } else {
            let req = Request::PressButton { button: "lock".into() };
            assert_eq!(r.unwrap_err().response().delivery(&req), Delivery::Unknown);
        }
        drop(g);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn sole_core_coordinate_gestures_refuse_cancellation_before_input() {
    for req in [
        Request::Tap { x: 10., y: 10., count: 1 },
        Request::TapSequence { points: vec![(10., 10.), (20., 20.)] },
        Request::LongPress { x: 10., y: 10., seconds: 1. },
        Request::Swipe { from: (10., 100.), to: (10., 50.), seconds: 0.3, hold: 0. },
    ] {
        assert!(selected(&req));
        let (d, dir) = test_daemon("sole-core-gesture-cancel");
        let mut g = d.inner.lock().await;
        let w = scripted();
        connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
        let response =
            d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| false).await;
        assert_eq!(response.delivery(&req), Delivery::NotSent, "{response:?}");
        assert_eq!(response.failure_stage(), Some(FailureStage::Preflight));
        assert_eq!(w.count("POST", "/actions"), 0);
        drop(g);
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn sole_core_coordinate_unknown_is_not_replayed_or_followed_by_more_input() {
    let (d, dir) = test_daemon("sole-core-gesture-unknown");
    let mut g = d.inner.lock().await;
    let w = scripted();
    connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
    w.on("POST", "/actions", Reply::interrupted());
    let req = Request::Tap { x: 10., y: 10., count: 1 };
    let response =
        d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true).await;
    assert_eq!(response.delivery(&req), Delivery::Unknown, "{response:?}");
    assert_eq!(w.count("POST", "/actions"), 1);
    w.on("POST", "/actions", Reply::value(json!({})));
    let response =
        d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true).await;
    assert_eq!(response.delivery(&req), Delivery::Unknown, "{response:?}");
    assert_eq!(w.count("POST", "/actions"), 1);
    drop(g);
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn core_hid_tree_requests_preserve_actionable_wda_down_guidance() {
    let (mut d, dir) = test_daemon("hid-tree-hints");
    Arc::get_mut(&mut d).unwrap().cfg.ios_backend = crate::config::IosBackend::Wda;
    let mut g = d.inner.lock().await;
    let w = scripted();
    connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
    g.info.as_mut().unwrap().product_version = "27.2.1".into();
    g.ios.runner = None;
    g.state = crate::core::DeviceState::Ready;
    let requests = [
        Request::TapElement {
            text: "Wi-Fi".into(),
            selector: Default::default(),
            index: 0,
            scroll: None,
            max_age_ms: 0,
        },
        Request::WaitFor { text: "Wi-Fi".into(), timeout_ms: 2000, selector: Default::default() },
        Request::WaitForDisappearance { text: "Wi-Fi".into(), timeout_ms: 2000, selector: Default::default() },
        Request::ScrollCollect(phone_use_protocol::ScrollCollect {
            down: true,
            max_scrolls: 1,
            filter: String::new(),
            until: String::new(),
            limit: 10,
            x: None,
        }),
    ];
    let expected = crate::core::wda_down(&g.state, g.info.as_ref());
    for req in requests {
        let r =
            d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true).await;
        assert_eq!(r.delivery(&req), Delivery::NotSent, "{r:?}");
        let Response::Error { message, .. } = r else { panic!("{r:?}") };
        assert!(message.contains(&expected), "{req:?}: {message}");
    }
    assert_eq!(w.count("POST", "/actions"), 0);
    assert_eq!(w.count("GET", "/source"), 0);
    drop(g);
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn core_hid_real_dispatch_connect_failure_is_not_sent() {
    let (mut d, dir) = test_daemon("hid-connect-failure");
    Arc::get_mut(&mut d).unwrap().cfg.ios_backend = crate::config::IosBackend::Wda;
    let mut g = d.inner.lock().await;
    connect(&d, &mut g, Phone::Scene(scripted(), false), true).await;
    g.info.as_mut().unwrap().product_version = "27.2.1".into();
    g.ios.runner = None;
    let req = Request::TypeText { text: "hello".into(), submit: false };
    let r = d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true).await;
    assert_eq!(r.delivery(&req), Delivery::NotSent, "{r:?}");
    assert!(
        matches!(
            r,
            Response::Error {
                failure: Some(phone_use_protocol::ActionFailure { stage: FailureStage::Connect, .. }),
                ..
            }
        ),
        "{r:?}"
    );
    drop(g);
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn core_daemon_wda_multiline_is_sent_once_and_unverified_newline_is_not_replayed() {
    for (input, after, verified) in [("北京\n上海", "北京\n上海", true), ("北京\n", "北京 ", false)] {
        let (d, dir) = test_daemon(&format!("wda-multiline-{verified}"));
        let mut g = d.inner.lock().await;
        let w = scripted();
        w.on("POST", "/elements", Reply::value(json!([{"ELEMENT":"K"}])));
        w.on("GET", "/element/active", Reply::value(json!({"ELEMENT":"F"})));
        w.on("GET", "/element/F/attribute/type", Reply::value(json!("XCUIElementTypeTextView")));
        w.on("GET", "/element/F/attribute/placeholderValue", Reply::value(Value::Null));
        w.on("GET", "/element/F/attribute/value", Reply::value(json!(after)));
        w.once("GET", "/element/F/attribute/value", Reply::value(json!("")));
        w.on("POST", "/wda/keys", Reply::value(Value::Null));
        connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
        let req = Request::TypeText { text: input.into(), submit: false };
        let r =
            d.dispatch_ios_core(&mut g, &req, &crate::tasks::Admission::Free, Default::default(), &mut |_| true).await;
        assert_eq!(r.delivery(&req), Delivery::Sent, "{r:?}");
        assert!(
            matches!(r, Response::Text { outcome: Some(Outcome { field_verified: Some(v), .. }), .. } if v == verified),
            "{r:?}"
        );
        assert_eq!(w.count("POST", "/wda/keys"), 1);
        assert_eq!(w.count("GET", "/element/F/attribute/value"), 2);
        drop(g);
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn scroll_analysis_failure_preserves_sent_and_released_fence() {
    use phone_use_execution::control::ControlPhase;
    let (d, dir) = test_daemon("scroll-readback-released");
    let w = scripted();
    let mut g = d.inner.lock().await;
    connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
    w.once("GET", "/source", Reply::value(json!(xml(&[("Button", "VPN", 50)]))));
    w.on("GET", "/source", Reply::Json(500, json!({"value":{"error":"unknown error","message":"readback failed"}})));
    drop(g);
    let req = Request::ScrollCollect(phone_use_protocol::ScrollCollect {
        down: true,
        max_scrolls: 1,
        limit: 150,
        filter: String::new(),
        until: "隐私与安全性".into(),
        x: None,
    });
    let r = d.handle(req.clone(), Instant::now(), Default::default()).await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    assert_eq!(r.delivery(&req), Delivery::Sent, "{r:?}");
    assert_eq!(w.count("POST", "/actions"), 1);
    assert_eq!(d.tasks.fence.snapshot().phase, ControlPhase::ActorOwned, "{r:?}");
    assert!(!d.tasks.fence.contact_held());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn fence_messages_distinguish_observation_from_reconciliation_generation() {
    use phone_use_execution::control::{ContactRelease, Owner};
    for reconcile in [false, true] {
        let (d, dir) = test_daemon("fence-phase-message");
        let w = scripted();
        let mut g = d.inner.lock().await;
        connect(&d, &mut g, Phone::Scene(w.clone(), false), true).await;
        drop(g);
        if reconcile {
            // Advance generation so the test catches hard-coded or omitted generation values.
            d.tasks.fence.revoke();
            d.tasks.fence.observation().observed();
            let lease = d.tasks.fence.lease(Owner::Actor).unwrap();
            d.tasks.fence.start(&lease).unwrap().finish(Delivery::Unknown, ContactRelease::Unknown);
        } else {
            d.tasks.fence.backend_lost();
        }
        let req = Request::Tap { x: 20., y: 50., count: 1 };
        let r =
            phone_use_l10n::scope(phone_use_l10n::Lang::Zh, d.handle(req.clone(), Instant::now(), Default::default()))
                .await;
        assert_eq!(r.delivery(&req), Delivery::NotSent, "{r:?}");
        let Response::Error { message, .. } = r else { panic!("{r:?}") };
        if reconcile {
            let generation = d.tasks.fence.snapshot().generation;
            assert!(
                message.contains(&format!(
                    "phone-use reconcile --generation {generation} --executor-stopped --contact-released"
                )),
                "{message}"
            );
            let status = d.handle(Request::Daemon, Instant::now(), Default::default()).await;
            let Response::Text { text, .. } = status else { panic!("{status:?}") };
            let value: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(value["control"]["generation"], generation);
        } else {
            assert!(message.contains("先截图或读元素"), "{message}");
            assert!(!message.contains("reconcile"), "{message}");
        }
        assert_eq!(w.count("POST", "/actions"), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
