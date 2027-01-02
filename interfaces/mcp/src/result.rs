use super::*;

/// tap_element 的结果是不是「没点到」（没找到、index 超出匹配个数、或整个被别的东西盖住）
pub fn tap_missed(outcome: Option<protocol::Outcome>) -> bool {
    outcome.is_some_and(|o| o.tapped_nothing)
}

/// 不带 then 的操作做完后要不要查系统弹窗（弹窗挡着时操作都落在弹窗上，WDA 照样报成功）。
/// 按键自己处理（Home 先查弹窗；锁屏后不用查），结束 App 后前台是主屏，不会冒出新弹窗
/// Every variant is listed (no `_`), so a new request type has to be decided here
pub fn wants_alert_check(req: &Request) -> bool {
    match req {
        Request::Tap { .. }
        | Request::TapSequence { .. }
        | Request::TapElement { .. }
        | Request::LongPress { .. }
        | Request::Swipe { .. }
        | Request::TypeText { .. }
        | Request::ReplaceText { .. }
        | Request::LaunchApp { .. }
        | Request::OpenUrl { .. } => true,
        // 按键见 PressButton 自己的弹窗处理；切换设备后新设备的 WDA 还没起来，查不了弹窗；
        // 安装、卸载、Web Inspector 不碰屏幕（Web Inspector 也不该为它排队等设备锁）
        // the web viewer's finger isn't an MCP tool; the person watching sees any alert
        Request::PressButton { .. }
        | Request::AndroidUnlock { .. }
        | Request::Touch { .. }
        | Request::TerminateApp { .. }
        | Request::SelectDevice { .. }
        | Request::InstallApp { .. }
        | Request::UninstallApp { .. }
        | Request::WebEval { .. }
        | Request::Status
        | Request::ScreenStream
        | Request::MjpegStream
        | Request::Observe { .. }
        | Request::Screenshot { .. }
        | Request::ScrollCollect(_)
        | Request::ListElements { .. }
        | Request::ListApps { .. }
        | Request::Settle { .. }
        | Request::AlertCheck
        | Request::WaitFor { .. }
        | Request::WaitForDisappearance { .. }
        | Request::Daemon
        | Request::Doctor
        | Request::WifiPair { .. }
        | Request::WifiIosPair { .. }
        | Request::WifiIosPin { .. }
        | Request::WifiIosList
        | Request::WifiPairQr { .. }
        | Request::WifiConnect { .. }
        | Request::WifiDisconnect { .. }
        | Request::WifiEnable { .. }
        | Request::WifiList
        | Request::Resign { .. }
        | Request::UnlockReset
        | Request::UnlockResetDevice { .. }
        | Request::SetupStep { .. }
        | Request::WdaForward { .. }
        | Request::PinCurrent { .. }
        | Request::ListDevices
        | Request::AppLogs { .. }
        | Request::CrashReports { .. }
        | Request::WebTargets
        // tasks: not tools, nothing on the screen
        | Request::TaskOpen { .. }
        | Request::TaskEvents { .. }
        | Request::TaskList
        | Request::TaskControl { .. }
        | Request::TaskAgent
        | Request::TaskCheck
        | Request::TaskStep { .. }
        | Request::TaskStepDone { .. }
        | Request::TaskConfirm { .. }
        | Request::TaskNote { .. }
        | Request::TaskFinish { .. } => false,
    }
}

pub(crate) fn with_element_data(mut result: CallToolResult, data: Option<protocol::Data>) -> CallToolResult {
    if let Some(data) = data {
        result.structured_content = serde_json::to_value(data).ok();
    }
    result
}

