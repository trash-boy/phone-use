use super::*;
use ictl_execution_core::context::CancelHandle;

#[test]
fn automatic_settle_has_no_slow_dump_or_false_stability() {
    run(async {
        for enabled in [false, true] {
            let mut ex = AndroidExecutor::new("gesture", phone(), FakeImages::default());
            ex.set_execution_core_enabled(enabled);
            let at = ictl_rt::time::Instant::now();
            let r = serde_json::to_value(ex.handle(Request::Settle { max_ms: 1500, automatic: true }).await).unwrap();
            assert!(!ran(&ex).iter().any(|c| c.contains("uiautomator")));
            if enabled {
                assert_eq!(r["outcome"]["settle"]["status"], "unverified");
                assert_eq!(r["outcome"]["settle"]["reason"], "no_cheap_evidence");
                assert_eq!(at.elapsed(), Duration::ZERO);
            } else {
                assert!(r["outcome"].is_null());
            }
        }
    });
}

struct GestureShell {
    phone: FakeShell,
    cancel: CancelHandle,
    unknown: bool,
    up_fails: bool,
}
impl Shell for GestureShell {
    async fn exec(&self, command: &str, timeout: Duration) -> Result<Vec<u8>> {
        let out = self.phone.exec(command, timeout).await?;
        if command.starts_with("input swipe") {
            self.cancel.cancel();
            if self.unknown {
                anyhow::bail!("sdk-secret-canary");
            }
        }
        if self.up_fails && command.starts_with("input motionevent UP") {
            anyhow::bail!("release-secret-canary");
        }
        Ok(out)
    }
}
#[test]
fn long_press_cancel_awaits_up_and_unknown_never_replays() {
    for (unknown, up_fails) in [(false, false), (true, false), (false, true)] {
        run(async {
            let cancel = CancelHandle::default();
            let shell = GestureShell { phone: phone(), cancel: cancel.clone(), unknown, up_fails };
            let mut ex = AndroidExecutor::new("gesture", shell, FakeImages::default());
            ex.set_execution_core_enabled(true);
            ex.set_wait_cancel(cancel);
            let r =
                serde_json::to_value(ex.handle(Request::LongPress { x: 100., y: 100., seconds: 2. }).await).unwrap();
            assert_eq!(r["kind"], "error", "{r}");
            assert_eq!(r["failure"]["delivery"], if unknown || up_fails { "unknown" } else { "sent" }, "{r}");
            let calls = ex.shell().phone.ran.borrow().clone();
            assert_eq!(calls.iter().filter(|s| s.starts_with("input swipe")).count(), 1);
            assert_eq!(calls.iter().filter(|s| s.starts_with("input motionevent UP")).count(), 1);
            assert!(!r.to_string().contains("canary"));
            drop(calls);
            if unknown || up_fails {
                ex.set_execution_core_enabled(false);
                ex.set_wait_cancel(CancelHandle::default());
                assert!(matches!(
                    ex.handle(Request::PressButton { button: "home".into() }).await,
                    Response::Error { .. }
                ));
            }
        });
    }
}

struct Pixels {
    mode: &'static str,
    calls: std::cell::Cell<u64>,
}

