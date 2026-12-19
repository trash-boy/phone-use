use std::cell::RefCell;
use std::io::Cursor;
use std::time::Duration;

use anyhow::Result;
use phone_use_protocol::{Data, Request, Response};
use serde_json::{Value, json};

use crate::text::{UiNode, image_size, quote, ui_nodes};
use crate::{AndroidExecutor, Images, Rect, Shell, View};

/// A phone whose shell answers by the first matching rule (a substring of the command → output) and keeps every
/// command it ran; `scrcpy` makes it a host that pastes and presses keys itself (as the browser's does)
#[derive(Default)]
struct FakeShell {
    rules: Vec<(&'static str, Vec<u8>)>,
    failures: Vec<&'static str>,
    ran: RefCell<Vec<String>>,
    scrcpy: bool,
    dumps: RefCell<std::collections::VecDeque<String>>,
}

impl FakeShell {
    fn on(mut self, needle: &'static str, out: impl Into<Vec<u8>>) -> Self {
        self.rules.push((needle, out.into()));
        self
    }
}

impl Shell for FakeShell {
    async fn exec(&self, command: &str, _timeout: Duration) -> Result<Vec<u8>> {
        self.ran.borrow_mut().push(command.to_owned());
        if self.failures.iter().any(|needle| command.contains(needle)) {
            anyhow::bail!("shell failed");
        }
        if command.contains("uiautomator dump") {
            if command.contains("--windows") && !self.dumps.borrow().is_empty() {
                return Ok(b"Usage: uiautomator dump [--compressed] [file]".to_vec());
            }
            let mut dumps = self.dumps.borrow_mut();
            if dumps.len() > 1 {
                return Ok(dumps.pop_front().unwrap().into_bytes());
            }
            if let Some(xml) = dumps.front() {
                return Ok(xml.as_bytes().to_vec());
            }
        }
        Ok(self.rules.iter().find(|(n, _)| command.contains(n)).map(|(_, o)| o.clone()).unwrap_or_default())
    }

    async fn paste(&self, text: &str) -> Result<bool> {
        if self.scrcpy {
            self.ran.borrow_mut().push(format!("paste {text}"));
        }
        Ok(self.scrcpy)
    }

    async fn key(&self, code: u32) -> Result<bool> {
        if self.scrcpy {
            self.ran.borrow_mut().push(format!("key {code}"));
        }
        Ok(self.scrcpy)
    }
}

/// Bitmaps are their sizes; records what it was asked to render and answers a tiny JPEG. `video` makes it a host
/// with live frames of that size showing a display of `display`
#[derive(Default)]
struct FakeImages {
    rendered: RefCell<Vec<(Rect, u32, u32)>>,
    video: Option<((u32, u32), crate::Display)>,
}

impl Images for FakeImages {
    type Bitmap = (u32, u32);

    async fn decode(&self, image: Vec<u8>) -> Result<(u32, u32)> {
        image_size(&image).ok_or_else(|| anyhow::anyhow!("not an image"))
    }

    fn size(&self, bitmap: &(u32, u32)) -> (u32, u32) {
        *bitmap
    }

    async fn render_jpeg(&self, _bitmap: &(u32, u32), crop: Rect, width: u32, height: u32) -> Result<Vec<u8>> {
        self.rendered.borrow_mut().push((crop, width, height));
        Ok(vec![0xff, 0xd8, 0xff, 0xd9])
    }

    async fn frame(&self) -> Result<Option<crate::Frame<(u32, u32)>>> {
        Ok(self.video.map(|(bitmap, display)| crate::Frame {
            bitmap,
            display: Some(display),
            source_bytes: 1234,
            source_format: "h264-stream".into(),
        }))
    }
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb([1, 2, 3]));
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(img).write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
    out
}

const XML: &str = r#"<?xml version='1.0' encoding='UTF-8' standalone='yes' ?><hierarchy rotation="0"><node index="0" text="" resource-id="" class="android.widget.FrameLayout" package="com.android.settings" content-desc="" clickable="false" enabled="true" bounds="[0,0][1080,2400]"><node index="0" text="Network &amp; internet" resource-id="android:id/title" class="android.widget.TextView" content-desc="" clickable="true" enabled="true" bounds="[100,400][980,520]" /><node index="1" text="" resource-id="com.android.settings:id/search" class="android.widget.ImageButton" content-desc="Search settings" clickable="true" enabled="true" bounds="[900,100][1060,260]" /><node index="2" text="Hidden" resource-id="" class="android.widget.TextView" content-desc="" clickable="false" enabled="true" visible-to-user="false" bounds="[0,0][100,100]" /><node index="3" text="Empty" resource-id="" class="android.widget.TextView" content-desc="" clickable="false" enabled="true" bounds="[5,5][5,5]" /></node></hierarchy>"#;

const PORTRAIT: &str = "  Viewport INTERNAL: displayId=0, valid=true, orientation=0, logicalFrame=[0, 0, 1080, 2400]";

const MULTI_WINDOW: &str = r#"<?xml version="1.0"?><displays><display id="0">
    <window index="0" title="" bounds="[0,0][3048,86]" active="false" focused="false" layer="3" type="TYPE_SYSTEM">
        <hierarchy rotation="1"><node text="Status bar" bounds="[1000,0][1100,86]" /></hierarchy>
    </window>
    <window index="1" title="" bounds="[1447,0][1602,101]" layer="2" type="TYPE_APPLICATION" />
    <window index="2" title="WLAN" bounds="[866,0][3048,2032]" active="true" focused="true" layer="1" type="TYPE_APPLICATION">
        <hierarchy rotation="1"><node text="WLAN" bounds="[1000,200][1200,300]" />
            <node text="Under empty application" bounds="[1450,10][1550,90]" /></hierarchy>
    </window>
    <window index="3" title="设置" bounds="[0,0][3048,2032]" active="false" focused="false" layer="0" type="TYPE_APPLICATION">
        <hierarchy rotation="1"><node text="我的设备" clickable="true" bounds="[100,200][600,300]" />
            <node text="Occluded" bounds="[1000,400][1200,500]" />
            <node text="WLAN" clickable="true" bounds="[100,400][600,500]" />
        </hierarchy>
    </window>
</display><display id="1"><window layer="99" bounds="[0,0][3048,2032]" type="TYPE_APPLICATION">
    <hierarchy><node text="Other display" bounds="[0,0][3048,2032]" /></hierarchy>
</window></display></displays>"#;

fn phone() -> FakeShell {
    FakeShell::default()
        .on("screencap -p", png(1080, 2400))
        .on("dumpsys window", "mCurrentFocus=Window{42 u0 com.example/.Main}")
        .on("uiautomator dump", XML)
        .on("dumpsys input", PORTRAIT)
}

fn run<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread().enable_time().start_paused(true).build().unwrap().block_on(f)
}

#[test]
fn m2a_shared_native_wasm_fixtures() {
    let cases: Value = serde_json::from_str(include_str!("../tests/fixtures/m2a.json")).unwrap();
    for case in cases.as_array().unwrap() {
        run(async {
            let shell = FakeShell::default()
                .on("dumpsys window", "mCurrentFocus=Window{42 u0 com.example/.Main}")
                .on("uiautomator dump", case["xml"].as_str().unwrap())
                .on("dumpsys input", if case["noViewport"] == true { "" } else { PORTRAIT })
                .on("screencap -p", png(1080, 2400));
            let mut ex = AndroidExecutor::new("m2a", shell, FakeImages::default());
            let response = serde_json::to_value(ex.handle_json(case["request"].clone()).await).unwrap();
            assert_eq!(response["kind"], case["kind"], "{}: {response}", case["name"]);
            if let Some(text) = case["text"].as_str() {
                assert!(
                    response["text"].as_str().or_else(|| response["message"].as_str()).unwrap().contains(text),
                    "{case}: {response}"
                );
            }
            let taps: Vec<_> = ran(&ex).into_iter().filter(|c| c.starts_with("input tap")).collect();
            let expected: Vec<_> = case["tap"].as_str().map(|s| format!("{s} 2>&1")).into_iter().collect();
            assert_eq!(taps, expected, "{}", case["name"]);
        });
    }
}

