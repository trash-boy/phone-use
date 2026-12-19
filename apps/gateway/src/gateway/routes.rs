//! Gateway HTTP routing, request limits, and route-level access rules.
use super::*;

use phone_use_http::{image_type, local_session_role, role_allows, session_role_allowed};
async fn body(request: Request<Body>) -> Result<Value> {
    body_with_limit(request, MAX_PAYLOAD).await
}
async fn body_with_limit(request: Request<Body>, limit: usize) -> Result<Value> {
    let bytes = tokio::time::timeout(Duration::from_secs(15), to_bytes(request.into_body(), limit))
        .await
        .map_err(|_| ApiError::new(408, "Request body timeout"))?
        .map_err(|_| ApiError::new(413, "Request body too large"))?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| ApiError::new(400, "Invalid JSON body"))?;
    if !value.is_object() {
        return Err(ApiError::new(400, "Invalid JSON body"));
    }
    Ok(value)
}
/// WebSocket subprotocol a relay client offers next to `ictl.token.<token>`;
/// the gateway selects it so browsers accept the upgrade.
const RELAY_PROTOCOL: &str = "ictl.relay";
/// The relay session token, preferring places that stay out of URLs and access
/// logs: an `Authorization: Bearer` header (non-browser clients), then an
/// `ictl.token.<token>` subprotocol (browsers cannot set WebSocket headers),
/// then the legacy `token` query parameter that `relayUrl` still carries.
/// The flag says whether the subprotocol form was used.
fn relay_token(headers: &axum::http::HeaderMap, url: &reqwest::Url) -> (String, bool) {
    if let Some(token) = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|v| !v.is_empty())
    {
        return (token.to_owned(), false);
    }
    let offered = headers.get_all("sec-websocket-protocol").iter().filter_map(|v| v.to_str().ok());
    if let Some(token) =
        offered.flat_map(|v| v.split(',')).find_map(|p| p.trim().strip_prefix("ictl.token.")).filter(|t| !t.is_empty())
    {
        return (token.to_owned(), true);
    }
    (url.query_pairs().find(|(k, _)| k == "token").map(|(_, v)| v.into_owned()).unwrap_or_default(), false)
}
fn require_role(who: Option<&phone_use_auth::Who>, required: Role) -> Result<()> {
    match who {
        Some(who) if role_allows(who.role, required) => Ok(()),
        Some(_) => Err(ApiError::new(403, "Role denied")),
        None => Err(ApiError::new(401, "Authentication required")),
    }
}

/// autoConfirm pre-approves sensitive actions, so an operator cannot opt into it.
/// Scoped execution capabilities retain their existing task semantics.
fn require_auto_confirm_authority(who: Option<&phone_use_auth::Who>, input: &Value) -> Result<()> {
    if input["autoConfirm"] == true && who.is_some_and(|w| w.role != Role::Owner) {
        return Err(ApiError::new(403, "Owner required to pre-approve task actions"));
    }
    Ok(())
}

fn login_host_allowed(g: &Gateway, headers: &http::HeaderMap) -> bool {
    let authorities: Vec<String> = g
        .config
        .origins
        .iter()
        .filter_map(|o| reqwest::Url::parse(o).ok())
        .chain(g.config.public_url.iter().cloned())
        .filter_map(|u| u.as_str().parse::<http::Uri>().ok()?.authority().map(|a| a.as_str().to_owned()))
        .collect();
    phone_use_auth::host_allowed(headers, &authorities)
}

