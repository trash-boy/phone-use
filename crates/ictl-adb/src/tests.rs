use std::cell::RefCell;
use std::io::Cursor;
use std::time::Duration;

use anyhow::Result;
use ictl_protocol::{Data, Request, Response};
use serde_json::{Value, json};

use crate::text::{UiNode, image_size, quote, ui_nodes};
use crate::{AndroidExecutor, Images, Rect, Shell, View};

/// A phone whose shell answers by the first matching rule (a substring of the command → output) and keeps every
/// command it ran
#[derive(Default)]
struct FakeShell {
    rules: Vec<(&'static str, Vec<u8>)>,
    ran: RefCell<Vec<String>>,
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
        Ok(self.rules.iter().find(|(n, _)| command.contains(n)).map(|(_, o)| o.clone()).unwrap_or_default())
    }
}

/// Records what it was asked to render and answers a tiny JPEG
#[derive(Default)]
struct FakeImages(RefCell<Vec<(Rect, u32, u32)>>);

impl Images for FakeImages {
    async fn render_jpeg(&self, _image: Vec<u8>, crop: Rect, width: u32, height: u32) -> Result<Vec<u8>> {
        self.0.borrow_mut().push((crop, width, height));
        Ok(vec![0xff, 0xd8, 0xff, 0xd9])
    }
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb([1, 2, 3]));
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(img).write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
    out
}

const XML: &str = r#"<?xml version='1.0' encoding='UTF-8' standalone='yes' ?><hierarchy rotation="0"><node index="0" text="" resource-id="" class="android.widget.FrameLayout" package="com.android.settings" content-desc="" clickable="false" enabled="true" bounds="[0,0][1080,2400]"><node index="0" text="Network &amp; internet" resource-id="android:id/title" class="android.widget.TextView" content-desc="" clickable="true" enabled="true" bounds="[100,400][980,520]" /><node index="1" text="" resource-id="com.android.settings:id/search" class="android.widget.ImageButton" content-desc="Search settings" clickable="true" enabled="true" bounds="[900,100][1060,260]" /><node index="2" text="Hidden" resource-id="" class="android.widget.TextView" content-desc="" clickable="false" enabled="true" visible-to-user="false" bounds="[0,0][100,100]" /><node index="3" text="Empty" resource-id="" class="android.widget.TextView" content-desc="" clickable="false" enabled="true" bounds="[5,5][5,5]" /></node></hierarchy>"#;

fn phone() -> FakeShell {
    FakeShell::default().on("screencap -p", png(1080, 2400)).on("uiautomator dump", XML)
}

fn run<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread().enable_time().start_paused(true).build().unwrap().block_on(f)
}

fn ran(ex: &AndroidExecutor<FakeShell, FakeImages>) -> Vec<String> {
    ex.shell_for_tests().ran.borrow().clone()
}

fn text_of(r: &Response) -> &str {
    match r {
        Response::Text { text, .. } => text,
        other => panic!("not text: {other:?}"),
    }
}

impl AndroidExecutor<FakeShell, FakeImages> {
    fn shell_for_tests(&self) -> &FakeShell {
        self.shell_ref()
    }
}

#[test]
fn the_view_scales_the_long_edge_to_1280() {
    let v = View::for_native(1080.0, 2400.0);
    assert_eq!((v.width, v.height), (576.0, 1280.0));
    assert_eq!(v.to_native(288.0, 640.0).unwrap(), (540, 1200));
    assert_eq!(v.to_native(575.9, 1279.9).unwrap(), (1079, 2399));
    assert!(v.to_native(576.0, 10.0).is_err());
    assert!(v.to_native(f64::NAN, 10.0).is_err());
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
        let last = *ex.images_ref().0.borrow().last().unwrap();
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
        assert_eq!(ran(&ex).iter().filter(|c| c.starts_with("input swipe 540 1728 540 672")).count(), 2);
    });
}

#[test]
fn types_ascii_newlines_and_refuses_unicode_without_adbkeyboard() {
    run(async {
        let mut ex = AndroidExecutor::new("R5CT1", phone(), FakeImages::default());
        let r = ex.handle_json(json!({"op": "type_text", "text": "a b's\nc", "submit": true})).await;
        assert!(!matches!(r, Response::Error { .. }), "{r:?}");
        let cmds = ran(&ex);
        assert!(
            cmds.iter().any(|c| c.starts_with(r"input text 'a%sb'\''s' && input keyevent 66 && input text 'c'")),
            "{cmds:?}"
        );
        assert!(cmds.iter().any(|c| c.starts_with("input keyevent 66 ")));
        let r = ex.handle_json(json!({"op": "type_text", "text": "你好", "submit": false})).await;
        let Response::Error { message, .. } = r else { panic!("{r:?}") };
        assert!(message.contains("ADBKeyBoard"), "{message}");
    });
}

#[test]
fn types_unicode_through_adbkeyboard() {
    run(async {
        let shell = phone().on("default_input_method", "com.android.adbkeyboard/.AdbIME\n");
        let mut ex = AndroidExecutor::new("R5CT1", shell, FakeImages::default());
        let r = ex.handle_json(json!({"op": "replace_text", "text": "你好", "submit": false})).await;
        assert!(!matches!(r, Response::Error { .. }), "{r:?}");
        let cmds = ran(&ex);
        assert!(cmds.iter().any(|c| c.starts_with("input keycombination 113 29")));
        assert!(cmds.iter().any(|c| c.contains("ADB_INPUT_B64 --es msg '5L2g5aW9'")), "{cmds:?}");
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
        assert_eq!(v["deviceId"], "R5CT1");
        assert!(v["imageBase64"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(v["elementsText"].as_str().unwrap().contains("Search settings"));
        assert_eq!(v["timings"]["sourceFormat"], "png");
    });
}
