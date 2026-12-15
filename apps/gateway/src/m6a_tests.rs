use super::*;
use phone_use_execution::control::ControlPhase;

#[tokio::test]
async fn m6a_http_status_bypasses_unknown_write_barrier_during_task_recovery() {
    let (g, s, _, _dir) = fixture_with_input(false, true).await;
    let task = s.claim_task().await.unwrap();
    s.run_task_command(tap("unknown"), crate::tasks::StepDispatch::new(&s.cancel), &task).await.unwrap();
    s.controller
        .get()
        .unwrap()
        .handle_event(&crate::relay::Frame::json(
            crate::relay::EVENT,
            0,
            &json!({"deviceId":"android:fixture","event":{"type":"state","state":"wda_starting"}}),
        ))
        .unwrap();
    let route = format!("/api/sessions/{}/command", s.id);
    let status =
        json!({"deviceId":"android:fixture","requestId":"status-during-recovery","tool":"phone_status","args":{}});
    let (code, body) = call(&g, Method::POST, &route, &s.token, Some(status)).await;
    assert_eq!(code, 200, "{body}");
    assert!(body["text"].is_string(), "read-only status must return its text: {body}");
    assert_eq!(s.control.fence().snapshot().phase, ControlPhase::NeedsReconciliation);
    // A task-owned preview serves the cached frame; it is not fresh reconciliation evidence.
    s.execute_bound(JobRequest::Preview, s.cancel.clone(), None, Instant::now(), None).await.unwrap();
    assert_eq!(s.control.fence().snapshot().phase, ControlPhase::NeedsReconciliation);
    assert_eq!(call(&g, Method::POST, &route, &s.token, Some(tap("other-entry"))).await.0, 409);
    drop(task);
    g.close().await;
}

#[tokio::test]
async fn m6a_all_gateway_entries_share_unknown_barrier_and_late_generation_rejection() {
    for entry in ["mcp", "command", "browser", "task", "fleet"] {
        let (g, s, sent, _dir) = fixture_with_input(false, true).await;
        // Get an actual Unknown reply from the device, not a display-only pending flag.
        let unknown = s.run_command(tap("unknown"), s.cancel.clone()).await.unwrap();
        assert_eq!(unknown["failure"]["delivery"], "unknown");
        assert_eq!(s.control.fence().snapshot().phase, ControlPhase::NeedsReconciliation);
        let before = sent.load(Ordering::SeqCst);
        match entry {
            "mcp" => {
                let req = phone_use_protocol::Request::Tap { x: 1., y: 2., count: 1 };
                assert_eq!(
                    s.execute_mcp_request(&req, s.cancel.clone()).await.unwrap().delivery(&req),
                    phone_use_protocol::Delivery::NotSent
                );
            }
            "command" | "browser" => {
                let error = s.run_command(tap(entry), s.cancel.clone()).await.unwrap_err();
                assert_eq!(error.status, 409);
                assert_eq!(error.execution.unwrap().delivery, phone_use_protocol::Delivery::NotSent);
            }
            "task" => assert!(s.claim_task().await.is_err()),
            "fleet" => {
                let result = g.fleet_tasks(json!({"sessions":[s.id],"instruction":"tap"})).await.unwrap();
                assert!(result.to_string().contains("error"), "{result}");
            }
            _ => unreachable!(),
        }
        assert_eq!(sent.load(Ordering::SeqCst), before, "{entry} bypassed the fence");
        g.close().await;
    }
}

#[tokio::test]
async fn m6a_takeover_waits_for_real_executor_reply_before_human_grant() {
    let (g, s, sent, _dir) = fixture_with_input(true, false).await;
    let request = {
        let s = s.clone();
        tokio::spawn(async move { s.run_command(tap("running"), s.cancel.clone()).await })
    };
    while sent.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    let (id, _wait) = s.mcp_activity.request_takeover("Inspect".into()).await.unwrap();
    assert_eq!(s.control.fence().snapshot().phase, ControlPhase::Quiescing);
    assert!(s.mcp_activity.resolve_takeover(&id, true, "").await.is_err());
    request.await.unwrap().unwrap();
    assert_eq!(s.control.fence().snapshot().phase, ControlPhase::HumanOwned);
    s.mcp_activity.resolve_takeover(&id, true, "").await.unwrap();
    g.close().await;
}

