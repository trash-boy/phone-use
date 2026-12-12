use super::*;
use phone_use_execution::{
    control::{CONTACT_RELEASED, ControlFence, Owner, response_facts},
    gesture::ContactRelease,
};
use phone_use_protocol::Delivery;
use std::cell::Cell;

struct SlowShell {
    phone: FakeShell,
    dump_ms: u64,
    fail_readback: bool,
    hang_readback: bool,
    sent: Cell<bool>,
    reads: Cell<u32>,
    paste_available: Option<bool>,
}
impl SlowShell {
    fn new(phone: FakeShell, dump_ms: u64) -> Self {
        Self {
            phone,
            dump_ms,
            fail_readback: false,
            hang_readback: false,
            sent: Cell::new(false),
            reads: Cell::new(0),
            paste_available: None,
        }
    }
}
impl Shell for SlowShell {
    fn text_paste_available(&self) -> Option<bool> {
        self.paste_available
    }
    async fn exec(&self, command: &str, timeout: Duration) -> Result<Vec<u8>> {
        if command.contains("uiautomator") && !command.contains("--windows") {
            self.reads.set(self.reads.get() + 1);
            if self.sent.get() && self.fail_readback {
                if self.hang_readback {
                    std::future::pending::<()>().await;
                }
                anyhow::bail!("readback unavailable");
            }
            tokio::time::sleep(Duration::from_millis(self.dump_ms)).await;
        }
        if command.starts_with("input ") {
            self.sent.set(true);
        }
        self.phone.exec(command, timeout).await
    }
}
fn collect_request() -> Request {
    serde_json::from_value(json!({"op":"scroll_collect","down":true,"max_scrolls":1,"limit":50,"filter":"","until":""}))
        .unwrap()
}
fn text_fixture(name: &str) -> (FakeShell, Value) {
    let cases: Value = serde_json::from_str(include_str!("../tests/fixtures/m2b.json")).unwrap();
    let c = cases.as_array().unwrap().iter().find(|c| c["name"] == name).unwrap();
    let dumps = c["trees"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            s.as_str().unwrap().replace("android.widget.EditText", "miuix.androidbasewidget.widget.ClearableEditText")
        })
        .collect();
    (FakeShell { dumps: RefCell::new(dumps), ..phone() }, c["request"].clone())
}
#[test]
fn android_slow_dump_scroll_and_replace_have_realistic_budgets() {
    run(async {
        let mut ex = AndroidExecutor::new("slow", SlowShell::new(phone(), 2500), FakeImages::default());
        let at = phone_use_runtime::time::Instant::now();
        let r = ex.handle(collect_request()).await;
        assert!(matches!(r, Response::Text { .. }), "{r:?}");
        assert_eq!(ex.shell().reads.get(), 3);
        assert!(at.elapsed() >= Duration::from_millis(7750));
    });
    run(async {
        let (phone, request) = text_fixture("replace without submit 3R");
        let mut ex = AndroidExecutor::new("slowtext", SlowShell::new(phone, 2800), FakeImages::default());
        let at = phone_use_runtime::time::Instant::now();
        let r = serde_json::to_value(ex.handle_json(request).await).unwrap();
        assert_eq!(r["kind"], "text", "{r}");
        assert_eq!(r["outcome"]["field_verified"], true, "{r}");
        assert_eq!(ex.shell().reads.get(), 3);
        assert!(at.elapsed() > Duration::from_secs(8));
    });
}
#[test]
fn android_completed_scroll_and_text_readback_errors_keep_fence_open() {
    for (mode, hang) in
        ["collect", "search", "text", "clear"].into_iter().flat_map(|mode| [(mode, false), (mode, true)])
    {
        run(async {
            let (phone, _) = if mode == "text" || mode == "clear" {
                text_fixture("readable submit 2R")
            } else {
                (phone(), Value::Null)
            };
            let mut shell = SlowShell::new(phone, 0);
            shell.fail_readback = true;
            shell.hang_readback = hang;
            let mut ex = AndroidExecutor::new("readback", shell, FakeImages::default());
            let req = match mode {
                "collect" => collect_request(),
                "search" => serde_json::from_value(
                    json!({"op":"tap_element","text":"Missing","index":0,"scroll":{"max":1,"down":true}}),
                )
                .unwrap(),
                "clear" => serde_json::from_value(json!({"op":"replace_text","text":"abc","submit":false})).unwrap(),
                _ => Request::TypeText { text: "abc".into(), submit: true },
            };
            let fence = ControlFence::default();
            let lease = fence.lease(Owner::Actor).unwrap();
            let flight = fence.start(&lease).unwrap();
            let r = ex.handle(req.clone()).await;
            let v = serde_json::to_value(&r).unwrap();
            assert_eq!(v["kind"], "error", "{mode}: {v}");
            assert_eq!(v["error"]["reason"], CONTACT_RELEASED, "{mode}: {v}");
            let (delivery, release) = response_facts(&req, &r);
            assert_eq!((delivery, release), (Delivery::Sent, ContactRelease::Released));
            flight.finish(delivery, release);
            assert!(fence.lease(Owner::Actor).is_ok(), "{mode}");
            assert!(matches!(ex.handle(Request::PressButton { button: "home".into() }).await, Response::Text { .. }));
        });
    }
}
#[test]
fn android_missing_keyboard_is_localized_not_sent_and_never_clears() {
    for known in [Some(false), None] {
        for lang in [phone_use_l10n::Lang::Zh, phone_use_l10n::Lang::En] {
            run(async {
                let (phone, _) = text_fixture("readable submit 2R");
                let mut shell = SlowShell::new(phone, 0);
                shell.paste_available = known;
                let mut ex = AndroidExecutor::new("keyboard", shell, FakeImages::default());
                let req = if known.is_some() {
                    json!({"op":"replace_text","text":"中文😀","submit":true})
                } else {
                    json!({"op":"type_text","text":"中文😀","submit":false})
                };
                let r = phone_use_l10n::scope(lang, ex.handle_json(req)).await;
                let v = serde_json::to_value(r).unwrap();
                let expected = phone_use_l10n::with_lang(lang, || {
                    phone_use_l10n::tr!(
                        "安卓上输入中文等非 ASCII 文字需要 ADBKeyBoard 输入法（github.com/senzhk/ADBKeyBoard）：安装后在手机上把它设为当前键盘",
                        "Typing text beyond ASCII (Chinese, emoji) on Android needs the ADBKeyBoard input method (github.com/senzhk/ADBKeyBoard): install it and make it the current keyboard"
                    )
                });
                assert_eq!(v["message"], expected, "{v}");
                assert_eq!(v["failure"]["delivery"], "not_sent");
                assert!(
                    !ex.shell()
                        .phone
                        .ran
                        .borrow()
                        .iter()
                        .any(|c| c.starts_with("input ") || c.starts_with("am broadcast"))
                );
                assert!(matches!(
                    ex.handle(Request::PressButton { button: "home".into() }).await,
                    Response::Text { .. }
                ));
            });
        }
    }
}
#[test]
fn android_tree_settle_waits_for_slow_dumps_and_reuses_final_tree() {
    for automatic in [true, false] {
        run(async {
            let mut ex = AndroidExecutor::new("tree", SlowShell::new(phone(), 2500), FakeImages::default());
            let r = serde_json::to_value(
                ex.handle(Request::Settle {
                    max_ms: if automatic { 1500 } else { 6000 },
                    automatic,
                    scope: Some(phone_use_protocol::SettleScope::Tree),
                })
                .await,
            )
            .unwrap();
            assert_eq!(r["outcome"]["settle"]["status"], "stable", "{r}");
            assert_eq!(r["outcome"]["settle"]["scope"], "tree");
            assert_eq!(ex.shell().reads.get(), 2);
            ex.handle_json(json!({"op":"list_elements","filter":"","limit":50})).await;
            assert_eq!(ex.shell().reads.get(), 2);
        });
    }
    run(async {
        let mut ex = AndroidExecutor::new("tree", SlowShell::new(phone(), 2500), FakeImages::default());
        let at = phone_use_runtime::time::Instant::now();
        let r = serde_json::to_value(
            ex.handle(Request::Settle {
                max_ms: 1000,
                automatic: true,
                scope: Some(phone_use_protocol::SettleScope::Tree),
            })
            .await,
        )
        .unwrap();
        assert_eq!(r["outcome"]["settle"]["status"], "unverified");
        assert_eq!(at.elapsed(), Duration::from_secs(1));
    });
}