#[test]
fn x1_shared_android_cancellation_fixture() {
    struct X1Shell {
        phone: FakeShell,
        cancel: CancelHandle,
        fault: String,
    }
    impl Shell for X1Shell {
        async fn exec(&self, command: &str, timeout: Duration) -> Result<Vec<u8>> {
            let out = self.phone.exec(command, timeout).await?;
            if command.starts_with("input swipe") {
                self.cancel.cancel();
                if self.fault == "duplicate" {
                    self.cancel.cancel();
                }
                if matches!(self.fault.as_str(), "lost" | "late") {
                    anyhow::bail!("lost receipt");
                }
            }
            if command.starts_with("input motionevent UP") && matches!(self.fault.as_str(), "timeout" | "late") {
                std::future::pending::<()>().await;
            }
            Ok(out)
        }
    }
    let fixture: Value =
        serde_json::from_str(include_str!("../../ictl-execution-core/tests/fixtures/x1.json")).unwrap();
    for case in fixture["cancellation"].as_array().unwrap() {
        run(async {
            let cancel = CancelHandle::default();
            let fault = case["fault"].as_str().unwrap();
            if fault == "before" {
                cancel.cancel();
            }
            let mut ex = AndroidExecutor::new(
                "x1",
                X1Shell { phone: phone(), cancel: cancel.clone(), fault: fault.into() },
                FakeImages::default(),
            );
            ex.set_execution_core_enabled(true);
            ex.set_wait_cancel(cancel);
            let req = Request::LongPress { x: 100., y: 100., seconds: 2. };
            let r = ex.handle(req.clone()).await;
            assert_eq!(serde_json::to_value(r.delivery(&req)).unwrap(), case["delivery"], "{case}: {r:?}");
            let writes = || ex.shell().phone.ran.borrow().iter().filter(|c| c.starts_with("input swipe")).count();
            assert_eq!(writes() as u64, case["writes"].as_u64().unwrap());
            assert_eq!(
                ex.shell().phone.ran.borrow().iter().filter(|c| c.starts_with("input motionevent UP")).count(),
                if fault == "before" { 0 } else { 1 }
            );
            if case["blocked"] == true {
                ex.set_execution_core_enabled(false);
                ex.set_wait_cancel(CancelHandle::default());
                assert!(matches!(
                    ex.handle(Request::PressButton { button: "home".into() }).await,
                    Response::Error { .. }
                ));
                assert_eq!(ex.shell().phone.ran.borrow().iter().filter(|c| c.starts_with("input swipe")).count(), 1);
            }
        });
    }
}
impl Images for Pixels {
    type Bitmap = (u32, u32);
    async fn decode(&self, _: Vec<u8>) -> Result<Self::Bitmap> {
        Ok((1, 1))
    }
    fn size(&self, b: &Self::Bitmap) -> (u32, u32) {
        *b
    }
    async fn render_jpeg(&self, _: &Self::Bitmap, _: Rect, _: u32, _: u32) -> Result<Vec<u8>> {
        Ok(vec![])
    }
    fn stability_sources(&self) -> Vec<ictl_execution_core::settle::EvidenceSource> {
        vec![ictl_execution_core::settle::EvidenceSource::Screenshot]
    }
    async fn stability_pixels(&self) -> Result<Option<crate::PixelEvidence>> {
        self.calls.set(self.calls.get() + 1);
        if self.mode == "hang" {
            std::future::pending::<()>().await;
        }
        Ok(Some(crate::PixelEvidence {
            rgba: vec![if self.mode == "changing" { self.calls.get() as u8 } else { 1 }, 0, 0, 255],
            width: 1,
            height: 1,
            sequence: if self.mode == "old" { 1 } else { self.calls.get() },
            source_epoch: 0,
            age: Duration::ZERO,
            geometry: Some(crate::Display {
                width: 1080.,
                height: 2400.,
                orientation: Some(if self.mode == "geometry" { self.calls.get() as u32 } else { 0 }),
            }),
            source: ictl_execution_core::settle::EvidenceSource::Screenshot,
        }))
    }
}
#[test]
fn screenshot_hashes_are_bounded_distinct_and_never_dump() {
    for mode in ["stable", "changing", "hang", "old", "geometry"] {
        run(async {
            let mut ex = AndroidExecutor::new("pixels", phone(), Pixels { mode, calls: Default::default() });
            ex.set_execution_core_enabled(true);
            let at = ictl_rt::time::Instant::now();
            let r = serde_json::to_value(ex.handle(Request::Settle { max_ms: 1500, automatic: true }).await).unwrap();
            assert_eq!(
                r["outcome"]["settle"]["status"],
                if mode == "stable" { "stable" } else { "unverified" },
                "{mode}: {r}"
            );
            assert!(at.elapsed() <= Duration::from_millis(400), "{mode}: {:?}", at.elapsed());
            assert!(!ex.shell().ran.borrow().iter().any(|s| s.contains("uiautomator") || s.contains("screencap")));
            assert!(ex.images().calls.get() <= 2);
        });
    }
}