#[tokio::test]
async fn m6a_reconcile_is_generation_bound_human_approval_then_fresh_observation() {
    let (g, s, sent, _dir) = fixture_with_input(false, true).await;
    s.run_command(tap("unknown"), s.cancel.clone()).await.unwrap();
    let generation = s.control.fence().snapshot().generation;
    let route = format!("/api/sessions/{}/takeover/current/reconcile", s.id);
    let proof = json!({"generation":generation,"executorStopped":true,"contactReleased":true});
    assert_eq!(call(&g, Method::POST, &route, &s.token, Some(proof.clone())).await.0, 403);
    assert_eq!(
        call(
            &g,
            Method::POST,
            &route,
            &s.approval_token,
            Some(json!({"generation":generation,"executorStopped":true,"contactReleased":false}))
        )
        .await
        .0,
        400
    );
    assert_eq!(call(&g, Method::POST, &route, &s.approval_token, Some(proof.clone())).await.0, 200);
    assert_eq!(call(&g, Method::POST, &route, &s.approval_token, Some(proof)).await.0, 409);
    let blocked = s.run_command(tap("before-observe"), s.cancel.clone()).await.unwrap_err();
    assert_eq!(blocked.status, 409);
    assert_eq!(sent.load(Ordering::SeqCst), 1);
    s.execute_mcp_request(&phone_use_protocol::Request::Screenshot { region: None }, s.cancel.clone()).await.unwrap();
    assert_eq!(s.control.fence().snapshot().phase, ControlPhase::ActorOwned);
    g.close().await;
}

#[tokio::test]
async fn m6a_late_manual_and_task_grants_cannot_rebind_to_a_returned_generation() {
    for task in [false, true] {
        let (g, s, sent, _dir) = fixture().await;
        let admission = if task {
            let task = s.claim_task().await.unwrap();
            s.control.task_job(&task).unwrap()
        } else {
            s.manual_admission().unwrap()
        };
        let old = admission.lease().cloned();
        let (id, _wait) = s.mcp_activity.force_takeover_for_test("Inspect".into()).await.unwrap();
        s.mcp_activity.resolve_takeover(&id, true, "").await.unwrap();
        let generation = s.mcp_activity.observation_generation().await;
        s.mcp_activity.observed(generation).await;
        assert!(!admission.valid(&s.control));
        let result = s
            .execute_bound(
                JobRequest::Command(json!({"op":"tap","x":1,"y":2}), CommandSource::Manual),
                s.cancel.clone(),
                None,
                Instant::now(),
                old,
            )
            .await
            .unwrap_err();
        assert_eq!(result.status, 409);
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        g.close().await;
    }
}

#[tokio::test]
async fn m6a_execution_token_cannot_borrow_human_ownership_via_command() {
    let (g, s, sent, _dir) = fixture().await;
    let (_id, _wait) = s.mcp_activity.request_takeover("Inspect".into()).await.unwrap();
    let route = format!("/api/sessions/{}/command", s.id);
    assert_eq!(call(&g, Method::POST, &route, &s.token, Some(tap("agent"))).await.0, 403);
    assert_eq!(sent.load(Ordering::SeqCst), 0);
    assert_eq!(call(&g, Method::POST, &route, &s.approval_token, Some(tap("human"))).await.0, 200);
    assert_eq!(sent.load(Ordering::SeqCst), 1);
    g.close().await;
}

#[tokio::test]
async fn m6a_supervisor_failed_keeps_http_and_mcp_status_readable() {
    let (g, s, _, _dir) = fixture_with_input(false, false).await;
    s.controller.get().unwrap().handle_event(&crate::relay::Frame::json(crate::relay::EVENT, 0,
        &json!({"deviceId":"android:fixture","event":{"type":"state","state":"failed","message":"WDA manual Retry required"}}))).unwrap();
    let route = format!("/api/sessions/{}/command", s.id);
    let (code, body) = call(&g, Method::POST, &route, &s.token,
        Some(json!({"deviceId":"android:fixture","requestId":"failed-status","tool":"phone_status","args":{}}))).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["kind"], "text");
    assert!(matches!(s.execute_mcp_request(&phone_use_protocol::Request::Status, s.cancel.clone()).await.unwrap(), phone_use_protocol::Response::Text { .. }));
    g.close().await;
}

