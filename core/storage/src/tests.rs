use super::*;
use phone_use_tasks::{TaskPhase, TaskState};
#[test]
fn retention_does_not_evict_a_long_running_task() {
    let dir = tempfile::tempdir().unwrap();
    let mut history = History::open(dir.path()).unwrap();
    let mut task = TaskState::new("active".into(), "goal", None, vec![], false);
    let active = Receipt::capture("device", &task);
    task.state = TaskPhase::Completed;
    let mut rows: Vec<_> = (0..FINISHED + 3)
        .map(|i| {
            task.id = i.to_string();
            Receipt::capture("device", &task)
        })
        .collect();
    rows.push(active);
    history.commit(rows).unwrap();
    assert_eq!(history.rows.len(), FINISHED + 1);
    assert_eq!(history.rows.last().unwrap().id, "active");
    assert_eq!(history.rows[0].id, "0");
}

#[tokio::test]
async fn recovered_long_running_task_is_visible_after_the_next_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let mut task = TaskState::new("active".into(), "goal", None, vec![], false);
    task.state = TaskPhase::Executing;
    let mut interrupted = json!(Receipt::capture("device", &task));
    interrupted["totalSteps"] = json!(7);
    interrupted["lastStep"] = json!("executing");
    task.state = TaskPhase::Completed;
    let mut rows: Vec<_> = (0..FINISHED)
        .map(|i| {
            task.id = i.to_string();
            json!(Receipt::capture("device", &task))
        })
        .collect();
    rows.push(interrupted);
    fs::write(dir.path().join(FILE), serde_json::to_vec(&rows).unwrap()).unwrap();
    let store = TaskStore::open(dir.path()).await.unwrap();
    let before = store.history().await;
    assert_eq!(before["tasks"].as_array().unwrap().len(), FINISHED);
    assert_eq!(before["tasks"][0]["id"], "active");
    assert_eq!(before["tasks"][0]["lastUncertainStep"], 7);
    assert_eq!(before["tasks"][1]["id"], "0");
    task.id = "new".into();
    store.save(Receipt::capture("device", &task)).await.unwrap();
    let disk: Value = serde_json::from_slice(&fs::read(dir.path().join(FILE)).unwrap()).unwrap();
    assert_eq!(disk[1], before["tasks"][0]);
}