fn split_xml(labels: &[&str], stationary: bool) -> String {
    let moving: String = labels
        .iter()
        .enumerate()
        .map(|(i, label)| {
            format!(
                r#"<node resource-id="row" text="{label}" class="android.widget.Button" bounds="[20,{}][300,{}]"/>"#,
                300 + i * 100,
                350 + i * 100
            )
        })
        .collect();
    let still = if stationary {
        r#"<node text="Detail" class="android.widget.TextView" bounds="[400,420][1000,460]"/><node text="Detail footer" class="android.widget.TextView" bounds="[400,720][1000,760]"/>"#
    } else {
        ""
    };
    format!(
        r#"<hierarchy rotation="0"><node class="android.widget.LinearLayout" resource-id="layout" bounds="[0,0][1080,2400]">{moving}{still}<node class="android.widget.LinearLayout" bounds="[0,200][1080,250]"/></node></hierarchy>"#
    )
}
#[test]
fn android_collection_keeps_repeats_but_deduplicates_split_pane_overlap() {
    for down in [true, false] {
        run(async {
            let (a, b) = if down {
                (vec!["A", "Same", "B", "Same", "C"], vec!["B", "Same", "C", "Same", "D"])
            } else {
                (vec!["B", "Same", "C", "Same", "D"], vec!["A", "Same", "B", "Same", "C"])
            };
            let old = split_xml(&a, true);
            let new = split_xml(&b, true);
            let shell = FakeShell { dumps: RefCell::new(vec![old, new.clone(), new].into()), ..phone() };
            let mut ex = AndroidExecutor::new("split", shell, FakeImages::default());
            let r = serde_json::to_value(ex.handle_json(json!({"op":"scroll_collect","down":down,"x":182,"max_scrolls":1,"limit":50,"filter":"","until":""})).await).unwrap();
            assert_eq!(r["kind"], "text", "{r}");
            let labels: Vec<_> =
                r["data"]["rows"].as_array().unwrap().iter().map(|row| row["label"].as_str().unwrap()).collect();
            assert!(labels.iter().all(|s| !s.is_empty()));
            assert_eq!(labels.iter().filter(|&&s| s == "Detail").count(), 1);
            assert_eq!(labels.iter().filter(|&&s| s == "Same").count(), 3);
            assert_eq!(labels.len(), 9, "{r}");
        });
    }
}