#[test]
fn shared_native_wasm_scroll_snap_rebound_identity_and_legacy() {
    let cases: Value = serde_json::from_str(include_str!("../tests/fixtures/m2b-gesture.json")).unwrap();
    for c in cases.as_array().unwrap() {
        run(async {
            for enabled in [false, true] {
                if !enabled && c["parity"] != true && c["legacyTap"].is_null() {
                    continue;
                }
                let shell = FakeShell {
                    dumps: RefCell::new(
                        c["trees"].as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_owned()).collect(),
                    ),
                    ..phone()
                };
                let mut ex = AndroidExecutor::new("scroll", shell, FakeImages::default());
                ex.set_execution_core_enabled(enabled);
                let r = serde_json::to_value(ex.handle_json(c["request"].clone()).await).unwrap();
                let calls = ran(&ex);
                let taps: Vec<_> = calls.iter().filter(|s| s.starts_with("input tap")).cloned().collect();
                let expected =
                    if !enabled && !c["legacyTap"].is_null() { c["legacyTap"].as_str() } else { c["tap"].as_str() };
                assert_eq!(
                    taps,
                    expected.map(|s| format!("{s} 2>&1")).into_iter().collect::<Vec<_>>(),
                    "{} enabled={enabled}: {r}",
                    c["name"]
                );
                if enabled {
                    assert_eq!(
                        calls.iter().filter(|s| s.starts_with("input swipe")).count(),
                        c["scrolls"].as_u64().unwrap() as usize,
                        "{}: {r}",
                        c["name"]
                    );
                    if let Some(code) = c["code"].as_str() {
                        assert_eq!(r["error"]["code"], code, "{}: {r}", c["name"]);
                        assert_eq!(r["failure"]["delivery"], "not_sent");
                        assert_eq!(r["error"]["sideEffectDelivery"], "sent");
                    } else {
                        assert_eq!(r["kind"], "text", "{}: {r}", c["name"]);
                    }
                    if let Some(stop) = c["stop"].as_str() {
                        assert_eq!(r["data"]["stop_reason"], stop, "{}: {r}", c["name"]);
                        assert_eq!(
                            r["data"]["rows"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .map(|v| v["label"].clone())
                                .collect::<Vec<_>>(),
                            *c["rows"].as_array().unwrap()
                        );
                    }
                    if c["miss"] == true {
                        assert_eq!(r["outcome"]["tapped_nothing"], true);
                    }
                    let strokes: Vec<_> = calls.iter().filter(|s| s.starts_with("input swipe")).collect();
                    assert!(strokes.iter().all(|s| s.ends_with("1000 2>&1")));
                    if c["name"] == "rebound needs two small probes" {
                        assert!(strokes[0].contains("1620 540 780"));
                        assert!(strokes[1].contains("1620 540 1410"));
                        assert!(strokes[2].contains("1620 540 1410"));
                    }
                }
            }
        });
    }
}

#[test]
fn cancelled_search_has_side_effects_but_no_target_and_no_restore_scroll() {
    run(async {
        let cancel = CancelHandle::default();
        let shell = GestureShell { phone: phone(), cancel: cancel.clone(), unknown: false, up_fails: false };
        let mut ex = AndroidExecutor::new("search-cancel", shell, FakeImages::default());
        ex.set_execution_core_enabled(true);
        ex.set_wait_cancel(cancel);
        let r = serde_json::to_value(
            ex.handle_json(json!({"op":"tap_element","text":"Missing","index":0,"scroll":{"max":3,"down":true}})).await,
        )
        .unwrap();
        assert_eq!(r["failure"]["delivery"], "not_sent");
        assert_eq!(r["error"]["sideEffectDelivery"], "sent");
        assert_eq!(r["error"]["code"], "CANCELLED");
        let calls = ex.shell().phone.ran.borrow().clone();
        assert_eq!(calls.iter().filter(|s| s.starts_with("input swipe")).count(), 1);
        assert_eq!(calls.iter().filter(|s| s.starts_with("input motionevent UP")).count(), 1);
        assert!(!calls.iter().any(|s| s.starts_with("input tap")));
    });
}