/// 守护进程响应 → MCP 结果。错误走工具错误（is_error），文字原样给客户端
pub fn to_result(r: Response) -> CallToolResult {
    let facts = protocol::DeliveryFacts::from_response(&r);
    match r {
        Response::Text { mut text, data, outcome } => {
            if let Some(protocol::Data::Status(status)) = &data
                && let Some(transport) = status.transport
            {
                text.push('\n');
                text.push_str(&transport.describe_via(status.endpoint.as_deref(), status.via.as_deref()));
            }
            let mut result = with_element_data(CallToolResult::success(vec![ContentBlock::text(text)]), data);
            if outcome.is_some_and(|o| o.system_fixed_hold) {
                result.structured_content.get_or_insert_with(|| json!({}))["system_fixed_hold"] = json!(true);
            }
            if let Some(side) = outcome.and_then(|o| o.side_effect_delivery) {
                result.structured_content.get_or_insert_with(|| json!({}))["side_effect_delivery"] = json!(side);
            }
            if let Some(delivery) = facts.primary {
                result.structured_content.get_or_insert_with(|| json!({}))["delivery"] = json!(delivery);
            }
            if let Some(settle) = outcome.and_then(|o| o.settle) {
                result.structured_content.get_or_insert_with(|| json!({}))["settle"] = json!(settle);
            }
            result
        }
        Response::Image { jpeg_base64, caption, geometry } => {
            let mut result = CallToolResult::success(vec![
                ContentBlock::image(jpeg_base64, "image/jpeg"),
                ContentBlock::text(caption),
            ]);
            if let Some(g) = geometry {
                result.structured_content = Some(json!({
                    "type": "screenshot",
                    "width": g.width,
                    "height": g.height,
                    "point_width": g.point_width,
                    "point_height": g.point_height,
                    "region": g.region,
                    "coordinate_scale": g.coordinate_scale,
                }));
            }
            result
        }
        Response::Error { message, failure, error, .. } => {
            let mut result = CallToolResult::error(vec![ContentBlock::text(message)]);
            if let Some(failure) = failure {
                result.structured_content = Some(json!({
                    "delivery": failure.delivery, "stage": failure.stage,
                    "readback": {"settle": "not_requested", "screen": "not_requested"},
                }));
            }
            if let Some(error) = error {
                result.structured_content.get_or_insert_with(|| json!({}))["error"] = json!(error);
            }
            result
        }
    }
}

/// Tools that expose delivery of their primary tap, gesture, or text input.
pub fn reports_input(name: &str) -> bool {
    matches!(
        canonical_tool_name(name).unwrap_or(name),
        "phone_tap"
            | "phone_tap_element"
            | "phone_type_text"
            | "phone_swipe"
            | "phone_long_press"
            | "phone_press_button"
            | "phone_launch_app"
            | "phone_terminate_app"
            | "phone_open_url"
            | "phone_scroll_collect"
            | "phone_batch"
    )
}

pub(crate) fn input_error(
    message: impl Into<String>,
    name: &str,
    delivery: Delivery,
    stage: Option<FailureStage>,
) -> CallToolResult {
    let mut message = message.into();
    let stage =
        if canonical_tool_name(name) == Some("phone_select_device") { Some(FailureStage::Preflight) } else { stage };
    let delivery = if reports_input(name) { delivery } else { Delivery::NotSent };
    if delivery == Delivery::Unknown {
        message += phone_use_l10n::tr!(
            "。输入可能已送达，请先查看屏幕再决定下一步。",
            ". Input may have reached the phone. Inspect the screen before retrying."
        );
    }
    let mut result = to_result(Response::error(message));
    result.structured_content =
        Some(json!({"delivery": delivery, "readback": {"screen": "not_requested", "settle": "not_requested"}}));
    if let Some(stage) = stage {
        result.structured_content.as_mut().unwrap()["stage"] = json!(stage);
    }
    result
}

pub fn add_delivery_hint(message: &mut String, delivery: Delivery) {
    let lower = message.to_ascii_lowercase();
    let already_guided =
        ["inspect the screen", "take a screenshot", "check with a screenshot", "查看屏幕", "截图确认", "截图看看"]
            .iter()
            .any(|hint| lower.contains(hint));
    message.truncate(message.trim_end().trim_end_matches(['.', '。']).len());
    message.push_str(match delivery {
        Delivery::NotSent => phone_use_l10n::tr!("。目标输入未发出。", ". The requested input was not sent."),
        Delivery::Unknown => phone_use_l10n::tr!("。输入可能已送达。", ". Input may have reached the phone."),
        Delivery::Sent => phone_use_l10n::tr!("。输入已发出。", ". Input was sent."),
    });
    if !already_guided && delivery != Delivery::NotSent {
        message.push_str(phone_use_l10n::tr!("请先查看屏幕再决定下一步。", " Inspect the screen before retrying."));
    }
}

