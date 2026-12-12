//! Session admission authority. Task authority is typed and never deserialized from browser input.
use phone_use_execution::control::{ControlFence, ControlLease, ControlPhase, Owner};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AdmissionError {
    #[error("Session closed")]
    Closed,
    #[error("Task owns session control; stop the task first")]
    Owned,
    #[error("Control admission limit reached")]
    AdmissionLimit,
    #[error("Session control is busy; wait for pending commands or stop the task")]
    Busy,
    #[error("Control generation limit reached")]
    GenerationLimit,
    #[error("Control requires reconciliation or observation")]
    ObservationRequired,
    #[error("Task control lease is cancelled or stale")]
    Stale,
}
type Result<T> = std::result::Result<T, AdmissionError>;

#[derive(Clone, Default)]
pub struct Control(Arc<Mutex<State>>);
#[derive(Default)]
struct State {
    manual: usize,
    fence: ControlFence,
    owner: Option<u64>,
    next: u64,
    /// Tasks waiting for running commands to finish: no new command is admitted meanwhile
    waiting: usize,
    /// Signalled whenever a command finishes
    released: Arc<tokio::sync::Notify>,
}

impl State {
    fn task_owned(&self) -> bool {
        self.owner.is_some() || self.waiting > 0
    }
}

/// The screen an external caller acted on may have changed during a whole
/// task, even when both ends of the interval are ActorOwned. Capture the task
/// sequence without occupying the device while a request body or batch waits.
pub struct InputIntent {
    control: Control,
    task_sequence: u64,
    lease: ControlLease,
}

impl InputIntent {
    /// Called after acquiring the permit, so another task cannot start between
    /// validation and queue admission. The lease still guards the actual send.
    pub fn valid_for(&self, admission: &Admission) -> bool {
        let Admission::Manual(permit) = admission else { return false };
        if !Arc::ptr_eq(&self.control.0, &permit.0.0) {
            return false;
        }
        let state = self.control.0.lock().unwrap();
        state.next == self.task_sequence
            && self.lease.check().is_ok()
            && permit.2.as_ref().is_some_and(|lease| {
                lease.owner() == self.lease.owner() && lease.generation() == self.lease.generation()
            })
    }
}

