use super::*;
use ictl_execution_core::control::ControlPhase;

#[tokio::test]
async fn m6a_http_status_bypasses_unknown_write_barrier_during_task_recovery() {
    let (g, s, _, _dir) = fixture_with_input(false, true).await;
    let task = s.claim_task().await.unwrap();
    s.run_task_command(tap("unknown"), s.cancel.clone(), &task).await.unwrap();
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
        json!({"deviceId":"android:fixture","requestId":"status-during-recovery","tool":"iphone_status","args":{}});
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
                let req = ictl_protocol::Request::Tap { x: 1., y: 2., count: 1 };
                assert_eq!(
                    s.execute_mcp_request(&req, s.cancel.clone()).await.unwrap().delivery(&req),
                    ictl_protocol::Delivery::NotSent
                );
            }
            "command" | "browser" => {
                let error = s.run_command(tap(entry), s.cancel.clone()).await.unwrap_err();
                assert_eq!(error.status, 409);
                assert_eq!(error.execution.unwrap().delivery, ictl_protocol::Delivery::NotSent);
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
    s.execute_mcp_request(&ictl_protocol::Request::Screenshot { region: None }, s.cancel.clone()).await.unwrap();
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
        let (id, _wait) = s.mcp_activity.request_takeover("Inspect".into()).await.unwrap();
        s.mcp_activity.resolve_takeover(&id, true, "").await.unwrap();
        let generation = s.mcp_activity.observation_generation().await;
        s.mcp_activity.observed(generation).await;
        assert!(!admission.valid(&s.control));
        let result = s
            .execute_bound(
                JobRequest::Command(json!({"op":"tap","x":1,"y":2}), false),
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