#[tokio::test(start_paused = true)]
async fn m6a_first_ios_status_waits_for_browser_ready_without_dispatching() {
    let (g, _, _, _dir) = fixture().await;
    let serial = "00008020-000925043499002E";
    let s = g
        .create_session(Device {
            serial_number: serial.into(),
            platform: Platform::Ios,
            vendor_id: 1,
            product_id: 1,
            product_name: None,
        })
        .await
        .unwrap();
    s.hello.cancel();
    let (outbound, mut frames) = mpsc::channel(8);
    let controller = BrowserController::new(Platform::Ios, serial.into(), outbound, s.cancel.clone());
    s.controller.set(controller.clone()).ok().unwrap();
    *s.state.lock().await = "connected".into();
    let event = |value| {
        controller
            .handle_event(&relay::Frame::json(relay::EVENT, 0, &json!({"deviceId":serial,"event":value})))
            .unwrap()
    };
    assert_eq!(s.summary().await.state, "connecting");
    assert!(!s.summary().await.ready);
    event(json!({"type":"state","state":"pairing","message":"Tap Trust on the iPhone"}));
    let request = {
        let g = g.clone();
        let s = s.clone();
        tokio::spawn(async move {
            call(
                &g,
                Method::POST,
                &format!("/api/sessions/{}/command", s.id),
                &s.token,
                Some(json!({"deviceId":serial,"requestId":"waits-for-browser","tool":"phone_status","args":{}})),
            )
            .await
        })
    };
    assert!(
        tokio::time::timeout(Duration::from_millis(200), frames.recv()).await.is_err(),
        "nothing is sent before the device is ready"
    );
    assert!(!request.is_finished());
    assert_eq!(s.summary().await.state, "pairing");
    event(json!({"type":"state","state":"degraded","message":"WDA recovering before initial readiness"}));
    assert!(
        tokio::time::timeout(Duration::from_millis(200), frames.recv()).await.is_err(),
        "initial degraded state is not permission to dispatch"
    );
    assert!(!request.is_finished());
    event(json!({"type":"ready","detail":{"model":"iPhone fixture"}}));
    let frame = tokio::time::timeout(Duration::from_secs(1), frames.recv()).await.unwrap().unwrap();
    let value: Value = serde_json::from_slice(&frame.payload).unwrap();
    assert_eq!(value["request"]["op"], "status");
    controller
        .handle_result(relay::Frame::json(
            relay::RESULT,
            frame.request_id,
            &json!({"deviceId":serial,"result":{"kind":"text","text":"ready"}}),
        ))
        .await
        .unwrap();
    assert_eq!(request.await.unwrap().0, 200);
    assert!(s.summary().await.ready);
    assert!(frames.try_recv().is_err());
    g.close().await;
}

#[tokio::test]
async fn p0a_read_failure_never_reserves_input() {
    let (g, s, _, _dir) = fixture().await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    let _ = s.execute_bound(JobRequest::Command(json!({"op":"screenshot"}), CommandSource::Manual), cancel, None, Instant::now(), s.control_lease()).await;
    assert_eq!(s.control.fence().snapshot().in_flight, 0);
    assert_eq!(s.control.fence().snapshot().phase, ControlPhase::ActorOwned);
    g.close().await;
}

#[tokio::test]
async fn p0a_old_mcp_screenshot_cannot_clear_backend_loss() {
    let (g, s, sent, _dir) = fixture().await;
    let read = { let s = s.clone(); tokio::spawn(async move { s.execute_mcp_request(&phone_use_protocol::Request::Screenshot {region:None}, s.cancel.clone()).await }) };
    while sent.load(Ordering::SeqCst) == 0 { tokio::task::yield_now().await; }
    s.control.fence().backend_lost();
    read.await.unwrap().unwrap();
    assert_ne!(s.control.fence().snapshot().phase, ControlPhase::ActorOwned);
    g.close().await;
}

#[tokio::test]
async fn p0a_human_owned_execution_token_can_read_commands() {
    let (g, s, _, _dir) = fixture().await;
    let (_id, _wait) = s.mcp_activity.request_takeover("Inspect".into()).await.unwrap();
    for tool in ["phone_status", "phone_screenshot", "phone_list_elements", "phone_list_apps"] {
        let (code, body) = call(&g, Method::POST, &format!("/api/sessions/{}/command", s.id), &s.token,
            Some(json!({"deviceId":"android:fixture","requestId":tool,"tool":tool,"args":{}}))).await;
        assert_eq!(code, 200, "{body}");
        assert_eq!(s.control.fence().snapshot().phase, ControlPhase::HumanOwned);
    }
    g.close().await;
}

#[tokio::test]
async fn p0a_shared_observation_releases_stopped_task_ownership() {
    let (g, s, sent, _dir) = fixture().await;
    let task = s.claim_task().await.unwrap();
    let read = { let s = s.clone(); let task = task.clone(); tokio::spawn(async move {
        s.run_task_command(json!({"deviceId":"android:fixture","requestId":"slow","tool":"phone_screenshot","args":{}}), crate::tasks::StepDispatch::new(&s.cancel), &task).await
    }) };
    while sent.load(Ordering::SeqCst) == 0 { tokio::task::yield_now().await; }
    task.cancel();
    read.abort();
    let _ = read.await;
    drop(task);
    assert!(!s.control.task_owned(), "shared read must not retain TaskOwner");
    g.close().await;
}

