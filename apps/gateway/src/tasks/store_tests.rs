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