pub struct ManualPermit(Control, u64, Option<ControlLease>);
#[derive(Clone)]
pub struct TaskLease(Arc<TaskOwner>);
struct TaskOwner {
    id: u64,
    lease: ControlLease,
    control: Control,
    cancel: CancellationToken,
    external_release: Option<tokio::sync::oneshot::Sender<()>>,
}
pub enum Admission {
    Manual(ManualPermit),
    Task(TaskLease, Option<ControlLease>),
    TaskRead(TaskLease),
}
impl Control {
    pub fn fence(&self) -> ControlFence {
        self.0.lock().unwrap().fence.clone()
    }
    pub fn manual(&self) -> Result<Admission> {
        self.manual_for(true)
    }
    pub fn input_intent(&self, actor: bool) -> Option<InputIntent> {
        let state = self.0.lock().unwrap();
        if state.task_owned() {
            return None;
        }
        let owner = if !actor && state.fence.snapshot().phase == ControlPhase::HumanOwned {
            Owner::Human
        } else {
            Owner::Actor
        };
        Some(InputIntent { control: self.clone(), task_sequence: state.next, lease: state.fence.lease(owner).ok()? })
    }
    pub fn manual_for(&self, actor: bool) -> Result<Admission> {
        let mut state = self.0.lock().unwrap();
        if state.fence.snapshot().phase == ControlPhase::Closed {
            return Err(AdmissionError::Closed);
        }
        let human = !actor && state.fence.snapshot().phase == ControlPhase::HumanOwned;
        if !human && state.task_owned() {
            return Err(AdmissionError::Owned);
        }
        state.manual = state.manual.checked_add(1).ok_or(AdmissionError::AdmissionLimit)?;
        let lease = state.fence.lease(if human { Owner::Human } else { Owner::Actor }).ok();
        Ok(Admission::Manual(ManualPermit(self.clone(), state.fence.snapshot().generation, lease)))
    }
    /// Control for a task once the commands already running finish (within `wait`); commands arriving meanwhile
    /// are refused, as they are once the task owns control, so a stream of them can't starve it
    pub async fn task_after(&self, wait: std::time::Duration) -> Result<TaskLease> {
        let deadline = tokio::time::Instant::now() + wait;
        let released = {
            let mut state = self.0.lock().unwrap();
            if state.fence.snapshot().phase == ControlPhase::Closed || state.owner.is_some() || state.manual == 0 {
                drop(state);
                return self.task();
            }
            state.waiting += 1;
            state.released.clone()
        };
        let _waiting = Waiting(self.clone());
        loop {
            let notified = released.notified();
            if self.0.lock().unwrap().manual == 0 {
                break;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                break;
            }
        }
        self.task()
    }
    pub fn task(&self) -> Result<TaskLease> {
        let mut state = self.0.lock().unwrap();
        if state.fence.snapshot().phase == ControlPhase::Closed {
            return Err(AdmissionError::Closed);
        }
        if state.owner.is_some() || state.manual > 0 {
            return Err(AdmissionError::Busy);
        }
        let lease = state.fence.lease(Owner::Actor).map_err(|_| AdmissionError::ObservationRequired)?;
        state.next = state.next.checked_add(1).ok_or(AdmissionError::GenerationLimit)?;
        let id = state.next;
        state.owner = Some(id);
        Ok(TaskLease(Arc::new(TaskOwner {
            id,
            lease,
            control: self.clone(),
            cancel: CancellationToken::new(),
            external_release: None,
        })))
    }
    pub fn task_job(&self, lease: &TaskLease) -> Result<Admission> {
        if !lease.valid(self) {
            return Err(AdmissionError::Stale);
        }
        Ok(Admission::Task(lease.clone(), self.fence().lease(Owner::Actor).ok()))
    }
    /// Recovery observations retain ownership without borrowing a grant for raw input or implicit unlock.
    pub fn task_read(&self, lease: &TaskLease) -> Result<Admission> {
        self.task_job(lease)?;
        Ok(Admission::TaskRead(lease.clone()))
    }
    /// A task owns control or is about to (waiting for commands to finish)
    pub fn task_owned(&self) -> bool {
        self.0.lock().unwrap().task_owned()
    }
    /// Keep the task admission lock through revocation. The fence itself drains
    /// running manual commands before granting human control.
    pub fn request_external_takeover(&self) -> Result<()> {
        let state = self.0.lock().unwrap();
        if state.fence.snapshot().phase == ControlPhase::Closed {
            return Err(AdmissionError::Closed);
        }
        if state.task_owned() {
            return Err(AdmissionError::Owned);
        }
        state.fence.request_takeover().map_err(|_| AdmissionError::ObservationRequired)
    }
    pub fn close(&self) {
        let state = self.0.lock().unwrap();
        state.fence.close();
    }
}
impl Drop for ManualPermit {
    fn drop(&mut self) {
        let mut state = self.0.0.lock().unwrap();
        state.manual -= 1;
        state.released.notify_waiters();
    }
}
struct Waiting(Control);
impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.0.lock().unwrap().waiting -= 1;
    }
}
impl Drop for TaskOwner {
    fn drop(&mut self) {
        if let Some(release) = self.external_release.take() {
            let _ = release.send(());
        } else {
            self.control.release_owner(self.id);
        }
    }
}
impl Control {
    fn release_owner(&self, id: u64) {
        let mut state = self.0.lock().unwrap();
        if state.owner == Some(id) {
            state.owner = None;
        }
    }
}
impl TaskLease {
    /// Keep ownership until an external lease has been released. Register the
    /// release future on a fresh lease, before publishing it to other tasks.
    pub fn release_after(&mut self, release: impl Future<Output = ()> + Send + 'static) -> Result<()> {
        let owner = Arc::get_mut(&mut self.0).ok_or(AdmissionError::Busy)?;
        if owner.external_release.is_some() {
            return Err(AdmissionError::Busy);
        }
        let (tx, dropped) = tokio::sync::oneshot::channel();
        owner.external_release = Some(tx);
        let (control, id) = (owner.control.clone(), owner.id);
        tokio::spawn(async move {
            let _ = dropped.await;
            release.await;
            control.release_owner(id);
        });
        Ok(())
    }
    pub fn cancel(&self) {
        self.0.cancel.cancel();
    }
    pub fn valid(&self, control: &Control) -> bool {
        if !Arc::ptr_eq(&self.0.control.0, &control.0) || self.0.cancel.is_cancelled() {
            return false;
        }
        let state = control.0.lock().unwrap();
        state.fence.snapshot().phase != ControlPhase::Closed && state.owner == Some(self.0.id) && self.0.lease.current()
    }
}
impl Admission {
    pub fn lease(&self) -> Option<&ControlLease> {
        match self {
            Self::Task(_, input) => input.as_ref(),
            Self::TaskRead(_) => None,
            Self::Manual(permit) => permit.2.as_ref(),
        }
    }
    pub fn valid(&self, control: &Control) -> bool {
        match self {
            Self::Task(lease, _) | Self::TaskRead(lease) => lease.valid(control),
            Self::Manual(permit) => {
                let state = control.0.lock().unwrap();
                Arc::ptr_eq(&permit.0.0, &control.0)
                    && state.fence.snapshot().phase != ControlPhase::Closed
                    && permit.1 == state.fence.snapshot().generation
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn external_input_is_bound_to_one_device_and_task_sequence() {
        let control = Control::default();
        let before = control.input_intent(true).unwrap();
        assert!(before.valid_for(&control.manual().unwrap()));
        assert!(!before.valid_for(&Control::default().manual().unwrap()));
        let lease = control.task().unwrap();
        assert!(control.input_intent(true).is_none());
        drop(lease);
        let permit = control.manual().unwrap();
        assert!(!before.valid_for(&permit));
        assert!(control.input_intent(true).unwrap().valid_for(&permit));
    }

    #[test]
    fn pending_manual_and_task_admission_are_exclusive() {
        let control = Control::default();
        let manual = control.manual().unwrap();
        assert!(control.task().is_err(), "a queued manual job must prevent task claim");
        drop(manual);
        let task = control.task().unwrap();
        assert!(control.manual().is_err(), "task owns the entire model/confirmation interval");
        assert!(control.task_job(&task).unwrap().valid(&control));
        drop(task);
        assert!(control.manual().is_ok());
    }
    #[tokio::test]
    async fn a_waiting_task_gets_control_when_running_commands_finish_and_new_ones_wait_behind_it() {
        let control = Control::default();
        let running = control.manual().unwrap();
        let c = control.clone();
        let waiting = tokio::spawn(async move { c.task_after(std::time::Duration::from_secs(5)).await });
        while !control.task_owned() {
            tokio::task::yield_now().await;
        }
        assert!(control.manual().is_err(), "a command arriving while a task waits can't starve it");
        assert_eq!(control.request_external_takeover(), Err(AdmissionError::Owned));
        assert!(running.valid(&control));
        drop(running);
        let lease = waiting.await.unwrap().unwrap();
        assert!(control.task_job(&lease).unwrap().valid(&control));
        drop(lease);
        assert!(!control.task_owned());
        assert!(control.manual().is_ok());
    }
    #[tokio::test]
    async fn a_task_gives_up_on_commands_that_never_finish_and_stops_blocking_them() {
        let control = Control::default();
        let _running = control.manual().unwrap();
        assert!(control.task_after(std::time::Duration::from_millis(30)).await.is_err());
        assert!(!control.task_owned());
        assert!(control.manual().is_ok());
    }
    #[test]
    fn cancelled_task_jobs_hold_ownership_until_dropped_but_cannot_dispatch() {
        let control = Control::default();
        let task = control.task().unwrap();
        let job = control.task_job(&task).unwrap();
        task.cancel();
        assert!(!job.valid(&control));
        assert!(control.task_job(&task).is_err());
        drop(task);
        assert!(control.manual().is_err(), "cancelled queued/inflight job still owns session");
        assert!(control.task().is_err());
        drop(job);
        assert!(control.task().is_ok());
    }
    #[tokio::test]
    async fn external_takeover_waits_for_cancelled_task_and_node_release() {
        let control = Control::default();
        let mut task = control.task().unwrap();
        let (release, released) = tokio::sync::oneshot::channel();
        task.release_after(async move { released.await.unwrap() }).unwrap();
        task.cancel();
        assert_eq!(control.request_external_takeover(), Err(AdmissionError::Owned));
        drop(task);
        assert_eq!(control.request_external_takeover(), Err(AdmissionError::Owned));
        release.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while control.task_owned() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let manual = control.manual().unwrap();
        control.request_external_takeover().unwrap();
        assert!(!manual.valid(&control));
        assert_eq!(control.manual_for(false).unwrap().lease().unwrap().owner(), Owner::Human);
    }
    #[test]
    fn external_takeover_and_task_claim_cannot_both_win() {
        for _ in 0..16 {
            let control = Control::default();
            let claim = control.clone();
            let start = Arc::new(std::sync::Barrier::new(2));
            let ready = start.clone();
            let task = std::thread::spawn(move || {
                ready.wait();
                claim.task()
            });
            start.wait();
            let takeover = control.request_external_takeover();
            match task.join().unwrap() {
                Ok(lease) => {
                    assert_eq!(takeover, Err(AdmissionError::Owned));
                    assert!(lease.valid(&control));
                }
                Err(error) => {
                    assert_eq!(error, AdmissionError::ObservationRequired);
                    takeover.unwrap();
                    assert_eq!(control.fence().snapshot().phase, ControlPhase::HumanOwned);
                }
            }
        }
    }
    #[test]
    fn racing_manual_and_task_claim_admit_exactly_one_owner() {
        for _ in 0..16 {
            let control = Control::default();
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let c = control.clone();
            let b = barrier.clone();
            let manual = std::thread::spawn(move || {
                b.wait();
                let result = c.manual();
                b.wait();
                result
            });
            let task = std::thread::spawn(move || {
                barrier.wait();
                let result = control.task();
                barrier.wait();
                result
            });
            let manual = manual.join().unwrap();
            let task = task.join().unwrap();
            assert!(manual.is_ok() ^ task.is_ok(), "both claims cannot be admitted together");
        }
    }
    #[test]
    fn foreign_task_lease_and_closed_session_never_admit_jobs() {
        let first = Control::default();
        let other = Control::default();
        let task = first.task().unwrap();
        assert!(other.task_job(&task).is_err());
        let job = first.task_job(&task).unwrap();
        first.close();
        assert_eq!(first.request_external_takeover(), Err(AdmissionError::Closed));
        assert!(!job.valid(&first));
        assert!(first.manual().is_err());
        assert!(first.task().is_err());
    }
}

#[cfg(test)]
mod recovery_lease_tests {
    use super::*;
    use phone_use_execution::control::ContactRelease;
    use phone_use_protocol::Delivery;

    #[test]
    fn task_identity_survives_unknown_but_input_remains_quarantined() {
        let control = Control::default();
        let task = control.task().unwrap();
        control.fence().start(&task.0.lease).unwrap().finish(Delivery::Unknown, ContactRelease::Unknown);
        assert!(control.task_job(&task).is_ok(), "a write barrier must not discard the holder");
        assert!(control.fence().start(&task.0.lease).is_err(), "Unknown still blocks input");
        assert!(control.manual().is_err(), "the task still owns the device during recovery");
    }

    #[test]
    fn self_observation_preserves_generation_but_takeover_and_close_revoke_task_identity() {
        let control = Control::default();
        let task = control.task().unwrap();
        let generation = control.fence().snapshot().generation;
        control.fence().observed(generation);
        assert!(control.task_job(&task).is_ok());
        assert_eq!(control.fence().snapshot().generation, generation);
        control.fence().request_takeover().unwrap();
        assert!(control.task_job(&task).is_err());
        control.fence().return_control().unwrap();
        control.fence().observed(control.fence().snapshot().generation);
        assert!(control.task_job(&task).is_err(), "old holder cannot silently rebind");
        control.close();
        assert!(control.task_job(&task).is_err());
    }
}
