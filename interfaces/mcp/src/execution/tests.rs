use std::{collections::VecDeque, sync::Mutex};

use super::*;

#[derive(Default)]
struct State {
    responses: VecDeque<Response>,
    sent: Vec<(Request, Option<String>)>,
    deliveries: Vec<Delivery>,
    cancelled: bool,
    controlled_udid: Option<&'static str>,
}

#[derive(Default)]
struct FakeBackend {
    state: Mutex<State>,
    cancel_after: Option<usize>,
    reject_buttons: bool,
    switch_after: Option<usize>,
}

impl FakeBackend {
    fn new(responses: impl IntoIterator<Item = Response>) -> Self {
        Self {
            state: Mutex::new(State { responses: responses.into_iter().collect(), ..Default::default() }),
            ..Default::default()
        }
    }
}

impl ToolBackend for FakeBackend {
    async fn execute(&self, req: Request, cx: &CallCx<'_>) -> Response {
        let mut state = self.state.lock().unwrap();
        if state.cancelled {
            return Response::error("cancelled").with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        state.sent.push((req, cx.udid.map(str::to_owned)));
        if let Some(current) = state.controlled_udid
            && cx.udid.is_some_and(|expected| expected != current)
        {
            return Response::error("controlled device changed")
                .with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        let response = state.responses.pop_front().expect("unexpected request");
        state.cancelled = self.cancel_after == Some(state.sent.len());
        if self.switch_after == Some(state.sent.len()) {
            state.controlled_udid = Some("phone-B");
        }
        response
    }

    fn validate(&self, req: &Request) -> Result<(), String> {
        if self.reject_buttons && matches!(req, Request::PressButton { .. }) {
            Err("unsupported button".into())
        } else {
            Ok(())
        }
    }

    async fn cancelled(&self) -> &'static str {
        if self.state.lock().unwrap().cancelled { "cancelled" } else { std::future::pending().await }
    }

    fn batch_finished(&self, deliveries: &[Delivery]) {
        self.state.lock().unwrap().deliveries = deliveries.to_vec();
    }
}

fn steps(value: Value) -> Vec<Step> {
    batch_steps(json!({"steps":value}).as_object().unwrap()).unwrap()
}

fn opts(then: Then) -> ThenOpts {
    ThenOpts { then, settle_ms: 0, settle_auto: false }
}

fn cx() -> CallCx<'static> {
    CallCx { udid: Some("phone-A"), alert_checks: false }
}

fn text(result: &CallToolResult) -> String {
    result.content.iter().filter_map(|block| block.as_text().map(|t| t.text.as_str())).collect::<Vec<_>>().join("\n")
}

fn taps() -> Vec<Step> {
    steps(json!([
        {"tool":"phone_tap","x":1,"y":2},
        {"tool":"phone_tap","x":3,"y":4},
        {"tool":"phone_tap","x":5,"y":6}
    ]))
}

#[tokio::test]
async fn local_batch_without_a_controlled_device_fails_closed_before_any_step_or_readback() {
    for udid in [None, Some("")] {
        for then in [Then::None, Then::Elements(String::new()), Then::Screenshot(None)] {
            let backend = FakeBackend::default();
            let steps = steps(json!([
                {"tool":"wait","seconds":0},
                {"tool":"phone_tap","x":1,"y":2},
                {"tool":"phone_type_text","text":"must not type"}
            ]));
            let result =
                execute_batch(&backend, steps, opts(then), BatchOptions::LOCAL, &CallCx { udid, alert_checks: true })
                    .await;
            assert_eq!(result.is_error, Some(true));
            assert_eq!(
                text(&result),
                phone_use_l10n::tr!(
                    "无法确认当前控制的设备，批量操作未执行",
                    "Could not confirm the controlled device; batch not run"
                )
            );
            let data = result.structured_content.unwrap();
            assert_eq!(data["delivery"], "not_sent");
            assert_eq!(data["stage"], "preflight");
            let state = backend.state.lock().unwrap();
            assert!(state.sent.is_empty());
            assert_eq!(state.deliveries, [Delivery::NotSent; 3]);
        }
    }
}

#[tokio::test]
async fn local_batch_pins_both_elements_and_screenshot_readbacks_to_the_input_device() {
    for then in [Then::Elements(String::new()), Then::Screenshot(None)] {
        let screen = match &then {
            Then::Elements(_) => Response::text("phone-A elements"),
            Then::Screenshot(_) => Response::Image {
                jpeg_base64: "phone-A image".into(),
                caption: "phone-A screen".into(),
                geometry: None,
            },
            Then::None => unreachable!(),
        };
        let backend = FakeBackend::new([Response::text("tapped"), Response::text("settled"), screen]);
        let steps = steps(json!([{"tool":"phone_tap","x":1,"y":2}]));
        let result = execute_batch(&backend, steps, opts(then), BatchOptions::LOCAL, &cx()).await;
        assert_ne!(result.is_error, Some(true));
        let state = backend.state.lock().unwrap();
        assert_eq!(state.sent.len(), 3);
        assert!(matches!(state.sent[1].0, Request::Settle { .. }));
        assert!(matches!(state.sent[2].0, Request::ListElements { .. } | Request::Screenshot { .. }));
        assert!(state.sent.iter().all(|(_, id)| id.as_deref() == Some("phone-A")));
    }
}

