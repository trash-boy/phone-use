//! Remote Streamable-HTTP MCP server exposed by the gateway.
//!
//! Two authenticated endpoints share the same `GatewayMcp` handler:
//! - `/mcp` (`Target::Pool`): authenticated with `CONTROL_ACCESS_TOKEN`. Routes to the
//!   single connected device automatically, or lets the MCP client switch between
//!   multiple connected iOS/Android sessions via `iphone_list_devices`,
//!   `iphone_select_device`, or the `X-Phone-Session` request header.
//! - `/api/sessions/{id}/mcp` (`Target::Pinned`): authenticated with the per-session
//!   Bearer token. Strictly scoped to one browser-connected device and revoked as soon
//!   as the session disconnects or is deleted.

use crate::{
    error::{ApiError, Result as ApiResult},
    gateway::{Gateway, Session},
    identity::Platform,
    mcp_activity::TouchOverlay,
};
use axum::{
    body::{Body, to_bytes},
    response::Response as AxumResponse,
};
use bytes::Bytes;
use http_body_util::Full;
use ictl_mcp::{
    Step, Then, ThenOpts, batch_steps, check_args, instructions, parse_then, tap_missed, to_request, to_result, tools,
};
use ictl_protocol::{Request, Response};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, InitializeResult, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, Tool,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde_json::{Map, Value, json};
use std::{
    sync::{
        Arc, Weak,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

/// Maximum JSON-RPC request body accepted on `/mcp` and `/api/sessions/{id}/mcp`.
pub const MAX_MCP_BODY: usize = 1024 * 1024;

/// Optional header on `/mcp` to target a specific active gateway session.
pub const SESSION_HEADER: &str = "x-phone-session";

// The rollback path uses the same conservative host-only tool boundary.
use ictl_mcp::contract::REMOTE_BLOCKED_TOOLS as BLOCKED_TOOLS;

/// Human-in-the-loop takeover tool for external MCP agents.
pub const TAKEOVER_TOOL: &str = "phone_request_human_takeover";
const DEFAULT_TAKEOVER_TIMEOUT_SECS: f64 = 300.0;
const MIN_TAKEOVER_TIMEOUT_SECS: f64 = 1.0;
const MAX_TAKEOVER_TIMEOUT_SECS: f64 = 600.0;
const MAX_TAKEOVER_REASON_CHARS: usize = 500;

pub type HttpMcpService = StreamableHttpService<GatewayMcp, LocalSessionManager>;

#[derive(Clone)]
enum Target {
    Pool { gateway: Weak<Gateway>, selected: Arc<Mutex<Option<String>>> },
    Pinned(Weak<Session>),
}

#[derive(Clone)]
pub struct GatewayMcp {
    target: Target,
}

/// Build the pool-scoped Streamable-HTTP MCP service for `/mcp`.
pub fn pool_service(gateway: Weak<Gateway>, cancel: CancellationToken) -> Arc<HttpMcpService> {
    let config =
        StreamableHttpServerConfig::default().with_allowed_hosts(Vec::<String>::new()).with_cancellation_token(cancel);
    Arc::new(StreamableHttpService::new(
        move || {
            Ok(GatewayMcp { target: Target::Pool { gateway: gateway.clone(), selected: Arc::new(Mutex::new(None)) } })
        },
        Arc::default(),
        config,
    ))
}

/// Build the session-scoped Streamable-HTTP MCP service for `/api/sessions/{id}/mcp`.
pub fn session_service(session: Weak<Session>, cancel: CancellationToken) -> Arc<HttpMcpService> {
    let config =
        StreamableHttpServerConfig::default().with_allowed_hosts(Vec::<String>::new()).with_cancellation_token(cancel);
    Arc::new(StreamableHttpService::new(
        move || Ok(GatewayMcp { target: Target::Pinned(session.clone()) }),
        Arc::default(),
        config,
    ))
}

/// Forward an authenticated Axum HTTP request into `rmcp`'s Streamable-HTTP service.
pub async fn serve_http(service: &HttpMcpService, request: axum::http::Request<Body>) -> ApiResult<AxumResponse> {
    let (parts, body) = request.into_parts();
    let bytes: Bytes = tokio::time::timeout(Duration::from_secs(15), to_bytes(body, MAX_MCP_BODY))
        .await
        .map_err(|_| ApiError::new(408, "Request body timeout"))?
        .map_err(|_| ApiError::new(413, "Request body too large"))?;
    let incoming = http::Request::from_parts(parts, Full::new(bytes));
    let (mut resp_parts, resp_body) = service.handle(incoming).await.into_parts();
    resp_parts.headers.remove(http::header::CONNECTION);
    resp_parts.headers.remove(http::header::TRANSFER_ENCODING);
    resp_parts.headers.insert(http::header::CACHE_CONTROL, http::HeaderValue::from_static("no-store"));
    resp_parts.headers.insert(http::header::REFERRER_POLICY, http::HeaderValue::from_static("no-referrer"));
    Ok(AxumResponse::from_parts(resp_parts, Body::new(resp_body)))
}

fn header_session(context: &RequestContext<RoleServer>) -> Option<String> {
    let parts = context.extensions.get::<http::request::Parts>()?;
    let value = parts.headers.get(SESSION_HEADER)?.to_str().ok()?.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn remote_context(include_select: bool) -> ictl_mcp::contract::ParseContext<'static> {
    use ictl_mcp::contract::{ArgPolicy, ParseContext, RemoteScope, TrustPolicy};
    ParseContext::new(ArgPolicy::Compatible, TrustPolicy::Remote).with_remote_scope(if include_select {
        RemoteScope::Pool
    } else {
        RemoteScope::Device
    })
}
fn remote_invocation(
    name: &str,
    args: &Map<String, Value>,
    include_select: bool,
) -> Result<ictl_mcp::contract::ParsedInvocation, ictl_mcp::contract::ToolContractError> {
    ictl_mcp::contract::convert_tool_call(name, args, &remote_context(include_select))
}
fn remote_tools(include_select: bool) -> Vec<Tool> {
    let mut catalog = tools();
    catalog.push(ictl_mcp::takeover_tool());
    ictl_mcp::contract::advertised_tools(catalog, &remote_context(include_select))
}

fn num_arg(args: &Map<String, Value>, key: &str) -> Option<f64> {
    let v = args.get(key)?;
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()).filter(|n| n.is_finite())
}

fn extract_overlay(name: &str, args: &Map<String, Value>) -> Option<TouchOverlay> {
    match name {
        "iphone_tap" | "iphone_long_press" => {
            Some(TouchOverlay { x: num_arg(args, "x")?, y: num_arg(args, "y")?, to_x: None, to_y: None })
        }
        "iphone_swipe" => Some(TouchOverlay {
            x: num_arg(args, "from_x")?,
            y: num_arg(args, "from_y")?,
            to_x: Some(num_arg(args, "to_x")?),
            to_y: Some(num_arg(args, "to_y")?),
        }),
        "iphone_batch" => args.get("steps").and_then(Value::as_array)?.iter().rev().find_map(|step| {
            let obj = step.as_object()?;
            extract_overlay(obj.get("tool")?.as_str()?, obj)
        }),
        _ => None,
    }
}

fn summarize_tool(name: &str, args: &Map<String, Value>) -> String {
    let short = |s: &str, n: usize| -> String {
        let mut out: String = s.chars().take(n).collect();
        if s.chars().count() > n {
            out.push('…');
        }
        out
    };
    match name {
        "iphone_tap" => match (num_arg(args, "x"), num_arg(args, "y")) {
            (Some(x), Some(y)) => format!("点击 ({x:.0}, {y:.0})"),
            _ => "点击坐标".into(),
        },
        "iphone_long_press" => match (num_arg(args, "x"), num_arg(args, "y")) {
            (Some(x), Some(y)) => format!("长按 ({x:.0}, {y:.0})"),
            _ => "长按坐标".into(),
        },
        "iphone_swipe" => {
            match (num_arg(args, "from_x"), num_arg(args, "from_y"), num_arg(args, "to_x"), num_arg(args, "to_y")) {
                (Some(x1), Some(y1), Some(x2), Some(y2)) => format!("滑动 ({x1:.0},{y1:.0})→({x2:.0},{y2:.0})"),
                _ => "滑动屏幕".into(),
            }
        }
        "iphone_tap_element" => {
            let text = args.get("text").and_then(Value::as_str).unwrap_or("");
            format!("按文字点击「{}」", short(text, 30))
        }
        "iphone_type_text" => {
            let len = args.get("text").and_then(Value::as_str).map(|s| s.chars().count()).unwrap_or(0);
            if args.get("replace").and_then(Value::as_bool) == Some(true) {
                format!("替换输入 ({len} 字)")
            } else {
                format!("输入文字 ({len} 字)")
            }
        }
        "iphone_press_button" => format!("按键 {}", args.get("button").and_then(Value::as_str).unwrap_or("")),
        "iphone_launch_app" => format!("打开「{}」", short(args.get("app").and_then(Value::as_str).unwrap_or(""), 30)),
        "iphone_terminate_app" => {
            format!("结束「{}」", short(args.get("app").and_then(Value::as_str).unwrap_or(""), 30))
        }
        "iphone_open_url" => "打开链接".into(),
        "iphone_screenshot" => "获取截图".into(),
        "iphone_list_elements" => "读取界面元素".into(),
        "iphone_scroll_collect" => "滚动收集元素".into(),
        "iphone_wait_for" => format!("等待「{}」", short(args.get("text").and_then(Value::as_str).unwrap_or(""), 30)),
        "iphone_batch" => {
            let n = args.get("steps").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0);
            format!("批量执行 {n} 步")
        }
        "iphone_status" => "查看设备状态".into(),
        "iphone_list_apps" => "列出已安装 App".into(),
        TAKEOVER_TOOL => {
            let reason = args.get("reason").and_then(Value::as_str).unwrap_or("");
            format!("请求人工接管：{}", short(reason, 60))
        }
        other => other.to_owned(),
    }
}