#[test]
fn core_honours_ten_second_stroke_and_rejects_unrepresentable_hold_without_input() {
    run(async {
        let mut ex = AndroidExecutor::new("duration", phone(), FakeImages::default());
        ex.set_execution_core_enabled(true);
        let r = ex.handle(Request::Swipe { from: (50., 100.), to: (50., 300.), seconds: 8., hold: 0. }).await;
        assert!(matches!(r, Response::Text { .. }), "{r:?}");
        assert!(ran(&ex).iter().any(|s| s.starts_with("input swipe") && s.ends_with("8000 2>&1")));
        let before = ran(&ex).len();
        let r = serde_json::to_value(
            ex.handle(Request::Swipe { from: (50., 100.), to: (50., 300.), seconds: 1., hold: 1.5 }).await,
        )
        .unwrap();
        assert_eq!(r["error"]["code"], "UNSUPPORTED_PARAMETER");
        assert_eq!(r["failure"]["delivery"], "not_sent");
        assert_eq!(ran(&ex).len(), before);
    });
}

#[test]
fn action_settle_budget_is_not_paid_twice_and_landed_tree_is_reused() {
    run(async {
        let mut ex = AndroidExecutor::new("cache", phone(), Pixels { mode: "stable", calls: Default::default() });
        ex.set_execution_core_enabled(true);
        ex.handle(Request::Swipe { from: (50., 100.), to: (50., 300.), seconds: 1., hold: 0. }).await;
        let probes = ex.images().calls.get();
        assert_eq!(probes, 2);
        let r = serde_json::to_value(ex.handle(Request::Settle { max_ms: 1500, automatic: true }).await).unwrap();
        assert_eq!(r["outcome"]["settle"]["status"], "stable");
        assert_eq!(ex.images().calls.get(), probes);
        assert!(!ex.shell().ran.borrow().iter().any(|s| s.contains("uiautomator")));
    });
    run(async {
        let cs: Value = serde_json::from_str(include_str!("../tests/fixtures/m2b-gesture.json")).unwrap();
        let c = cs.as_array().unwrap().iter().find(|c| c["name"] == "short budget is not end").unwrap();
        let shell = FakeShell {
            dumps: RefCell::new(c["trees"].as_array().unwrap().iter().map(|s| s.as_str().unwrap().into()).collect()),
            ..phone()
        };
        let mut ex = AndroidExecutor::new("cache", shell, FakeImages::default());
        ex.set_execution_core_enabled(true);
        ex.handle_json(c["request"].clone()).await;
        let reads = ran(&ex).iter().filter(|s| s.starts_with("uiautomator")).count();
        let r = serde_json::to_value(ex.handle(Request::Settle { max_ms: 1500, automatic: true }).await).unwrap();
        assert_eq!(r["outcome"]["settle"]["scope"], "tree");
        ex.handle_json(json!({"op":"list_elements","filter":"","limit":10})).await;
        assert_eq!(ran(&ex).iter().filter(|s| s.starts_with("uiautomator")).count(), reads);
    });
}