async fn wait_for_shared_observation_waiters(s: &Session, count: usize) {
    for _ in 0..1000 {
        if s.shared_reads.lock().await.get("observe:true").is_some_and(|read| read.links.lock().unwrap().len() == count)
        {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("shared observation did not gain {count} waiters");
}

async fn reply_to_shared_observation(s: &Session, request_id: u32) {
    s.controller
        .get()
        .unwrap()
        .handle_result(relay::Frame::json(
            relay::RESULT,
            request_id,
            &json!({"deviceId":s.device.serial_number,"result":{"kind":"text","text":json!({
            "deviceId":s.device.serial_number,"imageBase64":"AQID","caption":"fresh screen","elementsText":"fresh"
        }).to_string()}}),
        ))
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn shared_manual_screen_waiters_block_task_claim_until_their_waits_end() {
    let (g, _, _, _dir) = fixture().await;
    let (s, _, mut frames) = g.create_test_android_session("android:manual-observation").await;
    let cancel = CancellationToken::new();
    let first = {
        let s = s.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move { s.screen(cancel).await })
    };
    let frame = frames.recv().await.unwrap();
    assert_eq!(frame.kind, relay::REQUEST);
    assert!(s.control.task().is_err(), "an admitted screen waiter must retain its manual permit");
    let second = {
        let s = s.clone();
        tokio::spawn(async move { s.screen(s.cancel.clone()).await })
    };
    wait_for_shared_observation_waiters(&s, 2).await;
    cancel.cancel();
    assert_eq!(first.await.unwrap().unwrap_err().status, 409);
    assert!(
        s.control.task_after(Duration::from_millis(20)).await.is_err(),
        "the joined waiter must retain its own permit after the first cancels"
    );
    let waiting = {
        let control = s.control.clone();
        tokio::spawn(async move { control.task_after(Duration::from_secs(1)).await })
    };
    tokio::task::yield_now().await;
    assert!(!waiting.is_finished(), "task_after must wait for the remaining manual observation");
    reply_to_shared_observation(&s, frame.request_id).await;
    assert!(second.await.unwrap().is_ok());
    let lease = waiting.await.unwrap().unwrap();
    assert!(lease.valid(&s.control));
    assert!(frames.try_recv().is_err(), "both manual waiters share one device read");
    drop(lease);
    g.close().await;
}

#[tokio::test(start_paused = true)]
async fn cancelled_task_screen_releases_waiter_admission_without_cancelling_shared_read() {
    let (g, _, _, _dir) = fixture().await;
    let (s, _, mut frames) = g.create_test_android_session("android:task-observation").await;
    let task = s.claim_task().await.unwrap();
    let cancel = CancellationToken::new();
    let first = {
        let s = s.clone();
        let task = task.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move { s.task_screen(cancel, &task, true, None).await })
    };
    let frame = frames.recv().await.unwrap();
    task.cancel();
    cancel.cancel();
    assert_eq!(first.await.unwrap().unwrap_err().status, 409);
    drop(task);
    assert!(!s.control.task_owned(), "a stopped task's admission belongs to its waiter, not shared I/O");
    let next = s.claim_task().await.unwrap();
    let second = {
        let s = s.clone();
        let task = next.clone();
        tokio::spawn(async move { s.task_screen(s.cancel.clone(), &task, true, None).await })
    };
    wait_for_shared_observation_waiters(&s, 2).await;
    reply_to_shared_observation(&s, frame.request_id).await;
    assert!(second.await.unwrap().is_ok(), "the stopped waiter must not invalidate another task's shared read");
    assert!(frames.try_recv().is_err());
    drop(next);
    assert!(!s.control.task_owned());
    g.close().await;
}

#[tokio::test]
async fn revoked_admission_cannot_join_an_existing_shared_observation() {
    let (g, _, _, _dir) = fixture().await;
    let (s, _, mut frames) = g.create_test_android_session("android:revoked-observation").await;
    let task = s.claim_task().await.unwrap();
    let cancel = CancellationToken::new();
    let read = {
        let s = s.clone();
        let task = task.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move { s.task_screen(cancel, &task, true, None).await })
    };
    let _frame = frames.recv().await.unwrap();
    let admission = s.control.task_read(&task).unwrap();
    task.cancel();
    let result = s
        .enqueue(Job {
            links: Default::default(),
            trace: crate::mcp::CallTrace::capture(),
            request: JobRequest::Observe { include_elements: true, frame_guard: None },
            result: watch::channel(None).0,
            cancel: cancel.clone(),
            queued_at: Instant::now(),
            deadline: None,
            admission: Some(admission),
        })
        .await;
    assert!(result.is_err(), "joining shared I/O must validate admission before looking up an existing job");
    cancel.cancel();
    assert!(read.await.unwrap().is_err());
    drop(task);
    g.close().await;
}