/// The MCP tool call this task is answering: the device requests it makes count themselves here (and name the call
/// in their own `event=device_request` lines), so its log line says exactly which requests were its own
pub(crate) struct CallTrace {
    pub(crate) call: u64,
    pub(crate) context: ictl_protocol::TraceContext,
    pub(crate) requests: AtomicU32,
    pub(crate) device_ms: AtomicU64,
}

impl CallTrace {
    pub(crate) fn fresh() -> Arc<Self> {
        let id = uuid::Uuid::new_v4().to_string();
        Arc::new(Self {
            call: 0,
            context: ictl_protocol::TraceContext {
                trace_id: id.clone(),
                operation_id: id,
                span_id: uuid::Uuid::new_v4().to_string(),
                ..Default::default()
            },
            requests: AtomicU32::new(0),
            device_ms: AtomicU64::new(0),
        })
    }
    pub(crate) fn capture() -> Arc<Self> {
        CALL_TRACE.try_with(Clone::clone).unwrap_or_else(|_| Self::fresh())
    }
}

tokio::task_local! {
    pub(crate) static CALL_TRACE: Arc<CallTrace>;
    pub(crate) static CALL_CONTROL: Option<ictl_execution_core::control::ControlLease>;
}

/// The session's MCP tool calls: how many so far (numbers them in the log), how many are running now, and when the
/// last one ended (the gap to the next is the agent's own time: its model thinking, its network)
#[derive(Default)]
pub(crate) struct ToolCalls {
    count: u64,
    running: usize,
    last_end: Option<Instant>,
}

/// One line per MCP tool call, written when the call ends — answered, failed, or dropped by a cancel: the call's
/// number, the tool, how long it took, how many device requests it made and how long the device took over them, and
/// the agent's time since the previous call ended (`overlap` when another call was still running). Names only, no
/// argument values
struct ToolCallLog {
    session: Arc<crate::gateway::Session>,
    tool: String,
    then: String,
    trace: Arc<CallTrace>,
    since_prev: Option<Option<u128>>,
    started: Instant,
    ok: Option<bool>,
}

impl ToolCallLog {
    fn begin(session: &Arc<crate::gateway::Session>, name: &str, args: &Map<String, Value>) -> Self {
        let (call, since_prev) = {
            let mut calls = session.tool_calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            calls.count += 1;
            calls.running += 1;
            let since_prev =
                if calls.running > 1 { None } else { Some(calls.last_end.map(|end| end.elapsed().as_millis())) };
            (calls.count, since_prev)
        };
        let keep = |s: &str, n| s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(n).collect();
        Self {
            session: session.clone(),
            tool: if tools().iter().any(|t| t.name == name) || name == TAKEOVER_TOOL {
                keep(name, 48)
            } else {
                "unknown".into()
            },
            then: match args.get("then").and_then(Value::as_str) {
                Some(s @ ("none" | "elements" | "screenshot")) => s.into(),
                _ => String::new(),
            },
            trace: Arc::new(CallTrace {
                call,
                context: CallTrace::capture().context.clone(),
                requests: AtomicU32::new(0),
                device_ms: AtomicU64::new(0),
            }),
            since_prev,
            started: Instant::now(),
            ok: None,
        }
    }
}

impl Drop for ToolCallLog {
    fn drop(&mut self) {
        let end = Instant::now();
        {
            let mut calls = self.session.tool_calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            calls.running = calls.running.saturating_sub(1);
            calls.last_end = Some(end);
        }
        let since_prev = match self.since_prev {
            None => "overlap".to_owned(),
            Some(None) => "-".to_owned(),
            Some(Some(ms)) => ms.to_string(),
        };
        eprintln!(
            "{} event=mcp_tool session={} call={} trace={} operation={} tool={}{} ok={} duration_ms={} device_requests={} device_ms={} io_accounting=owned since_prev_ms={since_prev}",
            chrono::Utc::now().to_rfc3339(),
            self.session.id,
            self.trace.call,
            self.trace.context.trace_id,
            self.trace.context.operation_id,
            self.tool,
            if self.then.is_empty() { String::new() } else { format!(" then={}", self.then) },
            self.ok.map_or("cancelled", |ok| if ok { "true" } else { "false" }),
            end.duration_since(self.started).as_millis(),
            self.trace.requests.load(Ordering::Relaxed),
            self.trace.device_ms.load(Ordering::Relaxed),
        );
    }
}

fn first_text(result: &CallToolResult) -> Option<String> {
    result.content.iter().find_map(|c| {
        let v = serde_json::to_value(c).ok()?;
        v.get("text").and_then(Value::as_str).map(str::to_owned)
    })
}