#[test]
fn android_scoped_pixels_allow_slow_captures_and_small_animation() {
    struct CaptureShell {
        phone: FakeShell,
        captures: Cell<u8>,
        moving: bool,
    }
    impl Shell for CaptureShell {
        async fn exec(&self, command: &str, timeout: Duration) -> Result<Vec<u8>> {
            if command == "screencap -p" {
                self.captures.set(self.captures.get() + 1);
                tokio::time::sleep(Duration::from_secs(2)).await;
                return Ok(vec![self.captures.get() * if self.moving { 40 } else { 1 }]);
            }
            self.phone.exec(command, timeout).await
        }
    }
    struct Decoded;
    impl Images for Decoded {
        type Bitmap = u8;
        async fn decode(&self, bytes: Vec<u8>) -> Result<u8> {
            Ok(bytes[0])
        }
        fn size(&self, _: &u8) -> (u32, u32) {
            (64, 64)
        }
        fn rgba(&self, bitmap: &u8) -> Option<Vec<u8>> {
            Some([*bitmap, *bitmap, *bitmap, 255].repeat(64 * 64))
        }
        async fn render_jpeg(&self, _: &u8, _: Rect, _: u32, _: u32) -> Result<Vec<u8>> {
            Ok(vec![])
        }
    }
    for moving in [false, true] {
        run(async {
            let mut ex = AndroidExecutor::new(
                "pixels",
                CaptureShell { phone: phone(), captures: Cell::new(0), moving },
                Decoded,
            );
            let at = phone_use_runtime::time::Instant::now();
            let r = serde_json::to_value(
                ex.handle(Request::Settle {
                    max_ms: 6000,
                    automatic: true,
                    scope: Some(phone_use_protocol::SettleScope::Pixels),
                })
                .await,
            )
            .unwrap();
            assert_eq!(r["outcome"]["settle"]["status"], if moving { "unverified" } else { "stable" }, "{r}");
            assert_eq!(r["outcome"]["settle"]["scope"], "pixels");
            assert!(ex.shell().captures.get() >= 2);
            assert!(at.elapsed() <= Duration::from_secs(6));
            assert!(!ex.shell().phone.ran.borrow().iter().any(|c| c.contains("uiautomator")));
        });
    }
}

