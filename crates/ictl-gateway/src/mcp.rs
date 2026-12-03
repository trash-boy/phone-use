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
};
use axum::{
    body::{Body, to_bytes},
    response::Response as AxumResponse,
};
use bytes::Bytes;
use http_body_util::Full;
use ictl_mcp::{
    Step, THEN_LIMIT, THEN_SETTLE_MS, Then, ThenOpts, batch_steps, check_args, instructions, parse_then, tap_missed,
    to_request, to_result, tools, wants_alert_check,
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
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

/// Maximum JSON-RPC request body accepted on `/mcp` and `/api/sessions/{id}/mcp`.
pub const MAX_MCP_BODY: usize = 1024 * 1024;

/// Optional header on `/mcp` to target a specific active gateway session.
pub const SESSION_HEADER: &str = "x-phone-session";

/// Host-local developer tools are never exposed on the remote gateway.
const BLOCKED_TOOLS: [&str; 6] = [
    "iphone_app_logs",
    "iphone_crash_reports",
    "iphone_install_app",
    "iphone_uninstall_app",
    "iphone_web_targets",
    "iphone_web_eval",
];

const REMOTE_URL_SCHEMES: [&str; 5] = ["http", "https", "tel", "sms", "mailto"];
const MAX_URL_LEN: usize = 4096;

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

fn remote_tools(include_select: bool) -> Vec<Tool> {
    tools()
        .into_iter()
        .filter(|t| {
            let name = t.name.as_ref();
            !BLOCKED_TOOLS.contains(&name) && (include_select || name != "iphone_select_device")
        })
        .collect()
}

fn validate_remote_request(req: &Request, platform: Platform) -> Result<(), String> {
    match req {
        Request::OpenUrl { url } => {
            if url.is_empty() || url.len() > MAX_URL_LEN || url.chars().any(char::is_control) {
                return Err("Invalid URL".into());
            }
            let Some((scheme, _)) = url.split_once(':') else {
                return Err("Invalid URL: missing scheme".into());
            };
            let scheme = scheme.to_ascii_lowercase();
            if !REMOTE_URL_SCHEMES.contains(&scheme.as_str()) {
                return Err(format!("Unsupported URL scheme '{scheme}'; allowed: {}", REMOTE_URL_SCHEMES.join(", ")));
            }
        }
        Request::PressButton { button } if platform == Platform::Ios && button == "back" => {
            return Err("Back is supported on Android only".into());
        }
        _ => {}
    }
    Ok(())
}

fn platform_label(platform: Platform) -> &'static str {
    match platform {
        Platform::Ios => "iOS",
        Platform::Android => "Android",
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
                "\n\nRemote Gateway Mode: connected phones (iOS or Android) are bridged from a browser session. \
                 Use iphone_list_devices to inspect connected sessions and iphone_select_device (by deviceId, session ID, or 'auto') to switch."
            }
            Target::Pinned(_) => {
                "\n\nRemote Gateway Mode (Pinned Session): scoped to a single browser-connected phone (iOS or Android)."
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
        let fut = self.call_tool_inner(request, &context, cancel.clone());
        let result = tokio::select! {
            biased;
            r = fut => r,
            _ = cancel.cancelled() => CallToolResult::error(vec![ContentBlock::text(
                ictl_l10n::tr!("调用已取消", "Call cancelled")
            )]),
        };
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
        let name = request.name.as_ref();
        let args = request.arguments.unwrap_or_default();

        if BLOCKED_TOOLS.contains(&name) {
            return to_result(Response::error(format!("Tool '{name}' is disabled on the remote gateway")));
        }
        if matches!(self.target, Target::Pinned(_)) && name == "iphone_select_device" {
            return to_result(Response::error(
                "This MCP endpoint is pinned to a single session; switching devices is only available on /mcp",
            ));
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

        if name == "iphone_batch" {
            return self.handle_batch(&session, &args, then, cancel).await;
        }

        let req = match to_request(name, &args) {
            Ok(r) => r,
            Err(e) => return to_result(Response::error(e)),
        };
        if let Err(e) = validate_remote_request(&req, session.device.platform) {
            return to_result(Response::error(e));
        }

        let resp = self.dispatch(&session, &req, cancel.clone()).await;
        match resp {
            Response::Text { text, outcome, .. } if req.is_device_action() => {
                let check = session.device.platform == Platform::Ios
                    && wants_alert_check(&req)
                    && !outcome.is_some_and(|o| o.alert_reported);
                let settle = !tap_missed(outcome);
                self.finish(&session, text, false, then, check, settle, cancel).await
            }
            Response::Error { message, .. } if then.then != Then::None && req.is_device_action() => {
                self.finish(&session, message, true, then, false, false, cancel).await
            }
            other => to_result(other),
        }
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
        let Target::Pool { gateway, selected } = &self.target else {
            return to_result(Response::error("Switching devices is only available on /mcp"));
        };
        let Some(g) = gateway.upgrade() else {
            return to_result(Response::error("Gateway is closing"));
        };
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
            Err(api_err) => Response::error(api_err.message),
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
                Step::Request { tool, req } => match self.dispatch(session, req, cancel.clone()).await {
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
                },
            }
        }
        let check =
            !failed && session.device.platform == Platform::Ios && !last_outcome.is_some_and(|o| o.alert_reported);
        let settle = !failed && !tap_missed(last_outcome);
        self.finish(session, lines.join("\n"), failed, then, check, settle, cancel).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn finish(
        &self,
        session: &Session,
        mut text: String,
        failed: bool,
        opts: ThenOpts,
        alert_check: bool,
        settle: bool,
        cancel: CancellationToken,
    ) -> CallToolResult {
        let mut elements = None;
        let mut image = None;
        if opts.then == Then::None {
            if alert_check
                && let Response::Text { text: t, .. } =
                    self.dispatch(session, &Request::AlertCheck, cancel.clone()).await
            {
                text += &t;
            }
        } else {
            if settle {
                if session.device.platform == Platform::Ios {
                    match self.dispatch(session, &Request::Settle { max_ms: opts.settle_ms }, cancel.clone()).await {
                        Response::Text { text: t, .. } => text += &format!("\n{t}"),
                        Response::Error { message, .. } => text += &format!("\n(settle failed: {message})"),
                        _ => {}
                    }
                } else {
                    let wait = Duration::from_millis(opts.settle_ms.min(400));
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {},
                        _ = session.cancel.cancelled() => {},
                        _ = tokio::time::sleep(wait) => {},
                    }
                }
            }
            let read = match opts.then {
                Then::Elements(filter) => {
                    Request::ListElements { filter, limit: THEN_LIMIT, max_age_ms: THEN_SETTLE_MS, keep_locked: false }
                }
                Then::Screenshot(region) => Request::Screenshot { region },
                Then::None => unreachable!(),
            };
            match self.dispatch(session, &read, cancel).await {
                Response::Text { text: t, data, .. } if matches!(read, Request::ListElements { .. }) => {
                    elements = data;
                    text += &ictl_l10n::trf!("\n--- 操作后的界面 ---\n{t}", "\n--- Screen after the action ---\n{t}");
                }
                Response::Image { jpeg_base64, caption, geometry } if matches!(read, Request::Screenshot { .. }) => {
                    image = Some((jpeg_base64, caption, geometry));
                }
                Response::Error { message, .. } => {
                    text += &ictl_l10n::trf!("\n(读界面失败:{message})", "\n(reading the screen failed: {message})");
                }
                _ => {
                    text += ictl_l10n::tr!("\n(未收到请求的界面)", "\n(The requested screen was not returned.)");
                }
            }
        }
        let mut blocks = vec![ContentBlock::text(text)];
        let mut structured = None;
        if let Some((jpeg, caption, geometry)) = image {
            blocks.push(ContentBlock::image(jpeg, "image/jpeg"));
            blocks.push(ContentBlock::text(caption));
            if let Some(g) = geometry {
                structured = Some(json!({
                    "type": "screenshot",
                    "width": g.width,
                    "height": g.height,
                    "point_width": g.point_width,
                    "point_height": g.point_height,
                    "region": g.region,
                    "coordinate_scale": g.coordinate_scale,
                }));
            }
        } else if let Some(
            data @ (ictl_protocol::Data::Elements { .. } | ictl_protocol::Data::ScrollCollection { .. }),
        ) = elements
        {
            structured = serde_json::to_value(data).ok();
        }
        let mut result = if failed { CallToolResult::error(blocks) } else { CallToolResult::success(blocks) };
        result.structured_content = structured;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        controller::Controller,
        gateway::{Config, Gateway},
        model::Model,
        relay::Frame,
    };
    use axum::http::Method;
    use base64::Engine;
    use http_body_util::BodyExt;
    use std::collections::{HashMap, HashSet};
    use tempfile::TempDir;
    use tokio::sync::mpsc;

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
            native: dir.path().join("missing-native"),
            web_dist: dir.path().join("missing-dist"),
        };
        let model = Model::new(&HashMap::new()).unwrap();
        let gateway = Gateway::new(config, model).await.unwrap();
        (gateway, dir)
    }

    fn spawn_fake_android(session: Arc<Session>, mut rx: mpsc::Receiver<Frame>, seen: Arc<Mutex<Vec<Value>>>) {
        let device_id = session.device.serial_number.clone();
        tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                if frame.kind != 14 {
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
                    _ => json!({"kind": "text", "text": format!("ok {op} on {device_id}")}),
                };
                let reply = Frame::json(15, frame.request_id, 0, &json!({"deviceId": device_id, "result": result}));
                if let Some(Controller::Android(c)) = session.controller.get() {
                    let _ = c.handle(reply).await;
                }
            }
        });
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
        let lease = session.claim_task().unwrap();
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
}