/// Remote MCP input is held to the strict parser's bounds ([`Request::validate`] under `ArgPolicy::Strict`: text,
/// numbers, link schemes), and to what the session's platform has
fn validate_remote_request(req: &Request, platform: Platform) -> Result<(), String> {
    ictl_mcp::contract::validate_request(req, &remote_context(false)).map_err(|error| error.to_string())?;
    if let Request::PressButton { button } = req
        && platform == Platform::Ios
        && button == "back"
    {
        return Err("Back is supported on Android only".into());
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn remote_requests_are_held_to_the_strict_bounds() {
    let tap = |x: f64| Request::Tap { x, y: 10.0, count: 1 };
    assert!(validate_remote_request(&tap(10.0), Platform::Android).is_ok());
    assert!(validate_remote_request(&tap(1e300), Platform::Android).is_err());
    let typed = |text: &str| Request::TypeText { text: text.into(), submit: false };
    assert!(validate_remote_request(&typed("a\0b"), Platform::Android).is_err());
    assert!(validate_remote_request(&typed(&"x".repeat(20_000)), Platform::Android).is_err());
    let url = |url: &str| Request::OpenUrl { url: url.into() };
    assert!(validate_remote_request(&url("https://example.com/a"), Platform::Android).is_ok());
    assert!(validate_remote_request(&url("https:"), Platform::Android).is_err());
    assert!(validate_remote_request(&url("weixin://"), Platform::Android).is_err());
    let back = Request::PressButton { button: "back".into() };
    assert!(validate_remote_request(&back, Platform::Android).is_ok());
    assert!(validate_remote_request(&back, Platform::Ios).is_err());
}

fn platform_label(platform: Platform) -> &'static str {
    match platform {
        Platform::Ios => "iOS",
        Platform::Android => "Android",
        Platform::Harmony => "HarmonyOS",
    }
}

fn format_session_line(info: &crate::gateway::SessionSummary, current: bool) -> String {
    let marker = if current { "* " } else { "  " };
    let status = if info.busy {
        "busy (task running)"
    } else if info.ready {
        "ready"
    } else {
        info.state.as_str()
    };
    format!("{marker}{} [{}] session={} status={}", info.device_id, platform_label(info.platform), info.id, status)
}

impl ServerHandler for GatewayMcp {
    fn get_info(&self) -> InitializeResult {
        let extra = match &self.target {
            Target::Pool { .. } => {
                "\n\nRemote Gateway Mode: connected phones (iOS, Android or HarmonyOS NEXT) are bridged from a browser session. \
                 Use iphone_list_devices to inspect connected sessions and iphone_select_device (by deviceId, session ID, or 'auto') to switch. \
                 When a step requires human intervention (SMS/CAPTCHA codes, Face ID, login, payment), call phone_request_human_takeover. \
                 The iphone_* tools drive every platform; on a HarmonyOS NEXT phone (deviceId harmony:…): coordinates are in the latest screenshot's pixels; \
                 iphone_list_apps gives bundle names only; a locked phone can't be unlocked remotely (ask the user, or phone_request_human_takeover); \
                 typing needs a focused input and is read back; text inside an input doesn't satisfy iphone_wait_for."
            }
            Target::Pinned(_) => {
                "\n\nRemote Gateway Mode (Pinned Session): scoped to a single browser-connected phone (iOS, Android or HarmonyOS NEXT). \
                 When a step requires human intervention (SMS/CAPTCHA codes, Face ID, login, payment), call phone_request_human_takeover. \
                 The iphone_* tools drive every platform; on a HarmonyOS NEXT phone (deviceId harmony:…): coordinates are in the latest screenshot's pixels; \
                 iphone_list_apps gives bundle names only; a locked phone can't be unlocked remotely (ask the user, or phone_request_human_takeover); \
                 typing needs a focused input and is read back; text inside an input doesn't satisfy iphone_wait_for."
            }
        };
        InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions(format!("{}{extra}", instructions()))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let include_select = matches!(self.target, Target::Pool { .. });
        Ok(ListToolsResult::with_all_items(remote_tools(include_select)))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let cancel = context.ct.clone();
        let result = self.call_tool_inner(request, &context, cancel).await;
        Ok(result.into())
    }
}

impl GatewayMcp {
    async fn call_tool_inner(
        &self,
        request: CallToolRequestParams,
        context: &RequestContext<RoleServer>,
        cancel: CancellationToken,
    ) -> CallToolResult {
        let trace = CallTrace::fresh();
        let result = CALL_TRACE.scope(trace.clone(), self.execute_tool_inner(request, context, cancel)).await;
        {
            let mut result = ictl_mcp::with_execution_result(result, &trace.context, None);
            // ToolCallLog owns the counter Arc for the device work; it writes its totals below.
            if let Some(data) = &mut result.structured_content
                && data.get("deviceRequests").is_none()
            {
                data["deviceRequests"] = json!(trace.requests.load(Ordering::Relaxed));
            }
            result
        }
    }

    async fn execute_tool_inner(
        &self,
        request: CallToolRequestParams,
        context: &RequestContext<RoleServer>,
        cancel: CancellationToken,
    ) -> CallToolResult {
        let name = request.name.as_ref();
        let args = request.arguments.unwrap_or_default();
        if !ictl_mcp::contract::legacy_parser_enabled()
            && let Err(error) = remote_invocation(name, &args, matches!(self.target, Target::Pool { .. }))
        {
            return ictl_mcp::contract_error_result(&error, &CallTrace::capture().context);
        }

        if BLOCKED_TOOLS.contains(&name) {
            return to_result(Response::error(format!("Tool '{name}' is disabled on the remote gateway")));
        }
        if matches!(self.target, Target::Pinned(_)) && name == "iphone_select_device" {
            return to_result(Response::error(
                "This MCP endpoint is pinned to a single session; switching devices is only available on /mcp",
            ));
        }

        if name == TAKEOVER_TOOL {
            let session = match self.resolve_session(context).await {
                Ok(s) => s,
                Err(msg) => return to_result(Response::error(msg)),
            };
            return self.handle_human_takeover(&session, &args, cancel).await;
        }

        if let Err(e) = check_args(name, &args, &[], true) {
            return to_result(Response::error(e));
        }

        match name {
            "iphone_list_devices" => return self.handle_list_devices(context).await,
            "iphone_select_device" => return self.handle_select_device(&args).await,
            _ => {}
        }

        let then = match parse_then(&args) {
            Ok(t) => t,
            Err(e) => return to_result(Response::error(e)),
        };

        let session = match self.resolve_session(context).await {
            Ok(s) => s,
            Err(msg) => return to_result(Response::error(msg)),
        };

        let started = Instant::now();
        let mut log = ToolCallLog::begin(&session, name, &args);
        let event_id =
            session.mcp_activity.begin(name, summarize_tool(name, &args), extract_overlay(name, &args)).await;

        let control = session.control_lease();
        let mut result = CALL_CONTROL
            .scope(
                control,
                CALL_TRACE.scope(log.trace.clone(), async {
                    if name == "iphone_batch" {
                        self.handle_batch(&session, &args, then, cancel).await
                    } else {
                        match to_request(name, &args) {
                            Err(e) => to_result(Response::error(e)),
                            Ok(req) => match validate_remote_request(&req, session.device.platform) {
                                Err(e) => to_result(Response::error(e)),
                                Ok(()) => {
                                    let resp = self.dispatch(&session, &req, cancel.clone()).await;
                                    self.finish_response(&session, &req, resp, then, cancel).await
                                }
                            },
                        }
                    }
                }),
            )
            .await;

        if let Some(data) = &mut result.structured_content {
            data["deviceRequests"] = json!(log.trace.requests.load(Ordering::Relaxed));
        } else {
            result.structured_content = Some(json!({"deviceRequests":log.trace.requests.load(Ordering::Relaxed)}));
        }
        let ok = result.is_error != Some(true);
        let err_text = (!ok).then(|| first_text(&result)).flatten();
        session.mcp_activity.finish(event_id, ok, started.elapsed().as_millis() as u64, err_text.as_deref()).await;
        log.ok = Some(ok);
        drop(log);
        result
    }

    async fn handle_human_takeover(
        &self,
        session: &Session,
        args: &Map<String, Value>,
        cancel: CancellationToken,
    ) -> CallToolResult {
        let (reason, timeout_secs, then_mode) = if ictl_mcp::contract::legacy_parser_enabled() {
            if let Some(_unknown) = args.keys().find(|k| !matches!(k.as_str(), "reason" | "timeout_seconds" | "then")) {
                return to_result(Response::error("Unknown takeover parameter"));
            }
            let reason = args.get("reason").and_then(Value::as_str).unwrap_or("").trim();
            if reason.is_empty() || reason.chars().count() > MAX_TAKEOVER_REASON_CHARS || reason.contains('\0') {
                return to_result(Response::error(format!(
                    "Parameter 'reason' must be a non-empty string (at most {MAX_TAKEOVER_REASON_CHARS} characters)"
                )));
            }
            let timeout_secs = match args.get("timeout_seconds") {
                None | Some(Value::Null) => DEFAULT_TAKEOVER_TIMEOUT_SECS,
                Some(_) => match num_arg(args, "timeout_seconds") {
                    Some(v) if (MIN_TAKEOVER_TIMEOUT_SECS..=MAX_TAKEOVER_TIMEOUT_SECS).contains(&v) => v,
                    _ => {
                        return to_result(Response::error(format!(
                            "Parameter 'timeout_seconds' must be a number between {MIN_TAKEOVER_TIMEOUT_SECS} and {MAX_TAKEOVER_TIMEOUT_SECS}"
                        )));
                    }
                },
            };
            let then_mode = match args.get("then") {
                None | Some(Value::Null) => Then::Screenshot(None),
                Some(Value::String(s)) => match s.as_str() {
                    "none" | "" => Then::None,
                    "screenshot" => Then::Screenshot(None),
                    "elements" => Then::Elements(String::new()),
                    _ => {
                        return to_result(Response::error("Parameter 'then' must be none, screenshot, or elements"));
                    }
                },
                Some(_) => return to_result(Response::error("Parameter 'then' must be a string")),
            };

            (reason.to_owned(), timeout_secs, then_mode)
        } else {
            match ictl_mcp::contract::convert_tool_call(
                TAKEOVER_TOOL,
                args,
                &ictl_mcp::contract::ParseContext::new(
                    ictl_protocol::ArgPolicy::Compatible,
                    ictl_mcp::contract::TrustPolicy::Remote,
                ),
            ) {
                Ok(ictl_mcp::contract::ParsedInvocation::Host(ictl_mcp::contract::HostCommand::HumanTakeover {
                    reason,
                    timeout_seconds,
                    then,
                })) => (reason, timeout_seconds, then),
                Err(error) => return ictl_mcp::contract_error_result(&error, &CallTrace::capture().context),
                _ => unreachable!("takeover catalog entry"),
            }
        };

        let started = Instant::now();
        let event_id = session.mcp_activity.begin(TAKEOVER_TOOL, summarize_tool(TAKEOVER_TOOL, args), None).await;
        let (takeover_id, rx) = match session.mcp_activity.request_takeover(reason.to_owned()).await {
            Ok(pair) => pair,
            Err(e) => {
                session
                    .mcp_activity
                    .finish(event_id, false, started.elapsed().as_millis() as u64, Some(&e.message))
                    .await;
                return to_result(Response::error(e.message));
            }
        };

        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                session.mcp_activity.cancel_takeover(&takeover_id).await;
                Err("MCP wait cancelled; human control is retained".to_owned())
            }
            _ = session.cancel.cancelled() => {
                session.mcp_activity.cancel_takeover(&takeover_id).await;
                Err("Session closed while waiting for human takeover".to_owned())
            }
            res = tokio::time::timeout(Duration::from_secs_f64(timeout_secs), rx) => match res {
                Ok(Ok(resolution)) => Ok(resolution),
                Ok(Err(_)) => Err("Human takeover ended unexpectedly".to_owned()),
                Err(_) => {
                    session.mcp_activity.cancel_takeover(&takeover_id).await;
                    Err(format!("Timed out after {timeout_secs:.0}s waiting for human takeover; human control is retained"))
                }
            }
        };

        let result = match outcome {
            Err(err) => to_result(Response::error(err)),
            Ok(resolution) if !resolution.approved => {
                let msg = if resolution.note.is_empty() {
                    "Human cancelled the takeover request".to_owned()
                } else {
                    format!("Human cancelled the takeover request: {}", resolution.note)
                };
                to_result(Response::error(msg))
            }
            Ok(resolution) => {
                let text = if resolution.note.is_empty() {
                    "Human completed manual takeover and handed control back.".to_owned()
                } else {
                    format!("Human completed manual takeover and handed control back. Note: {}", resolution.note)
                };
                if then_mode == Then::None {
                    CallToolResult::success(vec![ContentBlock::text(text)])
                } else {
                    let opts = ThenOpts { then: then_mode, settle_ms: 0, settle_auto: true };
                    self.finish(session, text, false, opts, false, false, cancel).await
                }
            }
        };

        let ok = result.is_error != Some(true);
        let err_text = (!ok).then(|| first_text(&result)).flatten();
        session.mcp_activity.finish(event_id, ok, started.elapsed().as_millis() as u64, err_text.as_deref()).await;
        result
    }

    async fn handle_list_devices(&self, context: &RequestContext<RoleServer>) -> CallToolResult {
        match &self.target {
            Target::Pinned(weak) => match weak.upgrade() {
                Some(session) if !session.cancel.is_cancelled() => {
                    let info = session.summary().await;
                    let text = format_session_line(&info, true);
                    let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
                    result.structured_content = Some(json!({ "devices": [info] }));
                    result
                }
                _ => to_result(Response::error("Session closed; reconnect the device in the browser")),
            },
            Target::Pool { gateway, selected } => {
                let Some(g) = gateway.upgrade() else {
                    return to_result(Response::error("Gateway is closing"));
                };
                let devices = g.list_sessions().await;
                if devices.is_empty() {
                    return CallToolResult::success(vec![ContentBlock::text(
                        "No devices connected. Open the web console in Chrome and connect an iPhone or Android device.",
                    )]);
                }
                let pinned = header_session(context);
                let current_id = if let Some(h) = pinned {
                    Some(h)
                } else if let Some(s) = selected.lock().await.clone() {
                    Some(s)
                } else if devices.len() == 1 {
                    Some(devices[0].id.clone())
                } else {
                    None
                };
                let lines: Vec<String> = devices
                    .iter()
                    .map(|d| format_session_line(d, current_id.as_deref() == Some(d.id.as_str())))
                    .collect();
                let mut result = CallToolResult::success(vec![ContentBlock::text(lines.join("\n"))]);
                result.structured_content = Some(json!({ "devices": devices, "selectedSessionId": current_id }));
                result
            }
        }
    }

    async fn handle_select_device(&self, args: &Map<String, Value>) -> CallToolResult {
        let mut result = self.select_device_result(args).await;
        let failed = result.is_error == Some(true);
        let data = result.structured_content.get_or_insert_with(|| json!({}));
        data["delivery"] = json!(if failed { ictl_protocol::Delivery::NotSent } else { ictl_protocol::Delivery::Sent });
        if failed {
            data["stage"] = json!(ictl_protocol::FailureStage::Preflight);
        }
        result
    }

    async fn select_device_result(&self, args: &Map<String, Value>) -> CallToolResult {
        let Target::Pool { gateway, selected } = &self.target else {
            return to_result(Response::error("Switching devices is only available on /mcp"));
        };
        let Some(g) = gateway.upgrade() else {
            return to_result(Response::error("Gateway is closing"));
        };
        if args.get("device").is_some_and(|v| !v.is_string()) {
            return to_result(Response::error("Invalid device parameter"));
        }
        let query = args.get("device").and_then(Value::as_str).unwrap_or("").trim();
        if query.is_empty() || query.eq_ignore_ascii_case("auto") {
            *selected.lock().await = None;
            return CallToolResult::success(vec![ContentBlock::text(
                "Switched back to automatic device selection (uses the single connected device).",
            )]);
        }
        let devices = g.list_sessions().await;
        if devices.is_empty() {
            return to_result(Response::error("No devices connected"));
        }
        let found = devices
            .iter()
            .find(|d| d.id == query)
            .or_else(|| devices.iter().find(|d| d.device_id.eq_ignore_ascii_case(query)));
        let chosen = if let Some(exact) = found {
            exact
        } else {
            let needle = query.to_ascii_lowercase();
            let partial: Vec<_> = devices
                .iter()
                .filter(|d| {
                    d.device_id.to_ascii_lowercase().contains(&needle) || d.id.to_ascii_lowercase().contains(&needle)
                })
                .collect();
            match partial.as_slice() {
                [only] => *only,
                [] => {
                    let available: Vec<String> = devices.iter().map(|d| format_session_line(d, false)).collect();
                    return to_result(Response::error(format!(
                        "No connected device matches '{query}'. Connected:\n{}",
                        available.join("\n")
                    )));
                }
                many => {
                    let list: Vec<String> = many.iter().map(|d| format_session_line(d, false)).collect();
                    return to_result(Response::error(format!(
                        "Multiple devices match '{query}'; specify a full deviceId or session ID:\n{}",
                        list.join("\n")
                    )));
                }
            }
        };
        *selected.lock().await = Some(chosen.id.clone());
        CallToolResult::success(vec![ContentBlock::text(format!(
            "Selected {} [{}] (session={})",
            chosen.device_id,
            platform_label(chosen.platform),
            chosen.id
        ))])
    }

    async fn resolve_session(&self, context: &RequestContext<RoleServer>) -> Result<Arc<Session>, String> {
        match &self.target {
            Target::Pinned(weak) => match weak.upgrade() {
                Some(s) if !s.cancel.is_cancelled() => Ok(s),
                _ => Err("Session closed; reconnect the device in the browser".into()),
            },
            Target::Pool { gateway, selected } => {
                let g = gateway.upgrade().ok_or_else(|| "Gateway is closing".to_owned())?;
                if let Some(header_id) = header_session(context) {
                    return g
                        .get_session(&header_id)
                        .await
                        .filter(|s| !s.cancel.is_cancelled())
                        .ok_or_else(|| format!("Session '{header_id}' (from X-Phone-Session) is not connected"));
                }
                if let Some(selected_id) = selected.lock().await.clone() {
                    return g.get_session(&selected_id).await.filter(|s| !s.cancel.is_cancelled()).ok_or_else(|| {
                        format!(
                            "Selected session '{selected_id}' is no longer connected. \
                             Call iphone_list_devices and iphone_select_device (or 'auto') to pick an active device."
                        )
                    });
                }
                let active = g.active_sessions().await;
                match active.as_slice() {
                    [] => Err(
                        "No device connected. Open the web console in Chrome and connect an iPhone or Android device."
                            .into(),
                    ),
                    [only] => Ok(only.clone()),
                    many => {
                        let mut lines = Vec::with_capacity(many.len());
                        for s in many {
                            let info = s.summary().await;
                            lines.push(format_session_line(&info, false));
                        }
                        Err(format!(
                            "Multiple devices are connected; call iphone_select_device or set X-Phone-Session:\n{}",
                            lines.join("\n")
                        ))
                    }
                }
            }
        }
    }

    async fn dispatch(&self, session: &Session, req: &Request, cancel: CancellationToken) -> Response {
        match session.execute_mcp_request(req, cancel).await {
            Ok(resp) => resp,
            Err(api_err) => {
                if let Some(error) = api_err.execution {
                    let mut response = Response::execution_error(*error);
                    if let Response::Error { message, .. } = &mut response {
                        *message = api_err.message;
                    }
                    response
                } else {
                    Response::error(api_err.message)
                }
            }
        }
    }

    async fn handle_batch(
        &self,
        session: &Session,
        args: &Map<String, Value>,
        then: ThenOpts,
        cancel: CancellationToken,
    ) -> CallToolResult {
        let steps = match batch_steps(args) {
            Ok(s) => s,
            Err(e) => return to_result(Response::error(e)),
        };
        for (i, step) in steps.iter().enumerate() {
            if let Step::Request { req, .. } = step
                && let Err(e) = validate_remote_request(req, session.device.platform)
            {
                return to_result(Response::error(format!("Step {}: {e}", i + 1)));
            }
        }
        let mut delivery = ictl_mcp::BatchDelivery::default();
        let mut lines = Vec::with_capacity(steps.len());
        let mut failed = false;
        let mut last_outcome = None;
        for (i, step) in steps.iter().enumerate() {
            let n = i + 1;
            match step {
                Step::Wait(duration) => {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            lines.push(format!("{n}. wait: cancelled"));
                            failed = true;
                            break;
                        }
                        _ = session.cancel.cancelled() => {
                            lines.push(format!("{n}. wait: session closed"));
                            failed = true;
                            break;
                        }
                        _ = tokio::time::sleep(*duration) => {
                            lines.push(format!("{n}. waited {:.1}s", duration.as_secs_f64()));
                        }
                    }
                }
                Step::Request { tool, req } => {
                    let response = self.dispatch(session, req, cancel.clone()).await;
                    delivery.record(req, &response);
                    match response {
                        Response::Text { text, outcome, .. } => {
                            lines.push(format!("{n}. {tool}: {text}"));
                            last_outcome = outcome;
                            if tap_missed(outcome) {
                                failed = true;
                                break;
                            }
                        }
                        Response::Image { caption, .. } => {
                            lines.push(format!("{n}. {tool}: {caption}"));
                            last_outcome = None;
                        }
                        Response::Error { message, .. } => {
                            lines.push(format!("{n}. {tool} failed: {message}"));
                            failed = true;
                            break;
                        }
                    }
                }
            }
        }
        let check =
            !failed && session.device.platform == Platform::Ios && !last_outcome.is_some_and(|o| o.alert_reported);
        let settle = !failed && !tap_missed(last_outcome);
        delivery.finish(self.finish(session, lines.join("\n"), failed, then, check, settle, cancel).await)
    }

    #[allow(clippy::too_many_arguments)]
    async fn finish(
        &self,
        session: &Session,
        text: String,
        failed: bool,
        opts: ThenOpts,
        alert_check: bool,
        settle: bool,
        cancel: CancellationToken,
    ) -> CallToolResult {
        ictl_mcp::finish_action(text, failed, opts, alert_check, settle, None, None, |req| {
            let cancel = cancel.clone();
            async move { self.dispatch(session, &req, cancel).await }
        })
        .await
    }

    async fn finish_response(
        &self,
        session: &Session,
        req: &Request,
        resp: Response,
        opts: ThenOpts,
        cancel: CancellationToken,
    ) -> CallToolResult {
        ictl_mcp::finish_response(req, resp, opts, session.device.platform == Platform::Ios, None, |read| {
            let cancel = cancel.clone();
            async move { self.dispatch(session, &read, cancel).await }
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        gateway::{Config, Gateway},
        model::Model,
        relay::{self, Frame},
    };
    use axum::http::Method;
    use base64::Engine;
    use http_body_util::BodyExt;
    use std::collections::{HashMap, HashSet};
    use tempfile::TempDir;
    use tokio::sync::mpsc;

    #[test]
    fn remote_mcp_rejects_legacy_boundary_table_without_socket() {
        let rows: Vec<Value> =
            serde_json::from_str(include_str!("../../ictl-mcp/tests/fixtures/remote-denied.json")).unwrap();
        for row in rows {
            let tool = row["tool"].as_str().unwrap();
            let args = row["args"].as_object().unwrap();
            assert!(remote_invocation(tool, args, false).is_err(), "{}", row["label"]);
            if row["legacy"] == "gateway_device_scope" {
                assert!(remote_invocation(tool, args, true).is_ok());
            } else {
                assert!(remote_invocation(tool, args, true).is_err(), "{}", row["label"]);
            }
        }
        for include_select in [false, true] {
            let listed = remote_tools(include_select);
            let button = listed.iter().find(|tool| tool.name == "iphone_press_button").unwrap();
            assert_eq!(button.input_schema["properties"]["button"]["enum"], json!(ictl_protocol::tools::BUTTONS));
            assert_eq!(listed.iter().any(|tool| tool.name == "iphone_select_device"), include_select);
        }
    }

    const ADMIN_TOKEN: &str = "test-admin-token-0123456789";

    async fn test_gateway() -> (Arc<Gateway>, TempDir) {
        let dir = TempDir::new().unwrap();
        let mut origins = HashSet::new();
        origins.insert("https://phone.example.com".to_owned());
        let config = Config {
            token: ADMIN_TOKEN.to_owned(),
            origins,
            public_url: None,
            runtime: dir.path().join("runtime"),
            web_dist: dir.path().join("missing-dist"),
            ddi_url: None,
            apple: Default::default(),
        };
        let model = Model::new(&HashMap::new()).unwrap();
        let gateway = Gateway::new(config, model).await.unwrap();
        (gateway, dir)
    }

    fn spawn_fake_android(session: Arc<Session>, mut rx: mpsc::Receiver<Frame>, seen: Arc<Mutex<Vec<Value>>>) {
        let device_id = session.device.serial_number.clone();
        tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                if frame.kind != relay::REQUEST {
                    continue;
                }
                let payload: Value = serde_json::from_slice(&frame.payload).unwrap();
                let req = payload["request"].clone();
                seen.lock().await.push(req.clone());
                let op = req["op"].as_str().unwrap_or("");
                let result = match op {
                    "status" => json!({"kind": "text", "text": format!("ready on {device_id}")}),
                    "tap" => {
                        json!({"kind": "text", "text": format!("tapped ({},{}) on {device_id}", req["x"], req["y"])})
                    }
                    "screenshot" => {
                        let b64 = base64::engine::general_purpose::STANDARD.encode(b"\xff\xd8\xff\xe0testjpeg");
                        json!({"kind": "image", "jpeg_base64": b64, "caption": format!("390x844 on {device_id}")})
                    }
                    "open_url" => {
                        json!({"kind": "text", "text": format!("opened {}", req["url"].as_str().unwrap_or(""))})
                    }
                    "type_text" if req["text"] == "m0-readback-failure" => json!({"kind":"error",
                        "message":"fixture field readback failed", "failure":{"delivery":"unknown","stage":"readback"}}),
                    "scroll_collect" => json!({"kind":"text","text":"fixture collected",
                        "data":{"type":"scroll_collection","stop_reason":"max_scrolls","scrolls":2,
                            "rows":[{"type":"Cell","label":"row","name":"row-id","value":"value"}],"matched":null}}),
                    _ => json!({"kind": "text", "text": format!("ok {op} on {device_id}")}),
                };
                let reply =
                    Frame::json(relay::RESULT, frame.request_id, &json!({"deviceId": device_id, "result": result}));
                if let Some(c) = session.controller.get() {
                    let _ = c.handle_result(reply).await;
                }
            }
        });
    }

    #[tokio::test]
    async fn remote_and_local_response_contract_preserves_delivery_readback_stage_and_scroll_data() {
        let (gateway, _dir) = test_gateway().await;
        let (session, _, rx) = gateway.create_test_android_session("android:contract").await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        spawn_fake_android(session.clone(), rx, seen.clone());
        let mcp = GatewayMcp { target: Target::Pinned(Arc::downgrade(&session)) };
        let req = Request::TypeText { text: "draft".into(), submit: false };
        for delivery in [ictl_protocol::Delivery::Sent, ictl_protocol::Delivery::Unknown] {
            let resp =
                Response::error("field readback failed").with_failure(delivery, ictl_protocol::FailureStage::Readback);
            let opts = ThenOpts { then: Then::None, settle_ms: 0, settle_auto: true };
            let local = ictl_mcp::finish_response(&req, resp.clone(), opts.clone(), true, Some("phone-A"), |_| async {
                panic!("no extra observation requested")
            })
            .await;
            let remote = mcp.finish_response(&session, &req, resp, opts, CancellationToken::new()).await;
            assert_eq!(serde_json::to_value(&remote).unwrap(), serde_json::to_value(local).unwrap());
            let data = remote.structured_content.unwrap();
            assert_eq!(data["delivery"], json!(delivery));
            assert_eq!(data["stage"], "readback");
            assert_eq!(data["readback"]["field"], "failed");
        }
        let scan = ictl_mcp::to_request("iphone_scroll_collect", &Map::new()).unwrap();
        let data = ictl_protocol::Data::ScrollCollection {
            stop_reason: ictl_protocol::ScrollStop::MaxScrolls,
            scrolls: 2,
            rows: vec![ictl_protocol::ScrollRow {
                kind: "Cell".into(),
                label: "row".into(),
                name: "row-id".into(),
                value: "value".into(),
            }],
            matched: None,
        };
        let resp = Response::text_data("Collected", Default::default(), Some(data.clone()));
        let opts = ThenOpts { then: Then::None, settle_ms: 0, settle_auto: true };
        let remote = mcp.finish_response(&session, &scan, resp.clone(), opts, CancellationToken::new()).await;
        let mut expected = json!(data);
        expected["delivery"] = json!("sent");
        assert_eq!(remote.structured_content, Some(expected));
        assert_eq!(serde_json::to_value(remote).unwrap(), serde_json::to_value(ictl_mcp::to_result(resp)).unwrap());
        assert!(seen.lock().await.is_empty());
        gateway.close().await;
    }

    #[tokio::test]
    async fn http_mcp_old_observation_cannot_unlock_handoff_and_results_keep_delivery() {
        let (g, _dir) = test_gateway().await;
        let (session, token, mut rx) = g.create_test_android_session("android:m0-contract").await;
        let path = format!("/api/sessions/{}/mcp", session.id);
        let sid = init_mcp(&g, &path, &token).await;
        let old = tokio::spawn({
            let (g, path, token, sid) = (g.clone(), path.clone(), token.clone(), sid.clone());
            async move {
                mcp_post(
                    &g,
                    &path,
                    &token,
                    &sid,
                    &[],
                    json!({"jsonrpc":"2.0","id":2,
                    "method":"tools/call","params":{"name":"iphone_screenshot","arguments":{}}}),
                )
                .await
            }
        });
        // The old read is already at the device boundary, but its reply is deliberately delayed.
        let frame = tokio::time::timeout(Duration::from_secs(3), rx.recv()).await.unwrap().unwrap();
        assert_eq!(frame.kind, relay::REQUEST);
        let (id, _wait) = session.mcp_activity.request_takeover("Inspect".into()).await.unwrap();
        let route = format!("/api/sessions/{}/takeover/{id}/resume", session.id);
        for (auth, status) in [(token.as_str(), 403), (ADMIN_TOKEN, 200)] {
            assert_eq!(
                http_call(
                    &g,
                    Method::POST,
                    &route,
                    &[("Authorization", &format!("Bearer {auth}")), ("Content-Type", "application/json")],
                    r#"{"approved":true}"#
                )
                .await
                .0,
                status
            );
        }
        session
            .controller
            .get()
            .unwrap()
            .handle_result(Frame::json(
                relay::RESULT,
                frame.request_id,
                &json!({"deviceId":session.device.serial_number,"result":{"kind":"image",
                "jpeg_base64":base64::engine::general_purpose::STANDARD.encode(b"old"),"caption":"old"}}),
            ))
            .await
            .unwrap();
        assert_eq!(old.await.unwrap().0, 200);
        assert_eq!(
            session.control.fence().snapshot().phase,
            ictl_execution_core::control::ControlPhase::Reobserving,
            "the read begun before handback must not restore AI control"
        );
        while let Ok(frame) = rx.try_recv() {
            assert_eq!(frame.kind, relay::CANCEL);
        }

        let (_, blocked) = mcp_post(
            &g,
            &path,
            &token,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":3,
            "method":"tools/call","params":{"name":"iphone_tap","arguments":{"x":5,"y":7}}}),
        )
        .await;
        assert_eq!(blocked["result"]["isError"], true);
        assert_eq!(blocked["result"]["structuredContent"]["delivery"], "not_sent");
        assert_eq!(blocked["result"]["structuredContent"]["stage"], "preflight");
        assert!(rx.try_recv().is_err(), "blocked MCP input must never reach the device");

        let seen = Arc::new(Mutex::new(Vec::new()));
        spawn_fake_android(session.clone(), rx, seen.clone());
        let (_, fresh) = mcp_post(
            &g,
            &path,
            &token,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":4,
            "method":"tools/call","params":{"name":"iphone_screenshot","arguments":{}}}),
        )
        .await;
        assert_ne!(fresh["result"]["isError"], true);
        let (_, tapped) = mcp_post(
            &g,
            &path,
            &token,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":5,
            "method":"tools/call","params":{"name":"iphone_tap","arguments":{"x":5,"y":7,"then":"screenshot"}}}),
        )
        .await;
        assert_ne!(tapped["result"]["isError"], true);
        assert_eq!(tapped["result"]["structuredContent"]["delivery"], "sent");
        assert_eq!(tapped["result"]["structuredContent"]["readback"]["screen"], "ok");
        assert_eq!(seen.lock().await.iter().filter(|r| r["op"] == "tap").count(), 1);
        let (_, failed) = mcp_post(
            &g,
            &path,
            &token,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":6,
            "method":"tools/call","params":{"name":"iphone_type_text","arguments":{"text":"m0-readback-failure"}}}),
        )
        .await;
        assert_eq!(failed["result"]["isError"], true);
        assert_eq!(failed["result"]["structuredContent"]["delivery"], "unknown");
        assert_eq!(failed["result"]["structuredContent"]["stage"], "readback");
        assert_eq!(failed["result"]["structuredContent"]["readback"]["field"], "failed");
        let generation = session.mcp_activity.observation_generation().await;
        assert!(session.mcp_activity.action_blocked().await.is_some(), "Unknown keeps all writes quarantined");
        session.mcp_activity.observed(generation).await;
        assert!(session.mcp_activity.action_blocked().await.is_some(), "a screenshot alone cannot clear Unknown");
        session.mcp_activity.reconcile("current", generation).await.unwrap();
        let fresh_generation = session.mcp_activity.observation_generation().await;
        session.mcp_activity.observed(fresh_generation).await;
        let (_, scan) = mcp_post(
            &g,
            &path,
            &token,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":7,
            "method":"tools/call","params":{"name":"iphone_scroll_collect","arguments":{}}}),
        )
        .await;
        assert_ne!(scan["result"]["isError"], true);
        let data = &scan["result"]["structuredContent"];
        assert_eq!(data["stop_reason"], "max_scrolls");
        assert_eq!(data["scrolls"], 2);
        assert_eq!(data["rows"][0]["name"], "row-id");
        assert_eq!(seen.lock().await.iter().filter(|r| r["op"] == "type_text").count(), 1, "Unknown never retries");
        g.close().await;
    }

    #[tokio::test]
    async fn remote_barrier_keeps_not_sent_for_buttons_and_scroll_collection() {
        let (gateway, _dir) = test_gateway().await;
        let (session, _, _rx) = gateway.create_test_android_session("android:barrier-result").await;
        let mcp = GatewayMcp { target: Target::Pinned(Arc::downgrade(&session)) };
        let scan = ictl_mcp::to_request("iphone_scroll_collect", &Map::new()).unwrap();
        for req in [Request::PressButton { button: "home".into() }, scan] {
            let response = Response::error("Human takeover pending")
                .with_failure(ictl_protocol::Delivery::NotSent, ictl_protocol::FailureStage::Preflight);
            let result = mcp
                .finish_response(
                    &session,
                    &req,
                    response,
                    ThenOpts { then: Then::None, settle_ms: 0, settle_auto: true },
                    CancellationToken::new(),
                )
                .await;
            let data = result.structured_content.unwrap();
            assert_eq!(data["delivery"], "not_sent");
            assert_eq!(data["stage"], "preflight");
        }
        gateway.close().await;
    }

    #[tokio::test]
    async fn remote_then_screenshot_and_elements_preserve_primary_input_delivery() {
        let (gateway, _dir) = test_gateway().await;
        let (session, _, rx) = gateway.create_test_android_session("android:readbacks").await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        spawn_fake_android(session.clone(), rx, seen.clone());
        let mcp = GatewayMcp { target: Target::Pinned(Arc::downgrade(&session)) };
        let req = Request::TypeText { text: "draft".into(), submit: false };
        for then in [Then::Screenshot(None), Then::Elements(String::new())] {
            let resp = Response::text_with(
                "Typed",
                ictl_protocol::Outcome { field_verified: Some(true), ..Default::default() },
            );
            let result = mcp
                .finish_response(
                    &session,
                    &req,
                    resp,
                    ThenOpts { then, settle_ms: 0, settle_auto: true },
                    CancellationToken::new(),
                )
                .await;
            let data = result.structured_content.unwrap();
            assert_eq!(data["delivery"], "sent");
            assert_eq!(data["readback"]["field"], "verified");
            assert_eq!(data["readback"]["screen"], "ok");
            assert_eq!(data["readback"]["settle"], "ok");
        }
        let ops: Vec<_> = seen.lock().await.iter().map(|r| r["op"].as_str().unwrap().to_owned()).collect();
        assert_eq!(ops, ["settle", "screenshot", "settle", "list_elements"]);
        gateway.close().await;
    }

    async fn http_call(
        gateway: &Arc<Gateway>,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, http::HeaderMap, String) {
        use hyper::service::Service;
        use hyper_util::service::TowerToHyperService;
        let mut builder = http::Request::builder().method(method).uri(uri).header("Host", "phone.example.com");
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }
        let req = builder.body(Body::from(body.to_owned())).unwrap();
        let svc = TowerToHyperService::new(gateway.router());
        let resp = svc.call(req).await.unwrap();
        let (parts, body) = resp.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes();
        (parts.status.as_u16(), parts.headers, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Extract JSON-RPC payload from either plain JSON or `text/event-stream` (`data: {...}`).
    fn parse_mcp_json(body: &str) -> Value {
        let trimmed = body.trim();
        if trimmed.starts_with('{') {
            return serde_json::from_str(trimmed).unwrap_or_else(|e| panic!("invalid JSON {e}: {body}"));
        }
        for line in trimmed.lines() {
            if let Some(data) = line.strip_prefix("data:").map(str::trim)
                && !data.is_empty()
            {
                return serde_json::from_str(data).unwrap_or_else(|e| panic!("invalid SSE JSON {e}: {body}"));
            }
        }
        panic!("no JSON-RPC payload in response: {body}");
    }

    async fn init_mcp(gateway: &Arc<Gateway>, path: &str, auth: &str) -> String {
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#;
        let (status, headers, body) = http_call(
            gateway,
            Method::POST,
            path,
            &[
                ("Authorization", &format!("Bearer {auth}")),
                ("Content-Type", "application/json"),
                ("Accept", "application/json, text/event-stream"),
            ],
            init,
        )
        .await;
        assert_eq!(status, 200, "initialize failed: {body}");
        let sid = headers.get("mcp-session-id").expect("mcp-session-id header").to_str().unwrap().to_owned();
        let (status, _, body) = http_call(
            gateway,
            Method::POST,
            path,
            &[
                ("Authorization", &format!("Bearer {auth}")),
                ("Content-Type", "application/json"),
                ("Accept", "application/json, text/event-stream"),
                ("Mcp-Session-Id", &sid),
                ("Mcp-Protocol-Version", "2025-06-18"),
            ],
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        )
        .await;
        assert_eq!(status, 202, "initialized notification failed: {body}");
        sid
    }

    async fn mcp_post(
        gateway: &Arc<Gateway>,
        path: &str,
        auth: &str,
        mcp_sid: &str,
        extra: &[(&str, &str)],
        payload: Value,
    ) -> (u16, Value) {
        let auth_header = format!("Bearer {auth}");
        let mut headers = vec![
            ("Authorization", auth_header.as_str()),
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
            ("Mcp-Session-Id", mcp_sid),
            ("Mcp-Protocol-Version", "2025-06-18"),
        ];
        headers.extend_from_slice(extra);
        let (status, _, body) = http_call(gateway, Method::POST, path, &headers, &payload.to_string()).await;
        if status == 200 { (status, parse_mcp_json(&body)) } else { (status, json!({"raw": body})) }
    }

    #[tokio::test]
    async fn auth_origin_and_session_list_boundaries() {
        let (g, _dir) = test_gateway().await;
        let (s1, token1, _rx1) = g.create_test_android_session("android:dev-1").await;

        // /mcp requires admin token and rejects disallowed origins.
        let (st, _, _) = http_call(&g, Method::POST, "/mcp", &[], "{}").await;
        assert_eq!(st, 401);
        let (st, _, _) = http_call(&g, Method::POST, "/mcp", &[("Authorization", "Bearer wrong")], "{}").await;
        assert_eq!(st, 401);
        let (st, _, _) = http_call(
            &g,
            Method::POST,
            "/mcp",
            &[("Authorization", &format!("Bearer {ADMIN_TOKEN}")), ("Origin", "https://evil.example")],
            "{}",
        )
        .await;
        assert_eq!(st, 403);

        // GET /api/sessions requires admin token and never exposes session tokens.
        let (st, _, _) = http_call(&g, Method::GET, "/api/sessions", &[], "").await;
        assert_eq!(st, 401);
        let (st, _, body) =
            http_call(&g, Method::GET, "/api/sessions", &[("Authorization", &format!("Bearer {ADMIN_TOKEN}"))], "")
                .await;
        assert_eq!(st, 200);
        assert!(!body.contains(&token1), "session token must never leak in /api/sessions: {body}");
        let list: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(list["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(list["sessions"][0]["id"], s1.id);
        assert_eq!(list["sessions"][0]["deviceId"], "android:dev-1");

        // /api/sessions/{id}/mcp rejects admin token (must use per-session token).
        let pinned = format!("/api/sessions/{}/mcp", s1.id);
        let (st, _, _) =
            http_call(&g, Method::POST, &pinned, &[("Authorization", &format!("Bearer {ADMIN_TOKEN}"))], "{}").await;
        assert_eq!(st, 401);

        g.close().await;
    }

    #[tokio::test]
    async fn m1_real_mcp_queue_preserves_trace_and_counts_each_call() {
        let (g, _dir) = test_gateway().await;
        let (session, token, mut rx) = g.create_test_android_session("android:m1-trace").await;
        let controller = session.controller.get().unwrap().clone();
        let relay = tokio::spawn(async move {
            let mut traces = Vec::new();
            while traces.len() < 2 {
                let frame = rx.recv().await.unwrap();
                if frame.kind != relay::REQUEST {
                    continue;
                }
                let payload: Value = serde_json::from_slice(&frame.payload).unwrap();
                traces.push(payload["trace"].clone());
                controller
                    .handle_result(Frame::json(
                        relay::RESULT,
                        frame.request_id,
                        &json!({"deviceId":"android:m1-trace","result":{"kind":"text","text":"ready"}}),
                    ))
                    .await
                    .unwrap();
            }
            traces
        });
        let path = format!("/api/sessions/{}/mcp", session.id);
        let sid = init_mcp(&g, &path, &token).await;
        let payload = |id| json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"iphone_status","arguments":{}}});
        let (a, b) = tokio::join!(
            mcp_post(&g, &path, &token, &sid, &[], payload(101)),
            mcp_post(&g, &path, &token, &sid, &[], payload(102))
        );
        let traces = relay.await.unwrap();
        let a = &a.1["result"]["structuredContent"];
        let b = &b.1["result"]["structuredContent"];
        assert_ne!(a["operationId"], b["operationId"]);
        for result in [a, b] {
            assert!(traces.contains(&result["trace"]));
            assert!(result["operationId"].is_string());
            assert_eq!(result["deviceRequests"], 1);
        }
        g.close().await;
    }

    #[tokio::test]
    async fn tool_call_logs_count_their_own_requests_and_cancels() {
        let (g, _dir) = test_gateway().await;
        let (session, _token, rx) = g.create_test_android_session("android:pixel-9").await;
        spawn_fake_android(session.clone(), rx, Arc::new(Mutex::new(Vec::new())));
        let controller = session.controller.get().unwrap().clone();
        let request = |trace: Arc<CallTrace>| {
            let controller = controller.clone();
            CALL_TRACE.scope(trace, async move {
                controller
                    .request(json!({"op":"status"}), Duration::from_secs(5), CancellationToken::new())
                    .await
                    .unwrap();
            })
        };

        let first = ToolCallLog::begin(&session, "iphone_status", &Map::new());
        let second = ToolCallLog::begin(&session, "iphone_status", &Map::new());
        assert_eq!(first.since_prev, Some(None), "the session's first call has no previous one");
        assert_eq!(second.since_prev, None, "a call starting while another runs overlaps it");
        // interleaved: each counts only the requests made on its own behalf
        request(first.trace.clone()).await;
        request(second.trace.clone()).await;
        request(first.trace.clone()).await;
        controller.request(json!({"op":"status"}), Duration::from_secs(5), CancellationToken::new()).await.unwrap();
        assert_eq!(first.trace.requests.load(Ordering::Relaxed), 2);
        assert_eq!(second.trace.requests.load(Ordering::Relaxed), 1);

        // a call dropped mid-flight (the client cancelled) still ends: it isn't counted as running any more
        drop(first);
        drop(second);
        let next = ToolCallLog::begin(&session, "iphone_status", &Map::new());
        assert!(matches!(next.since_prev, Some(Some(_))));
        assert_eq!(next.trace.call, 3);
    }

    #[tokio::test]
    async fn pinned_session_mcp_tools_batch_security_and_mutex() {
        let (g, _dir) = test_gateway().await;
        let (session, token, rx) = g.create_test_android_session("android:pixel-9").await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        spawn_fake_android(session.clone(), rx, seen.clone());

        let path = format!("/api/sessions/{}/mcp", session.id);
        let sid = init_mcp(&g, &path, &token).await;

        // tools/list excludes dev tools and iphone_select_device on pinned sessions.
        let (st, resp) =
            mcp_post(&g, &path, &token, &sid, &[], json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).await;
        assert_eq!(st, 200);
        let names: Vec<&str> =
            resp["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        assert!(names.contains(&"iphone_tap") && names.contains(&"iphone_screenshot"));
        assert!(!names.contains(&"iphone_select_device"));
        assert!(!names.contains(&"iphone_install_app"));

        // Direct call to blocked dev tool or file:// URL is refused before hitting device.
        let (_, blocked) = mcp_post(
            &g,
            &path,
            &token,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"iphone_install_app","arguments":{"path":"/etc/passwd"}}}),
        )
        .await;
        assert_eq!(blocked["result"]["isError"], true);

        let (_, bad_url) = mcp_post(
            &g,
            &path,
            &token,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"iphone_open_url","arguments":{"url":"file:///etc/passwd"}}}),
        )
        .await;
        assert_eq!(bad_url["result"]["isError"], true);
        assert!(seen.lock().await.is_empty(), "refused calls must never reach the device");

        // Screenshot returns an MCP ImageContent block.
        let (_, shot) = mcp_post(
            &g,
            &path,
            &token,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"iphone_screenshot","arguments":{}}}),
        )
        .await;
        assert_ne!(shot["result"]["isError"], true);
        let blocks = shot["result"]["content"].as_array().unwrap();
        assert!(blocks.iter().any(|b| b["type"] == "image" && b["mimeType"] == "image/jpeg"), "{shot}");

        // Tap with then=screenshot returns action text + image.
        let (_, tap) = mcp_post(
            &g,
            &path,
            &token,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"iphone_tap","arguments":{"x":120,"y":240,"then":"screenshot","then_settle":0.05}}}),
        )
        .await;
        assert_ne!(tap["result"]["isError"], true);
        let tap_blocks = tap["result"]["content"].as_array().unwrap();
        assert!(tap_blocks.iter().any(|b| b["type"] == "image"), "{tap}");

        // Batch runs multiple steps in order.
        let (_, batch) = mcp_post(
            &g,
            &path,
            &token,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"iphone_batch","arguments":{"steps":[{"tool":"iphone_tap","x":10,"y":20},{"tool":"wait","seconds":0.01},{"tool":"iphone_open_url","url":"https://example.com"}]}}}),
        )
        .await;
        assert_ne!(batch["result"]["isError"], true, "{batch}");
        let batch_text = batch["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            batch_text.contains("tapped (10.0,20.0)") && batch_text.contains("opened https://example.com"),
            "{batch_text}"
        );

        // While a web task owns the session, MCP control actions are rejected cleanly.
        let lease = session.claim_task().await.unwrap();
        let (_, busy) = mcp_post(
            &g,
            &path,
            &token,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"iphone_tap","arguments":{"x":1,"y":2}}}),
        )
        .await;
        assert_eq!(busy["result"]["isError"], true);
        assert!(busy["result"]["content"][0]["text"].as_str().unwrap().contains("Task owns session control"), "{busy}");
        drop(lease);

        // Closing the session immediately revokes the pinned MCP endpoint.
        session.close().await;
        let (st, _, _) =
            http_call(&g, Method::POST, &path, &[("Authorization", &format!("Bearer {token}"))], "{}").await;
        assert!(st == 401 || st == 404, "expected 401/404 after close, got {st}");

        g.close().await;
    }

    #[tokio::test]
    async fn pool_mcp_auto_routes_and_switches_between_multiple_devices() {
        let (g, _dir) = test_gateway().await;
        let sid = init_mcp(&g, "/mcp", ADMIN_TOKEN).await;

        // 0 devices: list succeeds with message, status reports no device.
        let (_, empty_status) = mcp_post(
            &g,
            "/mcp",
            ADMIN_TOKEN,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"iphone_status","arguments":{}}}),
        )
        .await;
        assert_eq!(empty_status["result"]["isError"], true);
        assert!(empty_status["result"]["content"][0]["text"].as_str().unwrap().contains("No device connected"));

        // 1 device: auto-selected without calling iphone_select_device.
        let (s1, _, rx1) = g.create_test_android_session("android:phone-a").await;
        let seen1 = Arc::new(Mutex::new(Vec::new()));
        spawn_fake_android(s1.clone(), rx1, seen1.clone());

        let (_, one_status) = mcp_post(
            &g,
            "/mcp",
            ADMIN_TOKEN,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"iphone_status","arguments":{}}}),
        )
        .await;
        assert_ne!(one_status["result"]["isError"], true);
        assert!(one_status["result"]["content"][0]["text"].as_str().unwrap().contains("android:phone-a"));

        // 2 devices: ambiguous until selected or X-Phone-Session header is passed.
        let (s2, _, rx2) = g.create_test_android_session("android:phone-b").await;
        let seen2 = Arc::new(Mutex::new(Vec::new()));
        spawn_fake_android(s2.clone(), rx2, seen2.clone());

        let (_, ambig) = mcp_post(
            &g,
            "/mcp",
            ADMIN_TOKEN,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"iphone_status","arguments":{}}}),
        )
        .await;
        assert_eq!(ambig["result"]["isError"], true);
        assert!(ambig["result"]["content"][0]["text"].as_str().unwrap().contains("Multiple devices"));

        // Select phone-b via iphone_select_device.
        let (_, sel) = mcp_post(
            &g,
            "/mcp",
            ADMIN_TOKEN,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"iphone_select_device","arguments":{"device":"phone-b"}}}),
        )
        .await;
        assert_ne!(sel["result"]["isError"], true, "{sel}");

        let (_, st2) = mcp_post(
            &g,
            "/mcp",
            ADMIN_TOKEN,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"iphone_status","arguments":{}}}),
        )
        .await;
        assert!(st2["result"]["content"][0]["text"].as_str().unwrap().contains("android:phone-b"), "{st2}");

        // Header X-Phone-Session overrides selection for that request.
        let (_, st1) = mcp_post(
            &g,
            "/mcp",
            ADMIN_TOKEN,
            &sid,
            &[("X-Phone-Session", s1.id.as_str())],
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"iphone_status","arguments":{}}}),
        )
        .await;
        assert!(st1["result"]["content"][0]["text"].as_str().unwrap().contains("android:phone-a"), "{st1}");

        g.close().await;
    }

    #[tokio::test]
    async fn mcp_activity_trace_and_human_takeover_roundtrip() {
        let (g, _dir) = test_gateway().await;
        let (session, token, rx) = g.create_test_android_session("android:takeover-1").await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        spawn_fake_android(session.clone(), rx, seen.clone());

        let path = format!("/api/sessions/{}/mcp", session.id);
        let sid = init_mcp(&g, &path, &token).await;

        // 1. Tool calls record activity events and touch overlay coordinates in session snapshot.
        let (_, tap) = mcp_post(
            &g,
            &path,
            &token,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"iphone_tap","arguments":{"x":180,"y":360}}}),
        )
        .await;
        assert_ne!(tap["result"]["isError"], true);

        let (st, _, snap_body) = http_call(
            &g,
            Method::GET,
            &format!("/api/sessions/{}", session.id),
            &[("Authorization", &format!("Bearer {token}"))],
            "",
        )
        .await;
        assert_eq!(st, 200);
        let snap: Value = serde_json::from_str(&snap_body).unwrap();
        let events = snap["mcpActivity"]["events"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["tool"], "iphone_tap");
        assert_eq!(events[0]["status"], "ok");
        assert_eq!(events[0]["point"]["x"], 180.0);
        assert_eq!(events[0]["point"]["y"], 360.0);

        // 2. Human takeover pauses MCP call, exposes pending request, keeps manual control usable,
        //    and resumes with user note + fresh screenshot.
        let g_bg = g.clone();
        let path_bg = path.clone();
        let token_bg = token.clone();
        let sid_bg = sid.clone();
        let takeover_task = tokio::spawn(async move {
            mcp_post(
                &g_bg,
                &path_bg,
                &token_bg,
                &sid_bg,
                &[],
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":TAKEOVER_TOOL,"arguments":{"reason":"请输入短信验证码","timeout_seconds":30,"then":"screenshot"}}}),
            )
            .await
        });

        // Wait until the takeover shows up in session snapshot.
        let mut takeover_id = String::new();
        for _ in 0..40 {
            let act = session.mcp_activity.snapshot().await;
            if let Some(id) = act["takeover"]["id"].as_str() {
                assert_eq!(act["takeover"]["reason"], "请输入短信验证码");
                takeover_id = id.to_owned();
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!takeover_id.is_empty(), "takeover did not appear in snapshot");

        // While waiting for human takeover, manual browser commands still succeed without conflict.
        let (st, _, cmd_body) = http_call(
            &g,
            Method::POST,
            &format!("/api/sessions/{}/command", session.id),
            &[("Authorization", &format!("Bearer {}", session.approval_token_for_test())), ("Content-Type", "application/json")],
            &json!({"deviceId":"android:takeover-1","requestId":"manual-during-takeover","tool":"iphone_tap","args":{"x":50,"y":60}}).to_string(),
        )
        .await;
        assert_eq!(st, 200, "manual control during takeover failed: {cmd_body}");

        // Duplicate takeover request is rejected cleanly.
        let (_, dup) = mcp_post(
            &g,
            &path,
            &token,
            &sid,
            &[],
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":TAKEOVER_TOOL,"arguments":{"reason":"dup","timeout_seconds":10}}}),
        )
        .await;
        assert_eq!(dup["result"]["isError"], true);

        // Resume takeover using ADMIN_TOKEN (also works for external bot callbacks).
        let (st, _, resume_body) = http_call(
            &g,
            Method::POST,
            &format!("/api/sessions/{}/takeover/{takeover_id}/resume", session.id),
            &[("Authorization", &format!("Bearer {ADMIN_TOKEN}")), ("Content-Type", "application/json")],
            &json!({"approved": true, "note": "已输入验证码并登录"}).to_string(),
        )
        .await;
        assert_eq!(st, 200, "takeover resume failed: {resume_body}");

        let (mcp_st, takeover_resp) = takeover_task.await.unwrap();
        assert_eq!(mcp_st, 200);
        assert_ne!(takeover_resp["result"]["isError"], true, "{takeover_resp}");
        let blocks = takeover_resp["result"]["content"].as_array().unwrap();
        assert!(blocks[0]["text"].as_str().unwrap().contains("已输入验证码并登录"), "{takeover_resp}");
        assert!(blocks.iter().any(|b| b["type"] == "image" && b["mimeType"] == "image/jpeg"), "{takeover_resp}");
        assert!(session.mcp_activity.snapshot().await["takeover"].is_null());

        // 3. Cancelled takeover returns isError=true with reason.
        let g_bg = g.clone();
        let path_bg = path.clone();
        let token_bg = token.clone();
        let sid_bg = sid.clone();
        let cancel_task = tokio::spawn(async move {
            mcp_post(
                &g_bg,
                &path_bg,
                &token_bg,
                &sid_bg,
                &[],
                json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":TAKEOVER_TOOL,"arguments":{"reason":"确认支付","timeout_seconds":30,"then":"none"}}}),
            )
            .await
        });
        let mut tid2 = String::new();
        for _ in 0..40 {
            if let Some(id) = session.mcp_activity.snapshot().await["takeover"]["id"].as_str() {
                tid2 = id.to_owned();
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!tid2.is_empty());
        let (st, _, _) = http_call(
            &g,
            Method::POST,
            &format!("/api/sessions/{}/takeover/{tid2}/resume", session.id),
            &[("Authorization", &format!("Bearer {ADMIN_TOKEN}")), ("Content-Type", "application/json")],
            &json!({"approved": false, "note": "不支付"}).to_string(),
        )
        .await;
        assert_eq!(st, 200);
        let (_, cancel_resp) = cancel_task.await.unwrap();
        assert_eq!(cancel_resp["result"]["isError"], true);
        assert!(cancel_resp["result"]["content"][0]["text"].as_str().unwrap().contains("不支付"), "{cancel_resp}");

        g.close().await;
    }
}