#[test]
fn an_embedding_host_that_drops_inflight_input_cannot_start_another_gesture() {
    struct BusyShell(FakeShell);
    impl Shell for BusyShell {
        async fn exec(&self, c: &str, t: Duration) -> Result<Vec<u8>> {
            let out = self.0.exec(c, t).await?;
            if c.starts_with("input swipe") {
                std::future::pending::<()>().await;
            }
            Ok(out)
        }
    }
    run(async {
        let mut ex = AndroidExecutor::new("dropped", BusyShell(phone()), FakeImages::default());
        ex.set_execution_core_enabled(true);
        {
            let work = ex.handle(Request::LongPress { x: 50., y: 100., seconds: 2. });
            tokio::pin!(work);
            tokio::select! {_=&mut work=>panic!("test must drop an in-flight gesture"),_=tokio::time::sleep(Duration::from_millis(1))=>{}}
        }
        ex.set_execution_core_enabled(false);
        let r = ex.handle(Request::PressButton { button: "home".into() }).await;
        assert!(matches!(r, Response::Error { .. }));
        assert_eq!(ex.shell().0.ran.borrow().iter().filter(|s| s.starts_with("input swipe")).count(), 1);
        assert!(!ex.shell().0.ran.borrow().iter().any(|s| s.starts_with("input keyevent")));
    });
}

#[test]
fn x1_shared_android_collection_identity_fixture() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../ictl-execution-core/tests/fixtures/x1.json")).unwrap();
    for c in fixture["identity"].as_array().unwrap() {
        run(async {
            let xml = |name: &str| {
                let nodes: String = c[name].as_array().unwrap().iter().enumerate().map(|(i, row)| format!(r#"<node resource-id="{}" text="{}" class="android.widget.Button" enabled="true" bounds="[20,{}][220,{}]"/>"#, row[0].as_str().unwrap(), row[1].as_str().unwrap(), 300+100*i, 350+100*i)).collect();
                format!(
                    r#"<hierarchy rotation="0"><node class="android.widget.FrameLayout" bounds="[0,0][1080,2400]">{nodes}</node></hierarchy>"#
                )
            };
            let old = xml("before");
            let new = xml("after");
            let shell = FakeShell { dumps: RefCell::new(vec![old, new.clone(), new].into()), ..phone() };
            let mut ex = AndroidExecutor::new("x1-identity", shell, FakeImages::default());
            ex.set_execution_core_enabled(true);
            let r = serde_json::to_value(
                ex.handle_json(
                    json!({"op":"scroll_collect","down":true,"max_scrolls":1,"limit":50,"filter":"","until":""}),
                )
                .await,
            )
            .unwrap();
            assert_eq!(r["kind"] == "error", c["ambiguous"] == true, "{c}: {r}");
            if let Some(overlap) = c["overlap"].as_u64() {
                let expected =
                    c["before"].as_array().unwrap().len() + c["after"].as_array().unwrap().len() - overlap as usize;
                assert_eq!(r["data"]["rows"].as_array().unwrap().len(), expected, "{c}: {r}");
            }
        });
    }
}

#[test]
fn p1a_explicit_android_settle_honors_five_seconds() {
    run(async {
        let mut ex = AndroidExecutor::new("budget", phone(), Pixels { mode: "hang", calls: Default::default() });
        ex.set_execution_core_enabled(true);
        let at = ictl_rt::time::Instant::now();
        ex.handle(Request::Settle { max_ms: 5000, automatic: false }).await;
        assert_eq!(at.elapsed(), Duration::from_millis(5000));
    });
}

#[test]
fn p1a_android_cleanup_allows_only_bound_up_after_revocation() {
    use ictl_execution_core::{
        context::{ExecutionContext, ExecutionError, LocalFuture, RuntimeClock},
        control::{ControlFence, InputScope, Owner, input_boundary, shell_input_boundary},
        gesture::{CleanupPermit, ContactBackend, ContactRelease, search_drag},
    };
    struct ReleaseShell;
    impl Shell for ReleaseShell {
        async fn exec(&self, command: &str, _: Duration) -> Result<Vec<u8>> {
            assert!(input_boundary().is_err(), "cleanup cannot grant ordinary input");
            assert!(shell_input_boundary("input tap 10 10").is_err());
            assert!(shell_input_boundary("input motionevent UP 99 99 2>&1").is_err());
            shell_input_boundary(command)?;
            assert_eq!(command, "input motionevent UP 10 10 2>&1");
            Ok(vec![])
        }
    }
    struct Contact {
        fence: ControlFence,
    }
    impl ContactBackend for Contact {
        fn contact<'a>(
            &'a mut self,
            _: bool,
            _: (f64, f64),
            _: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, std::result::Result<ictl_protocol::Delivery, ExecutionError>> {
            Box::pin(async move {
                self.fence.request_takeover().unwrap();
                Ok(ictl_protocol::Delivery::Unknown)
            })
        }
        fn release<'a>(
            &'a mut self,
            permit: CleanupPermit,
            point: (f64, f64),
        ) -> LocalFuture<'a, std::result::Result<(), ExecutionError>> {
            Box::pin(async move {
                ReleaseShell
                    .release_contact(permit, point, Duration::from_millis(500))
                    .await
                    .map_err(|_| ExecutionError::Backend("release failed".into()))?;
                Ok(())
            })
        }
    }
    run(async {
        let fence = ControlFence::default();
        let scope = InputScope::local(fence.lease(Owner::Actor).unwrap());
        let clock = RuntimeClock::default();
        let cx = ExecutionContext::new(&clock, CancelHandle::default(), Duration::from_secs(2));
        let r = scope.run(search_drag(&mut Contact { fence }, (10., 10.), (10., 100.), &cx)).await;
        assert_eq!(r.release, ContactRelease::Released);
    });
}