pub struct InputResult<'a> {
    pub delivery: Delivery,
    pub stage: Option<FailureStage>,
    pub field: Option<&'static str>,
    pub udid: Option<&'a str>,
}

/// The response contract shared by the daemon-backed server and the browser gateway.
/// `alert_checks` reflects whether the device provides iOS alert checks.
pub async fn finish_response<F, Fut>(
    req: &Request,
    resp: Response,
    opts: ThenOpts,
    alert_checks: bool,
    udid: Option<&str>,
    call: F,
) -> CallToolResult
where
    F: FnMut(Request) -> Fut,
    Fut: std::future::Future<Output = Response>,
{
    // Selection is host administration, never input/readback (also for legacy daemons).
    let resp = if matches!(req, Request::SelectDevice { .. }) { resp.with_select_device_failure() } else { resp };
    if matches!(req, Request::SelectDevice { .. } | Request::ScrollCollect(_)) || !req.is_device_action() {
        let delivery = resp.delivery(req);
        let mut result = to_result(resp);
        result.structured_content.get_or_insert_with(|| json!({}))["delivery"] = json!(delivery);
        return result;
    }
    let input = (req.reports_delivery() || resp.failure_stage().is_some()).then(|| InputResult {
        delivery: resp.delivery(req),
        stage: resp.failure_stage(),
        field: resp.field_readback(req),
        udid,
    });
    let execution_error = match &resp {
        Response::Error { error, .. } => error.clone(),
        _ => None,
    };
    let primary_side = match &resp {
        Response::Text { outcome, .. } => outcome.and_then(|o| o.side_effect_delivery),
        Response::Error { error, .. } => error.as_ref().and_then(|e| e.side_effect_delivery),
        _ => None,
    };
    let system_fixed_hold = matches!(&resp, Response::Text {outcome:Some(outcome),..} if outcome.system_fixed_hold);
    let primary_settle = match &resp {
        Response::Text { outcome, .. } => outcome.and_then(|o| o.settle),
        _ => None,
    };
    let (text, failed, check, settle, data) = match resp {
        Response::Text { text, outcome, data } => (
            text,
            false,
            alert_checks && wants_alert_check(req) && !outcome.is_some_and(|o| o.alert_reported),
            !tap_missed(outcome),
            data,
        ),
        Response::Error { mut message, .. } => {
            if let Some(input) = &input {
                add_delivery_hint(&mut message, input.delivery);
            }
            (message, true, false, false, None)
        }
        other => return to_result(other),
    };
    let mut result = finish_action(text, failed, opts, check, settle, input, data, call).await;
    if system_fixed_hold {
        result.structured_content.get_or_insert_with(|| json!({}))["system_fixed_hold"] = json!(true);
    }
    if let Some(settle) = primary_settle {
        result.structured_content.get_or_insert_with(|| json!({}))["settle"] = json!(settle);
    }
    if let Some(side) = primary_side {
        result.structured_content.get_or_insert_with(|| json!({}))["side_effect_delivery"] = json!(side);
    }
    if let Some(error) = execution_error {
        result.structured_content.get_or_insert_with(|| json!({}))["error"] = json!(error);
    }
    result
}

