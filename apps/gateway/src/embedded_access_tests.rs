use super::*;
use base64::Engine;
use tower::ServiceExt;

async fn cookie_call(g: &Arc<Gateway>, cookie: &str, method: Method, path: &str, input: Option<Value>) -> (u16, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "localhost")
        .header("origin", "http://localhost")
        .header("cookie", cookie);
    let body = if let Some(input) = input {
        request = request.header("content-type", "application/json");
        Body::from(input.to_string())
    } else {
        Body::empty()
    };
    let response = g.router().oneshot(request.body(body).unwrap()).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn local_attachment_roles_are_scoped_and_remote_sessions_keep_capabilities() {
    let (g, remote, _, _dir) = boundary_tests::fixture().await;
    let store = TokenStore::new(g.config.tokens_file.clone().unwrap());
    let identities = json!({"platform":"android", "serialNumber":"android:attached", "vendorId":1, "productId":1});
    let mut attachment = g.attach(identities.clone()).await.unwrap();
    let sid = attachment.session_id().to_owned();
    assert!(attachment.session.local_attached);
    remote.attached.store(true, Ordering::SeqCst);
    assert!(!remote.local_attached);
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode_image(&image::DynamicImage::new_rgb8(2, 3)).unwrap();
    let image = base64::engine::general_purpose::STANDARD.encode(jpeg);
    let tx = attachment.to_gateway.clone();
    let mut rx = std::mem::replace(&mut attachment.from_gateway, mpsc::channel(1).1);
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let backend = tokio::spawn(async move {
        let mut ready_tx = Some(ready_tx);
        while let Some(bytes) = rx.recv().await {
            let frame = Frame::decode(&bytes).unwrap();
            if frame.kind == relay::EVENT {
                if let Some(tx) = ready_tx.take() {
                    let _ = tx.send(());
                }
            } else if frame.kind == relay::REQUEST {
                let request = frame.value().unwrap();
                let result = match request["request"]["op"].as_str().unwrap() {
                    "observe" => {
                        json!({"kind":"text", "text":json!({"deviceId":"android:attached", "imageBase64":image,"caption":"fixture", "elementsText":"[]"}).to_string()})
                    }
                    "screenshot" => json!({"kind":"image", "jpeg_base64":image,"caption":"fixture"}),
                    _ => json!({"kind":"text", "text":"local-command-result"}),
                };
                if tx
                    .send(
                        Frame::json(
                            relay::RESULT,
                            frame.request_id,
                            &json!({"deviceId":"android:attached","result":result}),
                        )
                        .encode()
                        .unwrap(),
                    )
                    .await
                    .is_err()
                {
                    break;
                }
            }
        }
    });
    attachment.to_gateway.send(Frame::json(relay::HELLO, 0, &identities).encode().unwrap()).await.unwrap();
    ready_rx.await.unwrap();
    for (name, role) in [("owner", Role::Owner), ("operator", Role::Operate), ("watcher", Role::View)] {
        store.add(name, role).unwrap();
        let cookie = g.auth.set_cookie(name, false);
        let base = format!("/api/sessions/{sid}");
        let (status, state) = cookie_call(&g, &cookie, Method::GET, &base, None).await;
        assert_eq!(status, 200);
        assert_eq!(state["localAttached"], true);
        assert_eq!(state["canOperate"], role != Role::View);
        assert_eq!(state["canAdmin"], role == Role::Owner);
        for route in ["screen", "screen.jpg", "frame.jpg", "preview", "diagnostics"] {
            assert_eq!(
                cookie_call(&g, &cookie, Method::GET, &format!("{base}/{route}"), None).await.0,
                200,
                "{name} {route}"
            );
        }
        let command = json!({"deviceId":"android:attached", "requestId":format!("{name}-tap"), "tool":"phone_tap", "args":{"x":1,"y":2}});
        let (status, result) = cookie_call(&g, &cookie, Method::POST, &format!("{base}/command"), Some(command)).await;
        assert_eq!(status, if role == Role::View { 403 } else { 200 });
        if role != Role::View {
            assert!(result.to_string().contains("local-command-result"));
        }
        // F3b panels share command authority and identity checks, including name-based input.
        for (index, (tool, args)) in [
            ("phone_launch_app", json!({"app":"test.fixture"})),
            ("phone_terminate_app", json!({"app":"test.fixture"})),
            ("phone_tap_element", json!({"text":"Save","index":1})),
            ("phone_open_url", json!({"url":"https://example.com"})),
        ]
        .into_iter()
        .enumerate()
        {
            let command = json!({"deviceId":"android:attached", "requestId":format!("{name}-panel-{index}"), "tool":tool, "args":args});
            assert_eq!(
                cookie_call(&g, &cookie, Method::POST, &format!("{base}/command"), Some(command.clone())).await.0,
                if role == Role::View { 403 } else { 200 },
                "{name} {tool}"
            );
            for device in [Value::Null, json!("android:switched")] {
                let mut mismatched = command.clone();
                mismatched["deviceId"] = device;
                assert_eq!(
                    cookie_call(&g, &cookie, Method::POST, &format!("{base}/command"), Some(mismatched)).await.0,
                    if role == Role::View { 403 } else { 409 },
                    "{name} {tool} device fence"
                );
            }
        }
        for route in ["tasks", "messages", "tasks/missing/stop", "tasks/missing/instruction", "attachments", "mcp"] {
            let (status, _) =
                cookie_call(&g, &cookie, Method::POST, &format!("{base}/{route}"), Some(json!({"invalid":true}))).await;
            if role == Role::View {
                assert_eq!(status, 403, "{name} {route}");
            } else {
                assert!(![401, 403].contains(&status), "{name} {route}: {status}");
            }
        }
        assert_eq!(
            cookie_call(&g, &cookie, Method::DELETE, &format!("{base}/attachments/missing"), None).await.0,
            if role == Role::View { 403 } else { 404 }
        );
        for route in ["tasks/missing/confirm", "takeover/missing/resume", "takeover/missing/reconcile"] {
            let status = cookie_call(&g, &cookie, Method::POST, &format!("{base}/{route}"), Some(json!({}))).await.0;
            if role == Role::Owner {
                assert!(![401, 403].contains(&status), "{route}: {status}");
            } else {
                assert_eq!(status, 403, "{name} {route}");
            }
        }
        // Local access cannot delete the host's attachment or pre-approve tasks as an operator.
        assert_eq!(cookie_call(&g, &cookie, Method::DELETE, &base, None).await.0, 401);
        if role == Role::Operate {
            assert_eq!(
                cookie_call(
                    &g,
                    &cookie,
                    Method::POST,
                    &format!("{base}/tasks"),
                    Some(json!({"instruction":"test","autoConfirm":true}))
                )
                .await
                .0,
                403
            );
        }
        // A live remote relay is never promoted into a local attachment.
        for (method, route, input) in [
            (Method::GET, "", None),
            (Method::GET, "screen", None),
            (Method::POST, "command", Some(json!({}))),
            (Method::POST, "mcp", Some(json!({}))),
            (Method::POST, "tasks", Some(json!({}))),
            (Method::GET, "diagnostics", None),
        ] {
            let path = format!("/api/sessions/{}/{}", remote.id, route);
            let path = path.trim_end_matches('/');
            assert_eq!(cookie_call(&g, &cookie, method, path, input).await.0, 401, "remote {name} {route}");
        }
    }
    assert_eq!(cookie_call(&g, "", Method::GET, &format!("/api/sessions/{sid}"), None).await.0, 401);
    let fleet = g.fleet().await;
    assert_eq!(fleet["devices"].as_array().unwrap().iter().find(|d| d["id"] == sid).unwrap()["localAttached"], true);
    let bad_bearer = Request::get(format!("/api/sessions/{sid}"))
        .header("cookie", g.auth.set_cookie("owner", false))
        .header("authorization", "Bearer wrong")
        .body(Body::empty())
        .unwrap();
    assert_eq!(g.router().oneshot(bad_bearer).await.unwrap().status(), 401);
    // Execution capabilities still cannot approve; the existing approval capability can.
    let route = format!("/api/sessions/{sid}/tasks/missing/confirm");
    assert_eq!(boundary_tests::call(&g, Method::POST, &route, &attachment.session.token, Some(json!({}))).await.0, 403);
    assert_eq!(
        boundary_tests::call(&g, Method::POST, &route, &attachment.session.approval_token, Some(json!({}))).await.0,
        400
    );
    attachment.detach().await;
    backend.await.unwrap();
    g.close().await;
}