pub(super) async fn handle(State(gateway): State<Arc<Gateway>>, request: Request<Body>) -> Response {
    let origin = request.headers().get("origin").and_then(|h| h.to_str().ok()).map(str::to_owned);
    if origin.as_ref().is_some_and(|o| !gateway.config.origins.contains(o)) {
        return ApiError::new(403, "Origin denied").into_response();
    }
    let mut response = match dispatch(gateway, request).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    };
    if let Some(origin) = origin {
        response.headers_mut().insert("access-control-allow-origin", origin.parse().unwrap());
        response.headers_mut().insert("access-control-expose-headers", "Mcp-Session-Id, ETag".parse().unwrap());
        response.headers_mut().insert("vary", "Origin".parse().unwrap());
    }
    response
}
pub(super) async fn dispatch(g: Arc<Gateway>, request: Request<Body>) -> Result<Response> {
    let entered = Instant::now();
    let control_path = request.method() == Method::POST && request.uri().path().ends_with("/command")
        || request.method() == Method::GET
            && (request.uri().path().ends_with("/screen")
                || request.uri().path().ends_with("/screen.jpg")
                || request.uri().path().ends_with("/preview"));
    let control_deadline = control_path.then(phone_use_protocol::ActionDeadline::admit);
    let path = request.uri().path().to_owned();
    let method = request.method().clone();
    // Fence even requests whose JSON body or model selection is still pending.
    let task_epoch = (method == Method::POST
        && (path.ends_with("/tasks")
            || path.ends_with("/messages")
            || path.ends_with("/guide")
            || path.ends_with("/guide-text")))
    .then(|| g.task_runs.snapshot().0);
    if path == "/ios/device/ws" || path == "/device/ws" {
        let origin = request.headers().get("origin").and_then(|v| v.to_str().ok()).unwrap_or("");
        if !g.config.origins.contains(origin) {
            return Err(ApiError::new(403, "Origin denied"));
        }
        let query = reqwest::Url::parse(&format!("http://gateway{}", request.uri()))
            .map_err(|_| ApiError::new(400, "Invalid relay URL"))?;
        let (token, subprotocol) = relay_token(request.headers(), &query);
        let registry = g.registry.lock().await;
        let session = registry
            .sessions
            .values()
            .find(|s| !s.cancel.is_cancelled() && equal(&token, &s.token))
            .cloned()
            .ok_or_else(|| ApiError::new(401, "Authentication required"))?;
        drop(registry);
        let (mut parts, _) = request.into_parts();
        let ws = WebSocketUpgrade::from_request_parts(&mut parts, &())
            .await
            .map_err(|_| ApiError::new(400, "Invalid WebSocket upgrade"))?;
        if session.attached.swap(true, Ordering::SeqCst) {
            return Err(ApiError::new(409, "Relay already connected"));
        }
        let ws = if subprotocol { ws.protocols([RELAY_PROTOCOL]) } else { ws };
        return Ok(ws
            .max_message_size(MAX_PAYLOAD + relay::HEADER)
            .max_frame_size(MAX_PAYLOAD + relay::HEADER)
            .on_upgrade(move |socket| session.websocket(socket))
            .into_response());
    }
    if method == Method::OPTIONS {
        let mut response = StatusCode::NO_CONTENT.into_response();
        response.headers_mut().insert(
            "access-control-allow-headers",
            "Authorization, Content-Type, If-Match, Mcp-Session-Id, Mcp-Protocol-Version, Last-Event-ID, X-Phone-Session"
                .parse()
                .unwrap(),
        );
        response.headers_mut().insert("access-control-allow-methods", "GET,POST,DELETE,OPTIONS".parse().unwrap());
        return Ok(response);
    }
    if method == Method::GET && path == "/api/config" {
        let mut config = g.model.configuration().await;
        // the page compares it with its own build: an open tab older than the server says to reload
        config["build"] = json!(BUILD);
        config["snapshotGuide"] = json!(true);
        config["snapshotText"] = json!(g.model.observation_mode() != crate::model::ObservationMode::Image);
        return Ok(reply(200, config));
    }
    if path == "/login" && matches!(method, Method::GET | Method::POST) {
        if !login_host_allowed(&g, request.headers())
            || !phone_use_auth::origin_allowed(
                request.headers(),
                |o| g.config.origins.contains(o),
                method == Method::POST,
            )
        {
            return Err(ApiError::new(403, "Login origin denied"));
        }
        let verdict = if method == Method::POST {
            if !request
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.split(';').next() == Some("application/x-www-form-urlencoded"))
            {
                return Err(ApiError::new(415, "Login form required"));
            }
            let bytes = tokio::time::timeout(Duration::from_secs(15), to_bytes(request.into_body(), 4096))
                .await
                .map_err(|_| ApiError::new(408, "Login form timeout"))?
                .map_err(|_| ApiError::new(413, "Login form too large"))?;
            phone_use_auth::form_token(&bytes)
                .filter(|t| !t.trim().is_empty())
                .map_or(Verdict::Missing, |t| g.auth.try_token(&t))
        } else {
            Verdict::Missing
        };
        let mut response = phone_use_auth::login_response_with_command(
            &g.auth,
            verdict,
            g.config.cookie_secure,
            "phone-use-gateway token show <name>",
        );
        if method == Method::GET {
            *response.status_mut() = StatusCode::OK;
        }
        return Ok(response.map(Body::from));
    }
    if let Some(response) = crate::static_files::serve_mounted(&g.config.web_dist, &method, &path, &g.base_path).await {
        return Ok(response);
    }
    let token = request
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("")
        .to_owned();
    let identity = g.auth.identify_headers(request.headers());
    // The existing console tests its Bearer login at GET /api/sessions. Count wrong global
    // credentials too, while leaving scoped execution/approval requests out of the login bucket.
    let global_route = matches!(
        path.as_str(),
        "/mcp"
            | "/api/tasks/history"
            | "/api/fleet"
            | "/api/fleet/tasks"
            | "/api/fleet/stop-all"
            | "/api/sessions"
            | "/api/apple"
    ) || path.starts_with("/api/apple/");
    if global_route && matches!(identity, Verdict::Wrong) && matches!(g.auth.failed(), Verdict::Limited) {
        return Err(ApiError::new(429, "Too many wrong tokens; try again in a minute"));
    }
    let who = match &identity {
        Verdict::Ok(who) => Some(who),
        _ => None,
    };
    if who.is_some_and(|w| !w.bearer)
        && (!login_host_allowed(&g, request.headers())
            || !phone_use_auth::origin_allowed(
                request.headers(),
                |o| g.config.origins.contains(o),
                !matches!(method, Method::GET | Method::HEAD),
            ))
    {
        return Err(ApiError::new(403, "Cookie origin denied"));
    }
    if path == "/mcp" && matches!(method, Method::GET | Method::POST | Method::DELETE) {
        require_role(who, Role::Operate)?;
        return crate::mcp::serve_http(&g.mcp, request).await;
    }
    if matches!(path.as_str(), "/api/fleet" | "/api/fleet/tasks" | "/api/fleet/stop-all") {
        require_role(who, if method == Method::GET && path == "/api/fleet" { Role::View } else { Role::Operate })?;
        return match (method, path.as_str()) {
            (Method::GET, "/api/fleet") => Ok(reply(200, g.fleet().await)),
            (Method::POST, "/api/fleet/tasks") => {
                // A full fleet of 1,024 UUIDs alone exceeds 32 KiB. Use the standard bounded
                // JSON reader; fleet_tasks validates the configured count before any dispatch.
                let input = body(request).await?;
                require_auto_confirm_authority(who, &input)?;
                Ok(reply(200, g.fleet_tasks_at(input, task_epoch.expect("task submission")).await?))
            }
            (Method::POST, "/api/fleet/stop-all") => {
                if !body(request).await?.as_object().unwrap().is_empty() {
                    return Err(ApiError::new(400, "Invalid stop-all request"));
                }
                Ok(reply(202, g.task_runs.stop_all()))
            }
            _ => Err(ApiError::new(404, "Route not found")),
        };
    }
    if method == Method::GET && path == "/api/tasks/history" {
        require_role(who, Role::Owner)?;
        return Ok(reply(200, g.task_store.history().await));
    }
    if method == Method::GET && path == "/api/sessions" {
        require_role(who, Role::Owner)?;
        return Ok(reply(200, json!({"sessions": g.list_sessions().await})));
    }
    if method == Method::POST && path == "/api/sessions" {
        require_role(who, Role::Owner)?;
        let host = request.headers().get("host").and_then(|v| v.to_str().ok()).unwrap_or("127.0.0.1").to_owned();
        let scheme = request.extensions().get::<http::uri::Scheme>().map_or("http", |s| s.as_str()).to_owned();
        let input = body(request).await?;
        let device = validate_device(&input["device"]).map_err(|_| ApiError::new(400, "Invalid device identity"))?;
        let base = g
            .config
            .public_url
            .clone()
            .map(Ok)
            .unwrap_or_else(|| reqwest::Url::parse(&format!("{scheme}://{host}")))
            .map_err(|_| ApiError::new(400, "Invalid host"))?;
        let mut relay = base
            .join(&format!(
                "{}{}",
                g.base_path,
                if device.platform == Platform::Ios { "/ios/device/ws" } else { "/device/ws" }
            ))
            .map_err(|_| ApiError::new(400, "Invalid relay URL"))?;
        relay
            .set_scheme(if base.scheme() == "https" { "wss" } else { "ws" })
            .map_err(|_| ApiError::new(400, "Invalid host"))?;
        let s = g.create_session(device).await?;
        relay.query_pairs_mut().append_pair("token", &s.token);
        return Ok(reply(
            201,
            json!({"id":s.id,"deviceId":s.device.serial_number,"token":s.token,"approvalToken":s.approval_token,"relayUrl":relay.as_str(),"state":"waiting_for_relay"}),
        ));
    }
    if path == "/api/apple" || path.starts_with("/api/apple/") {
        require_role(who, Role::Owner)?;
        return match (method, path.as_str()) {
            (Method::GET, "/api/apple") => Ok(reply(200, g.apple.status().await)),
            (Method::POST, "/api/apple/login") => {
                let input = body_with_limit(request, 4096).await?;
                Ok(reply(200, g.apple.login(&input).await?))
            }
            (Method::POST, "/api/apple/code") => {
                let input = body_with_limit(request, 1024).await?;
                Ok(reply(200, g.apple.code(&input).await?))
            }
            (Method::POST, "/api/apple/logout") => Ok(reply(200, g.apple.logout().await?)),
            _ => Err(ApiError::new(404, "Route not found")),
        };
    }
    let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
    if parts.len() < 3 || parts[0] != "api" || parts[1] != "sessions" || Uuid::parse_str(parts[2]).is_err() {
        return Err(ApiError::new(404, "Route not found"));
    }
    let s = g
        .registry
        .lock()
        .await
        .sessions
        .get(parts[2])
        .cloned()
        .ok_or_else(|| ApiError::new(404, "Session not found"))?;
    let route = &parts[3..];
    if let (&Method::GET, ["media", key]) = (&method, route) {
        if s.cancel.is_cancelled() {
            return Err(ApiError::new(410, "Session closed"));
        }
        return s.attachments.serve(key).await;
    }
    // Global credentials retain only the legacy frame/task/approval overrides.
    // All other session routes require their existing scoped capability.
    let local_role = s.local_attached.then(|| local_session_role(&method, route)).flatten();
    let local_access = match (who, local_role) {
        (Some(who), Some(required)) => {
            require_role(Some(who), required)?;
            true
        }
        _ => false,
    };
    let global_access = local_access || who.is_some_and(|w| session_role_allowed(w.role, &method, route));
    let approval_route = matches!(
        (&method, route),
        (&Method::POST, ["takeover", _, "resume" | "reconcile"] | ["tasks", _, "confirm"] | ["confirmation-preview"])
    );
    let command_route = matches!((&method, route), (&Method::POST, ["command"]));
    let human_authorized = equal(&token, &s.approval_token);
    let browser_approval = (approval_route || command_route) && equal(&token, &s.approval_token);
    if approval_route && !global_access && !browser_approval {
        return Err(ApiError::new(
            403,
            phone_use_l10n::tr!(
                "需要人工批准凭据，MCP 执行令牌不能批准请求",
                "Human approval credentials required; an MCP execution token cannot approve requests"
            ),
        ));
    }
    if s.cancel.is_cancelled() {
        return Err(ApiError::new(401, "Authentication required"));
    }
    if !global_access && !browser_approval && !equal(&token, &s.token) {
        return Err(ApiError::new(401, "Authentication required"));
    }
    match (method, route) {
        (Method::GET | Method::POST | Method::DELETE, ["mcp"]) => crate::mcp::serve_http(&s.mcp, request).await,
        (Method::POST, ["takeover", takeover_id, "reconcile"]) => {
            let input = body(request).await?;
            if input["executorStopped"] != true
                || input["contactReleased"] != true
                || input["generation"].as_u64().is_none()
            {
                return Err(ApiError::new(400, "Confirm executorStopped, contactReleased and current generation"));
            }
            Ok(reply(200, s.mcp_activity.reconcile(takeover_id, input["generation"].as_u64().unwrap()).await?))
        }
        (Method::POST, ["takeover", takeover_id, "resume"]) => {
            let input = body(request).await?;
            if input.as_object().unwrap().keys().any(|k| !["approved", "note"].contains(&k.as_str()))
                || !input["approved"].is_boolean()
                || input.get("note").is_some_and(|v| !v.is_string() && !v.is_null())
            {
                return Err(ApiError::new(400, "Invalid takeover resume request"));
            }
            let approved = input["approved"].as_bool().unwrap();
            let note = input.get("note").and_then(Value::as_str).unwrap_or("");
            Ok(reply(200, s.mcp_activity.resolve_takeover(takeover_id, approved, note).await?))
        }
        (Method::POST, ["diagnostics"]) => {
            // Allow all 64 streams with the expanded, strictly numeric window metrics.
            let input = body_with_limit(request, 64 * 1024).await?;
            crate::transport_diagnostics::record(&s.id, input)?;
            Ok(reply(200, json!({"recorded":true})))
        }
        (Method::POST, ["client-log"]) => {
            let input = body_with_limit(request, 128 * 1024).await?;
            let recorded = crate::client_log::record(&s.id, input)?;
            Ok(reply(200, json!({"recorded":recorded})))
        }
        (Method::POST, ["attachments"]) => {
            let input = body_with_limit(request, crate::attachments::MAX_UPLOAD_BODY).await?;
            Ok(reply(201, s.attachments.add(input).await?))
        }
        (Method::DELETE, ["attachments", attachment]) => {
            s.attachments.delete(attachment).await?;
            Ok(reply(200, json!({"deleted":true})))
        }
        (Method::GET, []) => {
            let mut snapshot = s.snapshot().await;
            if local_access && let Some(who) = who {
                snapshot["canOperate"] = json!(role_allows(who.role, Role::Operate));
                snapshot["canAdmin"] = json!(role_allows(who.role, Role::Owner));
                snapshot["canApprove"] = json!(who.role == Role::Owner);
            }
            Ok(reply(200, snapshot))
        }
        (Method::GET, ["diagnostics"]) if s.local_attached => {
            let snapshot = s.snapshot().await;
            Ok(reply(200, json!({"health":snapshot["health"], "device":snapshot["device"], "ready":snapshot["ready"]})))
        }
        #[cfg(not(feature = "ios-signing"))]
        (Method::GET, ["wda.ipa"]) if s.device.platform == Platform::Ios => {
            Err(ApiError::unavailable(phone_use_l10n::ios_signing_unavailable()))
        }
        #[cfg(feature = "ios-signing")]
        (Method::GET, ["wda.ipa"]) if s.device.platform == Platform::Ios => {
            let (path, size) = g
                .apple
                .signed_ipa(&s.device.serial_number)
                .await
                .ok_or_else(|| ApiError::new(404, "WDA has not been signed for this device yet"))?;
            let file = tokio::fs::File::open(&path).await.map_err(|_| ApiError::new(404, "WDA package not found"))?;
            // Streamed; the package is tens of MB.
            let chunks = futures_util::stream::unfold(file, |mut file| async move {
                use tokio::io::AsyncReadExt;
                let mut buffer = vec![0; 256 * 1024];
                match file.read(&mut buffer).await {
                    Ok(0) => None,
                    Ok(n) => {
                        buffer.truncate(n);
                        Some((Ok::<_, std::io::Error>(bytes::Bytes::from(buffer)), file))
                    }
                    Err(e) => Some((Err(e), file)),
                }
            });
            let mut response = Response::new(Body::from_stream(chunks));
            let headers = response.headers_mut();
            headers.insert("content-type", "application/octet-stream".parse().unwrap());
            headers.insert("content-length", size.into());
            headers.insert("content-disposition", "attachment; filename=\"WDA.ipa\"".parse().unwrap());
            headers.insert("cache-control", "no-store".parse().unwrap());
            Ok(response)
        }
        (Method::DELETE, []) => {
            eprintln!(
                "{} event=session_close_requested session={} reason=api_delete",
                chrono::Utc::now().to_rfc3339(),
                s.id
            );
            s.close_with_reason("api_deleted").await;
            Ok(reply(200, json!({"state":"closed"})))
        }
        (Method::POST, ["command"]) => {
            let deadline = control_deadline
                .expect("control route captured admission")
                .map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
            let origin = s.manual_origin(human_authorized);
            let input = body(request).await?;
            Ok(reply(200, s.run_command_admitted(input, s.cancel.clone(), entered, deadline, origin).await?))
        }
        (Method::GET, ["screen"]) => {
            let deadline = control_deadline
                .expect("control route captured admission")
                .map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
            Ok(reply(200, s.screen_admitted(s.cancel.clone(), None, entered, deadline, true, None).await?.value))
        }
        (Method::GET, ["frame.jpg" | "screen.jpg"]) => {
            let expected = request
                .headers()
                .get("if-match")
                .map(|tag| tag.to_str())
                .transpose()
                .map_err(|_| ApiError::new(400, "Invalid preview ETag"))?;
            // Only a bare single-device preview is allowed to capture on demand.
            if route == ["screen.jpg"] && expected.is_none() {
                let deadline = control_deadline
                    .expect("control route captured admission")
                    .map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
                s.preview_at(entered, deadline).await?;
            }
            let (bytes, etag) = s.cached_frame(expected).await?;
            let mut response = Response::new(Body::from(bytes.to_vec()));
            response.headers_mut().insert("etag", etag.parse().unwrap());
            response.headers_mut().insert("content-type", image_type(&bytes).parse().unwrap());
            response.headers_mut().insert("cache-control", "no-store".parse().unwrap());
            Ok(response)
        }
        (Method::GET, ["preview"]) => {
            let deadline = control_deadline
                .expect("control route captured admission")
                .map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
            let mut preview = s.preview_at(entered, deadline).await?;
            // `?image=0`: the client loads the picture from `screen.jpg`, so skip the base64 copy.
            if request.uri().query().is_some_and(|q| q.split('&').any(|kv| kv == "image=0"))
                && let Some(fields) = preview.as_object_mut()
            {
                fields.remove("imageBase64");
            }
            Ok(reply(200, preview))
        }
        (Method::POST, ["confirmation-preview"]) => {
            if s.local_attached || !human_authorized || token.is_empty() {
                return Err(ApiError::new(403, "Browser approval credential required"));
            }
            let input = body_with_limit(request, 1024).await?;
            let (Some(id), Some(action)) = (input["taskId"].as_str(), input["actionId"].as_str()) else {
                return Err(ApiError::new(400, "Missing confirmation identity"));
            };
            if input.as_object().unwrap().len() != 2 {
                return Err(ApiError::new(400, "Invalid confirmation preview request"));
            }
            Ok(reply(200, s.tasks.confirmation_preview(id, action).await?))
        }
        (Method::POST, ["guide" | "guide-text"]) => {
            let text_only = route == ["guide-text"];
            // Bound concurrency and honor stop-all without claiming device control.
            if s.local_attached || !equal(&token, &s.token) {
                return Err(ApiError::new(403, "WebUSB session credentials required"));
            }
            let ticket = g.task_runs.register(s.clone(), task_epoch.expect("guide registration"))?;
            let cancel = ticket.cancel.clone();
            let _retire = cancel.clone().drop_guard();
            let work = async {
                let input = body(request).await?;
                if text_only {
                    guide::text(&g.model, input, cancel.clone()).await
                } else {
                    guide::explain(&g.model, input, cancel.clone()).await
                }
            };
            let answer = tokio::select! { biased;
                _ = cancel.cancelled() => return Err(ApiError::new(409, "Guide cancelled")),
                result = tokio::time::timeout(s.task_timeout(), work) =>
                    result.map_err(|_| ApiError::unavailable("Guide timed out"))??,
            };
            Ok(reply(200, answer))
        }
        (Method::POST, ["tasks"]) | (Method::POST, ["messages"]) => {
            use crate::tasks::MessageTarget;
            let epoch = task_epoch.expect("task submission");
            // Legacy senders do not supply a context. Pin their intent before
            // reading the body, not after an upload or model lookup finishes.
            let target = if route == ["messages"] { Some(s.tasks.message_target().await) } else { None };
            let base = g.config.public_url.as_ref().map(|u| u.origin().ascii_serialization()).unwrap_or_else(|| {
                let scheme = request.extensions().get::<http::uri::Scheme>().map_or("http", |s| s.as_str());
                format!(
                    "{scheme}://{}",
                    request.headers().get("host").and_then(|v| v.to_str().ok()).unwrap_or("127.0.0.1")
                )
            });
            let input = body(request).await?;
            if input.as_object().unwrap().keys().any(|k| {
                !["instruction", "model", "attachments", "autoConfirm", "messageContext", "frameGuard"]
                    .contains(&k.as_str())
            }) || input.get("autoConfirm").is_some_and(|v| !v.is_boolean())
                || input.get("frameGuard").is_some_and(|v| !v.is_boolean())
            {
                return Err(ApiError::new(400, "Invalid task request"));
            }
            let frame_guard = input["frameGuard"] == true;
            if frame_guard && target.as_ref().is_some_and(|t| !t.starts_task()) {
                return Err(ApiError::new(400, "Frame guard requires a new WebUSB task"));
            }
            if let Some(context) = input.get("messageContext") {
                let target = target.as_ref().ok_or_else(|| ApiError::new(400, "Unexpected message context"))?;
                if *context != target.wire(&s.id, epoch) {
                    return Err(MessageTarget::stale());
                }
            }
            if local_access {
                require_auto_confirm_authority(who, &input)?;
            }
            let base = format!("{base}{}", g.base_path);
            let images = s.attachments.references(input.get("attachments"), &base, &s.id).await?;
            if let Some(target) = &target
                && !target.starts_task()
            {
                if epoch != g.task_runs.snapshot().0 {
                    return Err(MessageTarget::stale());
                }
                let updated = s.tasks.message_to(target, input["instruction"].as_str().unwrap_or(""), images).await?;
                return Ok(reply(200, updated));
            }
            let model = g.model.select(input.get("model")).await?;
            let ticket = g.task_runs.register(s.clone(), epoch)?;
            // Once registered no competing start can replace this session's task.
            if let Some(target) = target
                && s.tasks.message_target().await != target
            {
                return Err(MessageTarget::stale());
            }
            Ok(reply(
                201,
                s.tasks
                    .start_registered(
                        ticket,
                        input["instruction"].as_str().unwrap_or(""),
                        model,
                        images,
                        input["autoConfirm"] == true,
                        frame_guard,
                    )
                    .await?,
            ))
        }
        (Method::POST, ["tasks", task, "stop"]) => {
            if !body(request).await?.as_object().unwrap().is_empty() {
                return Err(ApiError::new(400, "Invalid stop request"));
            }
            Ok(reply(200, s.tasks.stop(task).await?))
        }
        (Method::POST, ["tasks", task, "instruction"]) => {
            let target = s.tasks.message_target().await;
            let input = body(request).await?;
            if input.as_object().unwrap().keys().any(|k| !["instruction"].contains(&k.as_str()))
                || !input["instruction"].is_string()
            {
                return Err(ApiError::new(400, "Invalid instruction update"));
            }
            Ok(reply(200, s.tasks.steer_to(task, &target, input["instruction"].as_str().unwrap()).await?))
        }
        (Method::POST, ["tasks", task, "confirm"]) => {
            let input = body(request).await?;
            if input.as_object().unwrap().keys().any(|k| !["actionId", "approved"].contains(&k.as_str()))
                || !input["actionId"].is_string()
                || !input["approved"].is_boolean()
            {
                return Err(ApiError::new(400, "Invalid confirmation request"));
            }
            Ok(reply(
                200,
                s.tasks
                    .confirm(task, input["actionId"].as_str().unwrap(), input["approved"].as_bool().unwrap())
                    .await?,
            ))
        }
        _ => Err(ApiError::new(404, "Route not found")),
    }
}