#[test]
fn android_keyboard_preflight_allows_adbkeyboard_and_already_equal_text() {
    for equal in [false, true] {
        run(async {
            let (mut phone, _) = text_fixture("readable submit 2R");
            let old = phone.dumps.borrow()[0].clone();
            let new = old.replace("text=\"\"", "text=\"中文\"");
            phone.dumps = RefCell::new(if equal { vec![new].into() } else { vec![old, new].into() });
            if !equal {
                phone = phone.on("settings get secure default_input_method", "com.android.adbkeyboard/.AdbIME");
            }
            let mut shell = SlowShell::new(phone, 0);
            shell.paste_available = Some(false);
            let mut ex = AndroidExecutor::new("ime", shell, FakeImages::default());
            let request = if equal {
                json!({"op":"replace_text","text":"中文","submit":false})
            } else {
                json!({"op":"type_text","text":"中文","submit":true})
            };
            let r = serde_json::to_value(ex.handle_json(request).await).unwrap();
            assert_eq!(r["kind"], "text", "{r}");
            assert_eq!(r["outcome"]["field_verified"], true, "{r}");
            if equal {
                assert!(
                    !ex.shell()
                        .phone
                        .ran
                        .borrow()
                        .iter()
                        .any(|c| c.contains("default_input_method") || c.starts_with("input "))
                );
            }
        });
    }
}

#[test]
fn android_tree_settle_supersedes_older_text_snapshot() {
    run(async {
        let (phone, request) = text_fixture("readable submit 2R");
        let mut ex = AndroidExecutor::new("tree-after-text", SlowShell::new(phone, 2500), FakeImages::default());
        assert!(matches!(ex.handle_json(request).await, Response::Text { .. }));
        *ex.shell().phone.dumps.borrow_mut() = vec![XML.to_owned()].into();
        let proof = serde_json::to_value(
            ex.handle(Request::Settle {
                max_ms: 6000,
                automatic: false,
                scope: Some(phone_use_protocol::SettleScope::Tree),
            })
            .await,
        )
        .unwrap();
        assert_eq!(proof["outcome"]["settle"]["status"], "stable");
        let reads = ex.shell().reads.get();
        let elements = ex.handle_json(json!({"op":"list_elements","filter":"Network","limit":50})).await;
        assert!(serde_json::to_string(&elements).unwrap().contains("Network"), "{elements:?}");
        assert_eq!(ex.shell().reads.get(), reads);
    });
}

#[test]
fn android_windows_dump_retries_transient_failures_but_retires_unsupported_flag() {
    struct ProbeShell {
        phone: FakeShell,
        first: &'static str,
        probes: Cell<u32>,
    }
    impl Shell for ProbeShell {
        async fn exec(&self, command: &str, timeout: Duration) -> Result<Vec<u8>> {
            if command.contains("--windows") {
                self.probes.set(self.probes.get() + 1);
                if self.probes.get() == 1 {
                    match self.first {
                        "transport" => anyhow::bail!("transport closed"),
                        "timeout" => {
                            tokio::time::sleep(timeout).await;
                            anyhow::bail!("transport timed out");
                        }
                        output => return Ok(output.as_bytes().to_vec()),
                    }
                }
                return Ok(MULTI_WINDOW.as_bytes().to_vec());
            }
            self.phone.exec(command, timeout).await
        }
    }
    for core in [false, true] {
        for (first, unsupported) in [
            ("ERROR: could not get idle state", false),
            ("", false),
            ("transport", false),
            ("timeout", false),
            ("Usage: uiautomator dump [--compressed] [file]", true),
            (XML, true),
        ] {
            run(async {
                let mut ex = AndroidExecutor::new(
                    "probe",
                    ProbeShell { phone: phone(), first, probes: Cell::new(0) },
                    FakeImages::default(),
                );
                let request = |label| {
                    if core {
                        json!({"op":"wait_for","text":label,"timeout_ms":100})
                    } else {
                        json!({"op":"list_elements","filter":label,"limit":20})
                    }
                };
                ex.handle_json(request("Network")).await;
                // Recover the non-focused pane on the next request after any transient failure.
                let label = if unsupported { "Network" } else { "我的设备" };
                let response = ex.handle_json(request(label)).await;
                assert!(matches!(response, Response::Text { .. }), "core={core}, first={first}: {response:?}");
                assert!(text_of(&response).contains(label), "{response:?}");
                assert_eq!(ex.shell().probes.get(), if unsupported { 1 } else { 2 }, "core={core}, first={first}");
            });
        }
    }
}

