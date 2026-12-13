use super::*;
use std::sync::atomic::AtomicUsize;

pub(crate) fn test_jpeg() -> &'static str {
    static IMAGE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        use base64::Engine;
        let mut buf = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(1, 1).write_to(&mut buf, image::ImageFormat::Jpeg).unwrap();
        base64::engine::general_purpose::STANDARD.encode(buf.into_inner())
    });
    &IMAGE
}

pub(crate) async fn fixture() -> (Arc<Gateway>, Arc<Session>, Arc<AtomicUsize>, tempfile::TempDir) {
    fixture_with_input(false, false).await
}
async fn fixture_with_input(
    delay_input: bool,
    unknown_input: bool,
) -> (Arc<Gateway>, Arc<Session>, Arc<AtomicUsize>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let gateway = Gateway::new(
        Config {
            token: "fixture".into(),
            tokens_file: Some(dir.path().join("gateway-tokens.json")),
            cookie_secure: false,
            port: 8787,
            origins: HashSet::from(["http://localhost".into()]),
            public_url: None,
            runtime: dir.path().into(),
            web_dist: dir.path().into(),
            ddi_url: None,
            apple: Default::default(),
        },
        // Scheduling fixtures require a configured planner but no host CLI.
        // No external provider is used. Tests drive the relay in memory.
        Model::new(&HashMap::from([
            ("LLM_BACKEND".into(), "openai".into()),
            ("LLM_BASE_URL".into(), "http://127.0.0.1:0/v1".into()),
            ("LLM_MODEL".into(), "fixture".into()),
            ("LLM_API_KEY".into(), "fixture".into()),
        ]))
        .unwrap(),
    )
    .await
    .unwrap();
    let device = Device {
        platform: Platform::Android,
        serial_number: "android:fixture".into(),
        vendor_id: 1,
        product_id: 1,
        product_name: None,
    };
    let session = gateway.create_session(device).await.unwrap();
    let (outbound, mut frames) = mpsc::channel(10);
    let controller = BrowserController::new(
        Platform::Android,
        session.device.serial_number.clone(),
        outbound,
        session.cancel.clone(),
    );
    assert!(session.controller.set(controller.clone()).is_ok());
    let sent = Arc::new(AtomicUsize::new(0));
    let counter = sent.clone();
    tokio::spawn(async move {
        while let Some(frame) = frames.recv().await {
            if frame.kind == relay::REQUEST {
                counter.fetch_add(1, Ordering::SeqCst);
                let request: Value = serde_json::from_slice(&frame.payload).unwrap();
                // Screenshots answer slowly so identical reads can pile up behind them.
                if request["request"]["op"] == "screenshot" {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                if delay_input && request["request"]["op"] == "tap" {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                let result = if unknown_input && request["request"]["op"] == "tap" {
                    json!({"kind":"error","message":"lost input receipt","failure":{"delivery":"unknown","stage":"reply"}})
                } else if request["request"]["op"] == "screenshot" {
                    json!({"kind":"image","jpeg_base64":test_jpeg(),"caption":"fixture"})
                } else {
                    json!({"kind":"text","text":"dispatched"})
                };
                controller
                    .handle_result(crate::relay::Frame::json(
                        crate::relay::RESULT,
                        frame.request_id,
                        &json!({"deviceId":"android:fixture","result":result}),
                    ))
                    .await
                    .unwrap();
            }
        }
    });
    (gateway, session, sent, dir)
}
pub(crate) async fn call(
    g: &Arc<Gateway>,
    method: Method,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let mut request = Request::builder().method(method).uri(path);
    if !token.is_empty() {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let request = match body {
        Some(b) => request.header("content-type", "application/json").body(Body::from(b.to_string())),
        None => request.body(Body::empty()),
    }
    .unwrap();
    let response = match dispatch(g.clone(), request).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    };
    let status = response.status().as_u16();
    let bytes = http_body_util::BodyExt::collect(response.into_body()).await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

pub(crate) fn role_tokens(g: &Gateway) -> Vec<Entry> {
    let store = TokenStore::new(g.config.tokens_file.clone().unwrap());
    let mut entries: Vec<_> = [Role::Owner, Role::Operate, Role::View]
        .into_iter()
        .map(|role| store.add(role.name(), role).unwrap())
        .collect();
    entries.push(Entry { name: "bootstrap".into(), role: Role::Owner, token: "fixture".into(), created: 0 });
    entries
}

#[tokio::test]
async fn named_roles_read_fleet_and_cached_frames_only() {
    let (g, session, sent, _dir) = fixture().await;
    session.cache_screen(Value::Null, Some(Arc::from(&b"\xff\xd8\xfffixture"[..]))).await;
    for entry in role_tokens(&g) {
        assert_eq!(call(&g, Method::GET, "/api/fleet", &entry.token, None).await.0, 200, "{} fleet", entry.name);
        let response = dispatch(
            g.clone(),
            Request::get(format!("/api/sessions/{}/frame.jpg", session.id))
                .header("authorization", format!("Bearer {}", entry.token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(response.status().as_u16(), 200, "{} cached frame", entry.name);
    }
    assert_eq!(sent.load(Ordering::SeqCst), 0, "global reads never ask the device for a fresh observation");
    assert_eq!(session.token.len(), 64);
    assert_eq!(session.approval_token.len(), 64);
    assert!(!equal(&session.token, &session.approval_token));
    g.close().await;
}

async fn wait_for_task_release(session: &Session) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while session.control.task_owned() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("stopped task releases its execution lease");
}

#[tokio::test]
async fn named_roles_are_refused_on_all_session_only_routes() {
    let (g, session, sent, _dir) = fixture().await;
    let base = format!("/api/sessions/{}", session.id);
    let routes = [
        (Method::GET, ""),
        (Method::DELETE, ""),
        (Method::GET, "screen"),
        (Method::GET, "screen.jpg"),
        (Method::GET, "preview"),
        (Method::GET, "wda.ipa"),
        (Method::POST, "command"),
        (Method::GET, "mcp"),
        (Method::POST, "mcp"),
        (Method::DELETE, "mcp"),
        (Method::POST, "tasks"),
        (Method::POST, "messages"),
        (Method::POST, "tasks/missing/instruction"),
        (Method::POST, "attachments"),
        (Method::DELETE, "attachments/missing"),
        (Method::POST, "diagnostics"),
        (Method::POST, "client-log"),
    ];
    for entry in role_tokens(&g) {
        let who = g.auth.verify_token(&entry.token).unwrap();
        let cookie = g.auth.cookie_for(&who, false);
        let pair = cookie.split(';').next().unwrap();
        for (method, route) in &routes {
            let path = if route.is_empty() { base.clone() } else { format!("{base}/{route}") };
            for bearer in [true, false] {
                let request = Request::builder()
                    .method(method.clone())
                    .uri(&path)
                    .header("host", "localhost")
                    .header("origin", "http://localhost")
                    .header("content-type", "application/json");
                let request = if bearer {
                    request.header("authorization", format!("Bearer {}", entry.token))
                } else {
                    request.header("cookie", pair)
                }
                .body(Body::from("{}"))
                .unwrap();
                assert_eq!(
                    handle(State(g.clone()), request).await.status().as_u16(),
                    401,
                    "{} {method} {route}, bearer={bearer}: global roles cannot replace scoped capabilities",
                    entry.name
                );
            }
        }
    }
    assert_eq!(sent.load(Ordering::SeqCst), 0, "reject before dispatch or body validation");
    // Possession of the execution/approval capabilities keeps its pre-F1 meaning.
    assert_eq!(call(&g, Method::GET, &base, &session.token, None).await.0, 200);
    assert_eq!(call(&g, Method::POST, &format!("{base}/command"), &session.token, Some(tap("scoped"))).await.0, 200);
    assert_eq!(
        call(&g, Method::POST, &format!("{base}/command"), &session.approval_token, Some(tap("human"))).await.0,
        200
    );
    assert_eq!(call(&g, Method::DELETE, &base, &session.token, None).await.0, 200);
    g.close().await;
}

#[tokio::test]
async fn named_roles_start_fleet_tasks() {
    let (g, session, _, _dir) = fixture().await;
    for entry in role_tokens(&g) {
        let (status, result) = call(
            &g,
            Method::POST,
            "/api/fleet/tasks",
            &entry.token,
            Some(json!({"sessions":[session.id], "instruction":"Inspect the phone"})),
        )
        .await;
        assert_eq!(status, if entry.role == Role::View { 403 } else { 200 }, "{} fleet tasks", entry.name);
        if entry.role != Role::View {
            assert_eq!(result["results"][0]["ok"], true, "{result}");
            let task = result["results"][0]["task"]["id"].as_str().unwrap();
            assert_eq!(
                call(
                    &g,
                    Method::POST,
                    &format!("/api/sessions/{}/tasks/{task}/stop", session.id),
                    &entry.token,
                    Some(json!({}))
                )
                .await
                .0,
                200
            );
            wait_for_task_release(&session).await;
        }
    }
    g.close().await;
}

#[tokio::test]
async fn named_roles_reserve_session_registration_for_owner_and_deletion_for_capabilities() {
    let (g, session, _, _dir) = fixture().await;
    for entry in role_tokens(&g) {
        let owner = entry.role == Role::Owner;
        assert_eq!(
            call(&g, Method::GET, "/api/sessions", &entry.token, None).await.0,
            if owner { 200 } else { 403 },
            "{} list sessions",
            entry.name
        );
        let mut device = session.device.clone();
        device.serial_number = format!("android:registration-{}", entry.name);
        let (status, created) =
            call(&g, Method::POST, "/api/sessions", &entry.token, Some(json!({"device":device}))).await;
        assert_eq!(status, if owner { 201 } else { 403 }, "{} create session", entry.name);
        let id = created["id"].as_str().unwrap_or(&session.id);
        let route = format!("/api/sessions/{id}");
        assert_eq!(
            call(&g, Method::DELETE, &route, &entry.token, None).await.0,
            401,
            "{} cannot delete with a global credential",
            entry.name
        );
        if owner {
            assert_eq!(call(&g, Method::DELETE, &route, created["token"].as_str().unwrap(), None).await.0, 200);
        }
    }
    g.close().await;
}

#[tokio::test]
async fn named_roles_reserve_apple_admin_for_owner() {
    let (g, _, _, _dir) = fixture().await;
    for entry in role_tokens(&g) {
        for (method, path, input) in [
            (Method::GET, "/api/apple", None),
            (Method::POST, "/api/apple/login", Some(json!({}))),
            (Method::POST, "/api/apple/code", Some(json!({}))),
            (Method::POST, "/api/apple/logout", Some(json!({}))),
        ] {
            let status = call(&g, method, path, &entry.token, input).await.0;
            if entry.role == Role::Owner {
                assert!(![401, 403].contains(&status), "{} {path}", entry.name);
            } else {
                assert_eq!(status, 403, "{} {path}", entry.name);
            }
        }
    }
    g.close().await;
}

#[tokio::test]
async fn named_roles_reserve_human_approval_and_reconciliation_for_owner() {
    let (g, session, _, _dir) = fixture().await;
    let base = format!("/api/sessions/{}", session.id);
    for entry in role_tokens(&g) {
        let (status, _) = call(
            &g,
            Method::POST,
            &format!("{base}/tasks/missing/confirm"),
            &entry.token,
            Some(json!({"actionId":"pending", "approved":true})),
        )
        .await;
        assert_eq!(status, if entry.role == Role::Owner { 409 } else { 403 }, "{} task confirm", entry.name);
        for route in ["resume", "reconcile"] {
            let status =
                call(&g, Method::POST, &format!("{base}/takeover/missing/{route}"), &entry.token, Some(json!({})))
                    .await
                    .0;
            assert_eq!(status, if entry.role == Role::Owner { 400 } else { 403 }, "{} takeover {route}", entry.name);
        }
    }
    g.close().await;
}

#[tokio::test]
async fn named_roles_cannot_preapprove_task_actions_without_owner() {
    let (g, _, _, _dir) = fixture().await;
    for entry in role_tokens(&g) {
        let status =
            call(&g, Method::POST, "/api/fleet/tasks", &entry.token, Some(json!({"autoConfirm":true}))).await.0;
        assert_eq!(status, if entry.role == Role::Owner { 400 } else { 403 }, "{} fleet pre-approval", entry.name);
    }
    g.close().await;
}

#[tokio::test]
async fn named_roles_do_not_replace_scoped_relay_credentials() {
    let (g, _, _, _dir) = fixture().await;
    for entry in role_tokens(&g) {
        let request = Request::get("/device/ws")
            .header("origin", "http://localhost")
            .header("authorization", format!("Bearer {}", entry.token))
            .body(Body::empty())
            .unwrap();
        assert_eq!(dispatch(g.clone(), request).await.err().unwrap().status, 401, "{} relay", entry.name);
    }
    g.close().await;
}

fn login_request(token: &str) -> Request<Body> {
    Request::post("/login")
        .header("host", "localhost")
        .header("origin", "http://localhost")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(format!("token={token}")))
        .unwrap()
}

#[tokio::test]
async fn cookie_login_revocation_and_csrf_checks() {
    let (g, session, _, _dir) = fixture().await;
    let store = TokenStore::new(g.config.tokens_file.clone().unwrap());
    let view = store.add("screen", Role::View).unwrap();
    let page =
        handle(State(g.clone()), Request::get("/login").header("host", "localhost").body(Body::empty()).unwrap()).await;
    assert_eq!(page.status(), 200);
    let page = to_bytes(page.into_body(), 100_000).await.unwrap();
    assert!(String::from_utf8_lossy(&page).contains("phone-use-gateway token show"));
    let response = handle(State(g.clone()), login_request(&view.token)).await;
    assert_eq!(response.status(), 303);
    assert_eq!(response.headers()["location"], "/");
    let cookie = response.headers()["set-cookie"].to_str().unwrap();
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    assert!(!cookie.contains("Secure") && !cookie.contains(&view.token));
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let read = || {
        Request::get("/api/fleet").header("host", "localhost").header("cookie", &cookie).body(Body::empty()).unwrap()
    };
    assert_eq!(handle(State(g.clone()), read()).await.status(), 200);
    let write = Request::post("/api/fleet/tasks")
        .header("host", "localhost")
        .header("cookie", &cookie)
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(handle(State(g.clone()), write).await.status(), 403, "cookies need Origin on writes");
    let foreign = Request::get("/api/fleet")
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("sec-fetch-site", "cross-site")
        .body(Body::empty())
        .unwrap();
    assert_eq!(handle(State(g.clone()), foreign).await.status(), 403);
    // An explicit scoped bearer retains its meaning even with an ambient, less privileged cookie.
    let scoped = Request::get(format!("/api/sessions/{}", session.id))
        .header("authorization", format!("Bearer {}", session.token))
        .header("cookie", &cookie)
        .body(Body::empty())
        .unwrap();
    assert_eq!(handle(State(g.clone()), scoped).await.status(), 200);
    store.renew("screen").unwrap();
    assert_eq!(handle(State(g.clone()), read()).await.status(), 401);
    for (host, origin, site) in [
        ("evil.example", "http://localhost", "same-origin"),
        ("localhost", "https://evil.example", "same-origin"),
        ("localhost", "http://localhost", "cross-site"),
    ] {
        let mut request = login_request("fixture");
        request.headers_mut().insert("host", host.parse().unwrap());
        request.headers_mut().insert("origin", origin.parse().unwrap());
        request.headers_mut().insert("sec-fetch-site", site.parse().unwrap());
        assert_eq!(handle(State(g.clone()), request).await.status(), 403);
    }
    g.close().await;
}

#[tokio::test]
async fn login_rate_limit_preserves_valid_bootstrap_and_named_logins() {
    let (g, _, _, _dir) = fixture().await;
    let named = TokenStore::new(g.config.tokens_file.clone().unwrap()).add("operator", Role::Operate).unwrap();
    for _ in 0..20 {
        assert_eq!(handle(State(g.clone()), login_request("wrong")).await.status(), 401);
    }
    let limited = handle(State(g.clone()), login_request("wrong")).await;
    assert_eq!(limited.status(), 429);
    assert_eq!(limited.headers()["retry-after"], "60");
    for token in ["fixture", &named.token] {
        assert_eq!(handle(State(g.clone()), login_request(token)).await.status(), 303);
    }
    assert_eq!(
        call(&g, Method::GET, "/api/sessions", "wrong", None).await.0,
        429,
        "the existing console Bearer login uses the same limiter"
    );
    // Scoped clients do not consume the login attempt allowance.
    assert_eq!(call(&g, Method::GET, "/api/fleet", "fixture", None).await.0, 200);
    g.close().await;
}

#[tokio::test]
async fn takeover_blocks_mcp_inputs_until_human_returns_and_ai_observes() {
    let (gateway, session, sent, _dir) = fixture().await;
    let tap = phone_use_protocol::Request::Tap { x: 5.0, y: 7.0, count: 1 };
    let (id, _wait) = session.mcp_activity.request_takeover("Inspect".into()).await.unwrap();
    let blocked = session.execute_mcp_request(&tap, CancellationToken::new()).await.unwrap();
    assert_eq!(blocked.delivery(&tap), phone_use_protocol::Delivery::NotSent);
    assert!(matches!(blocked, phone_use_protocol::Response::Error { .. }));
    assert_eq!(sent.load(Ordering::SeqCst), 0);
    let screenshot = phone_use_protocol::Request::Screenshot { region: None };
    assert!(matches!(
        session.execute_mcp_request(&screenshot, CancellationToken::new()).await.unwrap(),
        phone_use_protocol::Response::Image { .. }
    ));
    session.mcp_activity.resolve_takeover(&id, true, "").await.unwrap();
    assert!(matches!(
        session.execute_mcp_request(&tap, CancellationToken::new()).await.unwrap(),
        phone_use_protocol::Response::Error { .. }
    ));
    session.execute_mcp_request(&screenshot, CancellationToken::new()).await.unwrap();
    assert!(matches!(
        session.execute_mcp_request(&tap, CancellationToken::new()).await.unwrap(),
        phone_use_protocol::Response::Text { .. }
    ));
    assert_eq!(sent.load(Ordering::SeqCst), 3);
    gateway.close().await;
}

#[tokio::test]
async fn queued_mcp_action_is_rechecked_at_dispatch_and_manual_input_is_allowed() {
    let (gateway, session, sent, _dir) = fixture().await;
    let (id, _wait) = session.mcp_activity.request_takeover("Inspect".into()).await.unwrap();
    // This job represents an MCP action admitted before takeover but still waiting in the queue.
    let value = json!({"op":"tap","x":5,"y":7,"count":1});
    let result = session
        .execute(JobRequest::Command(value.clone(), CommandSource::Mcp), CancellationToken::new(), None, Instant::now())
        .await
        .unwrap();
    assert_eq!(result.value["failure"]["delivery"], "not_sent");
    assert_eq!(sent.load(Ordering::SeqCst), 0);
    session
        .execute(JobRequest::Command(value, CommandSource::Manual), CancellationToken::new(), None, Instant::now())
        .await
        .unwrap();
    assert_eq!(sent.load(Ordering::SeqCst), 1);
    session.mcp_activity.resolve_takeover(&id, true, "").await.unwrap();
    gateway.close().await;
}

#[tokio::test]
async fn mcp_session_token_cannot_approve_takeover_or_task() {
    let (gateway, session, _, _dir) = fixture().await;
    let (id, _wait) = session.mcp_activity.request_takeover("Inspect".into()).await.unwrap();
    let route = format!("/api/sessions/{}/takeover/{id}/resume", session.id);
    assert_eq!(call(&gateway, Method::POST, &route, &session.token, Some(json!({"approved":true}))).await.0, 403);
    assert_eq!(
        call(
            &gateway,
            Method::POST,
            &format!("/api/sessions/{}/tasks/missing/confirm", session.id),
            &session.token,
            Some(json!({"approved":true}))
        )
        .await
        .0,
        403
    );
    assert_eq!(
        call(&gateway, Method::POST, &route, &session.approval_token, Some(json!({"approved":true}))).await.0,
        200
    );
    let (id, _wait) = session.mcp_activity.request_takeover("Again".into()).await.unwrap();
    let route = format!("/api/sessions/{}/takeover/{id}/resume", session.id);
    assert_eq!(call(&gateway, Method::POST, &route, "fixture", Some(json!({"approved":true}))).await.0, 200);
    gateway.close().await;
}

#[tokio::test]
async fn degraded_device_is_dispatchable_but_not_ready_in_summary_or_fleet() {
    let (gateway, session, _, _dir) = fixture().await;
    session.controller.get().unwrap().handle_event(&relay::Frame::json(relay::EVENT, 0, &json!({"deviceId":session.device.serial_number,"event":{"type":"state","state":"degraded","message":"DDI unavailable","detail":{"ddi":false}}}))).unwrap();
    assert!(session.controller.get().unwrap().state().accepting());
    assert!(!session.summary().await.ready);
    assert_eq!(session.fleet_card().await["ready"], false);
    assert_eq!(session.controller.get().unwrap().snapshot()["ready"], false);
    assert_eq!(session.controller.get().unwrap().snapshot()["device"]["message"], "DDI unavailable");
    gateway.close().await;
}

#[tokio::test]
async fn u1_cached_preview_keeps_capture_identity_age_and_staleness() {
    let (gateway, session, sent, _dir) = fixture().await;
    *session.latest_screen.lock().await = Some(CapturedScreen {
        revision: 7,
        at: Instant::now() - Duration::from_secs(6),
        fresh: false,
        image: json!({"capturedAt":"original-capture","deviceId":"android:fixture"}),
        jpeg: None,
    });
    for _ in 0..2 {
        let image = session.cached_preview().await;
        assert_eq!(image["capturedAt"], "original-capture");
        assert_eq!(image["frameRevision"], 7);
        assert_eq!(image["frameFresh"], false);
        assert!(image["frameAgeMs"].as_u64().unwrap() >= 6000);
    }
    assert_eq!(sent.load(Ordering::SeqCst), 0);
    gateway.close().await;
}

#[tokio::test]
async fn fleet_frame_revision_advances_only_when_a_frame_is_captured() {
    let (gateway, session, _, _dir) = fixture().await;
    assert!(session.fleet_card().await["frameRevision"].is_null());
    for revision in 1..=2 {
        session.cache_screen(Value::Null, Some(Arc::from(&b"frame"[..]))).await;
        for _ in 0..2 {
            assert_eq!(session.fleet_card().await["frameRevision"], revision);
        }
    }
    gateway.close().await;
}

#[tokio::test]
async fn fleet_frame_rejects_superseded_or_invalidated_tags_without_capture() {
    let (gateway, session, sent, _dir) = fixture().await;
    session.cache_screen(Value::Null, Some(Arc::from(&b"A"[..]))).await;
    let a = session.fleet_card().await["frameETag"].as_str().unwrap().to_owned();
    assert_eq!(&*session.cached_frame(Some(&a)).await.unwrap().0, b"A");
    session.cache_screen(Value::Null, Some(Arc::from(&b"B"[..]))).await;
    assert_eq!(session.cached_frame(Some(&a)).await.unwrap_err().status, 412);
    let b = session.fleet_card().await["frameETag"].as_str().unwrap().to_owned();
    assert_eq!(&*session.cached_frame(Some(&b)).await.unwrap().0, b"B");
    session.latest_screen.lock().await.as_mut().unwrap().fresh = false;
    assert_eq!(session.cached_frame(Some(&b)).await.unwrap_err().status, 412);
    let card = session.fleet_card().await;
    let stale = card["frameETag"].as_str().unwrap();
    assert_ne!(b, stale);
    assert_eq!(&*session.cached_frame(Some(stale)).await.unwrap().0, b"B");
    assert_eq!(sent.load(Ordering::SeqCst), 0);
    gateway.close().await;
}

#[tokio::test]
async fn shutdown_waits_until_gateway_close_finishes() {
    let (gateway, session, _, _dir) = fixture().await;
    let upload = json!({"name":"fixture.jpg","mimeType":"image/jpeg","dataBase64":test_jpeg()});
    let attachment = session.attachments.add(upload.clone()).await.unwrap();
    let ids = json!([attachment["id"]]);
    let images = session.attachments.references(Some(&ids), "http://localhost", &session.id).await.unwrap();
    let key = images[0].url.rsplit('/').next().unwrap();
    assert!(session.attachments.serve(key).await.is_ok());
    let closing = session.close_lock.lock().await;
    let serving = tokio::spawn(crate::server::serve_with_shutdown(std::future::pending, gateway.clone(), async {}));
    tokio::time::timeout(Duration::from_secs(5), gateway.cancel.cancelled()).await.unwrap();
    assert!(!serving.is_finished());
    assert!(gateway.registry.lock().await.sessions.contains_key(&session.id));
    drop(closing);
    serving.await.unwrap().unwrap();
    assert!(gateway.registry.lock().await.sessions.is_empty());
    assert_eq!(session.attachments.serve(key).await.unwrap_err().status, 404);
    assert_eq!(session.attachments.add(upload).await.unwrap_err().status, 410);
    assert!(*session.close_lock.lock().await);
}

#[tokio::test]
async fn static_index_never_intercepts_mcp_authentication() {
    let (gateway, _, _, dir) = fixture().await;
    std::fs::write(dir.path().join("index.html"), "<html>app</html>").unwrap();
    assert_eq!(call(&gateway, Method::GET, "/mcp", "", None).await.0, 401);
    let response = dispatch(
        gateway.clone(),
        Request::get("/mcp")
            .header("authorization", "Bearer fixture")
            .header("accept", "text/event-stream")
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert!(!response.headers().get("content-type").is_some_and(|v| v.as_bytes().starts_with(b"text/html")));
    for path in ["/mcp/", "/mcp/child", "/%6dcp"] {
        assert!(crate::static_files::serve(dir.path(), &Method::GET, path).await.is_none());
    }
    gateway.close().await;
}

#[tokio::test]
async fn fleet_lists_devices_and_starts_tasks_only_for_the_controller_token() {
    let (gateway, session, sent, _dir) = fixture().await;
    assert_eq!(call(&gateway, Method::GET, "/api/fleet", "", None).await.0, 401);
    assert_eq!(call(&gateway, Method::GET, "/api/fleet", &session.token, None).await.0, 401);
    let (status, fleet) = call(&gateway, Method::GET, "/api/fleet", "fixture", None).await;
    assert_eq!(status, 200);
    let card = &fleet["devices"][0];
    assert_eq!(card["id"], session.id.as_str());
    assert_eq!(card["deviceId"], "android:fixture");
    assert_eq!(card["platform"], "android");
    assert!(card["task"].is_null() || card["task"].is_object(), "{card}");
    assert!(card["frameAgeMs"].is_null(), "no frame captured yet: {card}");

    let task = |body: Value| call(&gateway, Method::POST, "/api/fleet/tasks", "fixture", Some(body));
    for bad in [
        json!({"sessions":[session.id], "instruction":"  "}),
        json!({"sessions":[], "instruction":"打开设置"}),
        json!({"sessions":[session.id, 7], "instruction":"打开设置"}),
        json!({"sessions":[session.id], "instruction":"打开设置", "extra":1}),
        json!({"sessions":[session.id], "instruction":"打开设置", "autoConfirm":"yes"}),
    ] {
        assert_eq!(task(bad.clone()).await.0, 400, "{bad}");
    }
    assert_eq!(
        call(
            &gateway,
            Method::POST,
            "/api/fleet/tasks",
            &session.token,
            Some(json!({"sessions":[session.id],"instruction":"打开设置"}))
        )
        .await
        .0,
        401
    );
    // each device answers on its own: the connected one starts (or, without an AI model, refuses), an unknown
    // session is reported missing
    let (status, out) =
        task(json!({"sessions":[session.id, "00000000-0000-0000-0000-000000000000"], "instruction":"打开设置"})).await;
    assert_eq!(status, 200, "{out}");
    let results = out["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["session"], session.id.as_str());
    assert_eq!((results[1]["ok"].clone(), results[1]["status"].clone()), (json!(false), json!(404)), "{out}");
    if results[0]["ok"] == true {
        assert_eq!(results[0]["task"]["instruction"], "打开设置");
        // the console stops it with the controller token
        let id = results[0]["task"]["id"].as_str().unwrap();
        let stop = format!("/api/sessions/{}/tasks/{id}/stop", session.id);
        let (status, stopped) = call(&gateway, Method::POST, &stop, "fixture", Some(json!({}))).await;
        assert_eq!(status, 200, "{stopped}");
        let (_, fleet) = call(&gateway, Method::GET, "/api/fleet", "fixture", None).await;
        assert_eq!(fleet["devices"][0]["task"]["id"], id);
    } else {
        assert!(results[0]["error"].as_str().is_some_and(|e| !e.is_empty()), "{out}");
        assert_eq!(sent.load(Ordering::SeqCst), 0);
    }
    gateway.cancel.cancel();
    session.cancel.cancel();
}

#[tokio::test]
async fn controller_token_watches_frames_and_stops_tasks_but_cannot_drive_the_phone() {
    let (gateway, session, sent, _dir) = fixture().await;
    let base = format!("/api/sessions/{}", session.id);
    // no frame yet, and reading it never asks the phone for one
    assert_eq!(call(&gateway, Method::GET, &format!("{base}/frame.jpg"), "fixture", None).await.0, 404);
    assert_eq!(sent.load(Ordering::SeqCst), 0);
    *session.latest_screen.lock().await = Some(CapturedScreen {
        revision: 1,
        at: Instant::now(),
        fresh: true,
        image: Value::Null,
        jpeg: Some(Arc::from(&b"\xff\xd8\xff\xe0fixture"[..])),
    });
    let request = Request::get(format!("{base}/frame.jpg"))
        .header("authorization", "Bearer fixture")
        .body(Body::empty())
        .unwrap();
    let response = dispatch(gateway.clone(), request).await.unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(response.headers()["content-type"], "image/jpeg");
    assert_eq!(sent.load(Ordering::SeqCst), 0);
    let (_, fleet) = call(&gateway, Method::GET, "/api/fleet", "fixture", None).await;
    assert!(fleet["devices"][0]["frameAgeMs"].is_u64(), "{fleet}");
    // stopping an unknown task is answered by the task manager, not refused as unauthenticated
    let (status, _) =
        call(&gateway, Method::POST, &format!("{base}/tasks/none/stop"), "fixture", Some(json!({}))).await;
    assert_ne!(status, 401);
    // but the controller token is not this session's token for anything else
    for (method, route, body) in [
        (Method::POST, "command", Some(tap("admin"))),
        (Method::GET, "screen.jpg", None),
        (Method::GET, "", None),
        (Method::DELETE, "", None),
    ] {
        let path = if route.is_empty() { base.clone() } else { format!("{base}/{route}") };
        assert_eq!(call(&gateway, method.clone(), &path, "fixture", body).await.0, 401, "{method} {route}");
    }
    assert_eq!(sent.load(Ordering::SeqCst), 0);
    gateway.cancel.cancel();
    session.cancel.cancel();
}

#[tokio::test]
async fn deadline_is_rechecked_after_readiness_wait_without_reset() {
    let (gateway, _manual_session, _, _dir) = fixture().await;
    let device = Device {
        platform: Platform::Ios,
        serial_number: "b".repeat(40),
        vendor_id: 1452,
        product_id: 4776,
        product_name: None,
    };
    let session = gateway.create_session(device.clone()).await.unwrap();
    // The browser never reports this iPhone ready.
    let (outbound, _frames) = mpsc::channel(10);
    let browser = BrowserController::new(Platform::Ios, device.serial_number, outbound, session.cancel.clone());
    assert!(session.controller.set(browser).is_ok());
    let deadline =
        phone_use_protocol::ActionDeadline::parse(json!(phone_use_protocol::monotonic_ns().unwrap() + 40_000_000))
            .unwrap();
    tokio::time::pause();
    let running = session.clone();
    let operation = tokio::spawn(async move {
        running
            .execute(
                JobRequest::Command(json!({"op":"tap","x":1,"y":2}), CommandSource::Manual),
                running.cancel.clone(),
                Some(deadline),
                Instant::now(),
            )
            .await
    });
    tokio::task::yield_now().await;
    // Only a short monotonic deadline elapses; the 30s readiness timer is virtual.
    std::thread::sleep(Duration::from_millis(60));
    tokio::time::advance(Duration::from_secs(30)).await;
    let result = operation.await.unwrap();
    assert!(matches!(&result, Err(e) if e.status == 409 && e.message.contains("expired")), "{result:?}");
    assert_eq!(
        session.control.fence().snapshot().phase,
        phone_use_execution::control::ControlPhase::ActorOwned,
        "a preflight rejection has no uncertain input"
    );
    gateway.cancel.cancel();
}

#[tokio::test]
async fn node_lease_blocks_manual_input_until_release_receipt() {
    use phone_use_relay::RelayBackend;
    struct DeviceLease {
        active: bool,
        releasing: CancellationToken,
        acknowledge: CancellationToken,
    }
    impl RelayBackend for DeviceLease {
        fn identity(&self) -> Value {
            json!({"platform":"android","serialNumber":"android:leased","vendorId":1,"productId":1})
        }
        fn supports_task_lease(&self) -> bool {
            true
        }
        async fn task_lease(&mut self, active: bool) -> phone_use_protocol::Response {
            assert_ne!(self.active, active);
            if !active {
                self.releasing.cancel();
                self.acknowledge.cancelled().await;
            }
            self.active = active;
            phone_use_protocol::Response::text("ok")
        }
        async fn handle(&mut self, request: Value) -> phone_use_protocol::Response {
            assert!(self.active);
            assert_eq!(request["op"], "tap");
            assert!((1..=30000).contains(&request["relay_remaining_ms"].as_u64().unwrap()));
            phone_use_protocol::Response::text("ok")
        }
    }
    let (g, _, _, _dir) = fixture().await;
    let releasing = CancellationToken::new();
    let acknowledge = CancellationToken::new();
    let mut backend = DeviceLease { active: false, releasing: releasing.clone(), acknowledge: acknowledge.clone() };
    let mut attachment = g.attach(backend.identity()).await.unwrap();
    let session = attachment.session.clone();
    let node = phone_use_relay::serve_in_process(
        &mut backend,
        "android:leased",
        attachment.to_gateway.clone(),
        &mut attachment.from_gateway,
        std::future::pending(),
    );
    let check = async {
        while session.controller.get().is_none() {
            tokio::task::yield_now().await;
        }
        let lease = session.claim_task().await.unwrap();
        let mut cmd = tap("owned");
        cmd["deviceId"] = json!("android:leased");
        let result =
            session.run_task_command(cmd, crate::tasks::StepDispatch::new(&session.cancel), &lease).await.unwrap();
        assert_eq!(result["text"], "ok");
        drop(lease);
        releasing.cancelled().await;
        assert!(session.manual_admission().is_err());
        acknowledge.cancel();
        while session.control.task_owned() {
            tokio::task::yield_now().await;
        }
        assert!(session.manual_admission().is_ok());
    };
    tokio::select! {
        r = node => panic!("node stopped: {r:?}"),
        r = tokio::time::timeout(Duration::from_secs(3),check) => r.unwrap(),
    }
}

#[tokio::test]
async fn node_cancel_returns_an_explicit_unknown_receipt() {
    use phone_use_relay::RelayBackend;
    struct Slow {
        started: CancellationToken,
        cancelled: CancellationToken,
    }
    impl RelayBackend for Slow {
        fn identity(&self) -> Value {
            json!({"platform":"android","serialNumber":"android:node","vendorId":1,"productId":1})
        }
        async fn handle(&mut self, _: Value) -> phone_use_protocol::Response {
            self.started.cancel();
            std::future::pending().await
        }
        fn cancel(&mut self) {
            self.cancelled.cancel();
        }
    }
    let (g, _, _, _dir) = fixture().await;
    let started = CancellationToken::new();
    let cancelled = CancellationToken::new();
    let mut device = Slow { started: started.clone(), cancelled: cancelled.clone() };
    let mut a = g.attach(device.identity()).await.unwrap();
    let sess = a.session.clone();
    tokio::time::pause();
    let node = phone_use_relay::serve_in_process(
        &mut device,
        "android:node",
        a.to_gateway.clone(),
        &mut a.from_gateway,
        std::future::pending(),
    );
    let check = async {
        while sess.controller.get().is_none() {
            tokio::task::yield_now().await;
        }
        let s = sess.clone();
        let operation = tokio::spawn(async move {
            let mut cmd = tap("running");
            cmd["deviceId"] = json!("android:node");
            s.run_command(cmd, s.cancel.clone()).await
        });
        tokio::time::timeout(Duration::from_secs(2), started.cancelled()).await.unwrap();
        let (_id, _wait) = sess.mcp_activity.request_takeover("Check".into()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), cancelled.cancelled()).await.unwrap();
        let now = tokio::time::Instant::now();
        let result = operation.await.unwrap();
        let elapsed = now.elapsed();
        let phase = sess.control.fence().snapshot().phase;
        assert!(elapsed < Duration::from_secs(2), "after node cancelled: {elapsed:?}, {phase:?}, {result:?}");
        assert_eq!(phase, phone_use_execution::control::ControlPhase::NeedsReconciliation);
        assert_eq!(result.unwrap()["failure"]["delivery"], "unknown");
    };
    tokio::select! { r=node=>panic!("node stopped: {r:?}"), _=check=>{} }
}
fn tap(id: &str) -> Value {
    json!({"deviceId":"android:fixture","requestId":id,"tool":"phone_tap","args":{"x":1,"y":2}})
}

#[tokio::test]
async fn expired_gateway_admission_never_dispatches_or_renews_duplicate() {
    let (_gateway, session, sent, _dir) = fixture().await;
    let deadline =
        phone_use_protocol::ActionDeadline::admit_at(phone_use_protocol::monotonic_ns().unwrap() - 31_000_000_000)
            .unwrap();
    let entered = Instant::now() - Duration::from_secs(31);
    let first = session.run_command_at(tap("expired"), session.cancel.clone(), entered, deadline).await;
    assert!(matches!(&first, Err(error) if error.status == 409 && error.message.contains("expired")), "{first:?}");
    let retry = session.run_command(tap("expired"), session.cancel.clone()).await;
    assert!(matches!(&retry, Err(error) if error.message.contains("expired")), "{retry:?}");
    assert_eq!(sent.load(Ordering::SeqCst), 0);
    let fresh = session.run_command(tap("fresh"), session.cancel.clone()).await.unwrap();
    assert_eq!(session.run_command(tap("fresh"), session.cancel.clone()).await.unwrap(), fresh);
    assert_eq!(sent.load(Ordering::SeqCst), 1);
    session.cancel.cancel();
}

#[tokio::test]
async fn a_task_waits_for_a_running_command_instead_of_failing() {
    let (_gateway, session, _sent, _dir) = fixture().await;
    // a preview screenshot in flight
    let permit = session.manual_admission().unwrap();
    let claiming = {
        let session = session.clone();
        tokio::spawn(async move { session.claim_task().await.map(|_| ()) })
    };
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!claiming.is_finished(), "the task waits while the command runs");
    drop(permit);
    claiming.await.unwrap().expect("the task takes control once the command is done");
    // a task owning the session refuses another at once
    let lease = session.claim_task().await.unwrap();
    let started = Instant::now();
    assert!(session.claim_task().await.is_err());
    assert!(started.elapsed() < Duration::from_secs(1));
    drop(lease);
    session.cancel.cancel();
}

#[tokio::test]
async fn refused_input_preserves_prior_receipts_and_reports_not_sent() {
    let (g, s, sent, _dir) = fixture().await;
    let first = s.run_command(tap("first"), s.cancel.clone()).await.unwrap();
    for i in 1..s.limits.replies {
        let status =
            json!({"deviceId":"android:fixture","requestId":format!("status-{i}"),"tool":"phone_status","args":{}});
        s.run_command(status, s.cancel.clone()).await.unwrap();
    }
    let before = sent.load(Ordering::SeqCst);
    let task = s.claim_task().await.unwrap();
    let (code, refusal) =
        call(&g, Method::POST, &format!("/api/sessions/{}/command", s.id), &s.approval_token, Some(tap("busy"))).await;
    drop(task);
    assert_eq!(code, 409);
    assert_eq!(sent.load(Ordering::SeqCst), before);
    let cached = s.run_command(tap("first"), s.cancel.clone()).await;
    g.close().await;
    assert!(cached.is_ok(), "a refused command evicted an earlier receipt: {cached:?}; refusal={refusal}");
    assert_eq!(cached.unwrap(), first);
    assert_eq!(refusal["executionError"]["delivery"], "not_sent");
    assert_eq!(refusal["executionError"]["stage"], "preflight");
    assert_eq!(sent.load(Ordering::SeqCst), before);
}

#[tokio::test]
async fn evicted_command_cannot_be_dispatched_again() {
    let (_gateway, session, sent, _dir) = fixture().await;
    session.run_command(tap("first"), session.cancel.clone()).await.unwrap();
    session.commands.lock().await.cached.clear();
    let replay = session.run_command(tap("first"), session.cancel.clone()).await.unwrap_err();
    assert!(replay.message.contains("cannot be replayed"), "{}", replay.message);
    assert_eq!(sent.load(Ordering::SeqCst), 1);
    session.cancel.cancel();
}

#[tokio::test]
async fn mcp_reads_are_not_shared_and_each_trace_counts_its_own_io() {
    use crate::mcp::{CALL_TRACE, CallTrace};
    let (_gateway, session, sent, _dir) = fixture().await;
    let first = CallTrace::fresh();
    let second = CallTrace::fresh();
    let request = phone_use_protocol::Request::Screenshot { region: None };
    let (a, b) = tokio::join!(
        CALL_TRACE.scope(first.clone(), session.execute_mcp_request(&request, session.cancel.clone())),
        CALL_TRACE.scope(second.clone(), session.execute_mcp_request(&request, session.cancel.clone())),
    );
    assert!(matches!(a.unwrap(), phone_use_protocol::Response::Image { .. }));
    assert!(matches!(b.unwrap(), phone_use_protocol::Response::Image { .. }));
    assert_eq!(sent.load(Ordering::SeqCst), 2);
    assert_eq!(first.requests.load(Ordering::Relaxed), 1);
    assert_eq!(second.requests.load(Ordering::Relaxed), 1);
    session.cancel.cancel();
}

#[tokio::test]
async fn screenshots_cannot_share_across_a_queued_write() {
    let (_gateway, session, sent, _dir) = fixture().await;
    let shot = |id: &str| json!({"deviceId":"android:fixture","requestId":id,"tool":"phone_screenshot","args":{}});
    // Poll in admission order while the first capture is outstanding. A second reader
    // on the far side of the tap should still be able to join the *new* capture.
    let (before, tap_result, after, joined) = tokio::join!(biased;
        session.run_command(shot("before"), session.cancel.clone()),
        session.run_command(tap("write"), session.cancel.clone()),
        session.run_command(shot("after"), session.cancel.clone()),
        session.run_command(shot("joined"), session.cancel.clone()),
    );
    let (before, after, joined) = (before.unwrap(), after.unwrap(), joined.unwrap());
    tap_result.unwrap();
    assert_eq!(sent.load(Ordering::SeqCst), 3);
    assert!(before.get("traceLinks").is_none());
    assert_eq!(after["traceLinks"].as_array().unwrap().len(), 2);
    assert_eq!(after["traceLinks"], joined["traceLinks"]);
    session.cancel.cancel();
}

#[tokio::test]
async fn identical_queued_reads_share_one_device_call() {
    let (_gateway, session, sent, _dir) = fixture().await;
    let shot = |id: &str| json!({"deviceId":"android:fixture","requestId":id,"tool":"phone_screenshot","args":{}});
    let (a, b, c) = tokio::join!(
        session.run_command(shot("shot-a"), session.cancel.clone()),
        session.run_command(shot("shot-b"), session.cancel.clone()),
        session.run_command(shot("shot-c"), session.cancel.clone()),
    );
    let (a, b, c) = (a.unwrap(), b.unwrap(), c.unwrap());
    for result in [&a, &b, &c] {
        assert_eq!(result["kind"], "image");
        let links = result["traceLinks"].as_array().unwrap();
        assert_eq!(links.len(), 3);
        assert!(links.iter().all(|link| link["shared"] == true && link["ioTraceId"] == links[0]["traceId"]));
        assert_eq!(links[0]["role"], "owner");
        assert!(links[1..].iter().all(|link| link["role"] == "waiter"));
    }
    assert_ne!(a["operationId"], b["operationId"]);
    assert_ne!(b["operationId"], c["operationId"]);
    assert_eq!(sent.load(Ordering::SeqCst), 1, "identical reads must not each reach the device");
    assert!(session.shared_reads.lock().await.is_empty());
    // Once finished, the next read is a fresh device call; actions are never shared.
    session.run_command(shot("shot-d"), session.cancel.clone()).await.unwrap();
    let (x, y) = tokio::join!(
        session.run_command(tap("tap-x"), session.cancel.clone()),
        session.run_command(tap("tap-y"), session.cancel.clone()),
    );
    x.unwrap();
    y.unwrap();
    assert_eq!(sent.load(Ordering::SeqCst), 4);
    session.cancel.cancel();
}

#[tokio::test]
async fn a_cancelled_waiter_does_not_fail_the_shared_read() {
    let (_gateway, session, sent, _dir) = fixture().await;
    let shot = |id: &str| json!({"deviceId":"android:fixture","requestId":id,"tool":"phone_screenshot","args":{}});
    let cancel = CancellationToken::new();
    let first = {
        let session = session.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move { session.run_command(shot("first"), cancel).await })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    let second = {
        let session = session.clone();
        tokio::spawn(async move { session.run_command(shot("second"), session.cancel.clone()).await })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    cancel.cancel();
    assert_eq!(first.await.unwrap().unwrap_err().status, 409);
    assert_eq!(second.await.unwrap().unwrap()["kind"], "image");
    assert_eq!(sent.load(Ordering::SeqCst), 1);
    session.cancel.cancel();
}
mod m6a_tests {
    include!("../m6a_tests.rs");
}

#[tokio::test]
async fn late_mcp_frame_cannot_become_fresh_after_write() {
    let (g, s, sent, _dir) = fixture().await;
    let req = phone_use_protocol::Request::Screenshot { region: None };
    let shot = s.execute_mcp_request(&req, s.cancel.clone());
    tokio::pin!(shot);
    assert!(futures_util::poll!(&mut shot).is_pending());
    // The screenshot caller is descheduled; the session worker remains live.
    let tap_result = s.run_command(tap("write"), s.cancel.clone()).await.unwrap();
    assert_eq!(tap_result["kind"], "text");
    assert_eq!(sent.load(Ordering::SeqCst), 2);
    assert!(matches!(shot.await.unwrap(), phone_use_protocol::Response::Image { .. }));
    let cached = s.cached_preview().await;
    let _ = s.preview().await.unwrap();
    let count = sent.load(Ordering::SeqCst);
    assert_eq!(cached["frameFresh"], false);
    assert_eq!(cached["frameRevision"], 1);
    assert_eq!(s.cached_preview().await["frameRevision"], 2);
    g.close().await;
    assert_eq!(count, 3, "device preview reused the earlier MCP capture after a successful tap");
}

#[tokio::test]
async fn preview_and_image_must_describe_same_capture() {
    let (gw, s, sent, _dir) = fixture().await;
    let a = Arc::<[u8]>::from(&b"frame-A"[..]);
    s.cache_screen(json!({"caption":"portrait","deviceId":"android:fixture","capturedAt":"A"}), Some(a)).await;
    let base = format!("/api/sessions/{}", s.id);
    let (status, meta) = call(&gw, Method::GET, &format!("{base}/preview?image=0"), &s.token, None).await;
    assert_eq!(status, 200);
    assert_eq!(meta["capturedAt"], "A");
    assert_eq!(meta["frameRevision"], 1);
    let image = |tag: &str| {
        Request::get(format!("{base}/screen.jpg"))
            .header("authorization", format!("Bearer {}", s.token))
            .header("if-match", tag)
            .body(Body::empty())
            .unwrap()
    };
    let tag_a = meta["frameETag"].as_str().unwrap();
    let reply = dispatch(gw.clone(), image(tag_a)).await.unwrap();
    assert_eq!(reply.headers()["etag"], tag_a);
    let bytes = http_body_util::BodyExt::collect(reply.into_body()).await.unwrap().to_bytes();
    assert_eq!(&bytes[..], b"frame-A");
    s.cache_screen(
        json!({"caption":"landscape","deviceId":"android:fixture","capturedAt":"B"}),
        Some(Arc::from(&b"frame-B"[..])),
    )
    .await;
    assert_eq!(dispatch(gw.clone(), image(tag_a)).await.unwrap_err().status, 412);
    let (_, next) = call(&gw, Method::GET, &format!("{base}/preview?image=0"), &s.token, None).await;
    let tag_b = next["frameETag"].as_str().unwrap();
    assert_ne!(tag_a, tag_b);
    assert_eq!(next["caption"], "landscape");
    let reply = dispatch(gw.clone(), image(tag_b)).await.unwrap();
    let bytes = http_body_util::BodyExt::collect(reply.into_body()).await.unwrap().to_bytes();
    assert_eq!(&bytes[..], b"frame-B");
    // Invalidating a frame without replacing it must also invalidate its fresh ETag.
    s.latest_screen.lock().await.as_mut().unwrap().fresh = false;
    assert_eq!(dispatch(gw.clone(), image(tag_b)).await.unwrap_err().status, 412);
    let stale = s.cached_preview().await;
    assert_eq!(stale["frameFresh"], false);
    assert_ne!(stale["frameETag"], tag_b);
    assert_eq!(sent.load(Ordering::SeqCst), 0, "conditional reads must not capture again");
    gw.close().await;
}

#[tokio::test]
async fn freshly_captured_and_cached_previews_share_an_etag() {
    let (gw, s, sent, _dir) = fixture().await;
    let first = s.preview().await.unwrap();
    let cached = s.cached_preview().await;
    assert!(first["frameETag"].is_string());
    assert_eq!(first["frameETag"], cached["frameETag"]);
    assert_eq!(first["frameRevision"], cached["frameRevision"]);
    assert_eq!(sent.load(Ordering::SeqCst), 1);
    gw.close().await;
}

#[tokio::test]
async fn stop_all_includes_tasks_waiting_for_admission() {
    let (g, slow, _, _dir) = fixture().await;
    let (fast, _, _frames) = g.create_test_android_session("android:fast").await;
    let _held = slow.manual_admission().unwrap();
    let submit = {
        let g = g.clone();
        let ids = json!([fast.id, slow.id]);
        tokio::spawn(async move { g.fleet_tasks(json!({"sessions":ids,"instruction":"go home"})).await.unwrap() })
    };
    tokio::time::timeout(Duration::from_secs(3), async {
        while !fast.tasks.active().await || !slow.control.task_owned() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let fleet = g.fleet().await;
    // Only one card has an ID. Stopping just the visible card would miss the other device.
    assert_eq!(fleet["devices"].as_array().unwrap().iter().filter(|d| d["task"]["id"].is_string()).count(), 1);
    assert_eq!(fleet["registeredTasks"], 2);
    assert!(!submit.is_finished());
    let (status, stopped) = call(&g, Method::POST, "/api/fleet/stop-all", "fixture", Some(json!({}))).await;
    assert_eq!(status, 202);
    assert_eq!(stopped["stopRequested"], 2);
    assert_ne!(stopped["taskEpoch"], fleet["taskEpoch"]);
    // Cancellation must not depend on the caller releasing this permit.
    let result = tokio::time::timeout(Duration::from_secs(2), submit).await.unwrap().unwrap();
    assert_eq!(result["results"][1]["ok"], false);
    assert_eq!(result["results"][1]["status"], 409);
    drop(_held);
    tokio::time::timeout(Duration::from_secs(2), async {
        while g.task_runs.snapshot().1 > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(fast.tasks.snapshot().await["state"], "stopped");
    assert!(slow.tasks.snapshot().await.is_null());
    assert!(!slow.control.task_owned());
    g.close().await;
}

#[tokio::test]
async fn preview_is_not_actor_observation() {
    let (g, s, calls, _dir) = fixture().await;
    let (id, _waiting) = s.mcp_activity.request_takeover("inspect".into()).await.unwrap();
    s.mcp_activity.resolve_takeover(&id, true, "").await.unwrap();
    assert!(s.mcp_activity.needs_reobserve().await);
    let (status, _) = call(&g, Method::GET, &format!("/api/sessions/{}/preview?image=0", s.id), &s.token, None).await;
    assert_eq!(status, 200);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(s.mcp_activity.needs_reobserve().await, "browser preview alone cleared the AI re-observation requirement");
    let shot = json!({"deviceId":"android:fixture","requestId":"manual-shot","tool":"phone_screenshot","args":{}});
    let (status, _) = call(&g, Method::POST, &format!("/api/sessions/{}/command", s.id), &s.token, Some(shot)).await;
    assert_eq!(status, 200);
    assert!(s.mcp_activity.needs_reobserve().await);
    s.execute_mcp_request(&phone_use_protocol::Request::Screenshot { region: None }, s.cancel.clone()).await.unwrap();
    assert!(!s.mcp_activity.needs_reobserve().await);
    g.close().await;
}
#[tokio::test]
async fn old_message_never_changes_new_task() {
    let (g, _, _, _dir) = fixture().await;
    let (s, token, _frames) = g.create_test_android_session("android:message").await;
    let original = s.tasks.start(s.clone(), "Inspect the first page", g.model.clone(), vec![], false).await.unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
    let request = Request::post(format!("/api/sessions/{}/messages", s.id))
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from_stream(futures_util::stream::once(async move { Ok::<_, std::io::Error>(rx.await.unwrap()) })))
        .unwrap();
    let old = dispatch(g.clone(), request);
    tokio::pin!(old);
    assert!(futures_util::poll!(&mut old).is_pending());
    let (code, _) = call(&g, Method::POST, "/api/fleet/stop-all", "fixture", Some(json!({}))).await;
    assert_eq!(code, 202);
    tokio::time::timeout(Duration::from_secs(2), async {
        while g.task_runs.snapshot().1 > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let new = s.tasks.start(s.clone(), "Inspect the second page", g.model.clone(), vec![], false).await.unwrap();
    assert_ne!(original["id"], new["id"]);
    tx.send(json!({"instruction":"Old task instruction"}).to_string()).unwrap();
    let status = match old.await {
        Ok(response) => response.status().as_u16(),
        Err(e) => e.status,
    };
    let now = s.tasks.snapshot().await;
    assert_eq!(status, 409);
    assert_eq!(new["id"], now["id"]);
    g.close().await;
    assert_eq!(
        now["instruction"], new["instruction"],
        "delayed message accepted after stop-all and restart (HTTP {status})"
    );
}

#[tokio::test]
async fn messages_are_bound_to_session_task_intent_and_revision() {
    let (g, _, _, _dir) = fixture().await;
    let (s, token, _peer) = g.create_test_android_session("android:chat").await;
    let path = format!("/api/sessions/{}/messages", s.id);
    let send = |context: Value| {
        call(
            &g,
            Method::POST,
            &path,
            &token,
            Some(json!({"messageContext":context,"instruction":"Inspect this screen only"})),
        )
    };
    let initial = s.snapshot().await["messageContext"].clone();
    assert_eq!(initial["intent"], "start");
    let (status, task) = send(initial.clone()).await;
    assert_eq!(status, 201);
    assert_eq!(send(initial).await.0, 409, "an old start cannot become a steer");
    let target = s.snapshot().await["messageContext"].clone();
    assert_eq!(target["intent"], "steer");
    assert_eq!(target["taskId"], task["id"]);
    for field in ["taskId", "sessionId", "taskEpoch", "intent"] {
        let mut stale = target.clone();
        stale[field] = json!("obsolete");
        assert_eq!(send(stale).await.0, 409, "{field}");
    }
    let (a, b) = tokio::join!(send(target.clone()), send(target.clone()));
    assert!(matches!((a.0, b.0), (200, 409) | (409, 200)));
    let next = s.snapshot().await["messageContext"].clone();
    assert_eq!(next["revision"], 1);
    s.tasks.stop(task["id"].as_str().unwrap()).await.unwrap();
    assert_eq!(send(next).await.0, 409, "an old steer cannot start another task");
    assert_eq!(s.tasks.snapshot().await["id"], task["id"]);
    g.close().await;
}

#[tokio::test]
async fn followup_fleet_shows_invalidated_frame() {
    let (g, s, _, _dir) = fixture().await;
    s.preview().await.unwrap();
    assert_eq!(s.cached_preview().await["frameFresh"], true);
    let reply = s.run_command(tap("real-input"), s.cancel.clone()).await.unwrap();
    assert_eq!(reply["kind"], "text");
    let preview = s.cached_preview().await;
    assert_eq!(preview["frameFresh"], false);
    let fleet = g.fleet().await;
    let card = &fleet["devices"][0];
    assert_eq!(card["frameRevision"], preview["frameRevision"]);
    g.close().await;
    assert!(
        card["frameFresh"] == false || card["frameAgeMs"].is_null(),
        "invalidated after tap but fleet age={} rev={} frameFresh={}",
        card["frameAgeMs"],
        card["frameRevision"],
        card["frameFresh"]
    );
}
#[tokio::test]
async fn followup_instruction_steer_race() {
    let (g, _, _, _dir) = fixture().await;
    let (s, token, _peer) = g.create_test_android_session("android:instruction").await;
    let task = s.tasks.start(s.clone(), "Original", g.model.clone(), vec![], false).await.unwrap();
    let route = format!("/api/sessions/{}/tasks/{}/instruction", s.id, task["id"].as_str().unwrap());
    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
    let req = Request::post(&route)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from_stream(futures_util::stream::once(async move { Ok::<_, std::io::Error>(rx.await.unwrap()) })))
        .unwrap();
    let old = dispatch(g.clone(), req);
    tokio::pin!(old);
    assert!(futures_util::poll!(&mut old).is_pending());
    let context = s.snapshot().await["messageContext"].clone();
    let (status, _) = call(
        &g,
        Method::POST,
        &format!("/api/sessions/{}/messages", s.id),
        &token,
        Some(json!({"instruction":"Inspect the new page","messageContext":context})),
    )
    .await;
    assert_eq!(status, 200);
    tx.send(json!({"instruction":"Old goal"}).to_string()).unwrap();
    let code = match old.await {
        Ok(r) => r.status().as_u16(),
        Err(e) => e.status,
    };
    let now = s.tasks.snapshot().await;
    g.close().await;
    assert_eq!(
        now["instruction"],
        "Inspect the new page",
        "late legacy instruction returned HTTP {code}, updates={}",
        now["instructionUpdates"].as_array().unwrap().len()
    );
}
#[tokio::test]
async fn followup_after_mcp_disappeared() {
    let (g, s, _, _dir) = fixture().await;
    let (id, wait) = s.mcp_activity.request_takeover("check".into()).await.unwrap();
    s.mcp_activity.cancel_takeover(&id).await;
    drop(wait);
    s.mcp_activity.resolve_takeover(&id, false, "cancel").await.unwrap();
    s.preview().await.unwrap();
    let (status, _) =
        call(&g, Method::POST, &format!("/api/sessions/{}/command", s.id), &s.approval_token, Some(tap("manual")))
            .await;
    let result = s.claim_task().await;
    let phase = s.control.fence().snapshot().phase;
    g.close().await;
    assert!(
        result.is_ok() || status == 200,
        "MCP caller gone, user declined, manual={status}, task={:?}, phase={phase:?}",
        result.err().map(|e| e.status)
    );
}

#[tokio::test]
async fn morecheck_delayed_manual_tap_cannot_cross_handback() {
    let (g, s, sent, _dir) = fixture().await;
    let (id, _wait) = s.mcp_activity.request_takeover("inspect".into()).await.unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
    let req = Request::post(format!("/api/sessions/{}/command", s.id))
        .header("authorization", format!("Bearer {}", s.approval_token))
        .body(Body::from_stream(futures_util::stream::once(async move { Ok::<_, std::io::Error>(rx.await.unwrap()) })))
        .unwrap();
    let delayed = dispatch(g.clone(), req);
    tokio::pin!(delayed);
    assert!(futures_util::poll!(&mut delayed).is_pending());
    s.mcp_activity.resolve_takeover(&id, true, "").await.unwrap();
    s.execute_mcp_request(&phone_use_protocol::Request::Screenshot { region: None }, s.cancel.clone()).await.unwrap();
    assert!(!s.mcp_activity.needs_reobserve().await);
    assert_eq!(sent.load(Ordering::SeqCst), 1);
    tx.send(tap("old-human-tap").to_string()).unwrap();
    let status = match delayed.await {
        Ok(r) => r.status().as_u16(),
        Err(e) => e.status,
    };
    g.close().await;
    assert_eq!(sent.load(Ordering::SeqCst), 1, "old manual tap dispatched after handback, HTTP {status}");
    assert_eq!(status, 409);
}
#[tokio::test]
async fn delayed_manual_command_cannot_outlive_an_intervening_device_task() {
    let (g, s, sent, _dir) = fixture().await;
    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
    let request = Request::post(format!("/api/sessions/{}/command", s.id))
        .header("authorization", format!("Bearer {}", s.approval_token))
        .body(Body::from_stream(futures_util::stream::once(async move { Ok::<_, std::io::Error>(rx.await.unwrap()) })))
        .unwrap();
    let delayed = dispatch(g.clone(), request);
    tokio::pin!(delayed);
    assert!(futures_util::poll!(&mut delayed).is_pending());
    let task = s.claim_task().await.unwrap();
    s.run_task_command(tap("task-tap"), crate::tasks::StepDispatch::new(&s.cancel), &task).await.unwrap();
    drop(task);
    assert!(!s.control.task_owned());
    tx.send(tap("before-task").to_string()).unwrap();
    let result = delayed.await;
    assert_eq!(sent.load(Ordering::SeqCst), 1, "late tap was sent after the task had already changed the screen");
    let error = result.unwrap_err();
    assert_eq!(error.status, 409);
    assert_eq!(error.execution.unwrap().delivery, phone_use_protocol::Delivery::NotSent);
    s.run_command(tap("after-task"), s.cancel.clone()).await.unwrap();
    assert_eq!(sent.load(Ordering::SeqCst), 2);
    g.close().await;
}

#[tokio::test]
async fn an_mcp_call_cannot_resume_input_after_an_intervening_task() {
    let (g, s, sent, _dir) = fixture().await;
    let tap = phone_use_protocol::Request::Tap { x: 1., y: 2., count: 1 };
    crate::mcp::CALL_CONTROL
        .scope(s.control.input_intent(true), async {
            s.execute_mcp_request(&phone_use_protocol::Request::Status, s.cancel.clone()).await.unwrap();
            drop(s.claim_task().await.unwrap());
            let refused = s.execute_mcp_request(&tap, s.cancel.clone()).await.unwrap();
            assert_eq!(refused.delivery(&tap), phone_use_protocol::Delivery::NotSent);
            assert_eq!(sent.load(Ordering::SeqCst), 1);
        })
        .await;
    let next = crate::mcp::CALL_CONTROL
        .scope(s.control.input_intent(true), s.execute_mcp_request(&tap, s.cancel.clone()))
        .await
        .unwrap();
    assert_eq!(next.delivery(&tap), phone_use_protocol::Delivery::Sent);
    assert_eq!(sent.load(Ordering::SeqCst), 2);
    g.close().await;
}

#[tokio::test]
async fn morecheck_readonly_status_preserves_fleet_frame() {
    let (g, s, _, _dir) = fixture().await;
    let _ = s.preview().await.unwrap();
    let before = g.fleet().await["devices"][0].clone();
    assert_eq!(before["frameFresh"], true);
    let result = s.execute_mcp_request(&phone_use_protocol::Request::Status, s.cancel.clone()).await.unwrap();
    assert!(matches!(result, phone_use_protocol::Response::Text { .. }));
    let after = g.fleet().await["devices"][0].clone();
    g.close().await;
    assert_eq!(before["frameRevision"], after["frameRevision"]);
    assert_eq!(after["frameFresh"], true, "phone_status invalidated unchanged frame, age {}ms", after["frameAgeMs"]);
}

#[tokio::test]
async fn handback_requires_usable_evidence() {
    let (g, _, _, _dir) = fixture().await;
    let (s, _, mut frames) = g.create_test_android_session("android:proof").await;
    let (id, _wait) = s.mcp_activity.request_takeover("check".into()).await.unwrap();
    s.mcp_activity.resolve_takeover(&id, true, "").await.unwrap();
    for (encoded, usable) in [("???", false), ("AQID", false), (test_jpeg(), true)] {
        let respond = async {
            let frame = frames.recv().await.unwrap();
            s.controller.get().unwrap().handle_result(Frame::json(relay::RESULT,frame.request_id,
                &json!({"deviceId":s.device.serial_number,"result":{"kind":"image","caption":"test","jpeg_base64":encoded}}))).await.unwrap();
        };
        let (result, ()) = tokio::join!(
            s.execute_mcp_request(&phone_use_protocol::Request::Screenshot { region: None }, s.cancel.clone()),
            respond
        );
        result.unwrap();
        assert_eq!(s.mcp_activity.needs_reobserve().await, !usable);
    }
    let elements = phone_use_protocol::Request::ListElements {
        filter: String::new(),
        limit: 5,
        max_age_ms: 0,
        keep_locked: false,
    };
    assert!(!s.valid_observation(Some(&elements), &json!({"kind":"text","text":"  "})).await);
    assert!(s.valid_observation(Some(&elements), &json!({"kind":"text","text":"1. Button"})).await);
    g.close().await;
}