#[tokio::test]
async fn retry_never_reverts_a_newer_task_or_reopens_a_stopped_one() {
    let dir = tempfile::tempdir().unwrap();
    let store = TaskStore::open(dir.path()).await.unwrap();
    let path = dir.path().join(FILE);
    let blocked = path.with_extension("tmp");
    let mut first = TaskState::new("one".into(), "goal", None, vec![], false);
    let start = Receipt::capture("device", &first);
    store.save(start.clone()).await.unwrap();
    fs::create_dir(&blocked).unwrap();
    first.state = TaskPhase::Stopped;
    assert!(store.save(Receipt::capture("device", &first)).await.is_err());
    assert_eq!(store.history().await["tasks"][0]["persisted"], false);
    let second = TaskState::new("two".into(), "other", None, vec![], false);
    let gate = store.history.lock().await;
    let newer = store.save(Receipt::capture("device", &second));
    tokio::pin!(newer);
    tokio::select! {
        biased;
        _ = &mut newer => panic!("newer checkpoint must be blocked"),
        _ = std::future::ready(()) => {}
    }
    // Wait for the weak retry worker to upgrade and queue behind the newer
    // checkpoint. The store and the checkpoint already hold one Arc each.
    tokio::time::timeout(Duration::from_secs(3), async {
        while Arc::strong_count(&store.history) < 3 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    let attempts = gate.retry_attempts;
    fs::remove_dir(blocked).unwrap();
    drop(gate);
    newer.await.unwrap();
    assert!(store.save(start).await.is_err());
    let history = store.history.lock().await;
    assert!(history.retrying.is_none());
    assert_eq!(history.retry_attempts, attempts);
    drop(history);
    let disk: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(disk, store.history().await["tasks"]);
    assert_eq!(disk[0]["id"], "two");
    assert_eq!(disk[1]["state"], "stopped");
}

async fn failed_completion() -> (tempfile::TempDir, TaskStore, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let store = TaskStore::open(dir.path()).await.unwrap();
    let mut task = TaskState::new("done".into(), "goal", None, vec![], false);
    store.save(Receipt::capture("device", &task)).await.unwrap();
    let blocked = dir.path().join(FILE).with_extension("tmp");
    fs::create_dir(&blocked).unwrap();
    task.state = TaskPhase::Completed;
    assert!(store.save(Receipt::capture("device", &task)).await.is_err());
    (dir, store, blocked)
}

async fn wait_for_retries(store: &TaskStore, count: usize) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while store.history.lock().await.retry_attempts < count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn idle_store_recovers_after_the_initial_retries_and_another_failed_interval() {
    let (dir, store, blocked) = failed_completion().await;
    wait_for_retries(&store, 4).await;
    let pending = store.history().await;
    assert_eq!(pending["tasks"][0]["state"], "completed");
    assert_eq!(pending["tasks"][0]["recoveryPending"], true);
    fs::remove_dir(blocked).unwrap();
    // No further saves or flush calls. The next long-interval retry must repair the file.
    tokio::time::timeout(Duration::from_secs(3), async {
        while store.pending.lock().unwrap().contains("done") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let history = store.history.lock().await;
    assert!(history.retrying.is_none());
    assert!(history.retry_attempts >= 5);
    let disk: Value = serde_json::from_slice(&fs::read(dir.path().join(FILE)).unwrap()).unwrap();
    assert_eq!(disk[0]["state"], "completed");
    assert_eq!(disk[0]["interrupted"], false);
}

#[tokio::test]
async fn failed_flush_keeps_dirty_receipts_and_shutdown_flush_repairs_before_restart() {
    let (dir, store, blocked) = failed_completion().await;
    wait_for_retries(&store, 3).await;
    let err = store.flush().await.unwrap_err();
    assert!(err.downcast_ref::<std::io::Error>().is_some());
    assert!(store.pending.lock().unwrap().dirty.contains("done"));
    assert!(store.history.lock().await.retrying.is_some());
    let attempts = store.history.lock().await.retry_attempts;
    fs::remove_dir(blocked).unwrap();
    store.flush().await.unwrap();
    assert_eq!(store.history.lock().await.retry_attempts, attempts);
    assert!(!store.pending.lock().unwrap().contains("done"));
    drop(store);
    let reopened = TaskStore::open(dir.path()).await.unwrap();
    let tasks = reopened.history().await;
    assert_eq!(tasks["tasks"][0]["state"], "completed");
    assert_eq!(tasks["tasks"][0]["interrupted"], false);
}

#[tokio::test]
async fn flush_waits_for_a_detached_writer_even_if_it_gets_the_lock_first() {
    let (dir, store, blocked) = failed_completion().await;
    let mut next = TaskState::new("new".into(), "other", None, vec![], false);
    next.state = TaskPhase::Stopped;
    // Poll and cancel the caller without yielding to the detached writer.
    tokio::select! {
        biased;
        _ = store.save(Receipt::capture("device", &next)) => panic!("terminal save must be detached"),
        _ = std::future::ready(()) => {}
    }
    assert!(store.pending.lock().unwrap().queued.contains_key("new"));
    fs::remove_dir(blocked).unwrap();
    store.flush().await.unwrap();
    let disk: Value = serde_json::from_slice(&fs::read(dir.path().join(FILE)).unwrap()).unwrap();
    assert_eq!(disk[0]["id"], "new");
    assert_eq!(disk[0]["state"], "stopped");
    assert_eq!(disk[1]["state"], "completed");
    assert_eq!(disk, store.history().await["tasks"]);
}

#[tokio::test]
async fn flush_timeout_does_not_clear_queued_or_dirty_receipts() {
    let (_dir, store, blocked) = failed_completion().await;
    let guard = store.history.lock().await;
    let mut next = TaskState::new("new".into(), "other", None, vec![], false);
    next.state = TaskPhase::Stopped;
    tokio::select! {
        biased;
        _ = store.save(Receipt::capture("device", &next)) => panic!("writer must be blocked"),
        _ = std::future::ready(()) => {}
    }
    let error = tokio::time::timeout(FLUSH_TIMEOUT + Duration::from_secs(1), store.flush()).await.unwrap().unwrap_err();
    assert!(error.is::<tokio::time::error::Elapsed>());
    assert!(store.pending.lock().unwrap().queued.contains_key("new"));
    assert!(store.pending.lock().unwrap().dirty.contains("done"));
    fs::remove_dir(blocked).unwrap();
    drop(guard);
    store.flush().await.unwrap();
    let recovered = store.history().await;
    assert_eq!(recovered["tasks"][0]["state"], "stopped");
    assert_eq!(recovered["tasks"][1]["state"], "completed");
}

#[tokio::test]
async fn sleeping_retry_releases_the_store_and_file_lock() {
    let (dir, store, blocked) = failed_completion().await;
    wait_for_retries(&store, 3).await;
    let owner = Arc::downgrade(&store.history);
    drop(store);
    assert!(owner.upgrade().is_none());
    fs::remove_dir(blocked).unwrap();
    TaskStore::open(dir.path()).await.unwrap();
}

#[tokio::test]
async fn recovery_flushes_every_pending_terminal_before_normal_retention() {
    let dir = tempfile::tempdir().unwrap();
    let store = TaskStore::open(dir.path()).await.unwrap();
    let path = dir.path().join(FILE);
    let blocked = path.with_extension("tmp");
    let mut task = TaskState::new("0".into(), "inspect", None, vec![], false);
    for id in 0..=FINISHED {
        task.id = id.to_string();
        store.save(Receipt::capture("device", &task)).await.unwrap();
    }
    fs::create_dir(&blocked).unwrap();
    task.state = TaskPhase::Stopped;
    for id in 0..=FINISHED {
        task.id = id.to_string();
        assert!(store.save(Receipt::capture("device", &task)).await.is_err());
    }
    let mut before = json!({"id":"0"});
    store.annotate_persistence(&mut before);
    assert_eq!(before["persisted"], false);
    assert_eq!(store.history().await["tasks"].as_array().unwrap().len(), FINISHED + 1);
    // Hold the gate so a scheduled retry cannot be the first flush instead.
    let mut writer = store.history.lock().await;
    fs::remove_dir(&blocked).unwrap();
    let trigger = TaskState::new("new".into(), "inspect", None, vec![], false);
    writer.record(Receipt::capture("device", &trigger), Arc::downgrade(&store.history)).unwrap();
    let rows: Vec<Receipt> = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for id in 0..=FINISHED {
        let mut view = json!({"id":id.to_string()});
        store.annotate_persistence(&mut view);
        assert_ne!(view["persisted"], false);
        assert!(rows.iter().any(|row| row.id == id.to_string() && row.state == TaskPhase::Stopped));
    }
    drop(writer);
    // Display and subsequent normal writes still retain only 128 finished tasks.
    let view = store.history().await;
    assert_eq!(view["tasks"].as_array().unwrap().len(), FINISHED + 1);
    store.save(Receipt::capture("device", &trigger)).await.unwrap();
    let disk: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(disk, view["tasks"]);
    assert_eq!(disk[FINISHED]["id"], "1");
}

#[tokio::test]
async fn cancellation_while_queued_cannot_hide_a_pending_stop() {
    let dir = tempfile::tempdir().unwrap();
    let store = TaskStore::open(dir.path()).await.unwrap();
    let mut task = TaskState::new("job".into(), "goal", None, vec![], false);
    store.save(Receipt::capture("device", &task)).await.unwrap();
    let mut writer = store.history.lock().await;
    task.state = TaskPhase::Stopped;
    tokio::select! {
        biased;
        _ = store.save(Receipt::capture("device", &task)) => panic!("writer must still be blocked"),
        _ = std::future::ready(()) => {}
    }
    let mut view = task.to_value();
    store.annotate_persistence(&mut view);
    assert_eq!(view["persisted"], false);
    // The in-flight flush contains only the old observing record.
    let rows = writer.rows.clone();
    writer.commit(rows).unwrap();
    let mut view = task.to_value();
    store.annotate_persistence(&mut view);
    assert_eq!(view["recoveryPending"], true);
    drop(writer);
    let projected = store.history().await;
    assert_eq!(projected["tasks"][0]["state"], "stopped");
    tokio::time::timeout(Duration::from_secs(3), async {
        while store.history().await["tasks"][0]["recoveryPending"] == true {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let disk: Value = serde_json::from_slice(&fs::read(dir.path().join(FILE)).unwrap()).unwrap();
    assert_eq!(disk[0]["state"], "stopped");
}

#[tokio::test]
async fn failed_directory_sync_preserves_the_renamed_file_for_start_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let store = TaskStore::open(dir.path()).await.unwrap();
    let mut writer = store.history.lock().await;
    let task = TaskState::new("cancelled".into(), "goal", None, vec![], false);
    let start = store.watch_start(&task.id);
    let rows = vec![Receipt::capture("device", &task)];
    let result = writer.commit_with(rows, |_| Err(std::io::Error::other("directory sync failed")));
    assert!(result.is_err());
    let disk: Value = serde_json::from_slice(&fs::read(dir.path().join(FILE)).unwrap()).unwrap();
    assert_eq!(disk, json!(writer.rows));
    assert_eq!(disk[0]["id"], "cancelled");
    assert!(writer.pending.lock().unwrap().contains("cancelled"));
    drop(start);
    drop(writer);
    tokio::time::timeout(Duration::from_secs(3), async {
        while store.history().await["tasks"][0]["interrupted"] != true {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(store.save(Receipt::capture("device", &task)).await.is_err());
    let disk: Value = serde_json::from_slice(&fs::read(dir.path().join(FILE)).unwrap()).unwrap();
    assert_eq!(disk, store.history().await["tasks"]);
    assert_eq!(disk[0]["state"], "stopped");
    assert_eq!(disk[0]["interrupted"], true);
}