#[test]
fn p1a_android_foreign_cleanup_permit_never_reaches_shell() {
    use ictl_execution_core::{
        context::{ExecutionContext, ExecutionError, LocalFuture, RuntimeClock},
        control::InputScope,
        gesture::{CleanupPermit, ContactBackend, search_drag},
    };
    struct RecordingShell(std::rc::Rc<std::cell::Cell<u32>>);
    impl Shell for RecordingShell {
        async fn exec(&self, _: &str, _: Duration) -> Result<Vec<u8>> {
            self.0.set(self.0.get() + 1);
            anyhow::bail!("foreign scope")
        }
    }
    struct ForeignContact(std::rc::Rc<std::cell::Cell<u32>>);
    impl ContactBackend for ForeignContact {
        fn contact<'a>(
            &'a mut self,
            _: bool,
            _: (f64, f64),
            _: &'a ExecutionContext<'_>,
        ) -> LocalFuture<'a, std::result::Result<ictl_protocol::Delivery, ExecutionError>> {
            Box::pin(async { Ok(ictl_protocol::Delivery::Unknown) })
        }
        fn release<'a>(
            &'a mut self,
            permit: CleanupPermit,
            point: (f64, f64),
        ) -> LocalFuture<'a, std::result::Result<(), ExecutionError>> {
            Box::pin(async move {
                let shell = RecordingShell(self.0.clone());
                InputScope::read_only()
                    .run(shell.release_contact(permit, point, Duration::from_millis(500)))
                    .await
                    .map_err(|_| ExecutionError::ContextChanged)?;
                Ok(())
            })
        }
    }
    run(async {
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let clock = RuntimeClock::default();
        let cx = ExecutionContext::new(&clock, CancelHandle::default(), Duration::from_secs(2));
        search_drag(&mut ForeignContact(calls.clone()), (10., 10.), (10., 100.), &cx).await;
        assert_eq!(calls.get(), 0);
    });
}

