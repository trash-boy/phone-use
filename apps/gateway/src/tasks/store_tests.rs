use super::*;
use phone_use_storage::FILE;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use tokio_util::sync::CancellationToken;

fn step(state: StepState) -> StepView {
    StepView {
        id: "private-action".into(),
        number: 0,
        state,
        started_at: now(),
        finished_at: None,
        tool: json!("phone_type_text"),
        args: json!({"text":"private-text"}),
        reason: json!("private-reason"),
        result: Some(json!({"jpeg_base64":"private-image"})),
        planned: false,
        timings: None,
    }
}

async fn manager(store: &TaskStore, id: &str) -> TaskManager {
    let tasks = TaskManager::with_store(store.clone(), "device-hash".into());
    let state = TaskState::new(id.into(), "private-goal", None, vec!["private-file".into()], false);
    tasks.install("private-session", state, CancellationToken::new(), None, &[]).await.unwrap();
    tasks
}

#[tokio::test]
async fn only_global_owners_can_inspect_history_after_session_close() {
    use crate::gateway::boundary_tests::{call, fixture, role_tokens};
    use http::Method;
    use phone_use_auth::Role;
    let (g, s, _, _dir) = fixture().await;
    let state = TaskState::new("receipt".into(), "private-goal", None, vec![], false);
    s.tasks.install(&s.id, state, CancellationToken::new(), None, &[]).await.unwrap();
    s.close().await;
    let (other, token, _frames) = g.create_test_android_session("android:fixture").await;
    assert!(other.tasks.snapshot().await.is_null());
    let route = "/api/tasks/history";
    for token in [token.as_str(), other.approval_token_for_test()] {
        assert!(matches!(call(&g, Method::GET, route, token, None).await.0, 401 | 403));
    }
    for entry in role_tokens(&g) {
        let (status, data) = call(&g, Method::GET, route, &entry.token, None).await;
        if entry.role == Role::Owner {
            assert_eq!(status, 200);
            assert_eq!(data["tasks"][0]["id"], "receipt");
            assert_eq!(data["tasks"][0]["state"], "stopped");
            assert!(!data.to_string().contains("private-goal"));
        } else {
            assert_eq!(status, 403);
        }
    }
    g.close().await;
}

#[tokio::test]
async fn restart_keeps_results_but_never_restores_authority_or_private_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE);
    {
        let store = TaskStore::open(dir.path()).await.unwrap();
        assert!(TaskStore::open(dir.path()).await.is_err(), "a live owner is not a crash");
        for (id, state, step_state) in [
            ("done", TaskPhase::Completed, StepState::Succeeded),
            ("disconnected", TaskPhase::Executing, StepState::Executing),
            ("awaiting", TaskPhase::AwaitingConfirmation, StepState::AwaitingConfirmation),
            ("inflight", TaskPhase::Executing, StepState::Executing),
        ] {
            let tasks = manager(&store, id).await;
            tasks
                .update(id, |task| {
                    task.state.push_step(step(step_state));
                    task.state.state = if state.terminal() { TaskPhase::Executing } else { state };
                })
                .await
                .unwrap();
            match id {
                "done" => tasks.finish(id, state, Some("private-summary".into()), None).await,
                "disconnected" => tasks.disconnect().await,
                _ => {} // abrupt exit
            }
        }
    }
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(!fs::read_to_string(&path).unwrap().contains("private-"));
    fs::write(path.with_extension("tmp"), "partial").unwrap();
    let store = TaskStore::open(dir.path()).await.unwrap();
    let snapshot = store.history().await;
    let rows = snapshot["tasks"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["state"], "stopped");
    assert_eq!(rows[0]["lastStep"], "uncertain");
    assert_eq!(rows[0]["lastUncertainStep"], 1);
    assert_eq!(rows[0]["interrupted"], true);
    assert_eq!(rows[1]["lastStep"], "cancelled");
    assert_eq!(rows[1]["interrupted"], true);
    assert_eq!(rows[2]["lastStep"], "uncertain");
    assert_eq!(rows[2]["interrupted"], false);
    assert_eq!(rows[3]["state"], "completed");
    assert_eq!(rows[3]["lastStep"], "succeeded");
    let fresh = TaskManager::with_store(store, "device-hash".into());
    assert!(!fresh.active().await);
    assert!(fresh.snapshot().await.is_null());
    assert_eq!(fresh.conversation().await, json!([]));
    drop(fresh);
    assert_eq!(TaskStore::open(dir.path()).await.unwrap().history().await, snapshot);
}