#[test]
fn m2a_cancellation_and_budget_stop_fallback_and_further_reads() {
    use phone_use_execution::context::CancelHandle;
    struct ControlledShell {
        cancel: CancelHandle,
        cancel_on_read: bool,
        calls: RefCell<Vec<Duration>>,
    }
    impl Shell for ControlledShell {
        async fn exec(&self, _command: &str, timeout: Duration) -> Result<Vec<u8>> {
            self.calls.borrow_mut().push(timeout);
            if self.cancel_on_read {
                self.cancel.cancel();
                Ok(Vec::new())
            } else {
                std::future::pending().await
            }
        }
    }
    for cancel_on_read in [false, true] {
        run(async {
            let cancel = CancelHandle::default();
            let shell = ControlledShell { cancel: cancel.clone(), cancel_on_read, calls: RefCell::default() };
            let mut ex = AndroidExecutor::new("controlled", shell, FakeImages::default());
            ex.set_wait_cancel(cancel);
            let result = ex.handle_json(json!({"op":"wait_for","text":"Target","timeout_ms":10})).await;
            assert!(matches!(result, Response::Error { .. }), "{result:?}");
            assert!(
                matches!(result, Response::Error { failure: Some(f), .. } if f.delivery == phone_use_protocol::Delivery::NotSent)
            );
            assert_eq!(ex.shell().calls.borrow().len(), 1, "no plain-dump fallback after cancellation/deadline");
            assert!(ex.shell().calls.borrow()[0] <= Duration::from_millis(10));
        });
    }
}

#[cfg(feature = "native")]
mod keyguard {
    use super::*;
    use phone_use_execution::control::{InputScope, shell_changes_device};
    use phone_use_protocol::Delivery;
    use std::collections::VecDeque;

    const OPEN: &str = "mWakefulness=Awake\nshowing=false\ninputRestricted=false\noccluded=false\nsecure=true";
    const LOCK: &str = "mWakefulness=Awake\nshowing=true\ninputRestricted=false\noccluded=false\nsecure=true";
    const OFF: &str = "mWakefulness=Asleep\nshowing=true\ninputRestricted=false\noccluded=false\nsecure=true";
    #[derive(Default)]
    struct ShellScript {
        reads: RefCell<VecDeque<String>>,
        inputs: RefCell<Vec<String>>,
        fail: bool,
    }
    impl Shell for ShellScript {
        async fn exec(&self, command: &str, _: Duration) -> Result<Vec<u8>> {
            if command.starts_with("dumpsys power ") {
                return Ok(self.reads.borrow_mut().pop_front().expect("unexpected extra read").into_bytes());
            }
            assert!(shell_changes_device(command));
            let action = command.split(" 2>&1").next().unwrap();
            assert!(matches!(action, "input keyevent KEYCODE_WAKEUP" | "wm dismiss-keyguard"));
            self.inputs.borrow_mut().push(action.to_owned());
            anyhow::ensure!(!self.fail, "dropped reply");
            Ok(b"OK\r\n".to_vec())
        }
    }
    fn executor(reads: &[&str]) -> AndroidExecutor<ShellScript, FakeImages> {
        let script =
            ShellScript { reads: RefCell::new(reads.iter().map(|s| s.to_string()).collect()), ..Default::default() };
        AndroidExecutor::new("fixture", script, FakeImages::default())
    }
    const REQUEST: Request = Request::AndroidUnlock { check_only: false };
    const POLL: Request = Request::AndroidUnlock { check_only: true };
    #[test]
    fn android_unlock_wakes_once_and_requires_two_fresh_unlocked_reports() {
        run(async {
            let mut ex = executor(&[OFF, LOCK, OPEN, OPEN]);
            assert_eq!(text_of(&ex.handle(REQUEST).await), "unlocked");
            assert_eq!(*ex.shell().inputs.borrow(), ["input keyevent KEYCODE_WAKEUP", "wm dismiss-keyguard"]);
            let mut ex = executor(&[OPEN, OPEN]);
            assert_eq!(text_of(&ex.handle(REQUEST).await), "unlocked");
            assert!(ex.shell().inputs.borrow().is_empty());
            let mut ex = executor(&[&LOCK.replace("secure=true", "secure=false"), OPEN, OPEN]);
            assert_eq!(text_of(&ex.handle(REQUEST).await), "unlocked");
            assert_eq!(*ex.shell().inputs.borrow(), ["wm dismiss-keyguard"]);
        })
    }
    #[test]
    fn android_unlock_rejects_relay_frames_and_respects_a_new_lock() {
        run(async {
            let mut ex = executor(&[OPEN, OFF]);
            for request in [POLL, REQUEST] {
                let reply = ex.handle_json(serde_json::to_value(&request).unwrap()).await;
                assert!(matches!(reply, Response::Error { .. }));
                assert_eq!(reply.delivery(&request), Delivery::NotSent);
            }
            assert_ne!(text_of(&ex.handle(REQUEST).await), "unlocked");
            assert!(ex.shell().inputs.borrow().is_empty());
        });
    }
    #[test]
    fn android_unlock_challenge_waits_without_reissuing_input() {
        run(async {
            let mut ex = executor(&[LOCK, LOCK, OFF, OPEN, LOCK, OPEN, OPEN]);
            assert_eq!(text_of(&ex.handle(REQUEST).await), "authentication_required");
            for _ in 0..2 {
                assert_ne!(text_of(&ex.handle(POLL).await), "unlocked");
            }
            assert_eq!(text_of(&ex.handle(POLL).await), "unlocked");
            assert_eq!(*ex.shell().inputs.borrow(), ["wm dismiss-keyguard"]);
            assert!(REQUEST.requires_control() && !POLL.is_device_action());
        })
    }
    #[test]
    fn android_unlock_fails_closed_on_missing_ambiguous_or_restricted_state() {
        run(async {
            for state in
                ["showing=false", &format!("{OPEN}\nshowing=false"), &OPEN.replace("secure=true", "secure=unknown")]
            {
                let mut ex = executor(&[state]);
                assert_eq!(ex.handle(REQUEST).await.delivery(&REQUEST), Delivery::NotSent);
                assert!(ex.shell().inputs.borrow().is_empty());
            }
            for state in [
                LOCK.replace("occluded=false", "occluded=true"),
                OPEN.replace("inputRestricted=false", "inputRestricted=true"),
            ] {
                let mut ex = executor(&[&state]);
                assert_ne!(text_of(&ex.handle(POLL).await), "unlocked");
                assert!(ex.shell().inputs.borrow().is_empty());
            }
            let mut ex = executor(&[LOCK]);
            let r = InputScope::read_only().run(ex.handle(REQUEST)).await;
            assert_eq!(r.delivery(&REQUEST), Delivery::NotSent);
            assert!(ex.shell().inputs.borrow().is_empty());
            let mut ex = executor(&[LOCK]);
            ex.prepare_cancellation().unwrap().cancel();
            assert!(matches!(ex.handle(REQUEST).await, Response::Error { .. }));
            assert!(ex.shell().inputs.borrow().is_empty());
            let mut ex = AndroidExecutor::new(
                "fixture",
                ShellScript { fail: true, reads: RefCell::new([OFF.to_string()].into()), ..Default::default() },
                FakeImages::default(),
            );
            assert_eq!(ex.handle(REQUEST).await.delivery(&REQUEST), Delivery::Unknown);
            assert_eq!(ex.shell().inputs.borrow().len(), 1);
        })
    }
}

fn ran(ex: &AndroidExecutor<FakeShell, FakeImages>) -> Vec<String> {
    ex.shell().ran.borrow().clone()
}

fn text_of(r: &Response) -> &str {
    match r {
        Response::Text { text, .. } => text,
        other => panic!("not text: {other:?}"),
    }
}

#[test]
fn the_view_scales_the_long_edge_to_1280() {
    let v = View::for_native(1080.0, 2400.0);
    assert_eq!((v.width, v.height), (576.0, 1280.0));
    assert_eq!(v.to_native(288.0, 640.0).unwrap(), (540, 1200));
    assert_eq!(v.to_native(575.9, 1279.9).unwrap(), (1079, 2399));
    assert!(v.to_native(576.0, 10.0).is_none());
    assert!(v.to_native(f64::NAN, 10.0).is_none());
    let small = View::for_native(720.0, 1280.0);
    assert_eq!((small.width, small.height), (720.0, 1280.0));
}

#[test]
fn parses_the_hierarchy_and_image_sizes() {
    let (nodes, screen) = ui_nodes(XML).unwrap();
    assert_eq!(screen, Some((1080.0, 2400.0)));
    let labels: Vec<&str> = nodes.iter().map(UiNode::label).collect();
    assert!(labels.contains(&"Network & internet"), "{labels:?}");
    assert!(labels.contains(&"Search settings"));
    assert!(!labels.contains(&"Hidden") && !labels.contains(&"Empty"));
    assert_eq!(image_size(&png(30, 20)), Some((30, 20)));
    assert_eq!(image_size(b"error: no display"), None);
    assert_eq!(quote("it's"), r"'it'\''s'");
}

