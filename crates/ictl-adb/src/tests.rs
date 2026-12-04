use std::cell::RefCell;
use std::io::Cursor;
use std::time::Duration;

use anyhow::Result;
use ictl_protocol::{Data, Request, Response};
use serde_json::{Value, json};

use crate::text::{UiNode, image_size, quote, ui_nodes};
use crate::{AndroidExecutor, Images, Rect, Shell, View};

/// A phone whose shell answers by the first matching rule (a substring of the command → output) and keeps every
/// command it ran; `scrcpy` makes it a host that pastes and presses keys itself (as the browser's does)
#[derive(Default)]
struct FakeShell {
    rules: Vec<(&'static str, Vec<u8>)>,
    ran: RefCell<Vec<String>>,
    scrcpy: bool,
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

fn phone() -> FakeShell {
    FakeShell::default().on("screencap -p", png(1080, 2400)).on("uiautomator dump", XML).on("dumpsys input", PORTRAIT)
}

fn run<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread().enable_time().start_paused(true).build().unwrap().block_on(f)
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
        assert_eq!(v["deviceId"], "android:R5CT1", "the gateway checks the observation is its device's");
        assert!(v["imageBase64"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(v["elementsText"].as_str().unwrap().contains("Search settings"));
        assert_eq!(v["timings"]["sourceFormat"], "png");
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
        ex.handle_json(json!({"op": "type_text", "text": "你好 👋", "submit": true})).await;
        ex.handle_json(json!({"op": "press_button", "button": "home"})).await;
        let cmds = ran(&ex);
        assert!(cmds.contains(&"paste 你好 👋".to_owned()) && cmds.contains(&"key 66".to_owned()), "{cmds:?}");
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
        assert!(ex.take_timing().starts_with("uiautomator=1x"));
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