#[test]
fn android_replace_keeps_identity_when_miui_edittext_class_changes() {
    for id in ["android:id/input", ""] {
        run(async {
            let field = |class, value| {
                format!(
                    r#"<hierarchy rotation="0"><node class="android.widget.FrameLayout" bounds="[0,0][1080,2400]"><node text="{value}" resource-id="{id}" class="{class}" package="com.android.settings" enabled="true" focused="true" password="false" bounds="[163,96][681,202]"/></node></hierarchy>"#
                )
            };
            let subclass = "miuix.androidbasewidget.widget.ClearableEditText";
            let shell = FakeShell {
                dumps: RefCell::new(
                    vec![field(subclass, "wifi"), field("android.widget.EditText", ""), field(subclass, "abc")].into(),
                ),
                ..FakeShell::default()
                    .on("dumpsys window", "mCurrentFocus=Window{42 u0 com.android.settings/.MainSettings}")
            };
            let mut ex = AndroidExecutor::new("miui", shell, FakeImages::default());
            let response =
                serde_json::to_value(ex.handle_json(json!({"op":"replace_text","text":"abc","submit":false})).await)
                    .unwrap();
            assert_eq!(response["kind"], "text", "{response}");
            assert_eq!(response["outcome"]["field_verified"], true, "{response}");
            assert_eq!(response["outcome"]["delivery"], "sent");
            let commands = ran(&ex);
            assert_eq!(commands.iter().filter(|c| c.starts_with("uiautomator")).count(), 3);
            assert_eq!(commands.iter().filter(|c| c.starts_with("input text")).count(), 1);
            assert!(commands.iter().any(|c| c.starts_with("input keycombination 113 29")));
            assert!(commands.iter().any(|c| c.starts_with("input keyevent 67")));
        });
    }
}

#[test]
fn android_tree_settle_accepts_window_transition_and_caches_new_window() {
    struct LaunchShell {
        phone: FakeShell,
        window_reads: Cell<u32>,
        dumps: Cell<u32>,
    }
    impl Shell for LaunchShell {
        async fn exec(&self, command: &str, timeout: Duration) -> Result<Vec<u8>> {
            if command.starts_with("dumpsys window") {
                let reads = self.window_reads.get();
                self.window_reads.set(reads + 1);
                let window = if reads < 2 { "A" } else { "B" };
                return Ok(
                    format!("mCurrentFocus=Window{{{window} u0 com.android.settings/.MainSettings}}").into_bytes()
                );
            }
            if command.contains("uiautomator") {
                if command.contains("--windows") {
                    return Ok(b"Usage: uiautomator dump [--compressed] [file]".to_vec());
                }
                self.dumps.set(self.dumps.get() + 1);
                let label = if self.window_reads.get() < 2 { "Window A content" } else { "Window B content" };
                return Ok(XML.replace("Network &amp; internet", label).into_bytes());
            }
            self.phone.exec(command, timeout).await
        }
    }
    run(async {
        let shell = LaunchShell { phone: phone(), window_reads: Cell::new(0), dumps: Cell::new(0) };
        let mut ex = AndroidExecutor::new("launch", shell, FakeImages::default());
        let response = serde_json::to_value(
            ex.handle(Request::Settle {
                max_ms: 6000,
                automatic: false,
                scope: Some(phone_use_protocol::SettleScope::Tree),
            })
            .await,
        )
        .unwrap();
        assert_eq!(response["outcome"]["settle"]["status"], "stable", "{response}");
        assert_eq!(response["outcome"]["settle"]["samples"], 3);
        assert_eq!(ex.shell().dumps.get(), 3);
        let elements = ex.handle_json(json!({"op":"list_elements","filter":"Window B content","limit":20})).await;
        assert!(text_of(&elements).contains("Window B content"), "{elements:?}");
        assert_eq!(ex.shell().dumps.get(), 3, "follow-up must reuse Window B's confirmed XML");
    });
}