#[test]
fn merges_display_zero_topmost_first_and_removes_occluded_nodes() {
    let (nodes, screen) = ui_nodes(MULTI_WINDOW).unwrap();
    assert_eq!(screen, None, "a window root does not determine the display size");
    let labels: Vec<_> = nodes.iter().map(UiNode::label).collect();
    assert_eq!(labels, ["Status bar", "WLAN", "我的设备", "WLAN"]);
    let (reversed, _) = ui_nodes(&MULTI_WINDOW.replace("layer=\"3\"", "layer=\"-1\"")).unwrap();
    assert!(reversed.iter().any(|n| n.label() == "Status bar"), "system nodes survive application overlap");

    let extra = r#"<window layer="5" type="TYPE_SYSTEM" bounds="[0,0][800,2032]" />"#;
    let empty_system = MULTI_WINDOW.replacen("<display id=\"0\">", &format!("<display id=\"0\">{extra}"), 1);
    assert!(ui_nodes(&empty_system).unwrap().0.iter().any(|n| n.label() == "我的设备"));
    for kind in ["TYPE_APPLICATION", "TYPE_APPLICATION_ATTACHED_DIALOG", "TYPE_SYSTEM"] {
        let content = if kind == "TYPE_SYSTEM" {
            r#"><hierarchy><node text="Overlay" bounds="[0,0][800,2032]" /></hierarchy></window>"#
        } else {
            " />"
        };
        let extra = format!(r#"<window layer="5" type="{kind}" bounds="[0,0][800,2032]"{content}"#);
        let overlay = MULTI_WINDOW.replacen("<display id=\"0\">", &format!("<display id=\"0\">{extra}"), 1);
        assert!(!ui_nodes(&overlay).unwrap().0.iter().any(|n| n.label() == "我的设备"), "{kind}");
    }
}

#[test]
fn plain_and_multi_window_dumps_keep_the_node_cap() {
    let node = r#"<node text="Item" bounds="[0,100][100,200]" />"#;
    let plain = format!("<hierarchy>{}</hierarchy>", node.repeat(5001));
    assert_eq!(ui_nodes(&plain).unwrap().0.len(), 5000);
    let multi = format!(
        r#"<displays><display id="0"><window layer="0">{plain}</window>
        <window layer="1"><hierarchy><node text="On top" bounds="[200,100][300,200]" /></hierarchy></window>
        </display></displays>"#
    );
    let (nodes, _) = ui_nodes(&multi).unwrap();
    assert_eq!(nodes.len(), 5000);
    assert_eq!(nodes[0].label(), "On top");
    // Occluded nodes do not consume the merged cap or hide later, visible nodes in the same window.
    let multi = format!(
        r#"<displays><display id="0"><window layer="0"><hierarchy>{}
            <node text="Still visible" bounds="[200,100][300,200]" /></hierarchy></window>
        <window layer="1" type="TYPE_APPLICATION" bounds="[0,0][100,300]" />
        </display></displays>"#,
        node.repeat(5001)
    );
    let (nodes, _) = ui_nodes(&multi).unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].label(), "Still visible");
}

#[test]
fn foreground_executor_shares_status_parser_and_activity_fallback() {
    run(async {
        let focus = "      mCurrentFocusedWindow = com.android.settings\n\
            mCurrentFocus=Window{82298d6 u0 com.android.settings/com.android.settings.Settings$WifiSettingsActivity}\n\
            mFocusedApp=ActivityRecord{aaead1c u0 com.android.settings/.Settings$WifiSettingsActivity t990}";
        let shell = FakeShell::default().on("dumpsys window", focus);
        let mut ex = AndroidExecutor::new("pad", shell, FakeImages::default());
        assert_eq!(ex.foreground_package().await.unwrap(), "com.android.settings");
        let status = ex.handle_json(json!({"op": "status"})).await;
        assert!(text_of(&status).contains("com.android.settings"), "{status:?}");
        assert!(!ran(&ex).iter().any(|c| c.contains("topResumedActivity")));

        for focus in ["mCurrentFocus=null", "mCurrentFocusedWindow = com.android.settings"] {
            let shell = FakeShell::default()
                .on("dumpsys window", focus)
                .on("dumpsys activity activities", "topResumedActivity=ActivityRecord{42 u0 com.resumed/.Main t1}");
            let ex = AndroidExecutor::new("pad", shell, FakeImages::default());
            assert_eq!(ex.foreground_package().await.unwrap(), "com.resumed");
            assert_eq!(ran(&ex).len(), 2);
        }
        let ex = AndroidExecutor::new("pad", FakeShell::default(), FakeImages::default());
        assert_eq!(ex.foreground_package().await.unwrap(), "");
    });
}

#[test]
fn android_status_reuses_only_successful_build_properties_and_refreshes_foreground() {
    use std::cell::Cell;
    #[derive(Default)]
    struct StatusShell {
        reads: Cell<usize>,
        focus: Cell<usize>,
    }
    impl Shell for StatusShell {
        async fn exec(&self, cmd: &str, _: Duration) -> Result<Vec<u8>> {
            if cmd.starts_with("getprop ") {
                self.reads.set(self.reads.get() + 1);
                if self.reads.get() == 1 {
                    anyhow::bail!("first probe unavailable");
                }
                return Ok(if cmd.contains("ro.product.model") { b"Tablet".to_vec() } else { b"14".to_vec() });
            }
            assert!(cmd.starts_with("dumpsys window"));
            self.focus.set(self.focus.get() + 1);
            Ok(format!("mCurrentFocus=Window{{42 u0 com.example.app{}/.Main}}", self.focus.get()).into_bytes())
        }
    }
    run(async {
        let mut ex = AndroidExecutor::new("tablet", StatusShell::default(), FakeImages::default());
        for i in 1..=3 {
            let status = ex.handle(Request::Status).await;
            let text = text_of(&status);
            assert!(text.contains(&format!("com.example.app{i}")), "{text}");
            if i >= 2 {
                assert!(text.contains("Tablet") && text.contains("Android 14"));
            }
        }
        assert_eq!(ex.shell().reads.get(), 4);
        ex.reconcile_input();
        ex.handle(Request::Status).await;
        assert_eq!(ex.shell().reads.get(), 6);
        assert_eq!(ex.shell().focus.get(), 4);
    });
}

#[test]
fn android_coordinate_probes_overlap_but_input_waits_for_both() {
    use std::cell::Cell;
    struct ProbeShell {
        finished: Cell<u8>,
        failed: bool,
        sent: Cell<bool>,
    }
    impl Shell for ProbeShell {
        async fn exec(&self, cmd: &str, _: Duration) -> Result<Vec<u8>> {
            if cmd.starts_with("dumpsys input") {
                tokio::time::sleep(Duration::from_millis(80)).await;
                self.finished.set(self.finished.get() | 1);
                return Ok(PORTRAIT.as_bytes().to_vec());
            }
            if cmd.starts_with("dumpsys window") {
                tokio::time::sleep(Duration::from_millis(60)).await;
                self.finished.set(self.finished.get() | 2);
                if self.failed {
                    anyhow::bail!("no window");
                }
                return Ok(b"mCurrentFocus=Window{42 u0 com.example/.Main}".to_vec());
            }
            assert!(cmd.starts_with("input tap"), "{cmd}");
            assert_eq!(self.finished.get(), 3);
            self.sent.set(true);
            Ok(Vec::new())
        }
    }
    for failed in [false, true] {
        run(async {
            let shell = ProbeShell { finished: Cell::new(0), failed, sent: Cell::new(false) };
            let mut ex = AndroidExecutor::new("tablet", shell, FakeImages::default());
            ex.view = Some(View::for_native(1080., 2400.));
            let t = tokio::time::Instant::now();
            let result = ex.handle(Request::Tap { x: 20., y: 20., count: 1 }).await;
            assert_eq!(ex.shell().sent.get(), !failed, "{result:?}");
            assert_eq!(ex.shell().finished.get(), 3);
            assert!(t.elapsed() < Duration::from_millis(110), "independent probes ran serially");
            if failed {
                assert_eq!(serde_json::to_value(result).unwrap()["failure"]["delivery"], "not_sent");
            }
        });
    }
}