#[cfg(test)]
mod p0a_batch_tests {
    use super::*;
    #[tokio::test]
    async fn p0a_batch_reports_aggregate_delivery_including_wait_only() {
        let (g, s, _, _dir) = crate::gateway::boundary_tests::fixture().await;
        let handler = GatewayMcp { target: Target::Pinned(Arc::downgrade(&s)) };
        for (steps, expected) in
            [(json!([{"tool":"wait","seconds":0}]), "not_sent"), (json!([{"tool":"iphone_tap","x":1,"y":2}]), "sent")]
        {
            let args = json!({"steps":steps});
            let result = handler
                .handle_batch(
                    &s,
                    args.as_object().unwrap(),
                    ThenOpts { then: Then::None, settle_ms: 0, settle_auto: false },
                    s.cancel.clone(),
                )
                .await;
            assert_eq!(result.structured_content.unwrap_or_default()["delivery"], expected);
        }
        g.close().await;
    }
}

#[cfg(test)]
mod p0a_selection_tests {
    use super::*;
    #[tokio::test]
    async fn p0a_pool_selection_reports_sent_and_rejection_is_preflight_not_sent() {
        let (g, s, sent, _dir) = crate::gateway::boundary_tests::fixture().await;
        let handler = GatewayMcp { target: Target::Pool { gateway: Arc::downgrade(&g), selected: Default::default() } };
        for device in [s.device.serial_number.as_str(), "auto"] {
            let args = json!({"device":device});
            let result = handler.handle_select_device(args.as_object().unwrap()).await;
            assert_eq!(result.structured_content.unwrap_or_default()["delivery"], "sent");
        }
        let args = json!({"device":"missing"});
        let result = handler.handle_select_device(args.as_object().unwrap()).await;
        let data = result.structured_content.unwrap_or_default();
        assert_eq!(data["delivery"], "not_sent");
        assert_eq!(data["stage"], "preflight");
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        g.close().await;
    }
}