fn changing_window_ids_xml(revision: u32, labels: &[&str]) -> String {
    let system_id = 15771 + 16 * revision;
    let app_id = 15765 + 17 * revision;
    let rows: String = labels.iter().enumerate().map(|(i,label)| format!(r#"<node text="{label}" resource-id="com.example:id/{label}" class="android.widget.Button" package="com.example" enabled="true" bounds="[100,{}][600,{}]"/>"#,300+100*i,350+100*i)).collect();
    format!(
        r#"<displays><display id="0">
        <window index="0" title="" bounds="[0,0][3048,86]" id="{system_id}" layer="1" type="TYPE_SYSTEM">
            <hierarchy rotation="1"><node text="Status bar" class="android.widget.TextView" bounds="[1000,0][1100,86]"/></hierarchy>
        </window>
        <window index="1" title="系统桌面" bounds="[0,0][3048,2032]" id="{app_id}" layer="0" type="TYPE_APPLICATION">
            <hierarchy rotation="1"><node class="android.widget.FrameLayout" bounds="[0,0][3048,2032]">{rows}</node></hierarchy>
        </window>
    </display></displays>"#
    )
}

#[test]
fn android_window_provenance_is_stable_while_raw_ids_remain_distinct() {
    let old_xml = changing_window_ids_xml(0, &["A", "B"]);
    let old = ui_nodes(&old_xml).unwrap().0;
    let new = ui_nodes(&changing_window_ids_xml(1, &["A", "B"])).unwrap().0;
    assert_eq!(old.len(), new.len());
    assert_eq!(old[0].window.as_deref(), Some("15771"));
    assert_eq!(new[0].window.as_deref(), Some("15787"));
    assert_eq!(old.last().unwrap().window.as_deref(), Some("15765"));
    assert_eq!(new.last().unwrap().window.as_deref(), Some("15782"));
    for (a, b) in old.iter().zip(&new) {
        assert_ne!(a.window, b.window);
        assert!(a.window_key.is_some());
        assert_eq!(a.window_key, b.window_key);
    }
    assert_ne!(old[0].window_key, old.last().unwrap().window_key);
    for (from, to) in [
        ("title=\"系统桌面\"", "title=\"设置\""),
        ("layer=\"0\"", "layer=\"2\""),
        ("type=\"TYPE_APPLICATION\"", "type=\"TYPE_DIALOG\""),
        ("[0,0][3048,2032]", "[800,0][3048,2032]"),
    ] {
        let changed = ui_nodes(&old_xml.replace(from, to)).unwrap().0;
        let app = changed.iter().find(|n| n.text == "A").unwrap();
        assert_ne!(old.last().unwrap().window_key, app.window_key, "{from}");
    }
}

#[test]
fn android_changing_window_ids_allow_tree_settle_scroll_overlap_and_target_refresh() {
    struct WindowShell {
        phone: FakeShell,
        dumps: Cell<u32>,
        strokes: Cell<u32>,
    }
    impl Shell for WindowShell {
        async fn exec(&self, command: &str, timeout: Duration) -> Result<Vec<u8>> {
            if command.contains("--windows") {
                let revision = self.dumps.get();
                self.dumps.set(revision + 1);
                let labels = if self.strokes.get() == 0 { ["A", "B", "C"] } else { ["B", "C", "D"] };
                return Ok(changing_window_ids_xml(revision, &labels).into_bytes());
            }
            assert!(!command.starts_with("uiautomator"), "must retain multi-window support");
            if command.starts_with("dumpsys input") {
                return Ok(b"Viewport INTERNAL: displayId=0 orientation=1 logicalFrame=[0, 0, 3048, 2032]".to_vec());
            }
            if command.starts_with("input swipe") {
                self.strokes.set(self.strokes.get() + 1);
            }
            self.phone.exec(command, timeout).await
        }
    }
    for operation in ["tree", "collect", "search"] {
        run(async {
            let shell = WindowShell { phone: phone(), dumps: Cell::new(0), strokes: Cell::new(0) };
            let mut ex = AndroidExecutor::new("window-ids", shell, FakeImages::default());
            ex.view = Some(View::for_native(3048., 2032.));
            let request = match operation {
                "tree" => Request::Settle {
                    max_ms: 6000,
                    automatic: false,
                    scope: Some(phone_use_protocol::SettleScope::Tree),
                },
                "collect" => collect_request(),
                _ => serde_json::from_value(
                    json!({"op":"tap_element","text":"D","index":0,"scroll":{"max":1,"down":true}}),
                )
                .unwrap(),
            };
            let response = serde_json::to_value(ex.handle(request).await).unwrap();
            assert_eq!(response["kind"], "text", "{operation}: {response}");
            match operation {
                "tree" => {
                    assert_eq!(response["outcome"]["settle"]["status"], "stable");
                    assert_eq!(response["outcome"]["settle"]["samples"], 2);
                    assert_eq!(ex.shell().dumps.get(), 2);
                }
                "collect" => {
                    assert_eq!(response["data"]["scrolls"], 1);
                    let labels: Vec<_> = response["data"]["rows"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|r| r["label"].as_str().unwrap())
                        .collect();
                    assert_eq!(labels, ["Status bar", "A", "B", "C", "D"]);
                    assert_eq!(ex.shell().dumps.get(), 3);
                }
                _ => {
                    assert_eq!(ex.shell().strokes.get(), 1);
                    assert_eq!(ex.shell().dumps.get(), 4);
                    assert_eq!(ex.shell().phone.ran.borrow().iter().filter(|c| c.starts_with("input tap")).count(), 1);
                }
            }
        });
    }
}

#[test]
fn android_tree_settle_discards_torn_windows_and_respects_budget() {
    struct TornShell {
        phone: FakeShell,
        reads: Cell<u32>,
        dumps: Cell<u32>,
        torn_at: Option<u32>,
    }
    impl Shell for TornShell {
        async fn exec(&self, command: &str, timeout: Duration) -> Result<Vec<u8>> {
            if command.starts_with("dumpsys window") {
                let reads = self.reads.get();
                self.reads.set(reads + 1);
                let torn_start = self.torn_at.map_or(reads.is_multiple_of(2), |at| reads == 2 * at);
                let window = if torn_start { "A" } else { "B" };
                return Ok(format!("mCurrentFocus=Window{{{window} u0 com.example/.Main}}").into_bytes());
            }
            if command.contains("uiautomator") {
                if command.contains("--windows") {
                    return Ok(b"Usage: uiautomator dump [--compressed] [file]".to_vec());
                }
                self.dumps.set(self.dumps.get() + 1);
                return Ok(XML.replace("Network &amp; internet", "Window B content").into_bytes());
            }
            self.phone.exec(command, timeout).await
        }
    }
    // A torn sample must also break an earlier matching anchor, rather than bridge across the transition.
    for torn_at in [Some(0), Some(1), None] {
        run(async {
            let shell = TornShell { phone: phone(), reads: Cell::new(0), dumps: Cell::new(0), torn_at };
            let mut ex = AndroidExecutor::new("torn", shell, FakeImages::default());
            let at = phone_use_runtime::time::Instant::now();
            let response = serde_json::to_value(
                ex.handle(Request::Settle {
                    max_ms: 1000,
                    automatic: true,
                    scope: Some(phone_use_protocol::SettleScope::Tree),
                })
                .await,
            )
            .unwrap();
            if let Some(torn_at) = torn_at {
                assert_eq!(response["outcome"]["settle"]["status"], "stable", "{response}");
                assert_eq!(response["outcome"]["settle"]["samples"], torn_at + 2);
                let dumps = ex.shell().dumps.get();
                assert_eq!(dumps, torn_at + 3);
                let elements =
                    ex.handle_json(json!({"op":"list_elements","filter":"Window B content","limit":20})).await;
                assert!(text_of(&elements).contains("Window B content"), "{elements:?}");
                assert_eq!(ex.shell().dumps.get(), dumps);
            } else {
                assert_eq!(response["outcome"]["settle"]["status"], "unverified", "{response}");
                assert_eq!(response["outcome"]["settle"]["reason"], "budget_exceeded");
                assert_eq!(at.elapsed(), Duration::from_secs(1));
            }
        });
    }
}