#[tokio::test]
async fn switching_devices_mid_batch_cannot_return_the_other_devices_elements_or_screenshot() {
    for then in [Then::Elements(String::new()), Then::Screenshot(None)] {
        let backend = FakeBackend { switch_after: Some(1), ..FakeBackend::new([Response::text("tapped")]) };
        let steps = steps(json!([
            {"tool":"phone_tap","x":1,"y":2},
            {"tool":"phone_tap","x":3,"y":4}
        ]));
        let result = execute_batch(&backend, steps, opts(then), BatchOptions::LOCAL, &cx()).await;
        assert_eq!(result.is_error, Some(true));
        assert!(text(&result).contains("controlled device changed"));
        assert!(result.content.iter().all(|block| block.as_image().is_none()));
        let state = backend.state.lock().unwrap();
        assert_eq!(state.controlled_udid, Some("phone-B"));
        assert_eq!(state.sent.len(), 4); // input, rejected input, rejected settle, rejected screen readback
        assert!(matches!(state.sent[3].0, Request::ListElements { .. } | Request::Screenshot { .. }));
        assert!(state.sent.iter().all(|(_, id)| id.as_deref() == Some("phone-A")));
        assert_eq!(state.deliveries, [Delivery::Sent, Delivery::NotSent]);
    }
}

#[tokio::test]
async fn error_stops_both_profiles_and_marks_the_suffix_not_sent() {
    for options in [BatchOptions::LOCAL, BatchOptions::GATEWAY] {
        let backend = FakeBackend::new([
            Response::text("tapped"),
            Response::error("disconnected").with_failure(Delivery::Unknown, FailureStage::Reply),
        ]);
        let result = execute_batch(&backend, taps(), opts(Then::None), options, &cx()).await;
        assert_eq!(result.is_error, Some(true));
        assert_eq!(result.structured_content.as_ref().unwrap()["delivery"], "unknown");
        assert_eq!(result.structured_content.as_ref().unwrap()["stage"], "reply");
        let state = backend.state.lock().unwrap();
        assert_eq!(state.sent.len(), 2);
        assert!(state.sent.iter().all(|(_, id)| id.as_deref() == Some("phone-A")));
        assert_eq!(state.deliveries, [Delivery::Sent, Delivery::Unknown, Delivery::NotSent]);
        assert!(state.responses.is_empty());
        let expected = if options.local_wording {
            phone_use_l10n::tr!(
                "1. phone_tap → tapped\n2. phone_tap → 出错:disconnected\n第 2 步出错,后面 1 步没有执行",
                "1. phone_tap → tapped\n2. phone_tap → error: disconnected\nStep 2 failed, the remaining 1 step(s) didn't run"
            )
        } else {
            "1. phone_tap: tapped\n2. phone_tap failed: disconnected"
        };
        assert_eq!(text(&result), expected);
    }
}

#[tokio::test]
async fn tap_element_miss_stops_both_profiles_without_sending_the_rest() {
    for options in [BatchOptions::LOCAL, BatchOptions::GATEWAY] {
        let backend = FakeBackend::new([Response::text_with(
            "no match",
            protocol::Outcome { tapped_nothing: true, ..Default::default() },
        )]);
        let steps = steps(json!([
            {"tool":"iphone_tap_element","text":"absent"},
            {"tool":"phone_type_text","text":"must not type"},
            {"tool":"wait","seconds":0}
        ]));
        let result = execute_batch(&backend, steps, opts(Then::None), options, &cx()).await;
        assert_eq!(result.is_error, Some(true));
        assert_eq!(result.structured_content.unwrap()["delivery"], "not_sent");
        let state = backend.state.lock().unwrap();
        assert_eq!(state.sent.len(), 1);
        assert_eq!(state.deliveries, [Delivery::NotSent; 3]);
    }
}

#[tokio::test]
async fn cancellation_between_requests_sends_no_more_inputs() {
    for options in [BatchOptions::LOCAL, BatchOptions::GATEWAY] {
        let backend = FakeBackend { cancel_after: Some(1), ..FakeBackend::new([Response::text("tapped")]) };
        let result = execute_batch(&backend, taps(), opts(Then::None), options, &cx()).await;
        assert_eq!(result.is_error, Some(true));
        assert!(text(&result).contains("cancelled"));
        let state = backend.state.lock().unwrap();
        assert_eq!(state.sent.len(), 1);
        assert_eq!(state.deliveries, [Delivery::Sent, Delivery::NotSent, Delivery::NotSent]);
        assert_eq!(result.structured_content.unwrap()["delivery"], "sent");
    }
}

