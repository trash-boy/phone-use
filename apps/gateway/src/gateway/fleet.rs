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
    pub(crate) async fn fleet_tasks(&self, input: Value) -> Result<Value> {
        let invalid = || ApiError::new(400, "Invalid fleet task request");
        let fields = input.as_object().ok_or_else(invalid)?;
        let instruction = input["instruction"].as_str().unwrap_or("").trim();
        let ids = input["sessions"].as_array().ok_or_else(invalid)?;
        if fields.keys().any(|k| !["sessions", "instruction", "model", "autoConfirm"].contains(&k.as_str()))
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
        let instruction = Arc::<str>::from(instruction);
        let starts = sessions.into_iter().map(move |(id, session)| {
            let model = model.clone();
            let instruction = instruction.clone();
            async move {
                let started = async {
                    let s = session
                        .filter(|s| !s.cancel.is_cancelled())
                        .ok_or_else(|| ApiError::new(404, "Session not found"))?;
                    s.ready().await?;
                    s.tasks.start(s.clone(), &instruction, model, Vec::new(), auto_confirm).await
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