#[test]
fn p1b_tap_uses_one_geometry_and_window_read_with_hyperos_and_cached_view() {
    for focus in [
        "mCurrentFocus=Window{42 u0 com.example/.Main}",
        "mCurrentFocus=null\nmFocusedApp=ActivityRecord{42 u0 com.example/.Main t42}",
        "",
    ] {
        run(async {
            let shell = FakeShell::default()
                .on("dumpsys window", focus)
                .on("dumpsys input", if focus.is_empty() { "" } else { PORTRAIT });
            let mut ex = AndroidExecutor::new("tap", shell, FakeImages::default());
            ex.set_execution_core_enabled(true);
            if focus.is_empty() {
                ex.view = Some(View::for_native(1080., 2400.));
            }
            let r = ex.handle(Request::Tap { x: 100., y: 100., count: 1 }).await;
            assert!(matches!(r, Response::Text { .. }), "{focus}: {r:?}");
            let calls = ran(&ex);
            assert_eq!(calls.iter().filter(|c| c.contains("dumpsys window")).count(), 1);
            assert_eq!(calls.iter().filter(|c| c.contains("dumpsys input")).count(), 1);
            assert!(!calls.iter().any(|c| c.contains("screencap")));
        });
    }
}

#[test]
fn p1b_before_send_gesture_does_not_quarantine() {
    struct BeforeShell(FakeShell);
    impl Shell for BeforeShell {
        async fn exec(&self, c: &str, t: Duration) -> Result<Vec<u8>> {
            if c.starts_with("input tap") {
                return Err(ictl_execution_core::context::ExecutionError::BeforeSend(Box::new(
                    ictl_execution_core::context::ExecutionError::ContextChanged,
                ))
                .into());
            }
            self.0.exec(c, t).await
        }
    }
    run(async {
        let mut ex = AndroidExecutor::new("before", BeforeShell(phone()), FakeImages::default());
        ex.set_execution_core_enabled(true);
        let r = serde_json::to_value(ex.handle(Request::Tap { x: 100., y: 100., count: 1 }).await).unwrap();
        assert_eq!(r["failure"]["delivery"], "not_sent", "{r}");
        assert!(matches!(ex.handle(Request::PressButton { button: "home".into() }).await, Response::Text { .. }));
        assert!(!ex.shell().0.ran.borrow().iter().any(|c| c.contains("motionevent")));
    });
}

#[test]
fn p1b_explicit_reconciliation_restores_legacy_input_after_unknown() {
    run(async {
        let cancel = CancelHandle::default();
        let mut ex = AndroidExecutor::new(
            "reconcile",
            GestureShell { phone: phone(), cancel: cancel.clone(), unknown: true, up_fails: true },
            FakeImages::default(),
        );
        ex.set_execution_core_enabled(true);
        ex.set_wait_cancel(cancel);
        ex.handle(Request::LongPress { x: 100., y: 100., seconds: 1. }).await;
        ex.set_execution_core_enabled(false);
        assert!(matches!(ex.handle(Request::PressButton { button: "home".into() }).await, Response::Error { .. }));
        ex.reconcile_input();
        assert!(matches!(ex.handle(Request::PressButton { button: "home".into() }).await, Response::Text { .. }));
    });
}

#[test]
fn p1b_text_connect_failure_is_not_sent_and_does_not_quarantine() {
    struct BeforeText(FakeShell);
    impl Shell for BeforeText {
        async fn exec(&self, c: &str, t: Duration) -> Result<Vec<u8>> {
            if c.starts_with("input text") {
                return Err(ictl_execution_core::context::ExecutionError::BeforeSend(Box::new(
                    ictl_execution_core::context::ExecutionError::ContextChanged,
                ))
                .into());
            }
            self.0.exec(c, t).await
        }
    }
    run(async {
        let cases: Value = serde_json::from_str(include_str!("../tests/fixtures/m2b.json")).unwrap();
        let shell = BeforeText(FakeShell {
            dumps: RefCell::new(vec![cases[0]["trees"][0].as_str().unwrap().into()].into()),
            ..phone()
        });
        let mut ex = AndroidExecutor::new("beforetext", shell, FakeImages::default());
        ex.set_execution_core_enabled(true);
        let r = serde_json::to_value(ex.handle(Request::TypeText { text: "abc".into(), submit: true }).await).unwrap();
        assert_eq!(r["failure"]["delivery"], "not_sent", "{r}");
        assert!(matches!(ex.handle(Request::PressButton { button: "home".into() }).await, Response::Text { .. }));
    });
}