#[tokio::test]
async fn cancellation_during_a_wait_stops_the_suffix() {
    let backend = FakeBackend { cancel_after: Some(1), ..FakeBackend::new([Response::text("tapped")]) };
    let steps = steps(json!([
        {"tool":"phone_tap","x":1,"y":2},
        {"tool":"wait","seconds":5},
        {"tool":"phone_tap","x":3,"y":4}
    ]));
    let result = execute_batch(&backend, steps, opts(Then::None), BatchOptions::GATEWAY, &cx()).await;
    assert_eq!(text(&result), "1. phone_tap: tapped\n2. wait: cancelled");
    assert_eq!(result.is_error, Some(true));
    let state = backend.state.lock().unwrap();
    assert_eq!(state.sent.len(), 1);
    assert_eq!(state.deliveries, [Delivery::Sent, Delivery::NotSent, Delivery::NotSent]);
}

#[tokio::test]
async fn mixed_alias_steps_execute_and_report_canonical_names() {
    let backend = FakeBackend::new([Response::text("tapped"), Response::text("typed")]);
    let steps = steps(json!([
        {"tool":"iphone_tap","x":1,"y":2},
        {"tool":"phone_type_text","text":"hello"},
        {"tool":"wait","seconds":0}
    ]));
    let result = execute_batch(&backend, steps, opts(Then::None), BatchOptions::GATEWAY, &cx()).await;
    assert_eq!(text(&result), "1. phone_tap: tapped\n2. phone_type_text: typed\n3. waited 0.0s");
    assert_ne!(result.is_error, Some(true));
    let state = backend.state.lock().unwrap();
    assert!(matches!(&state.sent[0].0, Request::Tap { .. }));
    assert!(matches!(&state.sent[1].0, Request::TypeText { text, .. } if text == "hello"));
    assert_eq!(state.deliveries, [Delivery::Sent, Delivery::Sent, Delivery::NotSent]);
}

#[tokio::test]
async fn backend_validation_checks_the_entire_batch_before_sending() {
    let backend = FakeBackend { reject_buttons: true, ..Default::default() };
    let steps = steps(json!([
        {"tool":"phone_tap","x":1,"y":2},
        {"tool":"phone_press_button","button":"home"}
    ]));
    let result = execute_batch(&backend, steps, opts(Then::None), BatchOptions::GATEWAY, &cx()).await;
    assert_eq!(text(&result), "Step 2: unsupported button");
    assert_eq!(result.is_error, Some(true));
    let state = backend.state.lock().unwrap();
    assert!(state.sent.is_empty());
    assert_eq!(state.deliveries, [Delivery::NotSent; 2]);
}

#[tokio::test]
async fn only_gateway_stops_on_a_tap_miss_outcome_from_another_tool() {
    for options in [BatchOptions::LOCAL, BatchOptions::GATEWAY] {
        let backend = FakeBackend::new([
            Response::text_with("nothing", protocol::Outcome { tapped_nothing: true, ..Default::default() }),
            Response::text("tapped"),
            Response::text("tapped"),
        ]);
        let result = execute_batch(&backend, taps(), opts(Then::None), options, &cx()).await;
        assert_eq!(result.is_error == Some(true), !options.tap_element_miss_only);
        assert_eq!(backend.state.lock().unwrap().sent.len(), if options.tap_element_miss_only { 3 } else { 1 });
    }
}