#[cfg(test)]
mod p2_selection_tests {
    use super::*;
    #[tokio::test]
    async fn p2_legacy_takeover_errors_hide_unknown_values() {
        if !ictl_mcp::contract::legacy_parser_enabled() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "mcp::p2_selection_tests::p2_legacy_takeover_errors_hide_unknown_values"])
                .env(ictl_mcp::contract::LEGACY_PARSER_ENV, "1")
                .output()
                .unwrap();
            assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stdout));
            return;
        }
        let (g, s, _sent, _dir) = crate::gateway::boundary_tests::fixture().await;
        let handler = GatewayMcp { target: Target::Pinned(Arc::downgrade(&s)) };
        let result = handler
            .handle_human_takeover(
                &s,
                json!({"reason":"verify","then":"SYNTHETIC_SECRET"}).as_object().unwrap(),
                CancellationToken::new(),
            )
            .await;
        assert_eq!(result.is_error, Some(true));
        assert!(!format!("{result:?}").contains("SYNTHETIC_SECRET"));
        g.close().await;
    }

    #[tokio::test]
    async fn p2_fallback_select_rejects_non_string_without_clearing_selection() {
        let (g, s, _sent, _dir) = crate::gateway::boundary_tests::fixture().await;
        let selected = Arc::new(tokio::sync::Mutex::new(Some(s.id.clone())));
        let handler = GatewayMcp { target: Target::Pool { gateway: Arc::downgrade(&g), selected: selected.clone() } };
        for value in [json!(123), json!(true), json!(null), json!({"SECRET":"SECRET"})] {
            let result = handler.handle_select_device(json!({"device":value}).as_object().unwrap()).await;
            assert_eq!(result.is_error, Some(true));
            assert_eq!(*selected.lock().await, Some(s.id.clone()));
        }
        g.close().await;
    }
}
