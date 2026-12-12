//! A model run is stoppable from registration through finalization. The fleet
//! card is a display snapshot, never the source of truth for cancellation.
use super::{ApiError, HashMap, Result, Session, Uuid, Value, json};
use crate::tasks::TaskSubmitGate;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct StopHandle {
    gate: TaskSubmitGate,
    token: CancellationToken,
}

struct Runs {
    epoch: Uuid,
    by_session: HashMap<String, StopHandle>,
}

#[derive(Clone)]
pub(super) struct TaskRuns(Arc<Mutex<Runs>>);

impl Default for TaskRuns {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Runs { epoch: Uuid::new_v4(), by_session: HashMap::new() })))
    }
}

/// Non-cloneable: the pending start hands this to its worker. Dropping the
/// request before publication unregisters it without needing async cleanup.
pub(crate) struct TaskTicket {
    pub(crate) session: Arc<Session>,
    pub(crate) cancel: CancellationToken,
    runs: TaskRuns,
}

impl Drop for TaskTicket {
    fn drop(&mut self) {
        self.runs.0.lock().unwrap().by_session.remove(&self.session.id);
    }
}

impl TaskRuns {
    pub(super) fn snapshot(&self) -> (Uuid, usize) {
        let runs = self.0.lock().unwrap();
        (runs.epoch, runs.by_session.len())
    }

    pub(super) fn fleet_snapshot(&self) -> (Uuid, std::collections::HashSet<String>) {
        let runs = self.0.lock().unwrap();
        (runs.epoch, runs.by_session.keys().cloned().collect())
    }

    pub(super) fn register(&self, session: Arc<Session>, epoch: Uuid) -> Result<TaskTicket> {
        let mut runs = self.0.lock().unwrap();
        if runs.epoch != epoch {
            return Err(ApiError::new(409, "Task submission superseded by stop all"));
        }
        if runs.by_session.contains_key(&session.id) {
            return Err(ApiError::new(409, "Session already has an active task"));
        }
        let cancel = session.cancel.child_token();
        runs.by_session
            .insert(session.id.clone(), StopHandle { gate: session.tasks.submit_gate.clone(), token: cancel.clone() });
        Ok(TaskTicket { session, cancel, runs: self.clone() })
    }

    pub(super) fn stop_all(&self) -> Value {
        // A request that has not registered yet must either have the new epoch
        // or fail. Cancel outside the registry lock: workers may be dropping.
        let (epoch, handles) = {
            let mut runs = self.0.lock().unwrap();
            runs.epoch = Uuid::new_v4();
            (runs.epoch, runs.by_session.values().cloned().collect::<Vec<_>>())
        };
        for handle in &handles {
            handle.gate.cancel(&handle.token);
        }
        // Cancellation is not a receipt for an input already sent to a device.
        json!({"taskEpoch":epoch.to_string(), "stopRequested":handles.len()})
    }
}

impl Session {
    pub(crate) fn task_ticket(self: &Arc<Self>) -> Result<TaskTicket> {
        let gateway = self.gateway.upgrade().ok_or_else(|| ApiError::unavailable("Gateway closing"))?;
        let (epoch, _) = gateway.task_runs.snapshot();
        gateway.task_runs.register(self.clone(), epoch)
    }
}