/// Assemble action delivery, data and optional observations for local and remote MCP clients.
#[allow(clippy::too_many_arguments)]
pub async fn finish_action<F, Fut>(
    mut text: String,
    failed: bool,
    opts: ThenOpts,
    alert_check: bool,
    settle: bool,
    input: Option<InputResult<'_>>,
    primary_data: Option<protocol::Data>,
    mut call: F,
) -> CallToolResult
where
    F: FnMut(Request) -> Fut,
    Fut: std::future::Future<Output = Response>,
{
    let mut elements = primary_data;
    let mut readback = json!({"settle": "not_requested", "screen": "not_requested"});
    let mut image = None;
    if opts.then == Then::None {
        if alert_check {
            match call(Request::AlertCheck).await {
                Response::Text { text: t, .. } => {
                    text += &t;
                    readback["alert"] = "ok".into();
                }
                Response::Error { message, .. } if input.is_some() => {
                    text += &phone_use_l10n::trf!("\n(检查弹窗失败:{message})", "\n(alert check failed: {message})");
                    readback["alert"] = "failed".into();
                }
                _ => readback["alert"] = "failed".into(),
            }
        }
    } else {
        if settle {
            match call(Request::Settle {
                max_ms: opts.settle_ms,
                automatic: opts.settle_auto,
                scope: Some(if matches!(opts.then, Then::Elements(_)) {
                    protocol::SettleScope::Tree
                } else {
                    protocol::SettleScope::Pixels
                }),
            })
            .await
            {
                Response::Text { text: t, outcome, .. } => {
                    text += &format!("\n{t}");
                    readback["settle"] = "ok".into();
                    if let Some(settle) = outcome.and_then(|o| o.settle) {
                        readback["settle_evidence"] = json!(settle);
                    }
                }
                Response::Error { message, .. } => {
                    text += &phone_use_l10n::trf!(
                        "\n(等界面稳定失败:{message})",
                        "\n(waiting for the screen to settle failed: {message})"
                    );
                    readback["settle"] = "failed".into();
                }
                _ => readback["settle"] = "failed".into(),
            }
        }
        let read = match opts.then {
            Then::Elements(filter) => {
                Request::ListElements { filter, limit: THEN_LIMIT, max_age_ms: THEN_SETTLE_MS, keep_locked: false }
            }
            Then::Screenshot(region) => Request::Screenshot { region },
            Then::None => unreachable!(),
        };
        let screen = match call(read.clone()).await {
            Response::Text { text: t, data, .. } if matches!(read, Request::ListElements { .. }) => {
                elements = data;
                text += &phone_use_l10n::trf!("\n--- 操作后的界面 ---\n{t}", "\n--- Screen after the action ---\n{t}");
                "ok"
            }
            Response::Image { jpeg_base64, caption, geometry } if matches!(read, Request::Screenshot { .. }) => {
                image = Some((jpeg_base64, caption, geometry));
                "ok"
            }
            Response::Error { message, .. } => {
                text += &phone_use_l10n::trf!("\n(读界面失败:{message})", "\n(reading the screen failed: {message})");
                "failed"
            }
            _ => {
                text += phone_use_l10n::tr!("\n(未收到请求的界面)", "\n(The requested screen was not returned.)");
                "failed"
            }
        };
        readback["screen"] = screen.into();
    }
    let read_failed = readback.as_object().unwrap().values().any(|v| v == "failed");
    if input.is_some() && read_failed && !failed {
        text += phone_use_l10n::tr!(
            "\n请单独读取屏幕确认结果，避免重复之前的输入。",
            "\nRead the screen separately before repeating any input."
        );
    }
    let mut blocks = vec![ContentBlock::text(text)];
    let mut image_geometry = None;
    if let Some((jpeg, caption, geometry)) = image {
        blocks.push(ContentBlock::image(jpeg, "image/jpeg"));
        blocks.push(ContentBlock::text(caption));
        image_geometry = geometry;
    }
    let mut result = if failed { CallToolResult::error(blocks) } else { CallToolResult::success(blocks) };
    result = with_element_data(result, elements);
    if let Some(g) = image_geometry {
        let data = result.structured_content.get_or_insert_with(|| json!({}));
        data["screenshot"] = json!(g);
    }
    if let Some(input) = input {
        let data = result.structured_content.get_or_insert_with(|| json!({}));
        data["delivery"] = json!(input.delivery);
        data["readback"] = readback;
        if let Some(field) = input.field {
            data["readback"]["field"] = field.into();
        }
        if let Some(stage) = input.stage.or_else(|| (read_failed && !failed).then_some(FailureStage::Readback)) {
            data["stage"] = json!(stage);
        }
    }
    result
}