#[tokio::test]
async fn cancelled_publication_releases_control_and_interrupts_the_durable_receipt() {
    use std::{sync::atomic::Ordering, time::Duration};
    let (gateway, session, sent, _dir) = crate::gateway::boundary_tests::fixture().await;
    let store = &session.tasks.store.as_ref().unwrap().0;
    // Suspend publication after the first durable write, without a timing sleep.
    let blocked = session.tasks.conversation.lock().await;
    let s = session.clone();
    let model = gateway.model.clone();
    let start = tokio::spawn(async move { s.tasks.start(s.clone(), "go home", model, vec![], false).await });
    tokio::time::timeout(Duration::from_secs(3), async {
        while store.history().await["tasks"][0]["id"].is_null() {
            tokio::task::yield_now().await;
        }
        assert!(session.control.task_owned());
        start.abort();
        assert!(start.await.unwrap_err().is_cancelled());
        drop(blocked);
        assert!(!session.tasks.active().await);
        assert!(!session.control.task_owned());
        assert!(session.tasks.conversation().await.as_array().unwrap().is_empty());
        while store.history().await["tasks"][0]["state"] != "stopped" {
            tokio::task::yield_now().await;
        }
        assert_eq!(store.history().await["tasks"][0]["interrupted"], true);
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        drop(session.claim_task().await.unwrap());
    })
    .await
    .unwrap();
    gateway.close().await;
}

#[tokio::test]
async fn stop_waiting_on_publication_cannot_be_lost() {
    use std::{sync::atomic::Ordering, time::Duration};
    let (gateway, session, sent, _dir) = crate::gateway::boundary_tests::fixture().await;
    let store = &session.tasks.store.as_ref().unwrap().0;
    let blocked = session.tasks.conversation.lock().await;
    let s = session.clone();
    let model = gateway.model.clone();
    let start = tokio::spawn(async move { s.tasks.start(s.clone(), "go home", model, vec![], false).await });
    tokio::time::timeout(Duration::from_secs(3), async {
        let id = loop {
            if let Some(id) = store.history().await["tasks"][0]["id"].as_str() {
                break id.to_owned();
            }
            tokio::task::yield_now().await;
        };
        let stop = session.tasks.stop(&id);
        tokio::pin!(stop);
        assert!(futures_util::poll!(&mut stop).is_pending());
        drop(blocked);
        // Register the stop before the new worker has a chance to send input.
        let (installed, stopped) = tokio::join!(start, stop);
        assert_eq!(installed.unwrap().unwrap()["id"], id);
        assert_eq!(stopped.unwrap()["state"], "stopped");
        while session.control.task_owned() {
            tokio::task::yield_now().await;
        }
        assert!(!session.tasks.active().await);
        assert_eq!(store.history().await["tasks"][0]["state"], "stopped");
        assert_eq!(sent.load(Ordering::SeqCst), 0);
    })
    .await
    .unwrap();
    gateway.close().await;
}