#[test]
fn guarded_display_probe_only_falls_back_for_an_absent_field() {
    run(async {
        let focus = "mCurrentFocus=Window{42 u0 com.example/.Main}";
        for (report, expected, calls) in [
            (format!("Display: mDisplayId=0\n{focus}\nDisplay: mDisplayId=8\nmCurrentFocus=null"), Some(focus), 1),
            ("Display: mDisplayId=0".into(), Some(focus), 2),
            (String::new(), Some(focus), 2),
            ("mCurrentFocus=null".into(), None, 1),
            (format!("{focus}\n{focus}"), None, 1),
            (format!("Display: mDisplayId=0\n{focus}\nDisplay: mDisplayId=8"), None, 1),
        ] {
            let shell = FakeShell::default().on("dumpsys window displays", report).on("dumpsys window |", focus);
            assert_eq!(shell.focused_window().await.as_deref(), expected);
            assert_eq!(shell.ran.borrow().len(), calls);
        }
        let shell =
            FakeShell { failures: vec!["dumpsys window displays"], ..Default::default() }.on("dumpsys window |", focus);
        assert!(crate::executor::guarded_window(&shell, Duration::from_secs(1)).await.is_err());
        assert_eq!(shell.ran.borrow().len(), 1);
    });
}

#[test]
fn window_reader_refreshes_and_rejects_incomplete_or_empty_frames() {
    struct Reader(FakeShell, RefCell<std::collections::VecDeque<String>>);
    impl Shell for Reader {
        async fn read_windows(&self, _: Duration) -> Option<String> {
            self.1.borrow_mut().pop_front()
        }
        async fn exec(&self, command: &str, timeout: Duration) -> Result<Vec<u8>> {
            self.0.exec(command, timeout).await
        }
    }
    run(async {
        let samples = [
            MULTI_WINDOW.to_owned(),
            MULTI_WINDOW.replace("WLAN", "Changed"),
            MULTI_WINDOW.replace("</window>", ""),
            "<displays></displays>".to_owned(),
        ];
        let shell = Reader(phone(), RefCell::new(samples.into()));
        let mut ex = AndroidExecutor::new("pad", shell, FakeImages::default());
        for (index, expected) in ["WLAN", "Changed", "Search settings", "Search settings"].iter().enumerate() {
            let response = ex.handle_json(json!({"op":"list_elements","filter":"","limit":10})).await;
            assert!(text_of(&response).contains(expected));
            assert_eq!(ex.take_timing().contains("uiautomator="), index >= 2);
        }
    });
}