/// Delivery of the executed prefix, including a failed step; waits alone send no input.
pub struct BatchDelivery {
    delivery: Delivery,
    stage: Option<FailureStage>,
}
impl Default for BatchDelivery {
    fn default() -> Self {
        Self { delivery: Delivery::NotSent, stage: None }
    }
}
impl BatchDelivery {
    pub fn record(&mut self, req: &Request, response: &Response) {
        self.delivery = match (self.delivery, response.delivery(req)) {
            (Delivery::Unknown, _) | (_, Delivery::Unknown) => Delivery::Unknown,
            (Delivery::Sent, _) | (_, Delivery::Sent) => Delivery::Sent,
            _ => Delivery::NotSent,
        };
        if let Some(stage) = response.failure_stage() {
            self.stage = Some(stage);
        }
    }
    pub fn finish(self, mut result: CallToolResult) -> CallToolResult {
        let data = result.structured_content.get_or_insert_with(|| json!({}));
        data["delivery"] = json!(self.delivery);
        if let Some(stage) = self.stage {
            data["stage"] = json!(stage);
        }
        result
    }
}

/// Append correlation and delivery without replacing existing structured result fields.
pub fn with_execution_result(
    mut result: CallToolResult,
    trace: &protocol::TraceContext,
    code: Option<protocol::ErrorCode>,
) -> CallToolResult {
    let data = result.structured_content.get_or_insert_with(|| json!({}));
    if !data.is_object() {
        return result;
    }
    data["operationId"] = json!(trace.operation_id);
    data["trace"] = json!(trace);
    // A read/tool success is not evidence that input was delivered.
    let delivery =
        data.get("delivery").cloned().and_then(|v| serde_json::from_value(v).ok()).unwrap_or(Delivery::NotSent);
    data["delivery"] = json!(delivery);
    if result.is_error == Some(true) && data.get("error").is_none() {
        let stage =
            data.get("stage").cloned().and_then(|v| serde_json::from_value(v).ok()).unwrap_or(FailureStage::Reply);
        data["error"] = json!(protocol::ExecutionError::new(
            code.unwrap_or(if delivery == Delivery::NotSent {
                // No input was sent. A missing legacy error code is not a reconciliation fact.
                protocol::ErrorCode::Internal
            } else {
                protocol::ErrorCode::OperationNeedsReconciliation
            }),
            delivery,
            stage,
            trace.clone()
        ));
    }
    result
}

pub fn contract_error_result(error: &contract::ToolContractError, trace: &protocol::TraceContext) -> CallToolResult {
    let mut result = CallToolResult::error(vec![ContentBlock::text(error.to_string())]);
    result.structured_content =
        Some(json!({"delivery":"not_sent","stage":"preflight","error":error.envelope(trace.clone())}));
    with_execution_result(result, trace, Some(error.code))
}