#[tokio::test]
async fn a_failed_checkpoint_stops_dispatch_and_preserves_the_committed_record() {
    let dir = tempfile::tempdir().unwrap();
    let store = TaskStore::open(dir.path()).await.unwrap();
    let tasks = manager(&store, "task").await;
    let before = store.history().await;
    let path = dir.path().join(FILE);
    let bytes = fs::read(&path).unwrap();
    fs::create_dir(path.with_extension("tmp")).unwrap();
    let error = tasks
        .update("task", |task| {
            task.state.state = TaskPhase::Executing;
            task.state.push_step(step(StepState::Executing));
        })
        .await
        .unwrap_err();
    assert_eq!(error.status, 503);
    assert_eq!(store.history().await, before);
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

#[tokio::test]
async fn a_failed_terminal_write_is_visible_then_recovered_without_replaying() {
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let store = TaskStore::open(dir.path()).await.unwrap();
    let tasks = manager(&store, "task").await;
    let path = dir.path().join(FILE);
    let before = fs::read(&path).unwrap();
    let blocked = path.with_extension("tmp");
    fs::create_dir(&blocked).unwrap();
    let stopped = tasks.stop("task").await.unwrap();
    assert!(!tasks.active().await);
    let history = store.history().await;
    for view in [&stopped, &history["tasks"][0]] {
        assert_eq!(view["state"], "stopped");
        assert_eq!(view["persisted"], false);
        assert_eq!(view["recoveryPending"], true);
    }
    assert_eq!(fs::read(&path).unwrap(), before);
    fs::remove_dir(blocked).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while tasks.snapshot().await["recoveryPending"] == true {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_ne!(store.history().await["tasks"][0]["persisted"], false);
    let file: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(file[0]["state"], "stopped");
    assert_eq!(file[0]["interrupted"], false);
    assert!(file[0].get("recoveryPending").is_none());
}

#[tokio::test]
async fn fleet_timeouts_overlap_and_never_expose_cached_approvals() {
    use std::time::Duration;
    let (gw, first, _, _dir) = crate::gateway::boundary_tests::fixture().await;
    let mut state = TaskState::new("job".into(), "inspect", None, vec![], false);
    state.state = TaskPhase::AwaitingConfirmation;
    state.confirmation = Some(ConfirmationView {
        action_id: "step".into(),
        tool: json!("phone_tap"),
        args: json!({}),
        reason: json!("inspect"),
    });
    first.tasks.install(&first.id, state, CancellationToken::new(), None, &[]).await.unwrap();
    let cached = gw.fleet().await;
    assert_eq!(cached["devices"][0]["task"]["confirmation"]["actionId"], "step");
    let mut sessions = vec![first];
    for n in 0..5 {
        sessions.push(gw.create_test_android_session(&format!("android:slow-{n}")).await.0);
    }
    let mut held = vec![];
    for session in &sessions {
        held.push(session.tasks.task.lock().await);
    }
    tokio::time::pause();
    let cards = tokio::time::timeout(Duration::from_millis(100), gw.fleet()).await.unwrap();
    tokio::time::resume();
    drop(held);
    let devices = cards["devices"].as_array().unwrap();
    assert_eq!(devices.len(), sessions.len());
    for card in devices {
        assert_eq!(card["stale"], true);
        assert_eq!(card["ready"], false);
        assert!(card["task"]["confirmation"].is_null());
        if card["id"] == sessions[0].id {
            assert_eq!(card["task"]["id"], "job");
        } else {
            assert!(card["task"].is_null());
        }
    }
    gw.close().await;
}

#[tokio::test]
async fn stop_all_cancels_an_active_run_hidden_behind_a_stale_idle_card() {
    use crate::gateway::boundary_tests::{call, fixture};
    use std::time::Duration;
    let (gw, _, _, _dir) = fixture().await;
    let (session, _, _peer) = gw.create_test_android_session("android:pending").await;
    let _ = gw.fleet().await;
    session.tasks.start(session.clone(), "go home", gw.model.clone(), vec![], false).await.unwrap();
    let guard = session.tasks.task.lock().await;
    let fleet = gw.fleet().await;
    let card = fleet["devices"].as_array().unwrap().iter().find(|d| d["id"] == session.id).unwrap();
    assert_eq!(card["stale"], true);
    assert!(card["task"].is_null());
    assert_eq!(fleet["registeredTasks"], 1);
    let (status, body) = tokio::time::timeout(
        Duration::from_secs(1),
        call(&gw, http::Method::POST, "/api/fleet/stop-all", "fixture", Some(json!({}))),
    )
    .await
    .unwrap();
    assert_eq!(status, 202);
    assert_eq!(body["stopRequested"], 1);
    assert!(guard.as_ref().unwrap().cancel.is_cancelled());
    drop(guard);
    tokio::time::timeout(Duration::from_secs(3), async {
        while session.tasks.active().await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(session.tasks.snapshot().await["state"], "stopped");
    gw.close().await;
}

#[tokio::test]
async fn a_stalled_task_only_marks_its_own_fleet_card_stale() {
    use std::time::Duration;
    let (gw, s, _, _dir) = crate::gateway::boundary_tests::fixture().await;
    let (other, _, _peer) = gw.create_test_android_session("android:other").await;
    let baseline = gw.fleet().await;
    let held = s.tasks.task.lock().await;
    assert!(other.summary().await.ready);
    let cards = tokio::time::timeout(Duration::from_millis(120), gw.fleet()).await;
    drop(held);
    let unblocked = tokio::time::timeout(Duration::from_millis(120), gw.fleet()).await.unwrap();
    assert_eq!(unblocked["devices"].as_array().unwrap().len(), 2);
    gw.close().await;
    let cards = cards.expect("one blocked task prevented the fleet endpoint from returning the other ready device");
    let devices = cards["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2);
    for (i, card) in devices.iter().enumerate() {
        assert_eq!(card["id"], baseline["devices"][i]["id"]);
        assert_eq!(card["stale"], card["id"] == s.id);
        assert_eq!(card["ready"], card["id"] == other.id);
        assert_eq!(unblocked["devices"][i]["stale"], false);
    }
}