#[test]
fn window_reader_projection_is_scoped_to_one_read_and_counts_unshown_controls() {
    struct Reader(RefCell<std::collections::VecDeque<String>>, String);
    impl Shell for Reader {
        async fn read_windows(&self, _: Duration) -> Option<String> {
            self.0.borrow_mut().pop_front()
        }
        async fn exec(&self, command: &str, _: Duration) -> Result<Vec<u8>> {
            assert!(command.starts_with("uiautomator dump --windows"), "{command}");
            Ok(self.1.as_bytes().to_vec())
        }
    }
    run(async {
        let good = r#"<displays><display id="0"><window type="TYPE_APPLICATION" layer="1" bounds="[0,0][1080,2400]"><hierarchy><node class="android.widget.TextView" package="com.android.settings" text="A &amp; B" enabled="true" clickable="true" bounds="[100,400][980,520]"/></hierarchy></window></display></displays>"#;
        let extra = good.replace("</hierarchy>", r#"<node text="Later" bounds="[20,700][100,780]"/></hierarchy>"#);
        let malformed = good.replace("</hierarchy>", r#"<node visible-to-user="false"/></hierarchy>"#);
        let overlay =
            good.replace("</display>", r#"<window type="TYPE_SYSTEM" layer="3" bounds="[0,0][1080,2400]"/></display>"#);
        let shell =
            Reader(RefCell::new([good.into(), extra.clone(), overlay, malformed.clone(), extra].into()), malformed);
        let images = FakeImages {
            video: Some(((576, 1280), crate::Display { width: 1080., height: 2400., orientation: Some(0) })),
            ..Default::default()
        };
        let mut ex = AndroidExecutor::new("reader", shell, images);
        for index in 0..4 {
            let read = ex.handle_json(json!({"op":"observe","limit":1,"snapshot_timeout_ms":1000}));
            let (reply, target) = phone_use_execution::context::with_navigation_target("A & B".into(), read).await;
            assert!(text_of(&reply).contains("A & B"));
            assert!(!text_of(&reply).contains("Later"));
            assert_eq!(target.map(|t| (t.x, t.y)), (index == 0).then_some((53., 213.)));
            assert_eq!(ex.take_timing().contains("uiautomator="), index == 3);
        }
        let reply = ex.handle_json(json!({"op":"list_elements","limit":1,"filter":""})).await;
        let Response::Text { data: Some(Data::Elements { elements, matched_count, truncated, .. }), .. } = reply else {
            panic!("missing list");
        };
        assert_eq!((elements.len(), matched_count, truncated), (1, Some(2), Some(true)));
        assert!(ex.shell().0.borrow().is_empty());
    });
}

#[test]
fn observation_spends_one_budget_across_reader_and_stock_fallback() {
    struct Slow(FakeShell, Duration);
    impl Shell for Slow {
        async fn read_windows(&self, _: Duration) -> Option<String> {
            tokio::time::sleep(self.1).await;
            None
        }
        async fn exec(&self, command: &str, timeout: Duration) -> Result<Vec<u8>> {
            if command.contains("uiautomator") {
                assert!(timeout <= Duration::from_millis(30));
                self.0.ran.borrow_mut().push(command.into());
                return std::future::pending().await;
            }
            self.0.exec(command, timeout).await
        }
    }
    for delay in [70, 200] {
        run(async {
            let shell = Slow(phone(), Duration::from_millis(delay));
            let mut ex = AndroidExecutor::new("pad", shell, FakeImages::default());
            let start = tokio::time::Instant::now();
            let r = ex.handle_json(json!({"op":"observe","limit":80,"snapshot_timeout_ms":100})).await;
            let result: Value = serde_json::from_str(text_of(&r)).unwrap();
            assert!(result["elementsError"].is_string());
            assert!(result["imageBase64"].is_string());
            assert!(start.elapsed() <= Duration::from_millis(101));
            let calls = ex.shell().0.ran.borrow();
            assert_eq!(calls.iter().filter(|s| s.contains("uiautomator")).count(), usize::from(delay < 100));
        });
    }
}

#[test]
fn unsupported_windows_dump_falls_back_once_per_executor() {
    run(async {
        for output in [
            "Usage: uiautomator dump [--compressed] [file]",
            "Error: unknown option --windows",
            "Invalid flag --windows",
            XML,
        ] {
            let shell = FakeShell::default().on("--windows", output).on("uiautomator dump --compressed", XML);
            let mut ex = AndroidExecutor::new("old", shell, FakeImages::default());
            for _ in 0..2 {
                let r = ex.handle_json(json!({"op": "list_elements", "filter": "Network", "limit": 5})).await;
                assert!(text_of(&r).contains("Network & internet"), "{r:?}");
            }
            let commands = ran(&ex);
            assert_eq!(commands.iter().filter(|c| c.contains("--windows")).count(), 1, "{output}");
            assert_eq!(commands.iter().filter(|c| c.contains("uiautomator dump --compressed")).count(), 2);
        }
        let shell = FakeShell { failures: vec!["--windows"], ..phone() };
        let mut ex = AndroidExecutor::new("old", shell, FakeImages::default());
        for _ in 0..2 {
            let r = ex.handle_json(json!({"op": "list_elements", "filter": "Network", "limit": 5})).await;
            assert!(text_of(&r).contains("Network & internet"), "{r:?}");
        }
        assert_eq!(ran(&ex).iter().filter(|c| c.contains("--windows")).count(), 2);
    });
}

#[test]
fn merged_windows_feed_element_actions_and_use_display_geometry() {
    run(async {
        let shell = FakeShell::default()
            .on("--windows", MULTI_WINDOW)
            .on("dumpsys window", "mCurrentFocus=Window{42 u0 com.example/.Main}")
            .on("dumpsys input", "Viewport INTERNAL: displayId=0 orientation=1 logicalFrame=[0, 0, 3048, 2032]");
        let mut ex = AndroidExecutor::new("pad", shell, FakeImages::default());
        let r = ex.handle_json(json!({"op": "list_elements", "filter": "", "limit": 10})).await;
        let Response::Text { data: Some(Data::Elements { elements, .. }), .. } = &r else { panic!("{r:?}") };
        assert_eq!(elements.len(), 4);
        assert_eq!(elements[0].label, "Status bar");
        assert_eq!((ex.view().unwrap().native_width, ex.view().unwrap().native_height), (3048.0, 2032.0));
        let r = ex.handle_json(json!({"op": "tap_element", "text": "我的设备", "index": 0})).await;
        assert!(text_of(&r).contains("我的设备"), "{r:?}");
        assert!(ran(&ex).iter().any(|c| c.starts_with("input tap 350 250")));
        let r = ex.handle_json(json!({"op": "tap_element", "text": "WLAN", "index": 0})).await;
        assert!(text_of(&r).contains("WLAN"), "{r:?}");
        assert!(ran(&ex).iter().any(|c| c.starts_with("input tap 1100 250")), "topmost match wins");
        let r = ex.handle_json(json!({"op": "wait_for", "text": "我的设备", "timeout_ms": 1000})).await;
        assert!(text_of(&r).contains("我的设备"), "{r:?}");
        let commands = ran(&ex);
        assert!(!commands.iter().any(|c| c.contains("uiautomator dump --compressed") || c.contains("screencap")));
        assert_eq!(commands.iter().filter(|c| c.contains("dumpsys input")).count(), 1);
    });
}

#[test]
fn screenshots_scale_and_taps_map_to_display_pixels() {
    run(async {
        let mut ex = AndroidExecutor::new("R5CT1", phone(), FakeImages::default());
        let r = ex.handle(Request::Screenshot { region: None }).await;
        let Response::Image { geometry: Some(g), caption, .. } = r else { panic!("{r:?}") };
        assert_eq!((g.width, g.height), (576, 1280));
        assert!(caption.contains("1080"), "{caption}");
        let r = ex.handle_json(json!({"op": "tap", "x": 288.0, "y": 640.0})).await;
        assert!(!matches!(r, Response::Error { .. }), "{r:?}");
        assert!(ran(&ex).iter().any(|c| c.starts_with("input tap 540 1200")), "{:?}", ran(&ex));
        // outside the screenshot: an error, nothing typed
        let r = ex.handle_json(json!({"op": "tap", "x": 900.0, "y": 10.0})).await;
        assert!(matches!(r, Response::Error { .. }), "{r:?}");
    });
}

#[test]
fn a_region_zooms_into_display_pixels() {
    run(async {
        let images = FakeImages::default();
        let mut ex = AndroidExecutor::new("R5CT1", phone(), images);
        assert!(matches!(
            ex.handle(Request::Screenshot { region: Some((0.0, 0.0, 10.0, 10.0)) }).await,
            Response::Error { .. }
        ));
        ex.handle(Request::Screenshot { region: None }).await;
        let r = ex.handle(Request::Screenshot { region: Some((100.0, 200.0, 50.0, 40.0)) }).await;
        let Response::Image { geometry: Some(g), .. } = r else { panic!("{r:?}") };
        assert_eq!(g.region.x, 100.0);
        assert!(g.coordinate_scale > 1.8, "{}", g.coordinate_scale);
        let last = *ex.images().rendered.borrow().last().unwrap();
        assert_eq!((last.0.x, last.0.y), (187.5, 375.0));
    });
}

#[test]
fn lists_elements_in_screenshot_coordinates() {
    run(async {
        let mut ex = AndroidExecutor::new("R5CT1", phone(), FakeImages::default());
        let r = ex.handle_json(json!({"op": "list_elements", "filter": "", "limit": 10})).await;
        let Response::Text { data: Some(Data::Elements { elements, matched_count, .. }), text, .. } = r else {
            panic!("{r:?}")
        };
        assert_eq!(matched_count, Some(2), "{text}");
        let net = elements.iter().find(|e| e.label == "Network & internet").unwrap();
        // 1080 → 576: ×0.5333
        assert_eq!((net.x, net.y, net.width), (53.0, 213.0, 469.0));
        let r = ex.handle_json(json!({"op": "list_elements", "filter": "search", "limit": 10})).await;
        assert!(text_of(&r).contains("Search settings"));
    });
}

#[test]
fn taps_an_element_by_text_id_or_description() {
    run(async {
        let mut ex = AndroidExecutor::new("R5CT1", phone(), FakeImages::default());
        let r = ex.handle_json(json!({"op": "tap_element", "text": "network", "index": 0})).await;
        assert!(text_of(&r).contains("Network"), "{r:?}");
        assert!(ran(&ex).iter().any(|c| c.starts_with("input tap 540 460")), "{:?}", ran(&ex));
        let r =
            ex.handle_json(json!({"op": "tap_element", "text": "", "index": 0, "selector": {"id": "search"}})).await;
        assert!(text_of(&r).contains("Search settings"), "{r:?}");
        let r = ex
            .handle_json(
                json!({"op": "tap_element", "text": "Bluetooth", "index": 0, "scroll": {"down": true, "max": 2}}),
            )
            .await;
        let Response::Text { outcome: Some(o), .. } = &r else { panic!("{r:?}") };
        assert!(o.tapped_nothing);
        let calls = ran(&ex);
        assert_eq!(calls.iter().filter(|c| c.starts_with("input swipe 540 1620 540 780 1000")).count(), 1);
        assert_eq!(calls.iter().filter(|c| c.starts_with("input swipe 540 1620 540 1410 1000")).count(), 1);
    });
}

#[test]
fn launches_apps_and_reports_failures() {
    run(async {
        let shell = phone()
            .on("resolve-activity", "priority=0 preferredOrder=0\ncom.android.settings/.Settings\n")
            .on("am start -W -n 'com.android.settings/.Settings'", "Status: ok\n")
            .on("pm list packages -3", "package:com.b\npackage:com.a\n");
        let mut ex = AndroidExecutor::new("R5CT1", shell, FakeImages::default());
        let r = ex.handle_json(json!({"op": "launch_app", "app": "com.android.settings"})).await;
        assert!(text_of(&r).contains("com.android.settings"), "{r:?}");
        let r = ex.handle_json(json!({"op": "launch_app", "app": "Settings; reboot"})).await;
        assert!(matches!(r, Response::Error { .. }), "{r:?}");
        let r = ex.handle_json(json!({"op": "list_apps", "include_system": false})).await;
        assert_eq!(text_of(&r), "com.a\ncom.b");
        assert!(!ran(&ex).iter().any(|c| c.contains("reboot")));
    });
}

#[test]
fn buttons_urls_and_unsupported_ops() {
    run(async {
        let mut ex = AndroidExecutor::new("R5CT1", phone(), FakeImages::default());
        ex.handle_json(json!({"op": "press_button", "button": "back"})).await;
        assert!(ran(&ex).iter().any(|c| c.starts_with("input keyevent 4 ")));
        let r = ex.handle_json(json!({"op": "press_button", "button": "siri"})).await;
        assert!(matches!(r, Response::Error { .. }));
        ex.handle_json(json!({"op": "open_url", "url": "https://example.com/?a=1&b=2"})).await;
        assert!(ran(&ex).iter().any(|c| c.contains("-d 'https://example.com/?a=1&b=2'")));
        let r = ex.handle_json(json!({"op": "no_such_op"})).await;
        assert!(matches!(r, Response::Error { .. }));
        let r = ex.handle(Request::Daemon).await;
        let v: Value = serde_json::from_str(text_of(&r)).unwrap();
        assert_eq!(v["state"]["platform"], "android");
    });
}

#[test]
fn waits_for_an_element_to_appear_and_times_out() {
    run(async {
        let mut ex = AndroidExecutor::new("R5CT1", phone(), FakeImages::default());
        let r = ex.handle_json(json!({"op": "wait_for", "text": "Network", "timeout_ms": 1000})).await;
        assert!(text_of(&r).contains("Network"), "{r:?}");
        let r = ex.handle_json(json!({"op": "wait_for", "text": "Bluetooth", "timeout_ms": 1000})).await;
        assert!(matches!(r, Response::Error { .. }), "{r:?}");
        let r = ex.handle_json(json!({"op": "wait_for_disappearance", "text": "Bluetooth", "timeout_ms": 1000})).await;
        assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    });
}

#[test]
fn observe_has_the_shape_the_gateway_reads() {
    run(async {
        let mut ex = AndroidExecutor::new("R5CT1", phone(), FakeImages::default());
        let r = ex.handle_json(json!({"op": "observe", "limit": 5, "snapshot_timeout_ms": 0})).await;
        let v: Value = serde_json::from_str(text_of(&r)).unwrap();
        assert_eq!(v["deviceId"], "android:R5CT1", "the gateway checks the observation is its device's");
        assert!(v["imageBase64"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(v["elementsText"].as_str().unwrap().contains("Search settings"));
        assert_eq!(v["timings"]["sourceFormat"], "png");
    });
}

#[test]
fn task_read_only_observation_does_not_require_or_grant_input() {
    use phone_use_execution::control::{InputScope, input_boundary};
    run(async {
        let mut ex = AndroidExecutor::new("R5CT1", phone(), FakeImages::default());
        InputScope::read_only()
            .run(async {
                for limit in [0, 5] {
                    let response = ex.handle_json(json!({"op":"observe","limit":limit,"snapshot_timeout_ms":0})).await;
                    let observed: Value = serde_json::from_str(text_of(&response)).unwrap();
                    assert_eq!(observed["deviceId"], "android:R5CT1");
                    assert!(observed["imageBase64"].as_str().is_some_and(|image| !image.is_empty()));
                    assert_eq!(observed["elementsText"] == "", limit == 0);
                }
                assert!(input_boundary().is_err(), "observing does not confer input authority");
                let tap = ex.handle_json(json!({"op":"tap","x":10,"y":10,"count":1})).await;
                assert!(matches!(tap, Response::Error { .. }));
                assert!(ex.shell().ran.borrow().iter().all(|command| !command.starts_with("input ")));
            })
            .await;
    });
}

#[test]
fn a_turned_phone_stops_coordinate_actions_until_a_new_screenshot() {
    run(async {
        let mut ex = AndroidExecutor::new("R5CT1", phone(), FakeImages::default());
        ex.handle(Request::Screenshot { region: None }).await;
        assert_eq!(ex.view().unwrap().orientation, Some(0));
        // upside down: the same size, the other way round
        let turned = "Viewport INTERNAL: displayId=0, valid=true, orientation=2, logicalFrame=[0, 0, 1080, 2400]";
        let mut shell = phone();
        shell.rules.insert(0, ("dumpsys input", turned.into()));
        let mut ex2 = AndroidExecutor::new("R5CT1", shell, FakeImages::default());
        ex2.view = ex.view();
        let r = ex2.handle_json(json!({"op": "tap", "x": 10.0, "y": 10.0})).await;
        let Response::Error { message, .. } = r else { panic!("{r:?}") };
        assert!(message.contains("turned") || message.contains("方向"), "{message}");
        assert!(!ran(&ex2).iter().any(|c| c.starts_with("input tap")), "no tap after the phone turned");
        // with no screenshot yet, the display says how taps map
        let mut fresh = AndroidExecutor::new("R5CT1", phone(), FakeImages::default());
        fresh.handle_json(json!({"op": "tap", "x": 288.0, "y": 640.0})).await;
        assert!(ran(&fresh).iter().any(|c| c.starts_with("input tap 540 1200")), "{:?}", ran(&fresh));
        assert!(!ran(&fresh).iter().any(|c| c.contains("screencap")));
    });
}

#[test]
fn a_host_with_video_and_scrcpy_skips_screencap_and_the_shell_for_text_and_keys() {
    run(async {
        let display = crate::Display { width: 1080.0, height: 2400.0, orientation: Some(0) };
        let images = FakeImages { video: Some(((576, 1280), display)), ..FakeImages::default() };
        let shell = FakeShell { scrcpy: true, ..phone() };
        let mut ex = AndroidExecutor::new("android:R5CT1", shell, images);

        assert_eq!(ex.serial(), "R5CT1");
        let r = ex.handle(Request::Screenshot { region: None }).await;
        let Response::Image { geometry: Some(g), .. } = r else { panic!("{r:?}") };
        assert_eq!((g.width, g.height), (576, 1280));
        assert!(!ran(&ex).iter().any(|c| c.contains("screencap")));
        // a region of a video frame: crop in the frame's pixels, no upscaling past them
        ex.handle(Request::Screenshot { region: Some((100.0, 200.0, 50.0, 40.0)) }).await;
        let (crop, w, h) = *ex.images().rendered.borrow().last().unwrap();
        assert_eq!((crop.x, crop.y, w, h), (100.0, 200.0, 50, 40));
        ex.handle_json(json!({"op": "press_button", "button": "home"})).await;
        let cmds = ran(&ex);
        assert!(cmds.contains(&"key 3".to_owned()));
        assert!(!cmds.iter().any(|c| c.starts_with("input text") || c.starts_with("input keyevent")), "{cmds:?}");
        let v: Value = serde_json::from_str(text_of(
            &ex.handle_json(json!({"op": "observe", "limit": 5, "snapshot_timeout_ms": 0})).await,
        ))
        .unwrap();
        assert_eq!(v["timings"]["sourceFormat"], "h264-stream");
    });
}

#[test]
fn launch_failures_in_the_status_line_are_errors() {
    run(async {
        let shell = phone()
            .on("resolve-activity", "com.example/.Main\n")
            .on("am start -W -n", "Status: timeout\nActivity: com.example/.Main\n");
        let mut ex = AndroidExecutor::new("R5CT1", shell, FakeImages::default());
        let r = ex.handle_json(json!({"op": "launch_app", "app": "com.example"})).await;
        assert!(matches!(r, Response::Error { .. }), "{r:?}");
    });
}

#[test]
fn each_request_says_where_its_time_went() {
    run(async {
        let mut ex = AndroidExecutor::new("R5CT1", phone(), FakeImages::default());
        ex.handle(Request::Screenshot { region: None }).await;
        let timing = ex.take_timing();
        for stage in ["video_none=1x", "screencap=1x", "dumpsys=1x", "decode=1x", "jpeg=1x"] {
            assert!(timing.contains(stage), "{stage} in {timing}");
        }
        assert_eq!(ex.take_timing(), "", "taken once");
        ex.handle_json(json!({"op": "list_elements", "filter": "", "limit": 5})).await;
        assert!(ex.take_timing().starts_with("uiautomator=2x"), "first plain dump probes --windows");
        ex.handle_json(json!({"op": "list_elements", "filter": "", "limit": 5})).await;
        assert!(ex.take_timing().starts_with("uiautomator=1x"), "the plain format is cached");
    });
}

#[test]
fn input_text_keeps_percent_literal() {
    use super::executor::input_text_commands;
    assert_eq!(input_text_commands("50%"), vec!["input text '50%'"]);
    assert_eq!(input_text_commands("100%sure"), vec!["input text '100%'", "input text 'sure'"]);
    assert_eq!(input_text_commands("a b%"), vec!["input text 'a%sb%'"]);
    assert_eq!(input_text_commands("% s"), vec!["input text '%%ss'"]);
}

#[test]
fn requests_out_of_bounds_are_refused_before_the_shell_runs() {
    run(async {
        let mut ex = AndroidExecutor::new("android:R5CT1", phone(), FakeImages::default());
        for bad in [
            json!({"op": "tap", "x": 1, "y": 2, "count": 11}),
            json!({"op": "long_press", "x": 1, "y": 2, "seconds": 30}),
            json!({"op": "open_url", "url": "intent://scan/#Intent;end"}),
            json!({"op": "wait_for", "text": "", "timeout_ms": 1000}),
        ] {
            let r = ex.handle_json(bad.clone()).await;
            assert!(matches!(r, Response::Error { .. }), "{bad}: {r:?}");
        }
        assert!(ran(&ex).is_empty(), "{:?}", ran(&ex));
    });
}

#[test]
fn auto_prefers_exact_text_description_and_id_before_contains() {
    run(async {
        for field in ["text", "content-desc", "resource-id"] {
            let xml = format!(
                r#"<hierarchy><node {field}="Cancel subscription" enabled="true" bounds="[0,0][100,100]"/><node {field}="Cancel" enabled="true" bounds="[0,200][100,300]"/></hierarchy>"#
            );
            let shell = FakeShell::default()
                .on("dumpsys window", "mCurrentFocus=Window{42 u0 com.example/.Main}")
                .on("uiautomator dump", xml)
                .on("dumpsys input", PORTRAIT);
            let mut ex = AndroidExecutor::new("R5CT1", shell, FakeImages::default());
            let r = ex.handle_json(json!({"op":"tap_element","text":"Cancel","index":0})).await;
            assert!(ran(&ex).iter().any(|c| c.starts_with("input tap 50 250")), "{field}: {r:?}");
            let r = ex.handle_json(json!({"op":"tap_element","text":"Cancel","index":1})).await;
            assert!(matches!(r, Response::Text { outcome: Some(ref o), .. } if o.tapped_nothing));
            let r = ex.handle_json(json!({"op":"wait_for","text":"Cancel","timeout_ms":1000})).await;
            assert!(!text_of(&r).contains("subscription"), "{r:?}");
            for op in ["tap_element", "wait_for"] {
                let r = ex.handle_json(json!({"op":op,"text":"subscription","index":0,"timeout_ms":1000})).await;
                assert!(text_of(&r).contains("包含") || text_of(&r).contains("containing"), "{r:?}");
            }
        }
    });
}

#[test]
fn scroll_search_defers_contains_until_exact_search_finishes() {
    run(async {
        let xml = search_page("Cancel subscription", 200);
        let shell = FakeShell::default()
            .on("dumpsys window", "mCurrentFocus=Window{42 u0 com.example/.Main}")
            .on("uiautomator dump", xml.as_bytes().to_vec())
            .on("dumpsys input", PORTRAIT);
        let mut ex = AndroidExecutor::new("R5CT1", shell, FakeImages::default());
        let r =
            ex.handle_json(json!({"op":"tap_element","text":"Cancel","index":0,"scroll":{"down":true,"max":2}})).await;
        let commands = ran(&ex);
        assert_eq!(commands.iter().filter(|c| c.starts_with("input swipe")).count(), 2, "{r:?}");
        assert!(commands.last().unwrap().starts_with("input tap"), "{commands:?}");
    });
}

#[test]
fn wait_for_ignores_text_in_editable_fields() {
    run(async {
        let xml = r#"<hierarchy><node class="android.widget.EditText" text="Saved" enabled="true" bounds="[0,200][100,300]"/></hierarchy>"#;
        let shell = FakeShell::default()
            .on("dumpsys window", "mCurrentFocus=Window{42 u0 com.example/.Main}")
            .on("uiautomator dump", xml)
            .on("dumpsys input", PORTRAIT);
        let mut ex = AndroidExecutor::new("R5CT1", shell, FakeImages::default());
        let r = ex.handle_json(json!({"op":"wait_for","text":"Saved","timeout_ms":0})).await;
        assert!(matches!(r, Response::Error { .. }), "{r:?}");
    });
}

fn search_page(label: &str, y: u32) -> String {
    format!(
        r#"<hierarchy><node class="android.widget.FrameLayout" bounds="[0,0][1080,2400]"><node class="android.widget.Button" text="{label}" enabled="true" bounds="[100,{y}][300,{}]"/></node></hierarchy>"#,
        y + 100
    )
}

#[test]
fn explicit_contains_scroll_search_taps_without_looking_for_exact() {
    run(async {
        let shell = FakeShell { dumps: RefCell::new(vec![search_page("Cancel subscription", 400)].into()), ..phone() };
        let mut ex = AndroidExecutor::new("R5CT1", shell, FakeImages::default());
        ex.handle_json(json!({"op":"tap_element","text":"Cancel","index":0,"selector":{"mode":"contains"},"scroll":{"down":true,"max":2}})).await;
        assert!(!ran(&ex).iter().any(|c| c.starts_with("input swipe")));
        assert!(ran(&ex).last().unwrap().starts_with("input tap"));
    });
}

#[test]
fn m2b_shared_native_wasm_text_contracts() {
    let cases: Value = serde_json::from_str(include_str!("../tests/fixtures/m2b.json")).unwrap();
    for case in cases.as_array().unwrap() {
        run(async {
            let shell = FakeShell {
                scrcpy: true,
                dumps: RefCell::new(
                    case["trees"].as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_owned()).collect(),
                ),
                ..FakeShell::default().on("dumpsys window", "mCurrentFocus=Window{42 u0 com.example/.Main}")
            };
            let mut ex = AndroidExecutor::new("m2b", shell, FakeImages::default());
            let r = serde_json::to_value(ex.handle_json(case["request"].clone()).await).unwrap();
            let calls = ran(&ex);
            let reads = calls.iter().filter(|s| s.contains("uiautomator dump")).count();
            let writes = calls.iter().filter(|s| s.starts_with("paste ")).count();
            assert_eq!(reads, case["reads"].as_u64().unwrap() as usize, "{}: {r}", case["name"]);
            assert_eq!(writes, case["writes"].as_u64().unwrap() as usize, "{}: {r}", case["name"]);
            if case["code"].is_null() {
                assert_eq!(r["kind"], "text", "{}: {r}", case["name"]);
                assert_eq!(r["outcome"]["field_verified"], case["verified"], "{}: {r}", case["name"]);
            } else {
                assert_eq!(r["error"]["code"], case["code"], "{}: {r}", case["name"]);
            }
            let submits = calls.iter().filter(|s| s.as_str() == "key 66").count();
            assert_eq!(
                submits,
                usize::from(case["code"].is_null() && case["request"]["submit"] == true),
                "{}: {r}",
                case["name"]
            );
        });
    }
}

#[test]
fn m2b_focus_parser_requires_explicit_safe_complete_identity() {
    let cases: Value = serde_json::from_str(include_str!("../tests/fixtures/m2b.json")).unwrap();
    let xml = cases[0]["trees"][0].as_str().unwrap();
    let f = crate::text::focused_node(xml).unwrap();
    assert_eq!((f.focused, f.password, f.text_complete, f.identity_complete), (Some(true), Some(false), true, true));
    assert!(!format!("{f:?}").contains("com.example"));
    for bad in [
        xml.replace("focused=\"true\"", "focusable=\"true\""),
        xml.replace("</hierarchy>", ""),
        xml.replace("text=\"\"", "text=\"\" text=\"secret\""),
        xml.replace("text=\"\"", "text=\"&bad;\""),
    ] {
        assert!(crate::text::focused_node(&bad).is_none());
    }
    let hidden = xml.replace("</hierarchy>", "<node resource-id=\"com.example:id/field\" focused=\"false\" visible-to-user=\"false\" bounds=\"[0,0][1,1]\"/></hierarchy>");
    assert!(!crate::text::focused_node(&hidden).unwrap().identity_complete);
    let multi = format!(
        "<displays><display id=\"0\"><window id=\"7\" type=\"TYPE_APPLICATION\" layer=\"1\">{xml}</window></display></displays>"
    );
    assert_eq!(crate::text::focused_node(&multi).unwrap().window.as_deref(), Some("7"));
    assert_eq!(ui_nodes(&multi).unwrap().0.iter().find(|n| n.editable()).unwrap().window.as_deref(), Some("7"));
    assert!(!crate::text::focused_node(&multi.replace(" id=\"7\"", "")).unwrap().identity_complete);
}

#[test]
fn m2b_unknown_never_replays_or_falls_back_even_on_later_calls() {
    struct UnknownShell {
        phone: FakeShell,
        pastes: std::cell::Cell<usize>,
    }
    impl Shell for UnknownShell {
        async fn exec(&self, command: &str, timeout: Duration) -> Result<Vec<u8>> {
            self.phone.exec(command, timeout).await
        }
        async fn paste(&self, _: &str) -> Result<bool> {
            self.pastes.set(self.pastes.get() + 1);
            anyhow::bail!("sdk-secret-canary");
        }
    }
    run(async {
        let cases: Value = serde_json::from_str(include_str!("../tests/fixtures/m2b.json")).unwrap();
        let shell = UnknownShell {
            phone: FakeShell::default()
                .on("dumpsys window", "mCurrentFocus=Window{42 u0 com.example/.Main}")
                .on("uiautomator dump", cases[0]["trees"][0].as_str().unwrap().as_bytes().to_vec()),
            pastes: Default::default(),
        };
        let mut ex = AndroidExecutor::new("m2b", shell, FakeImages::default());
        let r = serde_json::to_value(ex.handle(Request::TypeText { text: "secret-canary".into(), submit: true }).await)
            .unwrap();
        assert_eq!(r["failure"]["delivery"], "unknown");
        assert_eq!(r["error"]["code"], "DELIVERY_UNKNOWN");
        assert!(!r.to_string().contains("canary"));
        assert!(matches!(
            ex.handle(Request::TypeText { text: "abc".into(), submit: false }).await,
            Response::Error { .. }
        ));
        assert!(matches!(ex.handle(Request::PressButton { button: "enter".into() }).await, Response::Error { .. }));
        assert_eq!(ex.shell().pastes.get(), 1);
        assert!(!ex.shell().phone.ran.borrow().iter().any(|s| s.starts_with("input")));
    });
}

#[test]
fn m2b_cancel_read_budget_and_atomic_input_prefix_facts() {
    use phone_use_execution::context::CancelHandle;
    struct CancelShell {
        phone: FakeShell,
        cancel: CancelHandle,
        mode: &'static str,
    }
    impl Shell for CancelShell {
        async fn exec(&self, command: &str, timeout: Duration) -> Result<Vec<u8>> {
            if command.starts_with("uiautomator") && matches!(self.mode, "read" | "budget") {
                self.phone.ran.borrow_mut().push(command.to_owned());
                assert!(timeout <= Duration::from_secs(10));
                if self.mode == "read" {
                    self.cancel.cancel();
                }
                std::future::pending::<()>().await;
            }
            let out = self.phone.exec(command, timeout).await;
            if command.starts_with("input text") && self.mode == "split" {
                self.cancel.cancel();
            }
            out
        }
        async fn paste(&self, _: &str) -> Result<bool> {
            if self.mode == "paste" {
                self.cancel.cancel();
                return Ok(true);
            }
            Ok(false)
        }
    }
    for mode in ["read", "budget", "paste", "split"] {
        run(async {
            let cases: Value = serde_json::from_str(include_str!("../tests/fixtures/m2b.json")).unwrap();
            let cancel = CancelHandle::default();
            let shell = CancelShell {
                phone: FakeShell::default()
                    .on("dumpsys window", "mCurrentFocus=Window{42 u0 com.example/.Main}")
                    .on("uiautomator dump", cases[0]["trees"][0].as_str().unwrap().as_bytes().to_vec()),
                cancel: cancel.clone(),
                mode,
            };
            let mut ex = AndroidExecutor::new("m2b", shell, FakeImages::default());
            ex.set_wait_cancel(cancel);
            let r =
                serde_json::to_value(ex.handle(Request::TypeText { text: "%s".into(), submit: true }).await).unwrap();
            assert_eq!(
                r["error"]["code"],
                if mode == "budget" { "DEADLINE_EXCEEDED" } else { "CANCELLED" },
                "{mode}: {r}"
            );
            assert_eq!(r["failure"]["delivery"], if matches!(mode, "paste" | "split") { "sent" } else { "not_sent" });
            let calls = ex.shell().phone.ran.borrow();
            assert!(!calls.iter().any(|s| s.contains("input keyevent 66")));
            assert_eq!(calls.iter().filter(|s| s.starts_with("input text")).count(), usize::from(mode == "split"));
            assert_eq!(calls.iter().filter(|s| s.starts_with("uiautomator")).count(), 1);
        });
    }
}

#[test]
fn m2b_replace_readback_is_reused_once_for_elements_and_invalidated_by_input() {
    run(async {
        let cases: Value = serde_json::from_str(include_str!("../tests/fixtures/m2b.json")).unwrap();
        let c = cases.as_array().unwrap().iter().find(|c| c["name"] == "replace without submit 3R").unwrap();
        let shell = FakeShell {
            scrcpy: true,
            dumps: RefCell::new(c["trees"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().into()).collect()),
            ..FakeShell::default().on("dumpsys window", "mCurrentFocus=Window{42 u0 com.example/.Main}")
        };
        let mut ex = AndroidExecutor::new("m2b", shell, FakeImages::default());
        ex.handle_json(c["request"].clone()).await;
        let reads = || ex.shell().ran.borrow().iter().filter(|s| s.starts_with("uiautomator")).count();
        assert_eq!(reads(), 3);
        ex.handle(Request::Settle { max_ms: 400, automatic: true, scope: None }).await;
        let r = ex.handle_json(json!({"op":"list_elements","filter":"","limit":10})).await;
        assert!(matches!(r, Response::Text { .. }));
        assert_eq!(ran(&ex).iter().filter(|s| s.starts_with("uiautomator")).count(), 3);
        ex.handle(Request::PressButton { button: "back".into() }).await;
        ex.handle_json(json!({"op":"list_elements","filter":"","limit":10})).await;
        assert!(ran(&ex).iter().filter(|s| s.starts_with("uiautomator")).count() > 3);
    });
}

#[test]
fn m2b_readback_failures_keep_sent_and_never_submit() {
    struct ReadbackShell {
        phone: FakeShell,
        sent: std::cell::Cell<bool>,
        mode: &'static str,
        reads: std::cell::Cell<usize>,
    }
    impl Shell for ReadbackShell {
        async fn exec(&self, command: &str, timeout: Duration) -> Result<Vec<u8>> {
            if command.starts_with("uiautomator") {
                self.reads.set(self.reads.get() + 1);
                if self.sent.get() {
                    if self.mode == "timeout" {
                        std::future::pending::<()>().await;
                    }
                    if self.mode == "error" {
                        anyhow::bail!("sdk-secret-canary");
                    }
                }
            }
            if command.starts_with("dumpsys window") && self.sent.get() && self.mode == "window" {
                return Ok(b"mCurrentFocus=Window{43 u0 com.example/.Main}".to_vec());
            }
            self.phone.exec(command, timeout).await
        }
        async fn paste(&self, _: &str) -> Result<bool> {
            self.sent.set(true);
            Ok(true)
        }
    }
    for mode in ["timeout", "error", "window"] {
        run(async {
            let cases: Value = serde_json::from_str(include_str!("../tests/fixtures/m2b.json")).unwrap();
            let shell = ReadbackShell {
                phone: FakeShell::default()
                    .on("dumpsys window", "mCurrentFocus=Window{42 u0 com.example/.Main}")
                    .on("uiautomator dump", cases[0]["trees"][0].as_str().unwrap().as_bytes().to_vec()),
                sent: Default::default(),
                mode,
                reads: Default::default(),
            };
            let mut ex = AndroidExecutor::new("m2b", shell, FakeImages::default());
            let r =
                serde_json::to_value(ex.handle(Request::TypeText { text: "abc".into(), submit: true }).await).unwrap();
            assert_eq!(r["failure"]["delivery"], "sent");
            assert_eq!(r["failure"]["stage"], "readback");
            assert_eq!(r["error"]["reason"], phone_use_execution::control::CONTACT_RELEASED);
            assert_eq!(
                r["error"]["code"],
                match mode {
                    "timeout" => "DEADLINE_EXCEEDED",
                    "window" => "CONTEXT_CHANGED",
                    _ => "FIELD_UNREADABLE",
                }
            );
            assert_eq!(ex.shell().reads.get(), 2);
            assert!(!r.to_string().contains("canary"));
            assert!(!ex.shell().phone.ran.borrow().iter().any(|c| c.starts_with("input")));
        });
    }
}

#[test]
fn m2b_native_ascii_and_adbkeyboard_verify_before_shell_enter() {
    for value in ["a b,%s", "你好 👋"] {
        run(async {
            let cases: Value = serde_json::from_str(include_str!("../tests/fixtures/m2b.json")).unwrap();
            let before = cases[0]["trees"][0].as_str().unwrap().to_owned();
            let after = before.replace("text=\"\"", &format!("text=\"{value}\""));
            let shell = FakeShell {
                dumps: RefCell::new([before, after].into()),
                ..FakeShell::default()
                    .on("dumpsys window", "mCurrentFocus=Window{42 u0 com.example/.Main}")
                    .on("default_input_method", "com.android.adbkeyboard/.AdbIME")
            };
            let mut ex = AndroidExecutor::new("m2b", shell, FakeImages::default());
            let r =
                serde_json::to_value(ex.handle(Request::TypeText { text: value.into(), submit: true }).await).unwrap();
            assert_eq!(r["outcome"]["field_verified"], true, "{r}");
            let calls = ran(&ex);
            assert_eq!(calls.iter().filter(|c| c.starts_with("uiautomator")).count(), 2);
            assert_eq!(calls.iter().filter(|c| c.starts_with("input keyevent 66")).count(), 1);
            let last_read = calls.iter().rposition(|c| c.starts_with("uiautomator")).unwrap();
            let enter = calls.iter().position(|c| c.starts_with("input keyevent 66")).unwrap();
            assert!(last_read < enter);
            if value.is_ascii() {
                assert_eq!(calls.iter().filter(|c| c.starts_with("input text")).count(), 2);
            } else {
                assert_eq!(calls.iter().filter(|c| c.starts_with("am broadcast -a ADB_INPUT_B64")).count(), 1);
            }
        });
    }
}

#[path = "gesture_tests.rs"]
mod gesture_tests;

#[test]
fn p1a_replace_failed_clear_preserves_side_effect_only() {
    run(async {
        let cases: Value = serde_json::from_str(include_str!("../tests/fixtures/m2b.json")).unwrap();
        let xml = cases[0]["trees"][1].as_str().unwrap().to_owned();
        let shell = FakeShell { scrcpy: true, dumps: RefCell::new(vec![xml].into()), ..phone() };
        let mut ex = AndroidExecutor::new("clear", shell, FakeImages::default());
        let r = serde_json::to_value(ex.handle_json(json!({"op":"replace_text","text":"new","submit":true})).await)
            .unwrap();
        assert_eq!(r["failure"]["delivery"], "not_sent", "{r}");
        assert_eq!(r["error"]["sideEffectDelivery"], "sent", "{r}");
        assert!(!ran(&ex).iter().any(|s| s.starts_with("paste ")));
    });
}

#[path = "smoke_tests.rs"]
mod smoke_tests;