#[cfg(test)]
mod p0a_tests {
    use super::*;
    #[tokio::test]
    async fn select_device_failure_is_never_input_even_from_legacy_daemon() {
        let req = Request::SelectDevice { device: "missing".into(), exact: false };
        let result = finish_response(
            &req,
            Response::error("Device missing is not connected"),
            parse_then(&serde_json::Map::new()).unwrap(),
            true,
            None,
            |_| async { panic!("Selection must never read back another device") },
        )
        .await;
        assert_eq!(result.is_error, Some(true));
        let wire = serde_json::to_value(&result).unwrap();
        let text = wire["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("not connected"));
        assert!(!text.contains("Input") && !text.contains("输入") && !text.contains("screen"));
        let data = with_execution_result(result, &Default::default(), None).structured_content.unwrap();
        assert_eq!(data["delivery"], "not_sent");
        assert_eq!(data["stage"], "preflight");
        assert_eq!(data["error"]["delivery"], "not_sent");
        assert_eq!(data["error"]["stage"], "preflight");
        for name in ["phone_select_device", "iphone_select_device"] {
            let transport = input_error("cancelled", name, Delivery::Unknown, None);
            let data = with_execution_result(transport, &Default::default(), None).structured_content.unwrap();
            assert_eq!(data["delivery"], "not_sent");
            assert_eq!(data["error"]["stage"], "preflight");
        }
    }

    #[test]
    fn transport_errors_preserve_the_same_delivery_for_aliases() {
        for &(legacy, canonical) in TOOL_ALIASES {
            let error = |name| input_error("interrupted", name, Delivery::Unknown, None).structured_content.unwrap();
            assert_eq!(error(legacy), error(canonical), "{legacy}");
        }
        assert!(reports_input("iphone_tap"));
        assert!(!reports_input("iphone_status"));
    }

    #[test]
    fn p0a_preflight_metadata_survives_all_tool_names() {
        for name in [
            "phone_press_button",
            "phone_launch_app",
            "phone_terminate_app",
            "phone_open_url",
            "phone_select_device",
            "phone_scroll_collect",
            "phone_batch",
            "phone_screenshot",
            "phone_wait_for",
        ] {
            let result = with_execution_result(
                input_error("denied", name, Delivery::NotSent, Some(FailureStage::Preflight)),
                &Default::default(),
                None,
            );
            let data = result.structured_content.unwrap();
            assert_eq!(data["delivery"], "not_sent", "{name}");
            assert_eq!(data["error"]["stage"], "preflight", "{name}");
            assert_ne!(data["error"]["code"], "OPERATION_NEEDS_RECONCILIATION", "{name}");
        }
    }
    #[tokio::test]
    async fn p0a_read_results_report_no_primary_input() {
        for response in [Response::text("read"), Response::error("timeout")] {
            let result = finish_response(
                &Request::Status,
                response,
                ThenOpts { then: Then::None, settle_ms: 0, settle_auto: false },
                false,
                None,
                |_| async { unreachable!() },
            )
            .await;
            let result = with_execution_result(result, &Default::default(), None);
            assert_eq!(result.structured_content.unwrap()["delivery"], "not_sent");
        }
    }
    #[tokio::test]
    async fn scroll_receipt_uses_whole_operation_and_preserves_uncertainty() {
        let request = serde_json::from_value(json!({
            "op":"scroll_collect","down":true,"max_scrolls":2,"filter":"","until":"","limit":10
        }))
        .unwrap();
        for (primary, side, expected) in [
            ("not_sent", "sent", "sent"),
            ("unknown", "sent", "unknown"),
            ("not_sent", "unknown", "unknown"),
            ("not_sent", "not_sent", "unknown"),
        ] {
            let response: Response = serde_json::from_value(json!({"kind":"text","text":"ok",
                "outcome":{"delivery":primary,"side_effect_delivery":side},
                "data":{"type":"scroll_collection","scrolls":2,"stop_reason":"end","rows":[]}
            }))
            .unwrap();
            let direct = to_result(response.clone()).structured_content.unwrap();
            assert_eq!(direct["delivery"], expected);
            let result = finish_response(
                &request,
                response,
                ThenOpts { then: Then::None, settle_ms: 0, settle_auto: false },
                false,
                None,
                |_| async { unreachable!() },
            )
            .await;
            assert_ne!(result.is_error, Some(true));
            let data = result.structured_content.unwrap();
            assert_eq!(data["delivery"], expected);
            assert_eq!(data["side_effect_delivery"], side);
            assert_eq!(data["scrolls"], 2);
        }
    }

    #[test]
    fn p0a_action_delivery_includes_sequences_buttons_apps_and_zero_scrolls() {
        for value in [
            json!({"op":"tap_sequence","points":[[1,2]]}),
            json!({"op":"press_button","button":"home"}),
            json!({"op":"launch_app","app":"com.test"}),
            json!({"op":"terminate_app","app":"com.test"}),
            json!({"op":"open_url","url":"https://example.com"}),
        ] {
            let req: Request = serde_json::from_value(value).unwrap();
            assert_eq!(Response::text("ok").delivery(&req), Delivery::Sent, "{req:?}");
        }
        let req: Request = serde_json::from_value(
            json!({"op":"scroll_collect","down":true,"max_scrolls":1,"filter":"","until":"","limit":10}),
        )
        .unwrap();
        for n in [0, 1] {
            let response: Response = serde_json::from_value(json!({"kind":"text","text":"ok","data":{"type":"scroll_collection","stop_reason":"max_scrolls","scrolls":n,"rows":[],"matched":null}})).unwrap();
            assert_eq!(response.delivery(&req), if n == 0 { Delivery::NotSent } else { Delivery::Sent });
        }
    }
}
