use super::*;
use std::collections::VecDeque;

struct Fake {
    backend: Backend,
    native: bool,
    attempt: Option<TextAttempt>,
    events: Vec<String>,
    errors: VecDeque<Option<Response>>,
}
impl Fake {
    fn new(backend: Backend) -> Self {
        Self { backend, native: false, attempt: None, events: vec![], errors: VecDeque::new() }
    }
    fn step(&mut self, event: String) -> Result<(), Response> {
        self.events.push(event);
        self.errors.pop_front().flatten().map_or(Ok(()), Err)
    }
}
impl HidText for Fake {
    async fn connect(&mut self) -> Result<(), Response> {
        self.step("connect".into())
    }
    async fn recheck(&mut self) -> Result<(), Response> {
        self.step("recheck".into())
    }
    async fn ascii(&mut self, payload: &str) -> Result<(), Response> {
        self.step(format!("ascii:{payload}"))
    }
    async fn paste(&mut self, text: &str) -> Result<(), Response> {
        self.step(format!("paste:{text}"))
    }
}
impl Routes for Fake {
    fn backend(&mut self) -> Backend {
        self.backend
    }
    fn native_available(&self) -> bool {
        self.native
    }
    fn hid_available(&self) -> bool {
        true
    }
    fn unavailable(&self) -> Response {
        Response::error("WDA unavailable; wait for recovery").with_failure(Delivery::NotSent, FailureStage::Preflight)
    }
    async fn wda(&mut self, _: &str, _: bool, _: bool) -> TextAttempt {
        self.events.push("wda".into());
        self.attempt.take().unwrap()
    }
    async fn native(&mut self, text: &str, submit: bool, replace: bool) -> Response {
        self.events.push(format!("native:{text}:{submit}:{replace}"));
        Response::text("native fixture receipt")
    }
    async fn hid(&mut self, text: &str, submit: bool) -> Response {
        hid_input(self, text, submit).await
    }
}
#[tokio::test]
async fn core_hid_ascii_and_paste_are_sent_but_never_readback_verified() {
    for (text, submit, sent) in [
        ("ASCII", false, "ascii:ASCII"),
        ("a", true, "ascii:a\n"),
        ("a\n", false, "ascii:a\n"),
        ("中文", true, "paste:中文"),
        ("中\n文", false, "paste:中\n文"),
    ] {
        let mut h = Fake::new(Backend::Hid);
        let r = execute(&mut h, text, submit, false).await;
        assert_eq!(h.events, ["connect", "recheck", sent]);
        let Response::Text { text: note, outcome: Some(outcome), .. } = r else { panic!("{r:?}") };
        assert_eq!(outcome.delivery, Some(Delivery::Sent));
        assert_eq!(outcome.field_verified, Some(false));
        if sent.starts_with("paste:") {
            assert!(note.contains("dtpasteboardd"));
            assert!(note.contains("45"));
            assert!(note.contains("未另按回车") || note.contains("No separate Return"));
        }
    }
    let mut h = Fake::new(Backend::Hid);
    let r = execute(&mut h, "replace", true, true).await;
    assert!(matches!(
        r,
        Response::Error { failure: Some(phone_use_protocol::ActionFailure { delivery: Delivery::NotSent, .. }), .. }
    ));
    assert!(h.events.is_empty(), "unreadable HID must not append in place of replacement");
}
#[tokio::test]
async fn core_hid_connect_failure_and_recheck_fence_send_no_text() {
    for step in 0..2 {
        let mut h = Fake::new(Backend::Hid);
        h.errors.extend((0..step).map(|_| None));
        h.errors.push_back(Some(
            Response::error("unavailable or revoked").with_failure(
                Delivery::NotSent,
                if step == 0 { FailureStage::Connect } else { FailureStage::Preflight },
            ),
        ));
        let req = Request::TypeText { text: "hi".into(), submit: false };
        let r = execute(&mut h, "hi", false, false).await;
        assert_eq!(r.delivery(&req), Delivery::NotSent);
        assert_eq!(h.events.len(), step + 1);
    }
}
#[tokio::test]
async fn core_wda_untouched_unavailable_falls_back_to_native_or_hid_only() {
    for native in [false, true] {
        for replace in [false, true] {
            let mut h = Fake::new(Backend::Wda);
            h.native = native;
            h.attempt = Some(TextAttempt {
                untouched_unavailable: true,
                response: Response::error("before input").with_failure(Delivery::NotSent, FailureStage::Connect),
            });
            execute(&mut h, "hello", true, replace).await;
            let expected: Vec<String> = if native {
                vec!["wda".into(), format!("native:hello:true:{replace}")]
            } else if replace {
                vec!["wda".into()]
            } else {
                vec!["wda".into(), "connect".into(), "recheck".into(), "ascii:hello\n".into()]
            };
            assert_eq!(h.events, expected);
        }
    }
}
#[tokio::test]
async fn core_wda_partial_clear_unknown_and_readback_failures_never_fall_back() {
    for native in [false, true] {
        for (delivery, stage) in [
            (Delivery::Unknown, FailureStage::Send),
            (Delivery::Sent, FailureStage::Readback),
            (Delivery::NotSent, FailureStage::Readback),
        ] {
            let mut h = Fake::new(Backend::Wda);
            h.native = native;
            h.attempt = Some(TextAttempt {
                untouched_unavailable: false,
                response: Response::error("no retry").with_failure(delivery, stage),
            });
            let req = Request::ReplaceText { text: "hello".into(), submit: true };
            let r = execute(&mut h, "hello", true, true).await;
            assert_eq!(r.delivery(&req), delivery);
            assert_eq!(h.events, ["wda"]);
        }
    }
}