#[tokio::test]
async fn alert_checks_keep_the_legacy_wait_button_error_and_image_rules() {
    for options in [BatchOptions::LOCAL, BatchOptions::GATEWAY] {
        for scenario in ["wait", "button", "error", "miss", "image"] {
            let (steps, mut responses, local_check, remote_check) = match scenario {
                "wait" => (steps(json!([{"tool":"wait","seconds":0}])), vec![], false, true),
                "button" => (
                    steps(json!([{"tool":"phone_press_button","button":"home"}])),
                    vec![Response::text("pressed")],
                    false,
                    true,
                ),
                "error" => (taps(), vec![Response::error("failed")], true, false),
                "miss" => (
                    steps(json!([{"tool":"phone_tap_element","text":"absent"}])),
                    vec![Response::text_with(
                        "no match",
                        protocol::Outcome { tapped_nothing: true, ..Default::default() },
                    )],
                    false,
                    false,
                ),
                "image" => (
                    steps(json!([{"tool":"phone_tap","x":1,"y":2},{"tool":"phone_tap","x":3,"y":4}])),
                    vec![
                        Response::text_with("tapped", protocol::Outcome { alert_reported: true, ..Default::default() }),
                        Response::Image {
                            jpeg_base64: "unused".into(),
                            caption: "caption only".into(),
                            geometry: None,
                        },
                    ],
                    false,
                    true,
                ),
                _ => unreachable!(),
            };
            let check = if options.action_alert_checks { local_check } else { remote_check };
            if check {
                responses.push(Response::text("alert checked"));
            }
            let backend = FakeBackend::new(responses);
            let result =
                execute_batch(&backend, steps, opts(Then::None), options, &CallCx { alert_checks: true, ..cx() }).await;
            let state = backend.state.lock().unwrap();
            assert_eq!(state.sent.iter().any(|(req, _)| matches!(req, Request::AlertCheck)), check, "{scenario}");
            assert!(state.responses.is_empty(), "{scenario}");
            // A primary batch image contributes only its caption; final `then` images are composed separately.
            assert!(result.content.iter().all(|block| block.as_image().is_none()));
        }
    }
}

#[tokio::test]
async fn dropping_a_local_style_batch_during_wait_records_the_unsent_suffix() {
    struct WaitingBackend {
        inner: FakeBackend,
        waiting: tokio::sync::Notify,
    }
    impl ToolBackend for WaitingBackend {
        async fn execute(&self, req: Request, cx: &CallCx<'_>) -> Response {
            self.inner.execute(req, cx).await
        }
        async fn cancelled(&self) -> &'static str {
            self.waiting.notify_one();
            std::future::pending().await
        }
        fn batch_finished(&self, deliveries: &[Delivery]) {
            self.inner.batch_finished(deliveries);
        }
    }
    let backend = WaitingBackend { inner: FakeBackend::new([Response::text("tapped")]), waiting: Default::default() };
    let steps = steps(json!([
        {"tool":"phone_tap","x":1,"y":2},
        {"tool":"wait","seconds":5},
        {"tool":"phone_tap","x":3,"y":4}
    ]));
    let cx = cx();
    let call = execute_batch(&backend, steps, opts(Then::None), BatchOptions::LOCAL, &cx);
    {
        tokio::pin!(call);
        tokio::select! {
            _ = &mut call => panic!("batch should be waiting"),
            _ = backend.waiting.notified() => {},
        }
    }
    let state = backend.inner.state.lock().unwrap();
    assert_eq!(state.sent.len(), 1);
    assert_eq!(state.deliveries, [Delivery::Sent, Delivery::NotSent, Delivery::NotSent]);
}

#[tokio::test]
async fn failure_followups_keep_each_profiles_settle_and_combined_image_behavior() {
    for options in [BatchOptions::LOCAL, BatchOptions::GATEWAY] {
        let mut responses = vec![Response::error("failed").with_failure(Delivery::NotSent, FailureStage::Preflight)];
        if options.settle_after_failure {
            responses.push(Response::text("settled"));
        }
        responses.push(Response::Image { jpeg_base64: "image".into(), caption: "screen".into(), geometry: None });
        let backend = FakeBackend::new(responses);
        let result = execute_batch(&backend, taps(), opts(Then::Screenshot(None)), options, &cx()).await;
        assert_eq!(result.is_error, Some(true));
        assert_eq!(result.content.len(), 3);
        assert!(result.content[1].as_image().is_some());
        assert!(text(&result).ends_with("screen"));
        let state = backend.state.lock().unwrap();
        assert_eq!(state.sent.len(), if options.settle_after_failure { 3 } else { 2 });
        assert!(matches!(state.sent.last().unwrap().0, Request::Screenshot { .. }));
        let expected = if options.require_device_guard { Some("phone-A") } else { None };
        assert!(state.sent[1..].iter().all(|(_, id)| id.as_deref() == expected));
        assert_eq!(state.deliveries, [Delivery::NotSent; 3]);
    }
}

#[tokio::test]
async fn single_request_keeps_the_same_device_for_primary_and_readbacks() {
    let backend = FakeBackend::new([
        Response::text("tapped"),
        Response::text("settled"),
        Response::Image { jpeg_base64: "image".into(), caption: "screen".into(), geometry: None },
    ]);
    let result =
        execute_request(&backend, &Request::Tap { x: 1., y: 2., count: 1 }, opts(Then::Screenshot(None)), &cx()).await;
    assert_eq!(result.content.len(), 3);
    let data = result.structured_content.unwrap();
    assert_eq!(data["delivery"], "sent");
    assert_eq!(data["readback"]["screen"], "ok");
    let state = backend.state.lock().unwrap();
    assert_eq!(state.sent.len(), 3);
    assert!(state.sent.iter().all(|(_, id)| id.as_deref() == Some("phone-A")));
}
