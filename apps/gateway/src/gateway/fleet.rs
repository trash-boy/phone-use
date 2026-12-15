//! Fleet admission and bounded task startup. Session workers own execution after admission.
use super::*;

/// Bound concurrent readiness waits, local lease claims and checkpoints for one submission.
/// A slow device must not block every slot while we preserve the caller's result order.
const START_WINDOW: usize = 16;

async fn ordered_starts(starts: impl ExactSizeIterator<Item = impl Future<Output = Value>>) -> Vec<Value> {
    let mut results = vec![Value::Null; starts.len()];
    let mut pending = futures_util::stream::iter(starts.enumerate())
        .map(|(index, start)| async move { (index, start.await) })
        .buffer_unordered(START_WINDOW);
    while let Some((index, result)) = pending.next().await {
        results[index] = result;
    }
    results
}

impl Gateway {
    /// `POST /api/fleet/tasks`: each selected device starts its own task. Refusals are per
    /// device; malformed batches are rejected in full before any lease can be acquired.
    #[cfg(test)]
    pub(crate) async fn fleet_tasks(&self, input: Value) -> Result<Value> {
        self.fleet_tasks_at(input, self.task_runs.snapshot().0).await
    }
    pub(super) async fn fleet_tasks_at(&self, input: Value, epoch: Uuid) -> Result<Value> {
        let invalid = || ApiError::new(400, "Invalid fleet task request");
        let fields = input.as_object().ok_or_else(invalid)?;
        let instruction = input["instruction"].as_str().unwrap_or("").trim();
        let ids = input["sessions"].as_array().ok_or_else(invalid)?;
        if let Some(version) = fields.get("taskEpoch") {
            let version = version.as_str().and_then(|s| Uuid::parse_str(s).ok()).ok_or_else(invalid)?;
            if version != epoch {
                return Err(ApiError::new(409, "Fleet changed after stop all; refresh before submitting"));
            }
        }
        if fields
            .keys()
            .any(|k| !["sessions", "instruction", "model", "autoConfirm", "taskEpoch"].contains(&k.as_str()))
            || instruction.is_empty()
            || instruction.chars().count() > 4000
            || ids.is_empty()
            || ids.len() > self.limits.sessions
            || input.get("autoConfirm").is_some_and(|v| !v.is_boolean())
        {
            return Err(invalid());
        }
        let mut seen = HashSet::with_capacity(ids.len());
        let mut targets = Vec::with_capacity(ids.len());
        for value in ids {
            let id = value.as_str().filter(|s| !s.is_empty() && s.len() <= 128).ok_or_else(invalid)?;
            if !seen.insert(id) {
                return Err(ApiError::new(400, "Duplicate session in fleet task request"));
            }
            targets.push(id.to_owned());
        }
        let model = self.model.select(input.get("model")).await?;
        let auto_confirm = input["autoConfirm"] == true;
        let sessions = {
            let registry = self.registry.lock().await;
            targets
                .into_iter()
                .map(|id| {
                    let session = registry.sessions.get(&id).cloned();
                    (id, session)
                })
                .collect::<Vec<_>>()
        };
        // Reserve every target before polling the first window. A stop between
        // registrations cancels earlier tickets and rejects the rest by epoch.
        let tickets: Vec<_> = sessions
            .into_iter()
            .map(|(id, session)| {
                let ticket = session
                    .filter(|s| !s.cancel.is_cancelled())
                    .ok_or_else(|| ApiError::new(404, "Session not found"))
                    .and_then(|s| self.task_runs.register(s, epoch));
                (id, ticket)
            })
            .collect();
        let instruction = Arc::<str>::from(instruction);
        let starts = tickets.into_iter().map(move |(id, ticket)| {
            let model = model.clone();
            let instruction = instruction.clone();
            async move {
                let started = async {
                    let ticket = ticket?;
                    let session = ticket.session.clone();
                    session.tasks.start_registered(ticket, &instruction, model, Vec::new(), auto_confirm, false).await
                }
                .await;
                eprintln!(
                    "{} event=fleet_task session={id} ok={}{}",
                    chrono::Utc::now().to_rfc3339(),
                    started.is_ok(),
                    started.as_ref().err().map(|e| format!(" error={:?}", e.message)).unwrap_or_default()
                );
                match started {
                    Ok(task) => json!({"session": id, "ok": true, "task": task}),
                    Err(e) => json!({"session": id, "ok": false, "status": e.status, "error": e.message}),
                }
            }
        });
        let mut response = json!({});
        response["results"] = Value::Array(ordered_starts(starts).await);
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::boundary_tests::{call, fixture};
    use std::cell::Cell;

    #[tokio::test(start_paused = true)]
    async fn slow_first_device_does_not_block_the_window_or_reorder_results() {
        let live = Cell::new(0);
        let high = Cell::new(0);
        let completed = Cell::new(0);
        let starts = (0..65usize).map(|index| {
            let (live, high, completed) = (&live, &high, &completed);
            async move {
                live.set(live.get() + 1);
                high.set(high.get().max(live.get()));
                if index == 0 {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    assert_eq!(completed.get(), 64);
                } else {
                    tokio::task::yield_now().await;
                }
                completed.set(completed.get() + 1);
                live.set(live.get() - 1);
                json!(index)
            }
        });
        let results = ordered_starts(starts).await;
        assert_eq!(high.get(), START_WINDOW);
        assert_eq!(results, (0..65).map(Value::from).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn stop_all_includes_the_unpolled_tail_and_does_not_cancel_the_next_submission() {
        let (gateway, _, _, _dir) = fixture().await;
        let mut sessions = Vec::new();
        let mut holds = Vec::new();
        let mut peers = Vec::new();
        for i in 0..START_WINDOW + 2 {
            let (s, _, rx) = gateway.create_test_android_session(&format!("android:queued-{i}")).await;
            if i < START_WINDOW {
                holds.push(s.manual_admission().unwrap());
            }
            sessions.push(s);
            peers.push(rx);
        }
        let epoch = gateway.fleet().await["taskEpoch"].clone();
        let ids: Vec<_> = sessions.iter().map(|s| s.id.clone()).collect();
        let pending = gateway.fleet_tasks(json!({"sessions":ids, "instruction":"go home", "taskEpoch":epoch}));
        tokio::pin!(pending);
        assert!(futures_util::poll!(&mut pending).is_pending());
        assert_eq!(gateway.task_runs.snapshot().1, sessions.len());
        assert!(!sessions[START_WINDOW].control.task_owned());
        let (status, stop) = call(&gateway, Method::POST, "/api/fleet/stop-all", "fixture", Some(json!({}))).await;
        assert_eq!(status, 202);
        assert_eq!(stop["stopRequested"], sessions.len());
        let reply = tokio::time::timeout(Duration::from_secs(1), pending).await.unwrap().unwrap();
        assert!(reply["results"].as_array().unwrap().iter().all(|r| r["status"] == 409));
        drop(holds);
        assert_eq!(gateway.task_runs.snapshot().1, 0);
        assert!(peers.iter_mut().all(|rx| rx.try_recv().is_err()));
        let send =
            |epoch: Value| gateway.fleet_tasks(json!({"sessions":[ids[0]],"instruction":"go home","taskEpoch":epoch}));
        assert_eq!(send(epoch).await.unwrap_err().status, 409);
        assert_eq!(send(stop["taskEpoch"].clone()).await.unwrap()["results"][0]["ok"], true);
        gateway.close().await;
    }

    #[tokio::test]
    async fn registered_start_is_visible_before_task_publication_and_cleared_on_drop() {
        let (g, session, _, _dir) = fixture().await;
        let ticket = session.task_ticket().unwrap();
        let fleet = g.fleet().await;
        assert_eq!(fleet["registeredTasks"], 1);
        assert_eq!(fleet["devices"][0]["taskRegistered"], true);
        assert!(fleet["devices"][0]["task"].is_null());
        drop(ticket);
        let fleet = g.fleet().await;
        assert_eq!(fleet["registeredTasks"], 0);
        assert_eq!(fleet["devices"][0]["taskRegistered"], false);
        g.close().await;
    }

    #[tokio::test]
    async fn stop_all_requires_operate_and_rejects_invalid_bodies_before_cancellation() {
        let (g, session, _, _dir) = fixture().await;
        let route = "/api/fleet/stop-all";
        let old = g.task_runs.snapshot().0;
        let ticket = session.task_ticket().unwrap();
        let roles = crate::gateway::boundary_tests::role_tokens(&g);
        let viewer = roles.iter().find(|e| e.role == Role::View).unwrap();
        let operator = roles.iter().find(|e| e.role == Role::Operate).unwrap();
        for token in ["", &session.token, viewer.token.as_str()] {
            assert!(matches!(call(&g, Method::POST, route, token, Some(json!({}))).await.0, 401 | 403));
        }
        assert_eq!(call(&g, Method::POST, route, &operator.token, Some(json!({"unexpected":1}))).await.0, 400);
        assert_eq!(g.task_runs.snapshot().0, old);
        assert!(!ticket.cancel.is_cancelled());
        assert_eq!(call(&g, Method::POST, route, &operator.token, Some(json!({}))).await.0, 202);
        assert!(ticket.cancel.is_cancelled());
        assert!(g.task_runs.register(session, old).is_err());
        g.close().await;
    }

    #[tokio::test]
    async fn duplicate_session_rejects_the_entire_request_before_dispatch() {
        let (gateway, session, sent, _dir) = fixture().await;
        let body = json!({"sessions":[session.id, session.id], "instruction":"go home"});
        let (status, _) = call(&gateway, Method::POST, "/api/fleet/tasks", "fixture", Some(body)).await;
        assert_eq!(status, 400);
        assert!(session.tasks.snapshot().await.is_null());
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        gateway.close().await;
    }

    #[tokio::test]
    async fn configured_fleet_accepts_65_devices_and_a_full_1024_id_body() {
        // Exercise the real startup and HTTP limits without mutating the environment of
        // other tests in this process, which run concurrently with the default limits.
        let key = phone_use_protocol::env::MAX_SESSIONS;
        if std::env::var(key).as_deref() != Ok("1024") {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg(std::thread::current().name().unwrap())
                .env(key, "1024")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        let (gateway, idle, _, _dir) = fixture().await;
        let mut ids = Vec::new();
        let mut peers = Vec::new();
        for n in 0..65 {
            let (session, _, rx) = gateway.create_test_android_session(&format!("android:fixture-{n}")).await;
            ids.push(session.id.clone());
            peers.push(rx);
        }
        let post = |ids: &[String]| {
            call(
                &gateway,
                Method::POST,
                "/api/fleet/tasks",
                "fixture",
                Some(json!({"sessions":ids,"instruction":"go home"})),
            )
        };
        let (status, reply) = post(&ids).await;
        assert_eq!(status, 200);
        let results = reply["results"].as_array().unwrap();
        assert_eq!(results.len(), 65);
        for (id, result) in ids.iter().zip(results) {
            assert_eq!(result["session"], *id);
            assert_eq!(result["ok"], true, "{result}");
        }
        // A real fleet can lose sessions between selection and submission. The caller
        // still receives an ordered row for every requested ID, including missing ones.
        ids.push(idle.id.clone());
        ids.extend((66..1024).map(|_| id()));
        assert!(serde_json::to_vec(&ids).unwrap().len() > 32 * 1024);
        let (status, reply) = post(&ids).await;
        assert_eq!(status, 200);
        let results = reply["results"].as_array().unwrap();
        assert_eq!(results.len(), ids.len());
        for (index, result) in results.iter().enumerate() {
            assert_eq!(result["session"], ids[index]);
            match index {
                0..65 => assert_eq!(result["status"], 409),
                65 => assert_eq!(result["ok"], true),
                _ => assert_eq!(result["status"], 404),
            }
        }
        ids.push(id());
        assert_eq!(post(&ids).await.0, 400);
        gateway.close().await;
    }
}
