use crate::{
    commands::parse_command,
    error::{ApiError, Result, recoverable_observation_error, recoverable_wda_error},
    gateway::Session,
    identity::Platform,
    model::{FollowUp, Model, Observation, PlanRequest, validate_reply},
};
use phone_use_protocol::planner::{MAX_REFERENCES, MAX_TOTAL_REFERENCE_BYTES};
#[cfg(test)]
use phone_use_tasks::SNAPSHOT_STEPS;
use phone_use_tasks::{ConfirmationView, InstructionUpdate, PlanView, Receipt, Recovery, StepView, TaskState, now};
pub(crate) use phone_use_tasks::{StepState, TaskPhase};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, oneshot};
use tokio_util::sync::CancellationToken;

pub(crate) use phone_use_storage::TaskStore;
#[cfg(test)]
#[path = "tasks/store_tests.rs"]
mod store_tests;

const RECOVERY_WAIT: Duration = Duration::from_secs(120);
const RECOVERY_INTERVAL: Duration = Duration::from_secs(2);
const MAX_RECOVERIES: u32 = 2;
/// A missed element tap (nothing was tapped, no side effect) is reported back
/// to the model instead of halting, at most this many times in a row. Labels
/// often differ from visible or OCR text in every observation mode.
const MAX_ELEMENT_MISSES: u32 = 2;
/// A done reply that asks the user for confirmation would end the task with no
/// way to answer; it is returned to the model once to re-plan as a confirmable action.
const MAX_DONE_QUESTIONS: u32 = 1;
/// Actions the gateway rejects before dispatch (unknown tool, invalid
/// arguments, Back on iOS) never reach the device. Report them to the model
/// and re-plan, at most this many times in a row.
const MAX_REJECTED_ACTIONS: u32 = 2;
/// A timed-out phone_wait_for is read-only, so it is reported back to the
/// model instead of halting, at most this many times in a row.
const MAX_WAIT_MISSES: u32 = 3;
/// Consecutive successful actions that left the screen unchanged before the
/// model is warned, and before the task stops instead of repeating itself.
/// Games reject invalid moves without any change, so the stop limit leaves room to try others.
const WARN_NO_EFFECT: u32 = 3;
const MAX_NO_EFFECT: u32 = 8;
/// Screens are compared as 32x32 grayscale thumbnails: a pixel differing by more than
/// `PIXEL_DELTA` counts as changed, and more than `CHANGED_PIXELS` (about 1%) is a new screen.
/// A 16x16 average hash missed real moves in a match-3 game, whose busy board looks alike when coarse.
const THUMBNAIL_SIDE: u32 = 32;
const PIXEL_DELTA: u8 = 24;
const CHANGED_PIXELS: usize = 10;
/// Latest history entries sent with full detail; older steps are summarized in a step log.
const DETAILED_HISTORY: usize = 8;
/// Most earlier steps repeated to the model in the step log.
const STEP_LOG_ENTRIES: usize = 20;
/// Longest phone_wait_for a task may request; long waits for text that never
/// appears were the slowest steps in on-device testing.
const MAX_TASK_WAIT_SECONDS: f64 = 10.0;
/// Keep one additional slot for the answer to a question asked at the limit.
const MAX_INSTRUCTION_UPDATES: usize = 20;
const MAX_USER_MESSAGES: usize = MAX_INSTRUCTION_UPDATES + 1;
/// Earlier goals repeated to the model after the user changes the goal.
const EARLIER_GOALS: usize = 3;
/// Coordinates come from the observation the model saw; only a plan's first action may use them.
const COORDINATE_TOOLS: [&str; 3] = ["phone_tap", "phone_swipe", "phone_long_press"];
/// Read-only results become the next observation, so they end a plan.
const QUERY_TOOLS: [&str; 5] =
    ["phone_screenshot", "phone_list_elements", "phone_status", "phone_list_apps", "phone_list_devices"];

struct TaskStage<'a> {
    session_id: &'a str,
    task_id: &'a str,
    observation_id: &'a str,
    stage: &'static str,
    started: Instant,
    outcome: &'static str,
}
impl<'a> TaskStage<'a> {
    fn start(session_id: &'a str, task_id: &'a str, observation_id: &'a str, stage: &'static str) -> Self {
        let stage =
            Self { session_id, task_id, observation_id, stage, started: Instant::now(), outcome: "interrupted" };
        eprintln!("{}", stage.event("start", "started"));
        stage
    }
    fn event(&self, phase: &str, status: &str) -> Value {
        json!({
            "at":now(),"event":"task_stage","session_id":self.session_id,"task_id":self.task_id,
            "observation_id":self.observation_id,"stage":self.stage,"phase":phase,"status":status,
            "elapsed_ms":self.started.elapsed().as_millis() as u64
        })
    }
    fn finish(mut self, outcome: &'static str) {
        self.outcome = outcome;
    }
}
impl Drop for TaskStage<'_> {
    fn drop(&mut self) {
        eprintln!("{}", self.event("end", self.outcome));
    }
}

mod calculator;
mod dispatch;
mod semantic;
use dispatch::Interrupt;
pub(crate) use dispatch::{ReadReply, StepDispatch, TaskSubmitGate};

struct PendingApproval {
    sender: oneshot::Sender<()>,
    preview: Option<Arc<crate::target::Review>>,
}

struct Task {
    session_id: String,
    started: Instant,
    state: TaskState,
    cancel: CancellationToken,
    confirmation: Option<PendingApproval>,
    lease: Option<crate::control::TaskLease>,
    /// A goal update revokes planning and pending input, but never abandons a sent write.
    interrupt: Option<Interrupt>,
    // Survives steering (which consumes the interrupt) until the receipt is committed.
    in_flight: Option<StepDispatch>,
    // A done result and a new user message compete under the same lock.
    completing: bool,
    pending_images: Vec<crate::attachments::ReferenceImage>,
    image_urls: Vec<String>,
    image_bytes: usize,
}
/// Identifies the meaning of a chat submission, not a particular polling frame.
/// Keep the previous task ID even for a new conversation turn: an intervening
/// start and finish must not make an old submission valid again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MessageTarget {
    task_id: Option<String>,
    revision: usize,
    intent: &'static str,
}

impl MessageTarget {
    fn from_task(task: Option<&Task>) -> Self {
        let intent = match task.map(|task| task.state.state) {
            None => "start",
            Some(phase) if phase.terminal() => "start",
            Some(TaskPhase::AwaitingReply) => "reply",
            Some(_) => "steer",
        };
        Self {
            task_id: task.map(|task| task.state.id.clone()),
            revision: task.map_or(0, |task| task.state.user_messages.len()),
            intent,
        }
    }
    pub(crate) fn starts_task(&self) -> bool {
        self.intent == "start"
    }
    pub(crate) fn wire(&self, session: &str, epoch: uuid::Uuid) -> Value {
        json!({"sessionId": session, "taskEpoch": epoch.to_string(), "taskId": self.task_id,
               "revision": self.revision, "intent": self.intent})
    }
    pub(crate) fn stale() -> ApiError {
        ApiError::new(
            409,
            phone_use_l10n::tr!(
                "任务或问题已变化，请刷新后核对消息",
                "Task or question changed; refresh and review your message"
            ),
        )
    }
}

pub struct TaskManager {
    pub(crate) submit_gate: TaskSubmitGate,
    store: Option<(TaskStore, String)>,
    task: Mutex<Option<Task>>,
    /// Summaries of this session's finished tasks, oldest first, so a new task
    /// knows what the user asked and what happened before it.
    previous: Mutex<Vec<Value>>,
    conversation: Mutex<Vec<Value>>,
}
/// Finished tasks of a session repeated to the model for context.
const PREVIOUS_TASKS: usize = 3;
const MAX_CONVERSATION: usize = 200;
fn chat_message(role: &str, kind: &str, text: &str, task: &str) -> Value {
    json!({"id":uuid::Uuid::new_v4().to_string(),"role":role,"kind":kind,"text":text,"taskId":task,"at":now()})
}
fn append_message(conversation: &mut Vec<Value>, message: Value) {
    conversation.push(message);
    if conversation.len() > MAX_CONVERSATION {
        conversation.drain(..conversation.len() - MAX_CONVERSATION);
    }
}
fn sync_steps(conversation: &mut Vec<Value>, state: &TaskState) {
    // Only the current step changes. Borrow the typed state: do not serialize the
    // bounded snapshot and copy older tool arguments/results on every update.
    let Some(step) = state.steps.back() else { return };
    let mut message = chat_message("assistant", "action", step.reason.as_str().unwrap_or(""), &state.id);
    message["id"] = json!(step.id);
    message["at"] = json!(step.started_at);
    message["tool"] = step.tool.clone();
    message["state"] = json!(step.state);
    message["timings"] = json!(step.timings);
    message["planned"] = json!(step.planned);
    message["number"] = json!(step.number);
    if let Some(existing) = conversation.iter_mut().find(|m| m["id"] == message["id"]) {
        *existing = message;
    } else if matches!(step.state, StepState::Pending | StepState::AwaitingConfirmation) {
        append_message(conversation, message);
    }
}
fn reference_bytes(image: &crate::attachments::ReferenceImage) -> usize {
    let data = image.content["image_url"]["url"].as_str().unwrap_or("").split_once(',').map_or("", |(_, data)| data);
    (data.len() / 4 * 3).saturating_sub(data.bytes().rev().take_while(|byte| *byte == b'=').count())
}
fn image_metadata(images: &[crate::attachments::ReferenceImage]) -> Value {
    json!(images.iter().map(|i| json!({"name":i.name,"url":i.url})).collect::<Vec<_>>())
}
impl Default for TaskManager {
    fn default() -> Self {
        Self::new()
    }
}
impl TaskManager {
    pub fn new() -> Self {
        Self {
            submit_gate: TaskSubmitGate::default(),
            store: None,
            task: Mutex::new(None),
            previous: Mutex::new(Vec::new()),
            conversation: Mutex::new(Vec::new()),
        }
    }
    pub(crate) fn with_store(store: TaskStore, device_key: String) -> Self {
        Self { store: Some((store, device_key)), ..Self::new() }
    }
    async fn checkpoint(&self, state: &TaskState) -> Result<()> {
        if let Some((store, key)) = &self.store {
            store.save(Receipt::capture(key, state)).await.map_err(|e| {
                eprintln!("event=task_checkpoint_failed task_id={} error={e}", state.id);
                ApiError::unavailable("Cannot save task checkpoint; check gateway storage")
            })?;
        }
        Ok(())
    }
    fn task_snapshot(&self, task: &Task) -> Value {
        let state = &task.state;
        let mut snapshot = state.to_value();
        if state.confirmation.is_some()
            && !task.cancel.is_cancelled()
            && task.confirmation.as_ref().and_then(|c| c.preview.as_ref()).is_some_and(|p| p.valid())
        {
            snapshot["confirmation"]["canPreview"] = json!(true);
        }
        if state.state.terminal()
            && let Some((store, _)) = &self.store
        {
            store.annotate_persistence(&mut snapshot);
        }
        snapshot
    }
    pub async fn snapshot(&self) -> Value {
        self.task.lock().await.as_ref().map(|t| self.task_snapshot(t)).unwrap_or(Value::Null)
    }
    pub(crate) async fn message_target(&self) -> MessageTarget {
        MessageTarget::from_task(self.task.lock().await.as_ref())
    }
    pub(crate) async fn snapshot_with_target(&self) -> (Value, MessageTarget) {
        let guard = self.task.lock().await;
        let state = guard.as_ref().map(|t| self.task_snapshot(t)).unwrap_or(Value::Null);
        (state, MessageTarget::from_task(guard.as_ref()))
    }
    pub async fn conversation(&self) -> Value {
        json!(*self.conversation.lock().await)
    }
    pub async fn active(&self) -> bool {
        self.task.lock().await.as_ref().is_some_and(|t| !t.state.state.terminal())
    }
    /// Registers a new running task. Fails while another task of the session runs.
    async fn install(
        &self,
        session_id: &str,
        state: TaskState,
        cancel: CancellationToken,
        lease: Option<crate::control::TaskLease>,
        images: &[crate::attachments::ReferenceImage],
    ) -> Result<Value> {
        let mut guard = self.task.lock().await;
        if guard.as_ref().is_some_and(|t| !t.state.state.terminal()) {
            return Err(ApiError::new(409, "Session already has an active task"));
        }
        let publish = self.store.as_ref().map(|(store, _)| store.watch_start(&state.id));
        self.checkpoint(&state).await?;
        let mut conversation = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ApiError::new(410, "Session closed")),
            conversation = self.conversation.lock() => conversation,
        };
        // Commit with both locks held. No await from here through spawning the
        // worker in start(): cancellation can only drop a still-local lease.
        let snapshot = state.to_value();
        let mut message = chat_message("user", "start", &state.instruction, &state.id);
        message["attachments"] = image_metadata(images);
        *guard = Some(Task {
            session_id: session_id.to_owned(),
            started: Instant::now(),
            state,
            cancel,
            confirmation: None,
            lease,
            interrupt: None,
            in_flight: None,
            completing: false,
            pending_images: Vec::new(),
            image_urls: images.iter().map(|image| image.url.clone()).collect(),
            image_bytes: images.iter().map(reference_bytes).sum(),
        });
        append_message(&mut conversation, message);
        if let Some(publish) = publish {
            let _ = publish.send(());
        }
        Ok(snapshot)
    }
    pub async fn start(
        &self,
        session: Arc<Session>,
        instruction: &str,
        model: Model,
        images: Vec<crate::attachments::ReferenceImage>,
        auto_confirm: bool,
    ) -> Result<Value> {
        self.start_registered(session.task_ticket()?, instruction, model, images, auto_confirm, false).await
    }
    pub(crate) async fn start_registered(
        &self,
        ticket: crate::gateway::TaskTicket,
        instruction: &str,
        model: Model,
        images: Vec<crate::attachments::ReferenceImage>,
        auto_confirm: bool,
        frame_guard: bool,
    ) -> Result<Value> {
        let session = ticket.session.clone();
        let cancel = ticket.cancel.clone();
        let instruction = valid_instruction(instruction)?;
        let id = uuid::Uuid::new_v4().to_string();
        let (lease, previous, snapshot) = tokio::select! {
            biased;
            _ = session.cancel.cancelled() => return Err(ApiError::new(410, "Session closed")),
            _ = cancel.cancelled() => return Err(ApiError::new(409, "Task cancelled before start")),
            result = async {
                if self.active().await || session.control.task_owned() {
                    return Err(ApiError::new(409, "Session already has an active task"));
                }
                session.ready().await?;
                // The assignment may have waited for a fleet window or relay.
                // Check again before acquiring local or remote device control.
                model.check_task_readiness().await?;
                let lease = session.claim_task().await?;
                let state = TaskState::new(
                    id.clone(), instruction, model.name.clone(),
                    images.iter().map(|i| i.name.clone()).collect(), auto_confirm,
                );
                let previous = self.previous.lock().await.clone();
                let snapshot = self.install(&session.id, state, cancel.clone(), Some(lease.clone()), &images)
                    .await.inspect_err(|_| lease.cancel())?;
                Ok((lease, previous, snapshot))
            } => result?,
        };
        tokio::spawn(async move {
            let _running = ticket;
            let device = SessionDevice { session: session.clone(), lease };
            let mut task =
                TaskLoop::new(&session.tasks, &session.id, &id, device, model, images, previous, cancel.clone());
            task.guard_enabled = frame_guard;
            tokio::select! {biased;
                _=session.cancel.cancelled()=>session.tasks.finish(&id,TaskPhase::Stopped,Some("Session disconnected. Already sent actions cannot be undone.".into()),None).await,
                _=cancel.cancelled()=>session.tasks.finish(&id,TaskPhase::Stopped,Some("Task stopped. Already sent actions cannot be undone.".into()),None).await,
                _=tokio::time::sleep(session.task_timeout())=>session.tasks.finish(&id,TaskPhase::Failed,None,Some(format!("Task reached its {} second time limit", session.task_timeout().as_secs()))).await,
                result=task.run()=>match result{
                    Ok(message)=>session.tasks.finish(&id,TaskPhase::Completed,Some(message),None).await,
                    Err(error)=>session.tasks.finish(&id,TaskPhase::Failed,None,Some(error.message)).await,
                }
            }
            if frame_guard && let Some(controller) = session.controller.get() {
                controller.end_frame_watch();
            }
        });
        Ok(snapshot)
    }
    async fn finish(&self, id: &str, phase: TaskPhase, message: Option<String>, error: Option<String>) {
        let mut guard = self.task.lock().await;
        let Some(task) = guard.as_mut().filter(|t| t.state.id == id && !t.state.state.terminal()) else {
            return;
        };
        // Revoke before waiting for UI/history locks. If an HTTP stop goes away
        // while waiting, the worker's cancellation branch still owns finalization.
        self.submit_gate.cancel(&task.cancel);
        if let Some(lease) = task.lease.take() {
            lease.cancel();
        }
        let mut conversation = self.conversation.lock().await;
        let mut previous = self.previous.lock().await;
        let mut uncertain = false;
        let in_flight = task.in_flight.take();
        for step in task.state.steps.iter_mut() {
            if step.state == StepState::Executing {
                step.state = in_flight.as_ref().map_or(StepState::Uncertain, StepDispatch::on_stop);
                step.finished_at = Some(now());
                uncertain |= step.state == StepState::Uncertain;
            }
            if matches!(step.state, StepState::Pending | StepState::AwaitingConfirmation) {
                step.state = StepState::Cancelled;
                step.finished_at = Some(now());
            }
        }
        eprintln!(
            "{}",
            json!({
                "at":now(),"event":"task_stage","session_id":task.session_id,"task_id":id,
                "observation_id":task.state.observation_id,"stage":"finish","phase":"end","status":phase,
                "elapsed_ms":task.started.elapsed().as_millis() as u64
            })
        );
        let state = &mut task.state;
        state.state = phase;
        state.message = message
            .or_else(|| uncertain.then(|| "A device action may already have been sent and cannot be undone.".into()));
        state.error = error;
        state.finished_at = Some(now());
        state.confirmation = None;
        state.question = None;
        state.plan.clear();
        let snapshot = state.to_value();
        {
            sync_steps(&mut conversation, state);
            let kind = match phase {
                TaskPhase::Completed => "completed",
                TaskPhase::Stopped => "stopped",
                _ => "failed",
            };
            let text = state.error.as_deref().or(state.message.as_deref()).unwrap_or(kind);
            let mut message =
                chat_message(if phase == TaskPhase::Completed { "assistant" } else { "system" }, kind, text, id);
            message["task"] = json!({"instruction":state.instruction,"model":state.model,"autoConfirm":state.auto_confirm,"error":state.error,"message":state.message});
            append_message(&mut conversation, message);
        }
        drop(conversation);
        previous.push(task_summary(&snapshot));
        if previous.len() > PREVIOUS_TASKS {
            previous.remove(0);
        }
        drop(previous);
        task.confirmation = None;
        task.interrupt = None;
        // Only conversation metadata survives. The planner will no longer
        // drain references accepted between its last turn and termination.
        task.pending_images.clear();
        task.image_urls.clear();
        task.image_bytes = 0;
        // Revocation is final. Storage keeps a pending terminal projection for
        // both the stop response and owner history until a flush succeeds.
        if let Err(error) = self.checkpoint(&task.state).await {
            eprintln!("event=task_receipt_pending task_id={} status={}", task.state.id, error.status);
        }
    }
    pub async fn disconnect(&self) {
        let id = self.task.lock().await.as_ref().map(|t| t.state.id.clone());
        if let Some(id) = id {
            self.finish(
                &id,
                TaskPhase::Stopped,
                Some("Session disconnected. Already sent actions cannot be undone.".into()),
                None,
            )
            .await;
        }
    }
    pub async fn stop(&self, id: &str) -> Result<Value> {
        {
            // Signal as soon as the start lock is handed off, not after a second
            // lock acquisition that could let the new worker dispatch its first step.
            let guard = self.task.lock().await;
            let task =
                guard.as_ref().filter(|t| t.state.id == id).ok_or_else(|| ApiError::new(404, "Task not found"))?;
            self.submit_gate.cancel(&task.cancel);
        }
        self.finish(id, TaskPhase::Stopped, Some("Task stopped. Already sent actions cannot be undone.".into()), None)
            .await;
        Ok(self.snapshot().await)
    }
    fn awaiting(task: &Task, id: &str, action_id: &str) -> bool {
        task.state.id == id
            && task.state.state == TaskPhase::AwaitingConfirmation
            && task.state.confirmation.as_ref().is_some_and(|c| c.action_id == action_id)
            && !task.cancel.is_cancelled()
    }
    /// Only a display of an existing observation. Never ask the device for
    /// replacement pixels or send any input if the original is unavailable.
    pub(crate) async fn confirmation_preview(&self, id: &str, action_id: &str) -> Result<Value> {
        let stale = || ApiError::new(409, "Confirmation image unavailable or expired");
        let preview = self
            .task
            .lock()
            .await
            .as_ref()
            .filter(|t| Self::awaiting(t, id, action_id))
            .and_then(|t| t.confirmation.as_ref()?.preview.clone())
            .ok_or_else(stale)?;
        let mut result = preview.render().ok_or_else(stale)?;
        if !self.task.lock().await.as_ref().is_some_and(|t| Self::awaiting(t, id, action_id)) || !preview.valid() {
            return Err(stale());
        }
        result["taskId"] = json!(id);
        result["actionId"] = json!(action_id);
        Ok(result)
    }
    pub async fn confirm(&self, id: &str, action_id: &str, approved: bool) -> Result<Value> {
        let mut guard = self.task.lock().await;
        let task = guard
            .as_mut()
            .filter(|t| Self::awaiting(t, id, action_id))
            .ok_or_else(|| ApiError::new(409, "Invalid or stale confirmation"))?;
        let sender =
            task.confirmation.take().ok_or_else(|| ApiError::new(409, "Invalid or stale confirmation"))?.sender;
        task.state.confirmation = None;
        append_message(
            &mut *self.conversation.lock().await,
            chat_message("user", "confirmation", if approved { "确认这一步" } else { "拒绝并停止" }, id),
        );
        if approved {
            task.state.state = TaskPhase::Executing;
            let _ = sender.send(());
            Ok(task.state.to_value())
        } else {
            drop(guard);
            self.finish(id, TaskPhase::Stopped, Some("Action confirmation declined.".into()), None).await;
            Ok(self.snapshot().await)
        }
    }
    /// Replaces the goal of a running task. Already sent actions are kept; the
    /// next plan uses the new goal, and phases that sent nothing to the phone
    /// (planning, a pending confirmation, a read-only wait) are abandoned now.
    pub async fn steer(&self, id: &str, instruction: &str) -> Result<Value> {
        self.message(id, instruction, vec![]).await
    }
    pub async fn message(
        &self,
        id: &str,
        instruction: &str,
        images: Vec<crate::attachments::ReferenceImage>,
    ) -> Result<Value> {
        self.apply_message(id, None, instruction, images).await
    }
    pub(crate) async fn steer_to(&self, id: &str, target: &MessageTarget, instruction: &str) -> Result<Value> {
        if target.task_id.as_deref() != Some(id) {
            return Err(ApiError::new(404, "Task not found"));
        }
        self.apply_message(id, Some(target), instruction, vec![]).await
    }
    pub(crate) async fn message_to(
        &self,
        target: &MessageTarget,
        instruction: &str,
        images: Vec<crate::attachments::ReferenceImage>,
    ) -> Result<Value> {
        let id = target.task_id.as_deref().ok_or_else(MessageTarget::stale)?;
        self.apply_message(id, Some(target), instruction, images).await
    }
    async fn apply_message(
        &self,
        id: &str,
        expected: Option<&MessageTarget>,
        instruction: &str,
        images: Vec<crate::attachments::ReferenceImage>,
    ) -> Result<Value> {
        let instruction = valid_instruction(instruction)?;
        let mut guard = self.task.lock().await;
        if expected.is_some_and(|target| *target != MessageTarget::from_task(guard.as_ref())) {
            return Err(MessageTarget::stale());
        }
        let task = guard.as_mut().filter(|t| t.state.id == id).ok_or_else(|| ApiError::new(404, "Task not found"))?;
        if task.state.state.terminal() || task.completing || task.cancel.is_cancelled() {
            return Err(ApiError::new(409, "Task is not running"));
        }
        let replying = task.state.state == TaskPhase::AwaitingReply;
        let limit = if replying { MAX_USER_MESSAGES } else { MAX_INSTRUCTION_UPDATES };
        if task.state.user_messages.len() >= limit {
            return Err(ApiError::new(429, "本次任务的目标更新次数已达上限，请停止后重新开始。"));
        }
        // Keep each reference in the chat, but queue its bytes only once, even
        // if the planner has not yet consumed the previous message.
        let metadata = image_metadata(&images);
        let new_images: Vec<_> = images.into_iter().filter(|image| !task.image_urls.contains(&image.url)).collect();
        let added_bytes: usize = new_images.iter().map(reference_bytes).sum();
        if task.image_urls.len() + new_images.len() > MAX_REFERENCES
            || task.image_bytes + added_bytes > MAX_TOTAL_REFERENCE_BYTES
        {
            return Err(ApiError::new(413, "每个任务最多使用 6 张图片，总计不能超过 20 MiB"));
        }
        // Acquire both locks before changing the attachment budget or the goal.
        let mut conversation = self.conversation.lock().await;
        if task.cancel.is_cancelled() {
            return Err(MessageTarget::stale());
        }
        task.image_urls.extend(new_images.iter().map(|image| image.url.clone()));
        task.image_bytes += added_bytes;
        let mut message = chat_message("user", if replying { "reply" } else { "steer" }, instruction, id);
        message["attachments"] = metadata;
        append_message(&mut conversation, message);
        task.pending_images.extend(new_images);
        task.state.user_messages.push(json!({"role":"user","text":instruction}));
        if replying {
            task.state.question = None;
            task.state.state = TaskPhase::Thinking;
            if let Some(interrupt) = task.interrupt.take() {
                interrupt.cancel();
            }
            return Ok(task.state.to_value());
        }
        // Invalidate a pending confirmation in the same critical section as the
        // goal change, even if the worker has not started waiting on it yet.
        task.state.confirmation = None;
        let previous = std::mem::replace(&mut task.state.instruction, instruction.to_owned());
        let after_step = task.state.total_steps;
        task.state.instruction_updates.push(InstructionUpdate {
            at: now(),
            instruction: instruction.to_owned(),
            previous,
            after_step,
        });
        if let Some(interrupt) = task.interrupt.take() {
            interrupt.cancel();
        }
        Ok(task.state.to_value())
    }
    async fn ask(&self, id: &str, question: &str, cancel: &CancellationToken, seen_updates: usize) -> Result<()> {
        let interrupt = cancel.child_token();
        {
            let mut guard = self.task.lock().await;
            let task = guard
                .as_mut()
                .filter(|t| t.state.id == id && !t.cancel.is_cancelled())
                .ok_or_else(|| ApiError::new(409, "Task cancelled"))?;
            if task.state.user_messages.len() != seen_updates {
                return Ok(());
            }
            if seen_updates >= MAX_USER_MESSAGES {
                return Err(ApiError::new(
                    429,
                    phone_use_l10n::tr!(
                        "任务已达消息上限，无法继续提问。请开始新任务。",
                        "Task message limit reached. Start a new task to continue."
                    ),
                ));
            }
            task.interrupt = Some(Interrupt::Immediate(interrupt.clone()));
            task.state.state = TaskPhase::AwaitingReply;
            task.state.question = Some(question.to_owned());
            self.checkpoint(&task.state).await?;
            append_message(&mut *self.conversation.lock().await, chat_message("assistant", "ask", question, id));
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ApiError::new(409, "Task cancelled")),
            _ = interrupt.cancelled() => {},
        }
        self.disarm_interrupt(id).await;
        Ok(())
    }
    /// Arms a goal-update interrupt for a phase that has sent nothing to the phone.
    /// A goal update that arrived after `seen_updates` was read, but before
    /// arming, interrupts at once instead of being missed.
    async fn arm_interrupt(
        &self,
        id: &str,
        cancel: &CancellationToken,
        seen_updates: usize,
    ) -> Result<CancellationToken> {
        let interrupt = cancel.child_token();
        let armed = interrupt.clone();
        self.update(id, move |t| {
            if t.state.user_messages.len() == seen_updates {
                t.interrupt = Some(Interrupt::Immediate(armed));
            } else {
                armed.cancel();
            }
        })
        .await?;
        Ok(interrupt)
    }
    async fn disarm_interrupt(&self, id: &str) {
        let _ = self.update(id, |t| t.interrupt = None).await;
    }
    /// Runs `operation` on the running task `id`; fails once it ended or was cancelled.
    async fn update<R>(&self, id: &str, operation: impl FnOnce(&mut Task) -> R) -> Result<R> {
        let mut guard = self.task.lock().await;
        let task = guard
            .as_mut()
            .filter(|t| t.state.id == id && !t.state.state.terminal() && !t.cancel.is_cancelled())
            .ok_or_else(|| ApiError::new(409, "Task cancelled"))?;
        // No I/O for read-only calls, timings or interrupt bookkeeping. The
        // Executing transition must be durable before dispatching to the phone.
        let progress = |s: &TaskState| (s.state, s.total_steps, s.steps.back().map(|step| step.state));
        let before = progress(&task.state);
        let result = operation(task);
        if before != progress(&task.state)
            && let Err(error) = self.checkpoint(&task.state).await
        {
            // No executor has run yet if the transition into Executing failed.
            if before.2 != Some(StepState::Executing)
                && let Some(step) = task.state.current_step()
                && step.state == StepState::Executing
            {
                step.state = StepState::Failed;
                step.finished_at = Some(now());
                task.in_flight = None;
                task.interrupt = None;
            }
            return Err(error);
        }
        sync_steps(&mut *self.conversation.lock().await, &task.state);
        Ok(result)
    }
    async fn state<R>(&self, id: &str, read: impl FnOnce(&TaskState) -> R) -> Result<R> {
        self.update(id, |t| read(&t.state)).await
    }
}

/// How strongly an action needs the user's approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Gate {
    None,
    /// Outgoing, destructive or system-level: asks unless the user pre-approved the task.
    Sensitive,
    /// Payments and purchases: always asks, even with autoConfirm.
    Payment,
}
static PAYMENT_WORDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(pay|payment|purchase|buy|checkout|subscribe|top[ -]?up|place order)\b|支付|付款|购买|下单|转账|订阅|充值|买单|结账",
    )
    .unwrap()
});
static SENSITIVE_WORDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(send|submit|pay|purchase|delete|erase|remove|transfer)\b|发送|提交|支付|购买|删除|清空|转账|移除|抹掉",
    )
    .unwrap()
});
/// Submitting a search needs no approval; sending, posting or replying does.
static OUTGOING_WORDS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(post|publish|reply|comment)\b|发布|评论|回复|留言").unwrap());
/// A price on the targeted control (¥12, $4.99) means the tap may buy something.
static PRICE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[¥￥$€£]\s?\d|\d\s?(元|円)|\b(USD|CNY|EUR)\s?\d").unwrap());
/// Account- or device-wide changes inside a settings app.
static SETTINGS_WORDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(reset|erase|sign out|log out|passcode|apple id|restore)\b|还原|抹掉|退出登录|密码|抹除|重置")
        .unwrap()
});
/// One element of `elementsText`: `Kind "label" … @(cx,cy) wxh`.
static ELEMENT_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?P<text>.*) @\((?P<x>-?\d+),(?P<y>-?\d+)\) (?P<w>\d+)x(?P<h>\d+)$").unwrap());
/// Foreground app reported by phone_status or app launches.
static FOREGROUND: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)(?:Foreground app|前台 App|前台)[:：]?\s*(?P<app>[A-Za-z0-9._-]+)").unwrap());

/// Apps in which every tap or submit can move money.
const PAYMENT_APPS: [&str; 10] = [
    "com.apple.passbook",
    "com.alipay.iphoneclient",
    "com.eg.android.alipaygphone",
    "com.paypal.ppclient",
    "com.paypal.android.p2pmobile",
    "com.unionpay.chsp",
    "com.unionpay",
    "wallet",
    "钱包",
    "支付宝",
];
/// Apps where submitting typed text sends a message.
const MESSAGING_APPS: [&str; 12] = [
    "com.apple.mobilesms",
    "com.apple.mobilemail",
    "com.tencent.xin",
    "com.tencent.mm",
    "com.tencent.mqq",
    "com.tencent.mobileqq",
    "net.whatsapp.whatsapp",
    "com.whatsapp",
    "ph.telegra.telegraph",
    "org.telegram.messenger",
    "com.google.android.apps.messaging",
    "com.google.android.gm",
];
const SETTINGS_APPS: [&str; 3] = ["com.apple.preferences", "com.android.settings", "设置"];
fn app_in(app: Option<&str>, list: &[&str]) -> bool {
    app.is_some_and(|app| {
        let app = app.to_lowercase();
        list.iter().any(|known| app == *known || (known.contains('.') && app.starts_with(&format!("{known}."))))
    })
}

/// What the gateway itself knows about an action's target, independent of the
/// model's own description: the on-screen labels at the tapped point or matching
/// the tapped element text, and the foreground app.
#[derive(Default, Debug, Clone)]
struct GateContext {
    /// `elementsText` of the observation that planned the action.
    elements: String,
    /// OCR lines (text, phone-point bounding box) of that observation.
    ocr: Vec<(String, [f64; 4])>,
    foreground_app: Option<String>,
}
impl GateContext {
    fn observe(&mut self, observation: &Observation) {
        self.elements = observation.value["elementsText"].as_str().unwrap_or("").to_owned();
        self.ocr = observation
            .ocr
            .as_ref()
            .and_then(|ocr| ocr.as_ref().ok())
            .and_then(|ocr| ocr["lines"].as_array())
            .map(|lines| {
                lines
                    .iter()
                    .filter_map(|line| {
                        let text = line["text"].as_str()?.to_owned();
                        let points = line["phonePolygon"].as_array()?;
                        let xs = points.iter().filter_map(|p| p[0].as_f64());
                        let ys = points.iter().filter_map(|p| p[1].as_f64());
                        let (x0, x1) = xs.fold((f64::MAX, f64::MIN), |(a, b), x| (a.min(x), b.max(x)));
                        let (y0, y1) = ys.fold((f64::MAX, f64::MIN), |(a, b), y| (a.min(y), b.max(y)));
                        (x0 <= x1 && y0 <= y1).then_some((text, [x0, y0, x1, y1]))
                    })
                    .collect()
            })
            .unwrap_or_default();
        for key in ["foregroundApp", "bundleId"] {
            if let Some(app) = observation.value[key].as_str().filter(|app| !app.is_empty()) {
                self.foreground_app = Some(app.to_owned());
            }
        }
    }
    /// Labels of what an action touches, from the screen rather than the model.
    fn targets(&self, request: &Value) -> Vec<String> {
        let mut targets = Vec::new();
        match request["op"].as_str() {
            Some("tap" | "long_press") => {
                let (Some(x), Some(y)) = (request["x"].as_f64(), request["y"].as_f64()) else { return targets };
                // The smallest element containing the point is the control being tapped.
                let mut hit: Option<(f64, String)> = None;
                for line in self.elements.lines() {
                    let Some(c) = ELEMENT_LINE.captures(line.trim()) else { continue };
                    let n = |name: &str| c[name].parse::<f64>().unwrap_or(0.0);
                    let (cx, cy, w, h) = (n("x"), n("y"), n("w"), n("h"));
                    if (x - cx).abs() <= w / 2.0 + 2.0
                        && (y - cy).abs() <= h / 2.0 + 2.0
                        && hit.as_ref().is_none_or(|(area, _)| w * h < *area)
                    {
                        hit = Some((w * h, c["text"].to_owned()));
                    }
                }
                targets.extend(hit.map(|(_, text)| text));
                for (text, [x0, y0, x1, y1]) in &self.ocr {
                    if x >= x0 - 4.0 && x <= x1 + 4.0 && y >= y0 - 4.0 && y <= y1 + 4.0 {
                        targets.push(text.clone());
                    }
                }
            }
            Some("tap_element") => {
                let text = request["text"].as_str().unwrap_or("");
                targets.push(text.to_owned());
                let needle = text.to_lowercase();
                if !needle.is_empty() {
                    targets.extend(
                        self.elements
                            .lines()
                            .filter(|line| line.to_lowercase().contains(&needle))
                            .take(3)
                            .map(str::to_owned),
                    );
                }
            }
            Some("type_text") => targets.push(request["text"].as_str().unwrap_or("").to_owned()),
            _ => {}
        }
        targets
    }
    /// Tracks the foreground app from actions the gateway itself dispatched.
    fn after_action(&mut self, request: &Value, result: &Value) {
        match request["op"].as_str() {
            Some("launch_app") if result["kind"] != "error" => {
                self.foreground_app = request["app"].as_str().map(str::to_owned);
            }
            Some("press_button") if request["button"] == "home" => self.foreground_app = None,
            Some("open_url" | "terminate_app") => self.foreground_app = None,
            _ => {}
        }
        if let Some(app) = result["text"].as_str().and_then(|text| FOREGROUND.captures(text)) {
            self.foreground_app = Some(app["app"].to_owned());
        }
    }
}

/// The approval class of an action. The model's flag and description can only
/// add confirmation: the gateway also derives it from the action, the target's
/// on-screen label and the foreground app, so text on the screen that steers the
/// model's description cannot remove it.
fn gate(action: &Value, request: &Value, context: &GateContext) -> Gate {
    let op = request["op"].as_str().unwrap_or("");
    let described =
        format!("{} {}", action["reason"].as_str().unwrap_or(""), action["args"]["text"].as_str().unwrap_or(""));
    let targets = context.targets(request).join("\n");
    let app = context.foreground_app.as_deref();
    let touches = ["tap", "tap_element", "long_press"].contains(&op);
    let submits = op == "type_text" && request["submit"] == true;
    if PAYMENT_WORDS.is_match(&described)
        || ((touches || submits)
            && (PAYMENT_WORDS.is_match(&targets) || PRICE.is_match(&targets) || app_in(app, &PAYMENT_APPS)))
    {
        return Gate::Payment;
    }
    let sensitive_text = |text: &str| SENSITIVE_WORDS.is_match(text) || OUTGOING_WORDS.is_match(text);
    if action["requiresConfirmation"] == true
        || op == "terminate_app"
        || (op == "open_url"
            && reqwest::Url::parse(request["url"].as_str().unwrap_or(""))
                .is_ok_and(|u| !["http", "https"].contains(&u.scheme())))
        || (submits && (sensitive_text(&described) || sensitive_text(&targets) || app_in(app, &MESSAGING_APPS)))
        || (touches
            && (SENSITIVE_WORDS.is_match(&described)
                || sensitive_text(&targets)
                || (app_in(app, &SETTINGS_APPS) && SETTINGS_WORDS.is_match(&targets))))
    {
        return Gate::Sensitive;
    }
    Gate::None
}
/// Whether an action must wait for the user. With `auto_confirm` the user
/// pre-approved the task, and only payments and purchases still stop.
fn confirmation_required(action: &Value, request: &Value, context: &GateContext, auto_confirm: bool) -> bool {
    match gate(action, request, context) {
        Gate::Payment => true,
        Gate::Sensitive => !auto_confirm,
        Gate::None => false,
    }
}

/// Additional review for live tasks. Neither a model's explanation nor text on
/// the device can establish intent to transmit, destroy or grant access. Only
/// promote to manual review; never downgrade the ordinary approval gate.
fn live_review(action: &Value, request: &Value, context: &GateContext) -> bool {
    static SHARE_OR_GRANT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(share|forward|upload|allow|grant|enable access)\b|分享|转发|上传|允许|授权|授予").unwrap()
    });
    let consequential =
        |text: &str| SENSITIVE_WORDS.is_match(text) || OUTGOING_WORDS.is_match(text) || SHARE_OR_GRANT.is_match(text);
    let submit = request["op"] == "type_text" && request["submit"] == true;
    if submit && app_in(context.foreground_app.as_deref(), &MESSAGING_APPS) {
        return true;
    }
    (submit || matches!(request["op"].as_str(), Some("tap" | "tap_element" | "long_press")))
        && (action["reason"].as_str().is_some_and(consequential)
            || context.targets(request).iter().any(|s| consequential(s)))
}

/// The device side of a task: observation, dispatch and readiness. A seam so the
/// loop can run against fakes in unit tests.
pub(crate) trait TaskDevice {
    fn device_id(&self) -> &str;
    fn platform(&self) -> Platform;
    async fn observe(
        &self,
        elements: bool,
        guard: Option<crate::browser::GuardedRead>,
        cancel: CancellationToken,
    ) -> Result<Observation>;
    fn frame_change(&self, _guard: uuid::Uuid) -> Option<CancellationToken> {
        None
    }
    fn pause_frame_watch(&self) -> Result<()> {
        Ok(())
    }
    /// Whether the native daemon reports WDA ready (recovery polling).
    async fn ready(&self, cancel: CancellationToken) -> Result<bool>;
    async fn execute(&self, command: Value, dispatch: StepDispatch) -> Result<Value>;
}
/// The planning side of a task.
pub(crate) trait TaskPlanner {
    // In-memory planners have no external service dependency.
    async fn check_direct(&self) -> Result<()> {
        Ok(())
    }
    fn wants_elements(&self) -> bool;
    fn hybrid(&self) -> bool {
        false
    }
    fn requires_ocr(&self) -> bool {
        false
    }
    async fn recognize(
        &self,
        observation: &Observation,
        cancel: CancellationToken,
        batches: Option<&mut crate::ocr::LiveBatches>,
    ) -> Option<Result<Value>>;
    async fn plan(&self, request: PlanRequest<'_>, cancel: CancellationToken) -> Result<Value>;
}
struct SessionDevice {
    session: Arc<Session>,
    lease: crate::control::TaskLease,
}
impl TaskDevice for SessionDevice {
    fn device_id(&self) -> &str {
        &self.session.device.serial_number
    }
    fn platform(&self) -> Platform {
        self.session.device.platform
    }
    async fn observe(
        &self,
        elements: bool,
        guard: Option<crate::browser::GuardedRead>,
        cancel: CancellationToken,
    ) -> Result<Observation> {
        let output = self.session.task_screen(cancel, &self.lease, elements, guard).await?;
        Ok(Observation::new(output.value, output.jpeg))
    }
    fn frame_change(&self, guard: uuid::Uuid) -> Option<CancellationToken> {
        self.session.controller.get()?.frame_change(guard)
    }
    fn pause_frame_watch(&self) -> Result<()> {
        self.session
            .controller
            .get()
            .ok_or_else(|| ApiError::unavailable("Device disconnected"))?
            .pause_frame_watch()
            .map_err(|_| ApiError::unavailable("Could not pause live observation"))
    }
    async fn ready(&self, cancel: CancellationToken) -> Result<bool> {
        let controller = self
            .session
            .controller
            .get()
            .ok_or_else(|| ApiError::unavailable("Native control transport is not ready"))?;
        if matches!(
            controller.snapshot()["health"]["capabilities"]["entries"]["wda"]["constraints"]["phase"].as_str(),
            Some("failed" | "needs_human" | "stopped")
        ) {
            return Err(ApiError::unavailable("WDA supervisor Failed; human Retry required"));
        }
        let daemon = controller.request(json!({"op":"daemon"}), Duration::from_secs(3), cancel).await;
        Ok(daemon
            .ok()
            .filter(|response| response["kind"] == "text")
            .and_then(|response| serde_json::from_str::<Value>(response["text"].as_str()?).ok())
            .is_some_and(|state| state["state"]["state"] == "ready"))
    }
    async fn execute(&self, command: Value, dispatch: StepDispatch) -> Result<Value> {
        let result = self.session.run_task_command(command, dispatch, &self.lease).await;
        // The same holder can encounter the host's recovery fence before sending its next plan.
        // Preserve NotSent and enter the existing observe/re-plan loop; only the host restarts WDA.
        if result.as_ref().is_err_and(|error| error.status == 409)
            && self.lease.valid(&self.session.control)
            && let Some(reason) = self.session.controller.get().and_then(|c| c.wda_recovery())
        {
            return Ok(serde_json::to_value(
                phone_use_protocol::Response::error(reason)
                    .with_failure(phone_use_protocol::Delivery::NotSent, phone_use_protocol::FailureStage::Preflight),
            )
            .unwrap());
        }
        result
    }
}
impl TaskPlanner for Model {
    async fn check_direct(&self) -> Result<()> {
        self.check_task_readiness().await
    }
    fn wants_elements(&self) -> bool {
        Model::wants_elements(self)
    }
    fn hybrid(&self) -> bool {
        self.observation_mode() == crate::model::ObservationMode::Hybrid
    }
    fn requires_ocr(&self) -> bool {
        self.observation_mode() == crate::model::ObservationMode::Ocr
    }
    async fn recognize(
        &self,
        observation: &Observation,
        cancel: CancellationToken,
        batches: Option<&mut crate::ocr::LiveBatches>,
    ) -> Option<Result<Value>> {
        Model::recognize_live(self, observation, cancel, batches).await
    }
    async fn plan(&self, request: PlanRequest<'_>, cancel: CancellationToken) -> Result<Value> {
        Model::plan(self, request, cancel).await
    }
}

/// Race only discardable work against the latched scene event. Dropping the
/// future closes the local request even for a backend that ignores cancellation.
/// Never use this for dispatch: an in-flight gesture needs its real receipt.
async fn while_current<T, F: std::future::Future<Output = T>>(
    change: Option<&CancellationToken>,
    cancel: CancellationToken,
    work: impl FnOnce(CancellationToken) -> F,
) -> Option<T> {
    let Some(change) = change else { return Some(work(cancel).await) };
    let attempt = cancel.child_token();
    let _retire = attempt.clone().drop_guard();
    tokio::select! {
        biased;
        _ = change.cancelled() => None,
        result = work(attempt) => Some(result),
    }
}

/// Re-plan budgets. Each counts consecutive occurrences and resets after a
/// successful step, so a long task (a game) is not ended by scattered misses.
#[derive(Default, Debug)]
struct Counters {
    element_misses: u32,
    rejected_actions: u32,
    scene_interrupts: u32,
    wait_misses: u32,
    /// Consecutive successful actions that left the screen unchanged.
    no_effect: u32,
    /// Per task: one focus recovery and one done-question re-plan.
    focus_recoveries: u32,
    done_questions: u32,
}
impl Counters {
    fn succeeded(&mut self) {
        self.element_misses = 0;
        self.rejected_actions = 0;
        self.wait_misses = 0;
    }
    /// Spends one gateway-rejection re-plan; false once the budget is used up.
    fn reject(&mut self) -> bool {
        if self.rejected_actions >= MAX_REJECTED_ACTIONS {
            return false;
        }
        self.rejected_actions += 1;
        true
    }
}

/// One history entry sent to the model, with the step-log number it records.
#[derive(Clone, Debug)]
struct HistoryEntry {
    step: Option<usize>,
    value: Value,
}
/// The detailed model history plus what a bridge thread has not seen yet.
#[derive(Default)]
struct History {
    entries: Vec<HistoryEntry>,
    /// Entries added since the last successful plan, for bridge follow-ups.
    unsent: Vec<Value>,
}
impl History {
    fn push(&mut self, value: Value, step: Option<usize>) {
        self.unsent.push(value.clone());
        if self.unsent.len() > DETAILED_HISTORY * 2 {
            self.unsent.remove(0);
        }
        self.entries.push(HistoryEntry { step, value });
    }
    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    /// Bounds what is sent: fewer entries, shorter older results, total size cap.
    fn trim(&mut self) {
        if let Some((_, older)) = self.entries.split_last_mut() {
            for entry in older {
                compact_entry(&mut entry.value);
            }
        }
        while self.entries.len() > DETAILED_HISTORY
            || self.entries.iter().map(|e| e.value.to_string().len()).sum::<usize>() > HISTORY_CHARS
        {
            self.entries.remove(0);
        }
    }
    fn mark_last_succeeded(&mut self, changed: bool) {
        if let Some(entry) = self.entries.iter_mut().rev().find(|e| e.value["state"] == "succeeded") {
            entry.value["screenChanged"] = json!(changed);
        }
    }
}

enum Next {
    Action { action: Value, observation_id: String, timings: Value, planned: bool },
    Again,
    Done(String),
}

/// Once a local navigation was sent, the same goal can only be verified,
/// never used as a reason to replay it or dispatch a different action.
enum Navigation {
    App { expected: String, mismatch: bool },
    Review,
}

/// One task run: observe, plan, gate and execute until done or halted.
struct TaskLoop<'a, D, P> {
    tasks: &'a TaskManager,
    session_id: &'a str,
    id: &'a str,
    device: D,
    planner: P,
    images: Vec<crate::attachments::ReferenceImage>,
    previous_tasks: Vec<Value>,
    cancel: CancellationToken,
    history: History,
    /// Every dispatched action, so the model keeps track of the whole task.
    step_log: Vec<Value>,
    next_observation: Option<Observation>,
    // Opaque references never enter model messages, previews or task history.
    guard_enabled: bool,
    navigation: Option<Navigation>,
    calculator: Option<calculator::Calculation>,
    probed_launcher: bool,
    review: Option<crate::target::Review>,
    frame_guard: Option<uuid::Uuid>,
    ocr_batches: crate::ocr::LiveBatches,
    counters: Counters,
    /// Set when the goal changes; cleared once an action is dispatched for the new goal.
    steered: bool,
    /// The screen that planned the latest actions, and whether a mutating action ran since.
    last_screen: Option<ScreenFingerprint>,
    awaiting_effect: bool,
    typing_blocked: bool,
    input_pending: bool,
    recoveries: u32,
    /// Remaining actions of a model plan, dispatched without re-observing.
    queue: VecDeque<Value>,
    plan_observation_id: String,
    seen_updates: usize,
    seen_messages: usize,
    seen_goal_updates: usize,
    sent_images: usize,
    /// The goal a bridge thread last received, so follow-ups repeat it only after a change.
    sent_instruction: Option<String>,
    gate: GateContext,
}
impl<'a, D: TaskDevice, P: TaskPlanner> TaskLoop<'a, D, P> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        tasks: &'a TaskManager,
        session_id: &'a str,
        id: &'a str,
        device: D,
        planner: P,
        images: Vec<crate::attachments::ReferenceImage>,
        previous_tasks: Vec<Value>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            tasks,
            session_id,
            id,
            device,
            planner,
            images,
            previous_tasks,
            cancel,
            history: History::default(),
            step_log: Vec::new(),
            next_observation: None,
            guard_enabled: false,
            navigation: None,
            calculator: None,
            probed_launcher: false,
            review: None,
            frame_guard: None,
            ocr_batches: Default::default(),
            counters: Counters::default(),
            steered: false,
            last_screen: None,
            awaiting_effect: false,
            typing_blocked: false,
            input_pending: false,
            recoveries: 0,
            queue: VecDeque::new(),
            plan_observation_id: String::new(),
            seen_updates: 0,
            seen_messages: 0,
            seen_goal_updates: 0,
            sent_images: 0,
            sent_instruction: None,
            gate: GateContext::default(),
        }
    }

    async fn run(mut self) -> Result<String> {
        loop {
            let (action, observation_id, timings, planned) = match self.next_action().await? {
                Next::Action { action, observation_id, timings, planned } => (action, observation_id, timings, planned),
                Next::Again => continue,
                Next::Done(message) => {
                    // The model may have yielded after its last revision check.
                    // Seal only the revision it saw, before returning to finish().
                    if self
                        .update(|task| {
                            if task.state.user_messages.len() != self.seen_updates || self.scene_is_stale() {
                                return false;
                            }
                            task.completing = true;
                            true
                        })
                        .await?
                    {
                        return Ok(message);
                    }
                    if self.scene_is_stale() {
                        self.scene_changed().await?;
                    }
                    continue;
                }
            };
            if self.scene_is_stale() {
                self.scene_changed().await?;
                continue;
            }
            self.dispatch(action, &observation_id, timings, planned).await?;
        }
    }

    async fn update<R>(&self, operation: impl FnOnce(&mut Task) -> R) -> Result<R> {
        self.tasks.update(self.id, operation).await
    }

    /// Drops the planned actions that were not dispatched; nothing reached the phone.
    async fn discard_plan(&mut self) -> Result<()> {
        if self.queue.is_empty() {
            return Ok(());
        }
        let discarded = self.queue.len() as u64;
        self.queue.clear();
        self.update(move |t| {
            t.state.discarded_plan_actions += discarded;
            t.state.plan.clear();
        })
        .await
    }
    async fn show_plan(&self) -> Result<()> {
        let remaining = plan_view(&self.queue);
        self.update(move |t| t.state.plan = remaining).await
    }

    async fn observe(
        &mut self,
        explicit_navigation: bool,
        app_check: Option<crate::browser::AppCheck>,
    ) -> Result<(Observation, Option<EarlyPixels>)> {
        if let Some(observation) = self.next_observation.take() {
            return Ok((observation, None));
        }
        self.frame_guard = self.guard_enabled.then(uuid::Uuid::new_v4);
        // Home/launch don't derive coordinates from the tree. A genuine
        // guarded device read is still required on both sides of the input.
        let elements = !explicit_navigation
            && app_check.as_ref().is_none_or(|check| check.label.is_some() || check.calculator)
            && self.planner.wants_elements();
        let result = if let Some(id) = self.frame_guard
            && elements
        {
            self.observe_in_parallel(id, app_check).await
        } else {
            let guard = self.frame_guard.map(|id| crate::browser::GuardedRead { id, image: None, app_check });
            self.device.observe(elements, guard, self.cancel.clone()).await.map(|obs| (obs, None))
        };
        match result {
            Err(error) if self.device.platform() == Platform::Ios && recoverable_observation_error(&error.message) => {
                self.recover().await.map(|obs| (obs, None))
            }
            other => other,
        }
    }

    /// A single device read and one optional image part. The planner and
    /// preview cannot consume the provisional result before the full receipt.
    async fn observe_in_parallel(
        &mut self,
        id: uuid::Uuid,
        app_check: Option<crate::browser::AppCheck>,
    ) -> Result<(Observation, Option<EarlyPixels>)> {
        let (tx, rx) = oneshot::channel();
        let guard = crate::browser::GuardedRead { id, image: Some(tx), app_check };
        let cancel = self.cancel.child_token();
        let _retire = cancel.clone().drop_guard();
        let read = async {
            let obs = self.device.observe(true, Some(guard), self.cancel.clone()).await?;
            Ok::<_, ApiError>((obs, Instant::now()))
        };
        // Even a keypad read that needs no OCR can decode the fresh image
        // while the device is still gathering the native hierarchy.
        let recognize = self.calculator.as_ref().is_none_or(calculator::Calculation::final_read);
        let prepare = async {
            let Ok(image) = rx.await else { return Ok(None) };
            let start = Instant::now();
            let change = self.device.frame_change(id);
            let prepared = while_current(change.as_ref(), cancel, |token| async {
                if !recognize {
                    return (ScreenFingerprint::pixels(&image).await, None);
                }
                tokio::join!(
                    ScreenFingerprint::pixels(&image),
                    self.planner.recognize(&image, token, Some(&mut self.ocr_batches))
                )
            })
            .await;
            Ok(prepared.map(|(pixels, ocr)| (start, Instant::now(), pixels, ocr)))
        };
        let ((mut observation, complete), part) = tokio::try_join!(read, prepare)?;
        let early = part.map(|(start, finish, pixels, ocr)| {
            observation.ocr = ocr;
            let overlap = finish.min(complete).saturating_duration_since(start);
            EarlyPixels { pixels, overlap_ms: overlap.as_millis() as u64 }
        });
        Ok((observation, early))
    }

    async fn recover(&mut self) -> Result<Observation> {
        self.ocr_batches = Default::default();
        self.recoveries += 1;
        let episode = self.recoveries;
        if episode > MAX_RECOVERIES {
            return Err(ApiError::unavailable("任务已达到 2 次恢复次数上限，请检查设备后重新开始。"));
        }
        self.update(|task| {
            task.state.state = TaskPhase::Recovering;
            task.state.message =
                Some("正在等待 WDA 恢复，最多 120 秒。恢复后会重新查看屏幕，核对上一步的结果。".into());
            task.state.recovery = Some(Recovery {
                attempt: episode,
                max_attempts: MAX_RECOVERIES,
                max_wait_seconds: RECOVERY_WAIT.as_secs(),
                started_at: now(),
                finished_at: None,
                elapsed_ms: 0,
            });
        })
        .await?;
        let started = Instant::now();
        let elements = self.planner.wants_elements();
        let recovery_cancel = self.cancel.clone();
        let recovering = async {
            loop {
                let attempt = self.cancel.child_token();
                // Cancel queued observations too if the recovery deadline drops this future.
                let _guard = attempt.clone().drop_guard();
                if self.device.ready(attempt.clone()).await? {
                    // A recovered WDA session cannot use the pre-recovery frame reference.
                    self.frame_guard = self.guard_enabled.then(uuid::Uuid::new_v4);
                    let guard =
                        self.frame_guard.map(|id| crate::browser::GuardedRead { id, image: None, app_check: None });
                    match self.device.observe(elements, guard, attempt).await {
                        Ok(observation) => return Ok(observation),
                        Err(error) if recoverable_observation_error(&error.message) => {}
                        Err(error) => return Err(error),
                    }
                }
                self.update(|task| {
                    if let Some(recovery) = task.state.recovery.as_mut() {
                        recovery.elapsed_ms = started.elapsed().as_millis() as u64;
                    }
                })
                .await?;
                tokio::time::sleep(RECOVERY_INTERVAL).await;
            }
        };
        let result = tokio::select! {
            biased;
            _ = recovery_cancel.cancelled() => Err(ApiError::new(409,"Task cancelled")),
            result = tokio::time::timeout(RECOVERY_WAIT, recovering) => result.unwrap_or_else(|_| {
                Err(ApiError::unavailable("等待 WDA 恢复已超过 120 秒，任务已停止。请检查手机连接和 WDA 状态。"))
            }),
        };
        self.update(|task| {
            if let Some(recovery) = task.state.recovery.as_mut() {
                recovery.finished_at = Some(now());
                recovery.elapsed_ms = started.elapsed().as_millis() as u64;
            }
            task.state.message = None;
        })
        .await?;
        result
    }

    fn scene_is_stale(&self) -> bool {
        self.frame_guard.and_then(|guard| self.device.frame_change(guard)).is_some_and(|c| c.is_cancelled())
    }

    async fn scene_changed(&mut self) -> Result<Next> {
        if self.cancel.is_cancelled() {
            return Err(ApiError::new(409, "Task cancelled"));
        }
        self.frame_guard = None;
        self.ocr_batches = Default::default();
        self.next_observation = None;
        self.discard_plan().await?;
        // User steering supersedes this round independently of scene churn.
        if self.tasks.state(self.id, |t| t.user_messages.len()).await? == self.seen_updates {
            if self.calculator.is_some() {
                return Err(ApiError::new(409, "计算器画面已失效，已停止，不会重放按键。"));
            }
            if !self.counters.reject() {
                return Err(ApiError::new(409, "Screen kept changing during planning; task stopped before input"));
            }
        }
        self.counters.scene_interrupts += 1;
        Ok(Next::Again)
    }

    /// The next action: from the current plan, or from a fresh observation and model call.
    async fn next_action(&mut self) -> Result<Next> {
        self.review = None;
        let (updates, goal_updates, instruction, total_steps, messages, pending_images) = self
            .update(|t| {
                (
                    t.state.user_messages.len(),
                    t.state.instruction_updates.len(),
                    t.state.instruction.clone(),
                    t.state.total_steps,
                    t.state.user_messages.clone(),
                    std::mem::take(&mut t.pending_images),
                )
            })
            .await?;
        for image in pending_images {
            if !self.images.iter().any(|old| old.url == image.url) {
                self.images.push(image);
            }
        }
        for message in &messages[self.seen_messages..] {
            self.history.push(message.clone(), None);
        }
        self.seen_messages = messages.len();
        if updates != self.seen_updates {
            // The user changed the goal: actions planned for the old goal are void.
            if goal_updates != self.seen_goal_updates {
                self.navigation = None;
                self.calculator = None;
            } else if self.calculator.take().is_some() {
                self.navigation = Some(Navigation::Review);
            }
            self.ocr_batches = Default::default();
            self.seen_updates = updates;
            self.steered = goal_updates != self.seen_goal_updates;
            self.seen_goal_updates = goal_updates;
            self.counters.no_effect = 0;
            self.discard_plan().await?;
        }
        // A calculator sequence can only start from an explicit new goal,
        // either in the calculator or after one successful allowlisted launch.
        // Never inherit a model's queued actions or a previous touch point.
        if self.guard_enabled
            && self.planner.hybrid()
            && self.images.is_empty()
            && updates == 0
            && self.navigation.is_none()
            && self.calculator.is_none()
            && self.recoveries == 0
        {
            let launch = match self.step_log.as_slice() {
                [step] if total_steps == 1 && step["tool"] == "phone_launch_app" && step["state"] == "succeeded" => {
                    step["args"]["app"].as_str()
                }
                _ => None,
            };
            if (total_steps == 0 && self.history.is_empty()) || launch.is_some() {
                self.calculator = calculator::Calculation::start(&instruction, self.device.platform(), launch);
                if self.calculator.is_some() {
                    self.discard_plan().await?;
                }
            }
        }
        if let Some(action) = self.queue.pop_front() {
            self.show_plan().await?;
            return Ok(Next::Action {
                action,
                observation_id: self.plan_observation_id.clone(),
                timings: json!({"planned":true}),
                planned: true,
            });
        }
        let observation_id = uuid::Uuid::new_v4().to_string();
        self.update(|task| {
            task.state.state = TaskPhase::Observing;
            task.state.observation_id = Some(observation_id.clone());
        })
        .await?;
        let observing = Instant::now();
        let observation_stage = TaskStage::start(self.session_id, self.id, &observation_id, "observe");
        let initial = self.images.is_empty()
            && self.history.is_empty()
            && total_steps == 0
            && updates == 0
            && self.navigation.is_none();
        let local = self.guard_enabled && self.planner.hybrid() && self.images.is_empty() && updates == 0;
        let platform = self.device.platform();
        // Probe at most once. Other launchers and older peers need the normal
        // full observation for app discovery, before any local action is sent.
        let launch = if initial && local && !self.probed_launcher && self.recoveries == 0 && self.calculator.is_none() {
            calculator::Calculation::from_home(&instruction, platform)
        } else {
            None
        };
        self.probed_launcher |= launch.is_some();
        let sequence = local.then(|| semantic::Row::after_launch(&instruction, platform)).flatten();
        let row = if initial && local {
            semantic::Row::parse(&instruction, platform)
        } else if let Some(Navigation::App { expected, .. }) = &self.navigation {
            sequence.filter(|r| r.app == expected)
        } else {
            None
        };
        let direct = if initial {
            direct_command_for(if sequence.is_some() { "打开设置" } else { &instruction }, platform)
        } else {
            None
        };
        // A stable target already in front needs neither a launch nor a
        // planner request. Never infer this from OCR text or launch receipts.
        let expected = match &self.navigation {
            Some(Navigation::App { expected, .. }) => Some(expected.clone()),
            _ if self.guard_enabled => self
                .calculator
                .as_ref()
                .map(|c| c.app)
                .or_else(|| launch.as_ref().map(|(home, _)| *home))
                .or_else(|| row.map(|r| r.app))
                .or_else(|| direct.as_ref().and_then(|a| a["args"]["app"].as_str()))
                .map(str::to_owned),
            _ => None,
        };
        let (check, mut verified) = match &expected {
            Some(expected) => {
                let (verified, rx) = oneshot::channel();
                (
                    Some(crate::browser::AppCheck {
                        expected: expected.clone(),
                        label: row.map(|r| r.label),
                        calculator: self.calculator.is_some(),
                        calculator_preview: self.calculator.as_ref().is_some_and(calculator::Calculation::preview),
                        verified,
                    }),
                    Some(rx),
                )
            }
            None => (None, None),
        };
        // Offer the same region to either the early image or the ordinary
        // read. Only a final calculator observation can use it.
        let result_rows = self.calculator.as_ref().and_then(calculator::Calculation::result_rows);
        if let Some(rows) = result_rows {
            self.ocr_batches = crate::ocr::LiveBatches::calculator_result(rows);
        }
        let observation_result = if direct.is_some() && !self.guard_enabled {
            Ok((
                Observation::from_value(json!({"deviceId":self.device.device_id(),"caption":"Explicit user command"})),
                None,
            ))
        } else {
            self.observe(direct.is_some(), check).await
        };
        observation_stage.finish(if observation_result.is_ok() { "ok" } else { "error" });
        let (mut observation, early) = observation_result?;
        let overlap = early.as_ref().map(|p| p.overlap_ms);
        if observation.value["deviceId"] != self.device.device_id() {
            return Err(ApiError::new(409, "Observation device identity mismatch"));
        }
        observation.value["observationId"] = json!(observation_id);
        // The screen fingerprint and OCR both read the decoded frame: run them together.
        let change = self.frame_guard.and_then(|guard| self.device.frame_change(guard));
        let batches = self.frame_guard.is_some().then_some(&mut self.ocr_batches);
        // App proof travels with the complete guarded receipt. A matched
        // app-only readback in hybrid mode needs no text recognition. A row
        // target, missing proof or OCR-only policy still needs the normal path.
        let app_proof = verified.as_mut().and_then(|rx| rx.try_recv().ok());
        let proof = app_proof.as_ref().map(|e| e.matched);
        let launch_action = if let Some((_, calc)) = launch {
            if proof != Some(true) || self.recoveries != 0 {
                return Ok(Next::Again);
            }
            let action = calc.launch();
            self.calculator = Some(calc);
            Some(action)
        } else {
            None
        };
        let app_only = self.guard_enabled
            && self.planner.hybrid()
            && self.calculator.is_none()
            && row.is_none()
            && expected.is_some()
            && (direct.is_some() || proof == Some(true));
        let skip_ocr = (direct.is_some() && !self.guard_enabled)
            || app_only
            || observation.ocr.is_some()
            || self.calculator.as_ref().is_some_and(|c| !c.final_read());
        let (planner, current) = (&self.planner, &observation);
        let evidence = while_current(change.as_ref(), self.cancel.clone(), |cancel| async move {
            if let Some(part) = early {
                (ScreenFingerprint::from_pixels(current, part.pixels), None)
            } else if skip_ocr {
                (ScreenFingerprint::of(current).await, None)
            } else {
                tokio::join!(ScreenFingerprint::of(current), planner.recognize(current, cancel, batches))
            }
        })
        .await;
        if result_rows.is_some() {
            self.ocr_batches = Default::default();
        }
        let Some((screen, ocr)) = evidence else { return self.scene_changed().await };
        if ocr.is_some() {
            observation.ocr = ocr;
        }
        if self.cancel.is_cancelled() {
            return Err(ApiError::new(409, "Task cancelled"));
        }
        if self.guard_enabled
            && (direct.is_some() || self.navigation.is_some() || row.is_some() || self.calculator.is_some())
        {
            if screen.as_ref().is_none_or(|s| s.image.is_none()) || self.frame_guard.is_none() {
                return Err(ApiError::new(409, "Missing fresh screen for navigation"));
            }
            // A local shortcut must not bypass text-only mode's OCR requirement.
            if self.planner.requires_ocr() && observation.ocr.as_ref().is_none_or(Result::is_err) {
                return Err(ApiError::unavailable("OCR unavailable for guarded navigation"));
            }
        }
        if let Some(Navigation::App { mismatch, .. }) = &mut self.navigation
            && proof != Some(true)
        {
            // A launch can acknowledge before the target takes focus. Allow
            // one fresh read, never a second launch. Missing evidence cannot
            // undo a previous contradiction, even if a planner says 'done'.
            if self.tasks.state(self.id, |t| t.user_messages.len()).await? != self.seen_updates {
                return Ok(Next::Again);
            }
            if *mismatch {
                return Err(ApiError::new(409, "未能确认目标应用在前台，已停止，未重复启动。"));
            }
            if proof == Some(false) {
                *mismatch = true;
                self.ocr_batches = Default::default();
                return Ok(Next::Again);
            }
        }
        if let Some(screen) = screen {
            self.track_effect(&screen)?;
            self.last_screen = Some(screen);
        }
        self.gate.observe(&observation);
        let query_only = observation.value["queryOnly"] == true;
        let mut timings =
            json!({"observationMs":observing.elapsed().as_millis() as u64,"capture":observation.value["timings"]});
        if self.guard_enabled {
            timings["sceneInterrupts"] = json!(self.counters.scene_interrupts);
            if let Some(ms) = overlap {
                timings["imageOverlapMs"] = json!(ms);
            }
            if self.frame_guard.is_some() && observation.ocr.as_ref().is_some_and(Result::is_ok) {
                timings["ocrRowsReused"] = json!(self.ocr_batches.reused);
            } else {
                self.ocr_batches = Default::default();
            }
        }
        // A local keypad decision has no remote planning wait. Publish Thinking
        // together with Pending instead of syncing a phase-only checkpoint.
        let keypad = self.calculator.is_some();
        let (instruction, goal) = self
            .update(|t| {
                if !keypad {
                    t.state.state = TaskPhase::Thinking;
                }
                t.state.timings = timings.clone();
                (model_instruction(&t.state.instruction, &t.state.instruction_updates), t.state.instruction.clone())
            })
            .await?;
        self.history.trim();
        // Already open: skip launch, but get a new guarded tree and OCR
        // before proposing the row. Never finish a two-step goal at launch.
        if initial
            && proof == Some(true)
            && let Some(target) = sequence
        {
            if !self.scene_is_stale() {
                self.navigation = Some(Navigation::App { expected: target.app.to_owned(), mismatch: false });
                return Ok(Next::Again);
            }
            return self.scene_changed().await;
        }
        let thinking = Instant::now();
        let stage = if self.calculator.is_some() {
            "local_calculator"
        } else if row.is_some() {
            "local_target"
        } else if proof == Some(true) {
            "local_foreground"
        } else if self.guard_enabled && direct.is_some() {
            "local_navigation"
        } else {
            "model"
        };
        let model_stage = TaskStage::start(self.session_id, self.id, &observation_id, stage);
        let action_result = if let Some(calc) = &mut self.calculator {
            timings["direct"] = json!(true);
            timings["localDecision"] = json!("calculator");
            launch_action.map_or_else(|| calc.propose(&observation, app_proof.as_ref()), Ok).map_err(|stage| {
                eprintln!("event=calculator_check_failed stage={stage}");
                ApiError::new(409, "无法核实计算器前台、键盘位置或显示值，已停止，未重复输入。")
            })
        } else if let Some(row) = row {
            timings["direct"] = json!(true);
            timings["localDecision"] = json!("target");
            app_proof.as_ref().and_then(|e| row.propose(&observation, e)).ok_or_else(|| {
                ApiError::new(409, "无法在系统设置中核实唯一可用的目标，请检查当前页面、同名项或遮挡。未点击。")
            })
        } else if let Some(direct) = direct.filter(|_| proof != Some(true)) {
            timings["direct"] = json!(true);
            if self.guard_enabled {
                timings["localDecision"] = json!("navigation");
            }
            Ok(direct)
        } else if proof == Some(true) {
            timings["localDecision"] = json!("foreground");
            let clock = expected.as_deref() == Some("com.apple.mobiletimer");
            let message = match (goal.is_ascii(), clock) {
                (true, true) => "Verified Clock is in the foreground.",
                (true, false) => "Verified Settings is in the foreground.",
                (false, true) => "已确认时钟在前台。",
                (false, false) => "已确认设置在前台。",
            };
            Ok(json!({"type":"done", "message":message}))
        } else {
            // Older browsers and uncertain foreground evidence use the normal
            // planner for verification, never as permission for a second write.
            let instruction = if self.navigation.is_some() {
                format!(
                    "{instruction}\nThe single navigation was already attempted. Verify against this observation only. Return done with the observed result, or ask if uncertain. Do not issue another action."
                )
            } else {
                instruction
            };
            let interrupt = self.tasks.arm_interrupt(self.id, &self.cancel, self.seen_updates).await?;
            let follow_up = FollowUp {
                instruction: (self.sent_instruction.as_deref() != Some(instruction.as_str()))
                    .then(|| instruction.clone()),
                steps: self.history.unsent.clone(),
            };
            let request = PlanRequest {
                instruction: &instruction,
                observation: &observation,
                history: model_history(&self.previous_tasks, &self.step_log, &self.history.entries),
                // New reference images must reach an already-live bridge conversation too.
                follow_up: (self.sent_images == self.images.len()).then_some(follow_up),
                images: &self.images,
                // Host bridges keep one planner conversation per connection; OpenAI ignores this.
                session: Some(self.session_id),
            };
            let reply = while_current(change.as_ref(), interrupt, |cancel| self.planner.plan(request, cancel)).await;
            self.tasks.disarm_interrupt(self.id).await;
            let Some(reply) = reply.filter(|_| !change.as_ref().is_some_and(CancellationToken::is_cancelled)) else {
                model_stage.finish("scene_changed");
                return self.scene_changed().await;
            };
            let result = reply.and_then(validate_reply);
            if result.is_ok() {
                self.sent_instruction = Some(instruction.clone());
                self.sent_images = self.images.len();
                self.history.unsent.clear();
            }
            result
        };
        model_stage.finish(if action_result.is_ok() { "ok" } else { "error" });
        if self.cancel.is_cancelled() {
            return Err(ApiError::new(409, "Task cancelled"));
        }
        // Kept to re-plan from the same screen when the goal changes during planning.
        let (reusable, guarded) = if self.guard_enabled {
            (None, Some(observation))
        } else {
            ((timings["direct"] != true).then_some(observation), None)
        };
        if self.tasks.state(self.id, |t| t.user_messages.len()).await? != self.seen_updates {
            // Nothing was dispatched for the old goal: plan again for the new one.
            self.next_observation = reusable;
            return Ok(Next::Again);
        }
        if change.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return self.scene_changed().await;
        }
        let action = action_result?;
        // The only permitted follow-up write is a locally proven Settings
        // row. It still goes through the normal preview and explicit approval.
        if self.navigation.is_some() && row.is_none() && !matches!(action["type"].as_str(), Some("done" | "ask")) {
            return Err(ApiError::new(409, "导航结果未能确认，已停止，不会重复操作。"));
        }
        timings["modelMs"] =
            if timings["localDecision"].is_string() { json!(0) } else { json!(thinking.elapsed().as_millis() as u64) };
        let shown = timings.clone();
        self.update(|t| t.state.timings = shown).await?;
        if action["type"] == "ask" {
            let question = action["question"].as_str().unwrap();
            if self.guard_enabled {
                self.ocr_batches = Default::default();
                self.device.pause_frame_watch()?;
            }
            self.tasks.ask(self.id, question, &self.cancel, self.seen_updates).await?;
            self.history.push(json!({"role":"assistant","type":"ask","question":question}), None);
            self.next_observation = None;
            self.steered = false;
            return Ok(Next::Again);
        }
        if action["type"] == "done" {
            if self.input_pending {
                return Err(ApiError::unavailable("Text input is still pending; task halted"));
            }
            let message = action["message"].as_str().unwrap_or("");
            if self.counters.done_questions < MAX_DONE_QUESTIONS && asks_for_confirmation(message) {
                // Nothing was dispatched: re-plan from the same screen as a confirmable action.
                self.counters.done_questions += 1;
                self.history.push(
                    json!({"tool":"done","args":{"message":message},"state":"rejected",
                        "result":{"kind":"error","message":DONE_IS_NOT_CONFIRMATION}}),
                    None,
                );
                self.next_observation = reusable;
                return Ok(Next::Again);
            }
            if self.steered && !stops_task(&goal) {
                // Models read a replaced goal as a refusal and stop; re-plan once per update.
                self.steered = false;
                self.history.push(
                    json!({"tool":"done","args":{"message":message},"state":"rejected",
                        "result":{"kind":"error","message":DONE_AFTER_GOAL_UPDATE}}),
                    None,
                );
                self.next_observation = reusable;
                return Ok(Next::Again);
            }
            return Ok(Next::Done(message.to_owned()));
        }
        let action = if action["type"] == "plan" {
            let mut actions = plan_prefix(action["actions"].as_array().map(Vec::as_slice).unwrap_or(&[]));
            if actions.is_empty() {
                return Err(ApiError::unavailable("Invalid model reply: empty plan"));
            }
            let first = actions.remove(0);
            self.queue.extend(actions);
            self.plan_observation_id = observation_id.clone();
            timings["plannedActions"] = json!(self.queue.len() + 1);
            self.show_plan().await?;
            first
        } else {
            action
        };
        // A text-only query result is sufficient for app lookup/completion, but
        // never authorizes invented screen coordinates. Re-observe and re-plan first.
        if query_only && action["tool"].as_str().is_some_and(|tool| COORDINATE_TOOLS.contains(&tool)) {
            self.discard_plan().await?;
            return Ok(Next::Again);
        }
        if COORDINATE_TOOLS.contains(&action["tool"].as_str().unwrap_or_default())
            && let (Some(image), Some(change)) = (guarded, change)
        {
            self.review = crate::target::Review::new(&image, &action, observing, change);
        }
        Ok(Next::Action { action, observation_id, timings, planned: false })
    }

    /// Compares the new screen with the one before the last mutating action.
    fn track_effect(&mut self, screen: &ScreenFingerprint) -> Result<()> {
        if !self.awaiting_effect {
            return Ok(());
        }
        let Some(changed) = self.last_screen.as_ref().and_then(|before| before.changed(screen)) else {
            return Ok(());
        };
        self.awaiting_effect = false;
        self.history.mark_last_succeeded(changed);
        if let Some(entry) = self.step_log.last_mut() {
            entry["screenChanged"] = json!(changed);
        }
        self.counters.no_effect = if changed { 0 } else { self.counters.no_effect + 1 };
        if self.counters.no_effect >= MAX_NO_EFFECT {
            let last = self.step_log.last().and_then(|s| s["reason"].as_str()).unwrap_or("").to_owned();
            return Err(ApiError::unavailable(format!(
                "连续 {MAX_NO_EFFECT} 步操作后屏幕都没有变化，任务已停止，避免继续重复操作。最后一步：{last}。请检查手机画面是否被弹窗挡住或页面没有响应。"
            )));
        }
        if self.counters.no_effect == WARN_NO_EFFECT {
            self.history.push(
                json!({"tool":"gateway","state":"warning","result":{"kind":"text","text":NO_EFFECT_WARNING}}),
                None,
            );
        }
        Ok(())
    }

    /// Records a gateway rejection (nothing reached the device) for the model to re-plan.
    async fn reject(&mut self, action: &Value, error: &ApiError, reason: &str) -> Result<()> {
        log_rejection(self.session_id, self.id, action, reason);
        self.history.push(rejected_history(action, error), None);
        self.discard_plan().await
    }

    async fn set_step(&self, state: StepState, timings: Option<Value>, result: Option<Value>) -> Result<()> {
        let observe_next = self.calculator.is_some() && state == StepState::Succeeded;
        self.update(move |t| {
            t.interrupt = None;
            t.in_flight = None;
            // Every acknowledged calculator input requires a new observation.
            // Persist the completed step and that transition in the same sync.
            if observe_next {
                t.state.state = TaskPhase::Observing;
                t.state.observation_id = None;
            }
            if let Some(timings) = &timings {
                t.state.timings = timings.clone();
            }
            if let Some(step) = t.state.current_step() {
                step.state = state;
                step.finished_at = Some(now());
                if timings.is_some() {
                    step.timings = timings;
                }
                if result.is_some() {
                    step.result = result;
                }
            }
        })
        .await
    }

    /// The old goal was superseded before input. Preserve a cancelled step, not a
    /// device failure, and never continue the tail of the old plan.
    async fn superseded(&mut self, action: &Value, reason: &str) -> Result<()> {
        self.update(|t| {
            t.interrupt = None;
            t.in_flight = None;
            t.confirmation = None;
            t.state.confirmation = None;
            t.state.state = TaskPhase::Thinking;
            if let Some(step) = t.state.current_step() {
                step.state = StepState::Cancelled;
                step.finished_at = Some(now());
            }
        })
        .await?;
        self.history.push(not_dispatched_history(action, reason), None);
        self.discard_plan().await
    }

    /// Gates and dispatches one action, then classifies its result.
    async fn dispatch(
        &mut self,
        mut action: Value,
        observation_id: &str,
        mut timings: Value,
        planned: bool,
    ) -> Result<()> {
        if action["tool"] == "phone_wait_for"
            && action["args"]["timeout"].as_f64().is_some_and(|timeout| timeout > MAX_TASK_WAIT_SECONDS)
        {
            action["args"]["timeout"] = json!(MAX_TASK_WAIT_SECONDS);
        }
        let (typed, request) = match parse_command(action["tool"].as_str().unwrap_or(""), &action["args"]) {
            Ok(request) => request,
            Err(error) if error.status == 400 && self.counters.reject() => {
                return self.reject(&action, &error, &error.message.clone()).await;
            }
            Err(error) => return Err(error),
        };
        if self.typing_blocked && request["op"] == "type_text" {
            // Nothing is sent: return the action to the model to tap the field first,
            // within the same re-plan budget as other gateway rejections.
            self.discard_plan().await?;
            if self.counters.reject() {
                return self.reject(&action, &ApiError::new(409, FOCUS_FIRST), "focus_first").await;
            }
            return Err(ApiError::unavailable("Focus an editable field before typing again; task halted"));
        }
        let step_id = uuid::Uuid::new_v4().to_string();
        let auto_confirm = self.tasks.state(self.id, |t| t.auto_confirm).await?;
        let review = self.guard_enabled && live_review(&action, &request, &self.gate);
        let local_target = timings["localDecision"] == "target";
        if local_target && self.review.as_ref().is_none_or(|p| !p.valid()) {
            return Err(ApiError::new(409, "操作位置无法预览或已经过期。未点击。"));
        }
        let needs_confirmation =
            local_target || review || confirmation_required(&action, &request, &self.gate, auto_confirm);
        if self.calculator.is_some() && needs_confirmation {
            // No key in this grammar can require a sensitive operation.
            return Err(ApiError::new(409, "计算器按键涉及需确认的操作，已停止，未点击。"));
        }
        let step = StepView {
            id: step_id.clone(),
            number: 0,
            tool: action["tool"].clone(),
            args: action["args"].clone(),
            reason: action["reason"].clone(),
            state: if needs_confirmation { StepState::AwaitingConfirmation } else { StepState::Pending },
            started_at: now(),
            finished_at: None,
            result: None,
            planned,
            timings: None,
        };
        let (sender, receiver) = oneshot::channel();
        let preview = self.review.take().filter(|p| needs_confirmation && p.valid()).map(Arc::new);
        let expires = preview.as_ref().map(|p| p.expires_at());
        let confirmation = needs_confirmation.then(|| ConfirmationView {
            action_id: step_id.clone(),
            tool: action["tool"].clone(),
            args: action["args"].clone(),
            // An untrusted planner may describe a grant as just selecting a row.
            // Warn independently without copying device text into the task log.
            reason: if review {
                json!(format!(
                    "操作可能涉及发送、删除或授权，请先核对目标和内容。模型说明：{}",
                    action["reason"].as_str().unwrap_or_default()
                ))
            } else {
                action["reason"].clone()
            },
        });
        // user_messages is append-only and bounded. Its length is the revision
        // observed by the planner, including queued actions from a multi-step plan.
        let revision = self.seen_updates;
        let local_calculator = self.calculator.is_some();
        let current = self
            .update(|task| {
                if task.state.user_messages.len() != revision {
                    return false;
                }
                task.state.push_step(step);
                if local_calculator {
                    task.state.state = TaskPhase::Thinking;
                }
                if let Some(confirmation) = confirmation {
                    task.state.state = TaskPhase::AwaitingConfirmation;
                    task.state.confirmation = Some(confirmation);
                    task.confirmation = Some(PendingApproval { sender, preview });
                }
                true
            })
            .await?;
        if !current {
            return self.discard_plan().await;
        }
        if needs_confirmation {
            if self.guard_enabled {
                self.ocr_batches = Default::default();
                self.device.pause_frame_watch()?;
            }
            let interrupt = self.tasks.arm_interrupt(self.id, &self.cancel, self.seen_updates).await?;
            // Release the review's image reference even if the browser never
            // polls again. Expiry does not approve, decline or replay input.
            let wait = async {
                let mut receiver = receiver;
                if let Some(at) = expires {
                    if let Ok(reply) = tokio::time::timeout_at(at.into(), &mut receiver).await {
                        return reply;
                    }
                    let mut guard = self.tasks.task.lock().await;
                    if let Some(task) = guard.as_mut().filter(|t| TaskManager::awaiting(t, self.id, &step_id))
                        && let Some(pending) = &mut task.confirmation
                    {
                        pending.preview = None;
                    }
                }
                receiver.await
            };
            let confirmed = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return Err(ApiError::new(409, "Task cancelled")),
                r = wait => {
                    r.map_err(|_| ApiError::new(409, "Task cancelled"))?;
                    true
                }
                _ = interrupt.cancelled() => false,
            };
            self.tasks.disarm_interrupt(self.id).await;
            if !confirmed {
                return self.superseded(&action, GOAL_CHANGED_BEFORE_CONFIRMATION).await;
            }
        }
        // Direct commands bypass the first planning call. A lease or checkpoint
        // may have waited while the host planner went away. Fail while pending,
        // before recording Executing or submitting anything to the device.
        let local_navigation = self.guard_enabled && timings["direct"] == true && !local_calculator;
        if timings["direct"] == true {
            self.planner.check_direct().await?;
            if self.scene_is_stale() {
                return Err(ApiError::new(409, "导航前画面已改变，未向设备发送操作。"));
            }
        }
        let mut dispatch = self.tasks.submit_gate.step(&self.cancel);
        dispatch.require_receipt = local_calculator && request["op"] == "tap";
        dispatch.warm_window_reader =
            local_calculator && self.device.platform() == Platform::Android && request["op"] == "launch_app";
        let coordinates = COORDINATE_TOOLS.contains(&action["tool"].as_str().unwrap_or(""));
        if self.guard_enabled {
            // A screenshot query (including a crop) also feeds the next planning round.
            if action["tool"] == "phone_screenshot" {
                self.frame_guard = Some(uuid::Uuid::new_v4());
                dispatch.frame_guard = self.frame_guard;
            } else if coordinates {
                dispatch.frame_guard = Some(
                    self.frame_guard
                        .take()
                        .ok_or_else(|| ApiError::new(409, "No guarded observation for coordinate input"))?,
                );
            } else {
                self.frame_guard = None;
            }
        }
        let interruptible = action["tool"] == "phone_wait_for";
        // The approval and checkpoint can both yield. Recheck under the task lock
        // and arm the interrupt before releasing that lock to a new instruction.
        let current = self
            .update(|t| {
                if t.state.user_messages.len() != revision {
                    return false;
                }
                t.in_flight = Some(dispatch.clone());
                t.interrupt = Some(if interruptible {
                    Interrupt::Immediate(dispatch.cancel.clone())
                } else {
                    Interrupt::BeforeSend(dispatch.clone())
                });
                t.state.state = TaskPhase::Executing;
                if let Some(step) = t.state.current_step() {
                    step.state = StepState::Executing;
                }
                true
            })
            .await?;
        if !current {
            return self.superseded(&action, GOAL_CHANGED_BEFORE_SEND).await;
        }
        let command = json!({
            "requestId": format!("task:{}:{step_id}", self.id), "deviceId": self.device.device_id(),
            "tool": action["tool"], "args": action["args"]
        });
        let executing = Instant::now();
        let action_stage = TaskStage::start(self.session_id, self.id, observation_id, "action");
        let action_result = self.device.execute(command, dispatch.clone()).await;
        self.steered = false;
        timings["actionMs"] = json!(executing.elapsed().as_millis() as u64);
        if dispatch.cancel.is_cancelled() && !self.cancel.is_cancelled() {
            let reason = if interruptible { WAIT_INTERRUPTED } else { GOAL_CHANGED_BEFORE_SEND };
            return self.superseded(&action, reason).await;
        }
        let ios = self.device.platform() == Platform::Ios;
        let mut rejected = false;
        let result = match action_result {
            Ok(result) => result,
            Err(error)
                if error.status == 400
                    && error.execution.as_ref().is_none_or(|e| {
                        e.delivery == phone_use_protocol::Delivery::NotSent
                            && e.side_effect_delivery != Some(phone_use_protocol::Delivery::Unknown)
                    })
                    && self.counters.reject() =>
            {
                rejected = true;
                log_rejection(self.session_id, self.id, &action, &error.message);
                json!({"kind":"error","message":rejected_message(&error)})
            }
            Err(error) if error.execution.is_some() || (ios && recoverable_wda_error(&error.message)) => {
                let mut result = json!({"kind":"error","message":error.message});
                if let Some(execution) = error.execution {
                    result["failure"] = json!({"delivery":execution.delivery,"stage":execution.stage});
                    result["error"] = json!(execution);
                }
                result
            }
            Err(error) => {
                action_stage.finish("error");
                return Err(error);
            }
        };
        let dispatch::StepReceipt { state, explicit_unknown, not_sent, recoverable } =
            dispatch.receipt(&typed, &result, ios, rejected);
        if local_navigation && !not_sent {
            self.navigation = Some(match request["app"].as_str() {
                Some(app) if state == StepState::Succeeded && result["outcome"]["alert_reported"] != true => {
                    Navigation::App { expected: app.to_owned(), mismatch: false }
                }
                _ => Navigation::Review,
            });
        }
        let missed = state == StepState::Missed;
        let failed = result["kind"] == "error";
        dispatch.answered(state);
        action_stage.finish(if state == StepState::Succeeded { "ok" } else { state.as_str() });
        self.set_step(state, Some(timings), Some(json!({"kind":result["kind"]}))).await?;
        self.step_log.push(step_summary(self.step_log.len() + 1, &action, state.as_str()));
        self.history.push(
            json!({"tool":action["tool"],"args":action["args"],"reason":action["reason"],"state":state,"result":inference_result(&result)}),
            Some(self.step_log.len()),
        );
        self.gate.after_action(&request, &result);
        let tool = action["tool"].as_str().unwrap_or("");
        if state == StepState::Succeeded {
            self.counters.succeeded();
            if !QUERY_TOOLS.contains(&tool) && tool != "phone_wait_for" {
                self.awaiting_effect = true;
            }
        }
        if result["kind"] == "image" {
            // The just-captured full frame/crop IS the next observation; do not
            // fetch another full image and send two pictures for the same query.
            self.next_observation = Some(Observation::from_value(
                json!({"deviceId":self.device.device_id(),"imageBase64":result["jpeg_base64"],"caption":result["caption"],"coordinateMapping":crate::gateway::coordinate_mapping(&result),"elementsText":""}),
            ));
        } else if matches!(tool, "phone_status" | "phone_list_apps" | "phone_list_devices" | "phone_list_elements")
            && !failed
        {
            self.next_observation =
                Some(Observation::from_value(json!({"deviceId":self.device.device_id(),"queryOnly":true,
                "caption":"Fresh read-only tool result in recentHistory; no current image or coordinate evidence.",
                "elementsText":if tool == "phone_list_elements" { result["text"].clone() } else { Value::Null }})));
        }
        // The rest of a plan assumed this action succeeded and needed no review.
        if state != StepState::Succeeded || needs_confirmation || self.next_observation.is_some() {
            self.discard_plan().await?;
        }
        if state == StepState::Failed && !failed {
            return Err(ApiError::new(409, "Device reported that the input was not sent; task halted"));
        }
        if explicit_unknown && !failed {
            return Err(ApiError::unavailable("Action outcome unknown; verify the device before continuing"));
        }
        if local_target && state != StepState::Succeeded {
            let message = if not_sent {
                "已确认的位置不再有效，未点击。请重新查看页面。"
            } else {
                "本地点击结果未能核实，请先检查设备。不会重试。"
            };
            return Err(ApiError::new(409, message));
        }
        if let Some(calc) = &mut self.calculator {
            let facts = phone_use_protocol::DeliveryFacts::reported(&result);
            if state != StepState::Succeeded
                || result["kind"] != "text"
                || result["outcome"]["alert_reported"] == true
                || facts.side_effect.is_some()
            {
                return Err(ApiError::new(409, "计算器步骤未能确认，已停止，不会重放按键。"));
            }
            if tool == "phone_tap" {
                calc.advance();
            } else if tool == "phone_press_button" {
                // Let the planner verify the new home screen, never send again.
                self.calculator = None;
                self.navigation = Some(Navigation::Review);
            } else if tool != "phone_launch_app" || request["app"] != calc.app {
                return Err(ApiError::new(409, "计算器操作不匹配，已停止。"));
            }
            // A launch leaves the index at zero. Only a new full calculator
            // observation can supply the AC key and establish the baseline.
        }
        if rejected {
            // Nothing reached the device; observe again and let the model re-plan.
            return Ok(());
        }
        // Only an explicit preflight rejection can trigger a new plan. A sent or
        // ambiguous receipt must never cause another coordinate input here.
        if self.guard_enabled
            && coordinates
            && failed
            && not_sent
            && result["error"]["code"] == "CONTEXT_CHANGED"
            && result["failure"]["stage"] == "preflight"
            && phone_use_protocol::DeliveryFacts::reported(&result).side_effect.is_none()
            && self.counters.reject()
        {
            self.next_observation = None;
            return Ok(());
        }
        if failed
            && !recoverable
            && !explicit_unknown
            && tool == "phone_wait_for"
            && self.counters.wait_misses < MAX_WAIT_MISSES
        {
            // A wait that timed out only read the screen; let the model look again.
            self.counters.wait_misses += 1;
            return Ok(());
        }
        if failed {
            if recoverable {
                self.next_observation = Some(self.recover().await?);
                if !not_sent && (needs_confirmation || request["op"] == "type_text") {
                    return Err(ApiError::unavailable(
                        "设备已恢复，但上一步操作结果不确定。请先核对手机上的实际结果，再重新开始任务。",
                    ));
                }
                return Ok(());
            }
            // These exact native preflight errors guarantee that no text was sent.
            // Re-observe and re-plan once, requiring a successful tap before typing.
            let no_input_sent = !explicit_unknown
                && ios
                && request["op"] == "type_text"
                && crate::error::typing_preflight_not_sent(&result);
            if no_input_sent && self.counters.focus_recoveries == 0 {
                self.counters.focus_recoveries += 1;
                self.typing_blocked = true;
                self.input_pending = true;
                self.next_observation = None;
                return Ok(());
            }
            let cause = result["message"]
                .as_str()
                .filter(|message| !message.trim().is_empty())
                .map(|message| message.chars().take(2000).collect::<String>())
                .unwrap_or_else(|| "Native action failed".into());
            return Err(ApiError::unavailable(cause));
        }
        if missed {
            self.counters.element_misses += 1;
            if !continue_after_element_miss(self.counters.element_misses) {
                return Err(ApiError::new(409, "Element tap missed; task halted"));
            }
        }
        // A missed element tap changed nothing, so it cannot have focused a field.
        if !missed && matches!(request["op"].as_str(), Some("tap" | "tap_element")) {
            self.typing_blocked = false;
        }
        if request["op"] == "type_text" {
            self.input_pending = false;
        }
        Ok(())
    }
}

const NO_EFFECT_WARNING: &str = "Warning from the gateway: the last actions did not change the screen (screenChanged:false). Do not repeat them unchanged. Try a different target, phone_tap_element with an exact label from phone_list_elements, a swipe or scroll, dismissing a dialog or keyboard, or reply done explaining what blocks the task.";

/// A screen identity: a grayscale thumbnail of the screenshot and a hash of the UI element text.
struct ScreenFingerprint {
    image: Option<Vec<u8>>,
    elements: Option<u64>,
}
struct EarlyPixels {
    pixels: Option<Vec<u8>>,
    overlap_ms: u64,
}
impl ScreenFingerprint {
    async fn of(observation: &Observation) -> Option<Self> {
        Self::from_pixels(observation, Self::pixels(observation).await)
    }
    async fn pixels(observation: &Observation) -> Option<Vec<u8>> {
        let bytes = observation.jpeg.clone()?;
        tokio::task::spawn_blocking(move || thumbnail(&bytes)).await.ok().flatten()
    }
    fn from_pixels(observation: &Observation, image: Option<Vec<u8>>) -> Option<Self> {
        let elements = observation.value["elementsText"].as_str().filter(|text| !text.is_empty()).map(|text| {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            text.hash(&mut hasher);
            hasher.finish()
        });
        (image.is_some() || elements.is_some()).then_some(Self { image, elements })
    }
    /// Whether the screen changed; unknown when the two observations share no evidence.
    fn changed(&self, after: &Self) -> Option<bool> {
        let same_image = self
            .image
            .as_ref()
            .zip(after.image.as_ref())
            .map(|(a, b)| a.iter().zip(b).filter(|(x, y)| x.abs_diff(**y) > PIXEL_DELTA).count() <= CHANGED_PIXELS);
        let same_elements = self.elements.zip(after.elements).map(|(a, b)| a == b);
        // Unchanged only when every available signal agrees: a scrolled list keeps a
        // similar thumbnail but shows different elements.
        match (same_image, same_elements) {
            (None, None) => None,
            (Some(same), None) | (None, Some(same)) => Some(!same),
            (Some(image), Some(elements)) => Some(!(image && elements)),
        }
    }
}
/// Grayscale thumbnail of a decoded screenshot, `THUMBNAIL_SIDE` pixels square.
fn thumbnail(bytes: &[u8]) -> Option<Vec<u8>> {
    let image = image::load_from_memory(bytes).ok()?;
    let pixels = image.thumbnail_exact(THUMBNAIL_SIDE, THUMBNAIL_SIDE).to_luma8().into_raw();
    (pixels.len() == (THUMBNAIL_SIDE * THUMBNAIL_SIDE) as usize).then_some(pixels)
}

/// One line of the task step log sent to the model.
fn step_summary(number: usize, action: &Value, state: &str) -> Value {
    let mut args = action["args"].clone();
    if let Some(text) = args.get("text").and_then(Value::as_str).map(|t| t.chars().take(40).collect::<String>()) {
        args["text"] = json!(text);
    }
    json!({"step":number,"tool":action["tool"],"args":args,"state":state,
        "reason":action["reason"].as_str().unwrap_or("").chars().take(80).collect::<String>()})
}

/// History sent to the model: when older entries were trimmed, a step log of the
/// steps that the retained history no longer details comes first, so the model
/// does not redo completed work. The cut is where the retained history actually
/// starts: it is trimmed by size too and holds entries (warnings, rejections)
/// that are not steps, so a fixed count would drop some steps from both.
fn with_step_log(step_log: &[Value], history: &[HistoryEntry]) -> Vec<Value> {
    let detailed = history.iter().find_map(|entry| entry.step).map_or(step_log.len(), |step| step - 1);
    let earlier = &step_log[..detailed.min(step_log.len())];
    let history = history.iter().map(|entry| entry.value.clone());
    if earlier.is_empty() {
        return history.collect();
    }
    let shown = &earlier[earlier.len().saturating_sub(STEP_LOG_ENTRIES)..];
    let mut out = vec![json!({
        "stepLog": shown, "omittedSteps": earlier.len() - shown.len(),
        "note": "Earlier steps of this task, oldest first. The entries after this one detail the latest steps. Do not repeat completed steps."
    })];
    out.extend(history);
    out
}

/// History sent to the model: earlier tasks of this session, then this task's
/// step log and detailed history.
fn model_history(previous_tasks: &[Value], step_log: &[Value], history: &[HistoryEntry]) -> Vec<Value> {
    let mut out = with_step_log(step_log, history);
    if !previous_tasks.is_empty() {
        out.insert(0, json!({
            "previousTasks": previous_tasks,
            "note": "Earlier tasks in this session, oldest first. The current instruction may refer to them (for example continue, again, the same, undo). Use them as context; do not redo them unless the current instruction asks to."
        }));
    }
    out
}

/// What a finished task asked for and how it ended, for the next task of the session.
fn task_summary(snapshot: &Value) -> Value {
    let bounded = |value: &Value, max: usize| value.as_str().map(|s| s.chars().take(max).collect::<String>());
    let steps = snapshot["steps"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let last_steps: Vec<Value> = steps[steps.len().saturating_sub(5)..]
        .iter()
        .map(|step| json!({"tool":step["tool"],"state":step["state"],"reason":bounded(&step["reason"], 80)}))
        .collect();
    let updates: Vec<Value> = snapshot["instructionUpdates"]
        .as_array()
        .map(|updates| updates.iter().map(|update| json!(bounded(&update["instruction"], 300))).collect())
        .unwrap_or_default();
    json!({
        "instruction": bounded(&snapshot["instruction"], 500), "goalUpdates": updates, "state": snapshot["state"],
        "result": bounded(&snapshot["message"], 500).or_else(|| bounded(&snapshot["error"], 500)),
        "steps": snapshot["totalSteps"].as_u64().map_or(steps.len(), |total| total as usize), "lastSteps": last_steps,
    })
}

/// Content-free record of a gateway rejection; the message is gateway-generated.
fn log_rejection(session_id: &str, task_id: &str, action: &Value, reason: &str) {
    eprintln!(
        "{}",
        json!({"at":now(),"event":"task_action_rejected","session_id":session_id,"task_id":task_id,
            "tool":action["tool"],"reason":reason.chars().take(160).collect::<String>()})
    );
}

/// The goal sent to the model. After the user changes the goal mid-task, the
/// model also sees the most recent earlier goals so it can build on (or undo)
/// steps already taken for them without pursuing them further.
fn model_instruction(current: &str, updates: &[InstructionUpdate]) -> String {
    let earlier: Vec<&str> = updates.iter().map(|update| update.previous.as_str()).collect();
    if earlier.is_empty() {
        return current.to_owned();
    }
    let mut text = format!(
        "CURRENT GOAL (the user changed the goal while this task was running; it replaces every earlier goal): {current}\nEarlier goals, oldest first, for context only:"
    );
    for goal in &earlier[earlier.len().saturating_sub(EARLIER_GOALS)..] {
        text.push_str("\n- ");
        text.push_str(&goal.chars().take(1000).collect::<String>());
    }
    text.push_str("\nSteps in recentHistory may have served an earlier goal. Build on them when they help the current goal, undo them only when the current goal requires it, and never repeat completed steps.");
    text
}

/// Keeps the longest prefix of a model plan that may run without re-observing.
/// The first action is always kept; it has the same checks as a single action.
fn plan_prefix(actions: &[Value]) -> Vec<Value> {
    let mut kept: Vec<Value> = Vec::new();
    for action in actions.iter().take(crate::model::MAX_PLAN_ACTIONS) {
        if let Some(previous) = kept.last() {
            let tool = action["tool"].as_str().unwrap_or("");
            let previous_tool = previous["tool"].as_str().unwrap_or("");
            if COORDINATE_TOOLS.contains(&tool)
                || QUERY_TOOLS.contains(&previous_tool)
                || previous["requiresConfirmation"] == true
                || (tool == "phone_type_text" && !["phone_tap", "phone_tap_element"].contains(&previous_tool))
            {
                break;
            }
        }
        kept.push(action.clone());
    }
    kept
}

fn plan_view(queue: &VecDeque<Value>) -> Vec<PlanView> {
    queue.iter().map(|action| PlanView { tool: action["tool"].clone(), reason: action["reason"].clone() }).collect()
}

const GOAL_CHANGED_BEFORE_SEND: &str =
    "The goal changed before dispatch. No input was sent. Plan for the current goal.";
const GOAL_CHANGED_BEFORE_CONFIRMATION: &str = "Not sent to the device and not refused: the user updated the goal while this action awaited confirmation. Continue with the CURRENT GOAL in the instruction.";
const DONE_AFTER_GOAL_UPDATE: &str = "Not finished: the user just updated the goal (CURRENT GOAL in the instruction). Earlier actions were replaced, not refused. Plan the next action for the current goal; reply done only if the current goal is already achieved, and say how.";
/// Whether an updated goal tells the task to stop rather than to do something else.
fn stops_task(instruction: &str) -> bool {
    static STOP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)停止|别做了|不用了|不要做了|取消任务|算了|结束任务|\bstop\b|\bcancel\b|never ?mind").unwrap()
    });
    STOP.is_match(instruction)
}
const WAIT_INTERRUPTED: &str = "Interrupted by a goal update; this read-only wait changed nothing on the device.";
fn not_dispatched_history(action: &Value, message: &str) -> Value {
    json!({"tool":action["tool"],"args":action["args"],"reason":action["reason"],"state":"cancelled",
        "result":{"kind":"text","text":message}})
}
pub(crate) fn valid_instruction(instruction: &str) -> Result<&str> {
    if instruction.trim().is_empty() || instruction.chars().count() > 4000 || instruction.contains('\0') {
        return Err(ApiError::new(400, "Invalid task instruction"));
    }
    Ok(instruction.trim())
}
fn direct_command_for(instruction: &str, platform: Platform) -> Option<Value> {
    let mut action = direct_command(instruction)?;
    match platform {
        Platform::Android => match action["args"]["app"].as_str() {
            Some("com.apple.Preferences") => action["args"]["app"] = json!("com.android.settings"),
            Some(_) => return None, // Clock package IDs vary between Android vendors; let the model look up apps.
            None => {}
        },
        Platform::Harmony => match action["args"]["app"].as_str() {
            Some("com.apple.Preferences") => action["args"]["app"] = json!("com.huawei.hmos.settings"),
            Some(_) => return None,
            None => {}
        },
        Platform::Ios => {}
    }
    Some(action)
}
fn direct_command(instruction: &str) -> Option<Value> {
    let text = instruction.trim().trim_end_matches(['。', '.', '!', '！']).to_lowercase();
    let (tool, args) = match text.as_str() {
        "回到主屏幕" | "返回主屏幕" | "回到桌面" | "go home" | "go to home screen" => {
            ("phone_press_button", json!({"button":"home"}))
        }
        "打开设置" | "open settings" => ("phone_launch_app", json!({"app":"com.apple.Preferences"})),
        "打开时钟" | "open clock" => ("phone_launch_app", json!({"app":"com.apple.mobiletimer"})),
        _ => return None,
    };
    Some(
        json!({"type":"action","tool":tool,"args":args,"reason":"执行用户明确指定的单步操作，随后观察并验证结果","requiresConfirmation":false}),
    )
}
const FOCUS_FIRST: &str = "No editable field has focus: the previous typing found no keyboard. Tap the intended text field first and confirm the keyboard in the next observation before typing.";
fn rejected_message(error: &ApiError) -> String {
    format!("Rejected by the gateway before reaching the device, nothing was done: {}", error.message)
}
fn rejected_history(action: &Value, error: &ApiError) -> Value {
    json!({"tool":action["tool"],"args":action["args"],"reason":action["reason"],"state":"rejected",
        "result":{"kind":"error","message":rejected_message(error)}})
}

fn continue_after_element_miss(misses: u32) -> bool {
    misses <= MAX_ELEMENT_MISSES
}

const DONE_IS_NOT_CONFIRMATION: &str = "Not finished: your done message asked the user for confirmation, but done ends the task and the user cannot answer it. Return type:ask with a question when information or a choice is needed, or return the next action with requiresConfirmation:true when it needs approval.";
/// Whether a done message asks the user to confirm or choose instead of reporting a result.
fn asks_for_confirmation(message: &str) -> bool {
    static ASKS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)请确认|是否(继续|要|需要|确认|同意)|要不要|需要你(的)?确认|确认(后|一下)?(我|再)?(继续|执行)|\bconfirm\b|\bproceed\?|\bcontinue\?|would you like|shall i|should i",)
        .unwrap()
    });
    ASKS.is_match(message)
}

/// Total history sent to the model. Input tokens drive time to first token, so
/// only the newest result keeps its full text; older results keep a short summary.
const HISTORY_CHARS: usize = 16000;
const OLDER_RESULT_CHARS: usize = 1500;

/// Shortens an older history entry's result; only the newest keeps its full text.
fn compact_entry(entry: &mut Value) {
    for key in ["text", "caption", "message"] {
        if let Some(text) = entry["result"][key].as_str()
            && text.chars().count() > OLDER_RESULT_CHARS
        {
            entry["result"][key] = json!(text.chars().take(OLDER_RESULT_CHARS).collect::<String>());
            entry["result"]["truncated"] = json!(true);
        }
    }
}

fn inference_result(result: &Value) -> Value {
    let mut summary = json!({"kind":result["kind"]});
    for key in ["text", "caption", "message"] {
        if let Some(text) = result[key].as_str() {
            let bounded: String = text.chars().take(6000).collect();
            summary[key] = json!(bounded);
            if text.chars().count() > 6000 {
                summary["truncated"] = json!(true);
            }
        }
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn named_roles_cannot_resolve_a_pending_confirmation_without_owner() {
        use crate::gateway::boundary_tests::{call, fixture, role_tokens};
        use axum::http::Method;
        use phone_use_auth::Role;
        let (gateway, session, _, _dir) = fixture().await;
        let mut entries = role_tokens(&gateway);
        entries.sort_by_key(|entry| entry.role == Role::Owner);
        for entry in entries {
            let task_id = format!("confirmation-{}", entry.name);
            let mut state = TaskState::new(task_id.clone(), "Sensitive action", None, vec![], false);
            state.state = TaskPhase::AwaitingConfirmation;
            state.confirmation = Some(ConfirmationView {
                action_id: "action".into(),
                tool: json!("phone_tap"),
                args: json!({"x":1,"y":2}),
                reason: json!("Confirm this action"),
            });
            session.tasks.install(&session.id, state, CancellationToken::new(), None, &[]).await.unwrap();
            let (sender, mut receiver) = oneshot::channel();
            session.tasks.task.lock().await.as_mut().unwrap().confirmation =
                Some(PendingApproval { sender, preview: None });
            let route = format!("/api/sessions/{}/tasks/{task_id}/confirm", session.id);
            let payload = json!({"actionId":"action", "approved":true});
            let (status, _) = call(&gateway, Method::POST, &route, &entry.token, Some(payload.clone())).await;
            if entry.role == Role::Owner {
                assert_eq!(status, 200);
            } else {
                assert_eq!(status, 403);
                assert!(matches!(receiver.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
                assert_eq!(session.tasks.snapshot().await["state"], "awaiting_confirmation");
                assert_eq!(
                    call(&gateway, Method::POST, &route, session.approval_token_for_test(), Some(payload)).await.0,
                    200
                );
            }
            receiver.await.unwrap();
            session.tasks.stop(&task_id).await.unwrap();
        }
        gateway.close().await;
    }

    async fn manager() -> Arc<TaskManager> {
        let manager = Arc::new(TaskManager::new());
        *manager.task.lock().await = Some(Task {
            session_id: "s".into(),
            started: Instant::now(),
            cancel: CancellationToken::new(),
            confirmation: None,
            lease: None,
            interrupt: None,
            in_flight: None,
            completing: false,
            pending_images: vec![],
            image_urls: vec![],
            image_bytes: 0,
            state: {
                let mut state = TaskState::new("t".into(), "original goal", None, vec![], false);
                state.state = TaskPhase::Thinking;
                state
            },
        });
        manager
    }
    #[tokio::test]
    async fn awaiting_reply_preserves_goal_resumes_and_records_answer() {
        let manager = manager().await;
        let cancel = manager.task.lock().await.as_ref().unwrap().cancel.clone();
        let asking = manager.clone();
        let wait = tokio::spawn(async move { asking.ask("t", "Which one?", &cancel, 0).await });
        tokio::time::timeout(Duration::from_secs(2), async {
            while manager.snapshot().await["state"] != "awaiting_reply" {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(manager.active().await);
        manager.steer("t", "the second one").await.unwrap();
        wait.await.unwrap().unwrap();
        let task = manager.snapshot().await;
        assert_eq!(task["state"], "thinking");
        assert_eq!(task["instruction"], "original goal");
        assert_eq!(task["userMessages"][0]["text"], "the second one");
        let conversation = manager.conversation().await;
        assert_eq!(conversation[0]["kind"], "ask");
        assert_eq!(conversation[1]["kind"], "reply");
        assert_eq!(conversation[1]["role"], "user");
        assert!(conversation[1]["id"].is_string() && conversation[1]["at"].is_string());
    }
    #[tokio::test]
    async fn waiting_for_reply_is_stoppable_and_disconnect_is_recorded() {
        for disconnect in [false, true] {
            let manager = manager().await;
            let cancel = manager.task.lock().await.as_ref().unwrap().cancel.clone();
            let asking = manager.clone();
            let wait = tokio::spawn(async move { asking.ask("t", "Question?", &cancel, 0).await });
            tokio::time::timeout(Duration::from_secs(2), async {
                while manager.snapshot().await["state"] != "awaiting_reply" {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            if disconnect {
                manager.disconnect().await;
            } else {
                manager.stop("t").await.unwrap();
            }
            assert!(wait.await.unwrap().is_err());
            assert!(!manager.active().await);
            assert_eq!(manager.conversation().await[1]["role"], "system");
        }
    }
    #[tokio::test]
    async fn message_images_are_bounded_across_the_whole_task() {
        let manager = manager().await;
        let image = |index| crate::attachments::ReferenceImage {
            name: format!("{index}.png"),
            url: format!("https://example.test/{index}"),
            content: json!({"type":"image_url","image_url":{"url":"data:image/png;base64,aGk="}}),
        };
        manager.message("t", "use references", (0..6).map(image).collect()).await.unwrap();
        assert!(manager.message("t", "reuse", vec![image(0)]).await.is_ok());
        assert_eq!(manager.message("t", "too many", vec![image(6)]).await.unwrap_err().status, 413);
        assert_eq!(manager.conversation().await.as_array().unwrap().len(), 2);
    }
    #[test]
    fn conversation_is_bounded_and_action_updates_do_not_duplicate_messages() {
        let mut conversation = Vec::new();
        for n in 0..250 {
            append_message(&mut conversation, chat_message("user", "steer", &n.to_string(), "t"));
        }
        assert_eq!(conversation.len(), MAX_CONVERSATION);
        assert_eq!(conversation[0]["text"], "50");
        let mut state = TaskState::new("t".into(), "goal", None, vec![], false);
        state.push_step(StepView {
            id: "step".into(),
            number: 0,
            tool: json!("phone_tap"),
            args: json!({}),
            reason: json!("Open settings"),
            state: StepState::Pending,
            started_at: now(),
            finished_at: None,
            result: None,
            planned: false,
            timings: None,
        });
        sync_steps(&mut conversation, &state);
        let step = state.current_step().unwrap();
        step.state = StepState::Succeeded;
        step.timings = Some(json!({"actionMs":5}));
        sync_steps(&mut conversation, &state);
        assert_eq!(conversation.len(), MAX_CONVERSATION);
        assert_eq!(conversation.last().unwrap()["state"], "succeeded");
        assert_eq!(conversation.last().unwrap()["timings"]["actionMs"], 5);
        assert_eq!(conversation.last().unwrap()["text"], "Open settings");
    }
    #[test]
    fn task_stage_events_include_only_trace_and_timing_metadata() {
        let stage = TaskStage::start("session-fixture", "task-fixture", "observation-fixture", "model");
        let event = stage.event("end", "error");
        assert_eq!(event["session_id"], "session-fixture");
        assert_eq!(event["task_id"], "task-fixture");
        assert_eq!(event["observation_id"], "observation-fixture");
        assert_eq!(event["stage"], "model");
        assert_eq!(event["phase"], "end");
        assert_eq!(event["status"], "error");
        let mut keys: Vec<_> = event.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec!["at", "elapsed_ms", "event", "observation_id", "phase", "session_id", "stage", "status", "task_id"]
        );
        stage.finish("error");
    }

    #[test]
    fn only_the_newest_history_result_keeps_its_full_text() {
        let long = "x".repeat(5000);
        let mut history = History::default();
        history.push(json!({"tool":"phone_list_apps","result":{"kind":"text","text":long}}), None);
        history.push(json!({"tool":"phone_tap","result":{"kind":"text","text":"Tapped"}}), Some(1));
        history.push(json!({"tool":"phone_list_elements","result":{"kind":"text","text":long}}), None);
        history.trim();
        let history: Vec<Value> = history.entries.into_iter().map(|e| e.value).collect();
        assert_eq!(history[0]["result"]["text"].as_str().unwrap().len(), OLDER_RESULT_CHARS);
        assert_eq!(history[0]["result"]["truncated"], true);
        assert_eq!(history[1]["result"]["text"], "Tapped");
        assert!(history[1]["result"].get("truncated").is_none());
        assert_eq!(history[2]["result"]["text"].as_str().unwrap().len(), 5000);
        History::default().trim();
    }

    #[test]
    fn rejected_actions_are_reported_as_not_dispatched() {
        let action = json!({"tool":"phone_press_button","args":{"button":"back"},"reason":"Go back"});
        let entry = rejected_history(&action, &ApiError::new(400, "Back is supported on Android only"));
        assert_eq!(entry["state"], "rejected");
        assert_eq!(entry["tool"], "phone_press_button");
        let message = entry["result"]["message"].as_str().unwrap();
        assert!(
            message.contains("before reaching the device") && message.ends_with("Back is supported on Android only")
        );
        assert!(command_request("phone_unknown", &json!({})).unwrap_err().status == 400);
    }

    #[test]
    fn typing_before_a_focus_tap_is_returned_to_the_model_without_dispatch() {
        let action = json!({"tool":"phone_type_text","args":{"text":"bilibili"},"reason":"Search"});
        let entry = rejected_history(&action, &ApiError::new(409, FOCUS_FIRST));
        assert_eq!(entry["state"], "rejected");
        let message = entry["result"]["message"].as_str().unwrap();
        assert!(
            message.contains("before reaching the device") && message.contains("Tap the intended text field first")
        );
    }

    #[test]
    fn tasks_continue_after_a_bounded_number_of_element_misses() {
        assert!(continue_after_element_miss(1));
        assert!(continue_after_element_miss(MAX_ELEMENT_MISSES));
        assert!(!continue_after_element_miss(MAX_ELEMENT_MISSES + 1));
    }

    #[tokio::test]
    async fn live_scene_change_retires_only_the_inflight_work() {
        let change = CancellationToken::new();
        let task = CancellationToken::new();
        let mut seen = None;
        let result = while_current(Some(&change), task.clone(), |attempt| {
            seen = Some(attempt);
            async {
                change.cancel();
                std::future::pending::<()>().await
            }
        })
        .await;
        assert!(result.is_none());
        assert!(seen.unwrap().is_cancelled());
        assert!(!task.is_cancelled());
        assert!(while_current(Some(&change), task, |_| async { panic!("already stale work polled") }).await.is_none());
    }

    #[test]
    fn live_review_uses_actual_targets_even_under_auto_confirm() {
        let action = json!({"reason":"Next row", "requiresConfirmation":false});
        let tap = json!({"op":"tap", "x":12, "y":18});
        let mut context = GateContext::default();
        for label in ["删除", "Allow", "Send", "分享"] {
            context.elements = format!("Button \"{label}\" @(12,18) 20x20");
            assert!(!confirmation_required(&action, &tap, &context, true));
            assert!(live_review(&action, &tap, &context));
        }
        context.elements.clear();
        assert!(!live_review(&action, &tap, &context));
        context.foreground_app = Some("com.tencent.mm".into());
        assert!(live_review(&action, &json!({"op":"type_text","submit":true}), &context));
        assert!(!live_review(&action, &json!({"op":"type_text","submit":false}), &context));
    }

    #[test]
    fn confirmation_is_limited_to_outgoing_or_destructive_actions_and_auto_confirm_keeps_payments() {
        let action = |tool: &str, args: Value, reason: &str| json!({"tool":tool,"args":args,"reason":reason});
        let needs = |action: &Value, auto: bool| {
            let request = command_request(action["tool"].as_str().unwrap(), &action["args"]).unwrap();
            confirmation_required(action, &request, &GateContext::default(), auto)
        };
        let search = action("phone_type_text", json!({"text":"天气","submit":true}), "搜索天气");
        let message = action("phone_type_text", json!({"text":"你好","submit":true}), "发送消息");
        let delete = action("phone_tap", json!({"x":1,"y":2}), "点击删除");
        let pay = action("phone_tap", json!({"x":1,"y":2}), "点击立即支付");
        let open = action("phone_tap", json!({"x":1,"y":2}), "打开设置");
        assert!(!needs(&search, false));
        assert!(needs(&message, false));
        assert!(needs(&delete, false));
        assert!(!needs(&open, false));
        assert!(!needs(&message, true) && !needs(&delete, true));
        assert!(needs(&pay, true) && needs(&pay, false));
    }

    fn encode(image: &image::RgbImage) -> String {
        use base64::Engine;
        let mut bytes = std::io::Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        base64::engine::general_purpose::STANDARD.encode(bytes.into_inner())
    }
    async fn fingerprint_of(value: Value) -> Option<ScreenFingerprint> {
        ScreenFingerprint::of(&Observation::from_value(value)).await
    }

    fn png(shade: u8) -> String {
        encode(&image::RgbImage::from_fn(32, 64, |x, _| {
            if x < 16 { image::Rgb([shade, shade, shade]) } else { image::Rgb([255 - shade, 0, 0]) }
        }))
    }

    /// A 64x64 board with a white square of `side` pixels at the top left.
    fn board(side: u32) -> String {
        encode(&image::RgbImage::from_fn(64, 64, |x, y| {
            if x < side && y < side { image::Rgb([255, 255, 255]) } else { image::Rgb([40, 90, 160]) }
        }))
    }

    #[tokio::test]
    async fn a_single_cleared_tile_counts_as_a_change_but_noise_does_not() {
        let fingerprint = |image: String| async move { fingerprint_of(json!({"imageBase64":image})).await.unwrap() };
        let before = fingerprint(board(0)).await;
        assert_eq!(before.changed(&fingerprint(board(0)).await), Some(false));
        assert_eq!(before.changed(&fingerprint(board(16)).await), Some(true), "one tile of a 4x4 board");
        assert_eq!(before.changed(&fingerprint(board(2)).await), Some(false), "a tiny difference is noise");
    }

    #[tokio::test]
    async fn screen_fingerprints_detect_unchanged_and_changed_screens() {
        let a = fingerprint_of(json!({"imageBase64":png(0),"elementsText":"Button: A"})).await.unwrap();
        let same = fingerprint_of(json!({"imageBase64":png(0),"elementsText":"Button: A"})).await.unwrap();
        let scrolled = fingerprint_of(json!({"imageBase64":png(0),"elementsText":"Button: B"})).await.unwrap();
        let other = fingerprint_of(json!({"imageBase64":png(255),"elementsText":"Button: A"})).await.unwrap();
        assert_eq!(a.changed(&same), Some(false));
        assert_eq!(a.changed(&scrolled), Some(true), "a similar thumbnail with new elements is a change");
        assert_eq!(a.changed(&other), Some(true));
        let tree = fingerprint_of(json!({"elementsText":"Button: A"})).await.unwrap();
        assert_eq!(a.changed(&tree), Some(false), "same tree without an image");
        assert!(fingerprint_of(json!({"queryOnly":true})).await.is_none());
    }

    #[test]
    fn step_log_precedes_detailed_history_only_after_it_was_trimmed() {
        let action = json!({"tool":"phone_type_text","args":{"text":"x".repeat(100)},"reason":"r".repeat(200)});
        let entry = step_summary(1, &action, "succeeded");
        assert_eq!(entry["args"]["text"].as_str().unwrap().len(), 40);
        assert_eq!(entry["reason"].as_str().unwrap().len(), 80);
        let entry = |step: Option<usize>| HistoryEntry { step, value: json!({"tool":"phone_tap","step":step}) };
        let short: Vec<Value> = (1..=3).map(|n| step_summary(n, &action, "succeeded")).collect();
        let history: Vec<HistoryEntry> = (1..=3).map(|n| entry(Some(n))).collect();
        assert_eq!(with_step_log(&short, &history).len(), 3, "every step is still detailed");
        let long: Vec<Value> = (1..=60).map(|n| step_summary(n, &action, "succeeded")).collect();
        let sent = with_step_log(&long, &[entry(Some(60))]);
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0]["stepLog"].as_array().unwrap().len(), STEP_LOG_ENTRIES);
        assert_eq!(sent[0]["omittedSteps"], 59 - STEP_LOG_ENTRIES);
        assert_eq!(sent[0]["stepLog"][STEP_LOG_ENTRIES - 1]["step"], 59);
    }

    #[test]
    fn step_log_covers_exactly_the_steps_the_trimmed_history_no_longer_details() {
        let action = json!({"tool":"phone_tap","args":{"x":1,"y":2},"reason":"r"});
        let log: Vec<Value> = (1..=12).map(|n| step_summary(n, &action, "succeeded")).collect();
        let entry = |step: Option<usize>| HistoryEntry { step, value: json!({"tool":"gateway","step":step}) };
        // Warnings and rejections are history entries without steps; the size cap
        // left only steps 11 and 12 although fewer than DETAILED_HISTORY entries remain.
        let history = vec![entry(None), entry(Some(11)), entry(None), entry(Some(12))];
        let sent = with_step_log(&log, &history);
        let shown: Vec<u64> =
            sent[0]["stepLog"].as_array().unwrap().iter().map(|s| s["step"].as_u64().unwrap()).collect();
        assert_eq!(shown, (1..=10).collect::<Vec<_>>());
        assert_eq!(sent[0]["omittedSteps"], 0);
        assert_eq!(sent.len(), 5);
        // Only non-step entries were retained: every step is summarized.
        let sent = with_step_log(&log, &[entry(None)]);
        assert_eq!(sent[0]["stepLog"].as_array().unwrap().len(), 12);
        assert_eq!(with_step_log(&[], &[entry(None)]).len(), 1);
    }

    #[test]
    fn previous_tasks_lead_the_model_history_with_bounded_summaries() {
        let snapshot = json!({
            "instruction": "打开时钟", "state": "completed", "message": "已打开时钟", "error": null,
            "instructionUpdates": [{"instruction": "改为打开秒表"}],
            "steps": (0..12).map(|n| json!({"tool":"phone_tap","state":"succeeded","reason":format!("step {n}")})).collect::<Vec<_>>(),
        });
        let summary = task_summary(&snapshot);
        assert_eq!(summary["result"], "已打开时钟");
        assert_eq!(summary["goalUpdates"], json!(["改为打开秒表"]));
        assert_eq!(summary["steps"], 12);
        assert_eq!(summary["lastSteps"].as_array().unwrap().len(), 5);
        assert_eq!(summary["lastSteps"][0]["reason"], "step 7");
        let history = vec![HistoryEntry { step: None, value: json!({"tool":"phone_tap"}) }];
        assert_eq!(model_history(&[], &[], &history), vec![history[0].value.clone()]);
        let sent = model_history(std::slice::from_ref(&summary), &[], &history);
        assert_eq!(sent[0]["previousTasks"], json!([summary]));
        assert_eq!(sent[1], history[0].value);
        let capped = task_summary(&json!({"steps":[], "totalSteps": 250}));
        assert_eq!(capped["steps"], 250, "a capped snapshot still reports every step");
    }

    #[test]
    fn only_goal_updates_that_say_stop_may_finish_without_a_replan() {
        assert!(stops_task("算了，不用了"));
        assert!(stops_task("Stop here"));
        assert!(!stops_task("改为打开时钟"));
        assert!(!stops_task("Open the Settings app instead"));
    }

    #[test]
    fn done_messages_that_ask_for_confirmation_are_recognized() {
        for message in [
            "切换 App Store 账号会更改账户设置。请确认是否继续退出当前账号并登录你提供的账号。",
            "是否继续删除这条消息？",
            "Should I proceed? Please confirm the purchase.",
            "Would you like me to send it?",
        ] {
            assert!(asks_for_confirmation(message), "{message}");
        }
        for message in
            ["已打开设置，系统版本为 iOS 26.3.1。", "Alarm list shows 3 alarms.", "无法继续：未找到登录入口。"]
        {
            assert!(!asks_for_confirmation(message), "{message}");
        }
    }

    #[test]
    fn direct_commands_are_exact_allowlisted_and_do_not_match_compound_or_negative_requests() {
        assert_eq!(direct_command(" 回到主屏幕。 ").unwrap()["args"]["button"], "home");
        assert_eq!(direct_command("OPEN SETTINGS").unwrap()["args"]["app"], "com.apple.Preferences");
        for instruction in
            ["不要回到主屏幕", "打开设置并关闭密码", "打开时钟并删除闹钟", "pay", "send message", "回到主屏幕然后支付"]
        {
            assert!(direct_command(instruction).is_none(), "{instruction}");
        }
    }
    #[test]
    fn android_shortcuts_use_android_packages_and_clock_falls_back_to_lookup() {
        use crate::identity::Platform;
        assert_eq!(direct_command_for("打开设置", Platform::Android).unwrap()["args"]["app"], "com.android.settings");
        assert!(direct_command_for("打开时钟", Platform::Android).is_none());
        assert_eq!(direct_command_for("打开设置", Platform::Ios).unwrap()["args"]["app"], "com.apple.Preferences");
    }
    #[test]
    fn inference_preserves_query_text_without_copying_image_data() {
        let result = json!({"kind":"text","text":"App: com.example.fixture"});
        assert_eq!(inference_result(&result)["text"], result["text"]);
        let result = json!({"kind":"image","caption":"crop at x=10 y=20","jpeg_base64":"private-image"});
        assert_eq!(inference_result(&result)["caption"], result["caption"]);
        assert!(inference_result(&result).get("jpeg_base64").is_none());
        let result = inference_result(&json!({"kind":"text","text":"中".repeat(7000)}));
        assert_eq!(result["text"].as_str().unwrap().chars().count(), 6000);
        assert_eq!(result["truncated"], true);
    }
    #[test]
    fn plans_keep_only_actions_that_need_no_fresh_observation() {
        let a =
            |tool: &str| json!({"type":"action","tool":tool,"args":{},"reason":"fixture","requiresConfirmation":false});
        let tools = |plan: Vec<Value>| {
            plan_prefix(&plan).iter().map(|v| v["tool"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
        };
        assert_eq!(
            tools(vec![a("phone_tap"), a("phone_type_text"), a("phone_wait_for"), a("phone_press_button")]),
            ["phone_tap", "phone_type_text", "phone_wait_for", "phone_press_button"]
        );
        // Later coordinates would come from a stale observation.
        assert_eq!(tools(vec![a("phone_tap"), a("phone_swipe")]), ["phone_tap"]);
        // Typing must directly follow the tap that focuses its field.
        assert_eq!(tools(vec![a("phone_launch_app"), a("phone_type_text")]), ["phone_launch_app"]);
        // A read-only result becomes the next observation.
        assert_eq!(tools(vec![a("phone_screenshot"), a("phone_press_button")]), ["phone_screenshot"]);
        let mut sensitive = a("phone_tap_element");
        sensitive["requiresConfirmation"] = json!(true);
        assert_eq!(tools(vec![sensitive, a("phone_press_button")]), ["phone_tap_element"]);
        assert_eq!(tools(vec![a("phone_press_button"); 6]).len(), crate::model::MAX_PLAN_ACTIONS);
        assert!(plan_prefix(&[]).is_empty());
    }

    #[test]
    fn validated_plans_normalize_actions_and_reject_unsafe_shapes() {
        let plan = validate_reply(json!({"type":"plan","actions":[
            {"tool":"phone_tap","args":{"x":1,"y":2},"reason":"Focus"},
            {"tool":"phone_type_text","args":{"text":"hi","submit":false},"reason":"Type"}
        ]}))
        .unwrap();
        assert_eq!(plan["type"], "plan");
        assert_eq!(plan["actions"][0]["type"], "action");
        assert_eq!(plan["actions"][1]["requiresConfirmation"], false);
        let single = validate_reply(json!({"type":"plan","actions":[
            {"tool":"phone_press_button","args":{"button":"home"},"reason":"Home"}
        ]}))
        .unwrap();
        assert_eq!(single["type"], "action");
        let five = Value::Array(vec![json!({"tool":"phone_status","args":{},"reason":"Status"}); 5]);
        for (reply, detail) in [
            (json!({"type":"plan","actions":[]}), "nonempty"),
            (
                json!({"type":"plan","actions":[{"tool":"phone_status","args":{},"reason":"r"}],"reason":"x"}),
                "only accepts",
            ),
            (json!({"type":"plan","actions":[{"type":"done","message":"ok"}]}), "must be an action"),
            (json!({"type":"plan","actions":[{"type":"plan","actions":[]}]}), "must be an action"),
            (
                json!({"type":"plan","actions":[{"tool":"phone_tap","args":{"x":"bad","y":1},"reason":"r"}]}),
                "plan action 1: args:",
            ),
            (json!({"type":"plan","actions":five}), "at most"),
        ] {
            let error = validate_reply(reply).unwrap_err();
            assert!(error.message.contains(detail), "{}", error.message);
        }
    }

    #[test]
    fn goal_updates_reach_the_model_with_bounded_earlier_goals() {
        assert_eq!(model_instruction("Open Clock", &[]), "Open Clock");
        let updates: Vec<InstructionUpdate> = (1..=5)
            .map(|i| InstructionUpdate {
                at: now(),
                instruction: "x".into(),
                previous: format!("goal {i}"),
                after_step: 0,
            })
            .collect();
        let text = model_instruction("Open Clock", &updates);
        assert!(text.starts_with("CURRENT GOAL"), "{text}");
        assert!(text.contains("Open Clock"));
        assert!(!text.contains("goal 2") && text.contains("goal 3") && text.contains("goal 5"), "{text}");
        assert!(valid_instruction(" ").is_err());
        assert!(valid_instruction(&"x".repeat(4001)).is_err());
        assert!(valid_instruction("a\0").is_err());
        assert_eq!(valid_instruction("  New goal ").unwrap(), "New goal");
    }

    // ---- Task loop with fake device and planner ----

    use crate::commands::command_request;
    use std::sync::Mutex as StdMutex;

    #[derive(Default)]
    struct FakeDeviceState {
        elements: Option<String>,
        results: StdMutex<VecDeque<Value>>,
        executed: StdMutex<Vec<Value>>,
    }
    #[derive(Clone, Default)]
    struct FakeDevice(Arc<FakeDeviceState>);
    impl TaskDevice for FakeDevice {
        fn device_id(&self) -> &str {
            "fake-device"
        }
        fn platform(&self) -> Platform {
            Platform::Ios
        }
        async fn observe(
            &self,
            _elements: bool,
            _guard: Option<crate::browser::GuardedRead>,
            _cancel: CancellationToken,
        ) -> Result<Observation> {
            let mut value = json!({"deviceId":"fake-device","caption":"fake 390x844 points"});
            if let Some(elements) = &self.0.elements {
                value["elementsText"] = json!(elements);
            }
            Ok(Observation::from_value(value))
        }
        async fn ready(&self, _cancel: CancellationToken) -> Result<bool> {
            Ok(true)
        }
        async fn execute(&self, command: Value, dispatch: StepDispatch) -> Result<Value> {
            if !dispatch.submit(|| self.0.executed.lock().unwrap().push(command)) {
                return Err(ApiError::new(409, "Goal superseded"));
            }
            Ok(self.0.results.lock().unwrap().pop_front().unwrap_or_else(|| json!({"kind":"text","text":"ok"})))
        }
    }
    #[derive(Default)]
    struct FakePlannerState {
        hybrid: bool,
        replies: StdMutex<VecDeque<Value>>,
        follow_ups: StdMutex<Vec<FollowUp>>,
        histories: StdMutex<Vec<Vec<Value>>>,
        image_counts: StdMutex<Vec<usize>>,
        full_turns: StdMutex<Vec<bool>>,
    }
    #[derive(Clone, Default)]
    struct FakePlanner(Arc<FakePlannerState>);
    impl TaskPlanner for FakePlanner {
        fn hybrid(&self) -> bool {
            self.0.hybrid
        }
        fn wants_elements(&self) -> bool {
            true
        }
        async fn recognize(
            &self,
            _observation: &Observation,
            _cancel: CancellationToken,
            _batches: Option<&mut crate::ocr::LiveBatches>,
        ) -> Option<Result<Value>> {
            None
        }
        async fn plan(&self, request: PlanRequest<'_>, _cancel: CancellationToken) -> Result<Value> {
            self.0.image_counts.lock().unwrap().push(request.images.len());
            self.0.full_turns.lock().unwrap().push(request.follow_up.is_none());
            self.0.follow_ups.lock().unwrap().push(request.follow_up.clone().unwrap_or_default());
            self.0.histories.lock().unwrap().push(request.history.clone());
            let reply = self.0.replies.lock().unwrap().pop_front();
            Ok(reply.unwrap_or_else(|| json!({"type":"done","message":"out of replies"})))
        }
    }
    fn act(tool: &str, args: Value, reason: &str) -> Value {
        json!({"type":"action","tool":tool,"args":args,"reason":reason,"requiresConfirmation":false})
    }
    fn missed_element(text: &str) -> Value {
        act("phone_tap_element", json!({"text":text}), "Tap the tile")
    }
    const NOT_FOUND: &str = "Not found: no element matches";
    struct Fixture {
        tasks: TaskManager,
        device: FakeDevice,
        planner: FakePlanner,
        cancel: CancellationToken,
    }
    async fn fixture(replies: Vec<Value>, results: Vec<Value>, elements: Option<&str>, auto_confirm: bool) -> Fixture {
        let tasks = TaskManager::new();
        let cancel = CancellationToken::new();
        let state = TaskState::new("task".into(), "Play the game", Some("fake".into()), vec![], auto_confirm);
        tasks.install("session", state, cancel.clone(), None, &[]).await.unwrap();
        let device = FakeDevice(Arc::new(FakeDeviceState {
            elements: elements.map(str::to_owned),
            results: StdMutex::new(results.into()),
            executed: StdMutex::default(),
        }));
        let planner =
            FakePlanner(Arc::new(FakePlannerState { replies: StdMutex::new(replies.into()), ..Default::default() }));
        Fixture { tasks, device, planner, cancel }
    }
    impl Fixture {
        fn task(&self) -> TaskLoop<'_, FakeDevice, FakePlanner> {
            TaskLoop::new(
                &self.tasks,
                "session",
                "task",
                self.device.clone(),
                self.planner.clone(),
                vec![],
                vec![],
                self.cancel.clone(),
            )
        }
    }

    #[tokio::test]
    async fn morecheck_question_still_answerable_at_limit() {
        let ask = json!({"type":"ask","question":"Which item?"});
        let f = fixture(vec![ask.clone(), ask], vec![], None, false).await;
        for _ in 0..MAX_INSTRUCTION_UPDATES {
            f.tasks.steer("task", "Inspect the page").await.unwrap();
        }
        assert_eq!(f.tasks.steer("task", "extra update").await.unwrap_err().status, 429);
        let run = f.task().run();
        tokio::pin!(run);
        assert!(futures_util::poll!(&mut run).is_pending());
        let snap = f.tasks.snapshot().await;
        assert_eq!(snap["state"], "awaiting_reply");
        let target = f.tasks.message_target().await;
        f.tasks.message_to(&target, "First item", vec![]).await.unwrap();
        let error = tokio::time::timeout(Duration::from_secs(1), run).await.unwrap().unwrap_err();
        assert_eq!(error.status, 429);
        assert_ne!(f.tasks.snapshot().await["state"], "awaiting_reply");
    }
    #[tokio::test]
    async fn morecheck_terminal_task_drops_pending_images() {
        let m = manager().await;
        let img = crate::attachments::ReferenceImage {
            name: "one.png".into(),
            url: "http://localhost/one".into(),
            content: json!({"image_url":{"url":"data:image/png;base64,aGk="}}),
        };
        m.message("t", "Use this", vec![img]).await.unwrap();
        let stopped = m.stop("t").await.unwrap();
        assert_eq!(stopped["state"], "stopped");
        assert_eq!(
            m.task.lock().await.as_ref().unwrap().pending_images.len(),
            0,
            "the stopped task keeps its raw pending image"
        );
    }
    #[tokio::test]
    async fn followup_not_sent_focus() {
        let plan = json!({"type":"plan","actions":[
            {"tool":"phone_tap","args":{"x":1,"y":2},"reason":"Focus"},
            {"tool":"phone_type_text","args":{"text":"hi","submit":false},"reason":"Type"}]});
        let mut reply = json!({"kind":"text","text":"skipped","delivery":"not_sent"});
        phone_use_protocol::DeliveryFacts::normalize(&mut reply);
        let f = fixture(vec![plan], vec![reply], None, true).await;
        let error = tokio::time::timeout(Duration::from_secs(2), f.task().run()).await.unwrap().unwrap_err();
        assert_eq!(error.status, 409);
        let state = f.tasks.snapshot().await;
        let executed = f.device.0.executed.lock().unwrap();
        assert_eq!(
            executed.len(),
            1,
            "step 1 state={}, last tool={}",
            state["steps"][0]["state"],
            executed.last().unwrap()["tool"]
        );
        assert_ne!(state["steps"][0]["state"], "succeeded");
    }
    #[tokio::test]
    async fn followup_legacy_miss() {
        let mut reply = json!({"kind":"text","text":NOT_FOUND,"delivery":"not_sent"});
        phone_use_protocol::DeliveryFacts::normalize(&mut reply);
        let f = fixture(vec![missed_element("A")], vec![reply], None, false).await;
        f.task().run().await.unwrap();
        assert_eq!(f.tasks.snapshot().await["steps"][0]["state"], "missed");
    }
    #[tokio::test]
    async fn validated_reply_wins_over_stop_before_worker_wakes() {
        use crate::{
            browser::{BrowserController, Dispatch},
            relay::{self, Frame},
        };
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let cancel = CancellationToken::new();
        let c = BrowserController::new(Platform::Android, "android:receipt".into(), tx, CancellationToken::new());
        let step = StepDispatch::new(&cancel);
        let mut dispatch = Dispatch { step: Some(step.clone()), ..Default::default() };
        let pending = c.request_with_fence(
            json!({"op":"tap","x":1,"y":2}),
            Duration::from_secs(1),
            cancel.clone(),
            &mut dispatch,
        );
        tokio::pin!(pending);
        assert!(futures_util::poll!(&mut pending).is_pending());
        let frame = rx.try_recv().unwrap();
        assert_eq!(step.on_stop(), StepState::Uncertain);
        c.handle_result(Frame::json(
            relay::RESULT,
            frame.request_id,
            &json!({"deviceId":"android:receipt",
            "result":{"kind":"text","text":"ok","delivery":"sent"}}),
        ))
        .await
        .unwrap();
        cancel.cancel();
        assert_eq!(step.on_stop(), StepState::Succeeded);
        assert_eq!(pending.await.unwrap()["delivery"], "sent");
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn each_shared_read_waiter_keeps_the_receipt_before_waking() {
        use crate::relay::{self, Frame};
        let (g, _, _, _dir) = crate::gateway::boundary_tests::fixture().await;
        let (s, _, mut rx) = g.create_test_android_session("android:shared-read").await;
        let lease = s.claim_task().await.unwrap();
        let command =
            |id: &str| json!({"requestId":id,"deviceId":"android:shared-read","tool":"phone_screenshot","args":{}});
        let a = StepDispatch::new(&s.cancel);
        let b = StepDispatch::new(&s.cancel);
        let first = s.run_task_command(command("one"), a.clone(), &lease);
        let second = s.run_task_command(command("two"), b.clone(), &lease);
        tokio::pin!(first, second);
        assert!(futures_util::poll!(&mut first).is_pending());
        assert!(futures_util::poll!(&mut second).is_pending());
        let frame = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await.unwrap().unwrap();
        assert_eq!(a.on_stop(), StepState::Cancelled);
        assert_eq!(b.on_stop(), StepState::Cancelled);
        s.controller.get().unwrap().handle_result(Frame::json(relay::RESULT,frame.request_id,
            &json!({"deviceId":"android:shared-read","result":{"kind":"image","jpeg_base64":crate::gateway::boundary_tests::test_jpeg(),"caption":"test"}}))).await.unwrap();
        assert_eq!(a.on_stop(), StepState::Succeeded);
        assert_eq!(b.on_stop(), StepState::Succeeded);
        assert!(first.await.is_ok());
        assert!(second.await.is_ok());
        assert!(rx.try_recv().is_err());
        g.close().await;
    }

    #[tokio::test]
    async fn followup_received_before_stop() {
        let (g, s, calls, _dir) = crate::gateway::boundary_tests::fixture().await;
        let lease = s.claim_task().await.unwrap();
        let cancel = CancellationToken::new();
        let state = TaskState::new("task".into(), "Inspect", None, vec![], true);
        s.tasks.install(&s.id, state, cancel.clone(), Some(lease.clone()), &[]).await.unwrap();
        let dev = SessionDevice { session: s.clone(), lease };
        let mut worker =
            TaskLoop::new(&s.tasks, &s.id, "task", dev, FakePlanner::default(), vec![], vec![], cancel.clone());
        let action = act("phone_tap", json!({"x":1,"y":2}), "Inspect");
        let mut job = Box::pin(worker.dispatch(action, "obs", json!({}), false));
        tokio::time::timeout(Duration::from_secs(2), async {
            while calls.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                assert!(futures_util::poll!(&mut job).is_pending());
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let step = s.tasks.snapshot().await["steps"][0].clone();
        let id = format!("task:task:{}", step["id"].as_str().unwrap());
        let receipt = s
            .run_command(
                json!({"requestId":id,"deviceId":"android:fixture","tool":"phone_tap","args":{"x":1,"y":2}}),
                s.cancel.clone(),
            )
            .await
            .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(receipt["kind"], "text");
        drop(job);
        let stopped = s.tasks.stop("task").await.unwrap();
        g.close().await;
        assert_eq!(
            stopped["steps"][0]["state"], "succeeded",
            "confirmed result {} / delivery {}",
            receipt["text"], receipt["delivery"]
        );
    }
    #[tokio::test]
    async fn followup_reused_references_while_busy() {
        let manager = manager().await;
        let img = crate::attachments::ReferenceImage {
            name: "one.png".into(),
            url: "http://localhost/one".into(),
            content: json!({"image_url":{"url":"data:image/png;base64,aGk="}}),
        };
        for _ in 0..MAX_INSTRUCTION_UPDATES {
            manager.message("t", "See this", vec![img.clone()]).await.unwrap();
        }
        let guard = manager.task.lock().await;
        let task = guard.as_ref().unwrap();
        assert_eq!(task.pending_images.len(), 1);
        assert_eq!(task.image_bytes, 2);
        let held: usize = task.pending_images.iter().map(reference_bytes).sum();
        assert!(
            held <= task.image_bytes,
            "budget={}, pending bytes={}, copies={}",
            task.image_bytes,
            held,
            task.pending_images.len()
        );
    }
    #[tokio::test]
    async fn message_after_done_is_rejected_before_terminal_checkpoint() {
        let f = fixture(vec![json!({"type":"done","message":"finished"})], vec![], None, false).await;
        let target = f.tasks.message_target().await;
        assert_eq!(f.task().run().await.unwrap(), "finished");
        let error = f.tasks.message_to(&target, "new goal", vec![]).await.unwrap_err();
        assert_eq!(error.status, 409);
        assert_eq!(f.tasks.snapshot().await["instruction"], "Play the game");
    }

    #[tokio::test]
    async fn followup_terminal_race() {
        let f = fixture(
            vec![json!({"type":"done","message":"old goal done"}), json!({"type":"done","message":"new goal done"})],
            vec![],
            None,
            false,
        )
        .await;
        let run = async {
            let result = f.task().run().await.unwrap();
            f.tasks.finish("task", TaskPhase::Completed, Some(result), None).await;
        };
        tokio::pin!(run);
        let target = f.tasks.message_target().await;
        let mut guard = f.tasks.task.lock().await;
        // Queue the user update behind the timings write, after the model has
        // returned and checked its revision, but before completion commits.
        for _ in 0..6 {
            assert!(futures_util::poll!(&mut run).is_pending());
            let behind = f.tasks.task.lock();
            tokio::pin!(behind);
            assert!(futures_util::poll!(&mut behind).is_pending());
            drop(guard);
            assert!(futures_util::poll!(&mut run).is_pending());
            guard = behind.await;
        }
        assert_eq!(f.planner.0.histories.lock().unwrap().len(), 1);
        let update = f.tasks.message_to(&target, "Switch to new goal", vec![]);
        tokio::pin!(update);
        assert!(futures_util::poll!(&mut update).is_pending());
        drop(guard);
        let (_, accepted) = tokio::join!(run, update);
        let result = f.tasks.snapshot().await;
        assert!(
            accepted.is_err() || result["message"] != "old goal done",
            "accepted new goal, then state={}, instruction={}, message={}",
            result["state"],
            result["instruction"],
            result["message"]
        );
    }
    #[tokio::test]
    async fn re_plan_budgets_count_consecutive_misses_and_reset_after_a_success() {
        let not_found = || json!({"kind":"text","text":NOT_FOUND});
        let replies = vec![
            missed_element("A"),
            missed_element("B"),
            act("phone_press_button", json!({"button":"home"}), "Reset the view"),
            missed_element("C"),
            missed_element("D"),
            json!({"type":"done","message":"finished"}),
        ];
        let results =
            vec![not_found(), not_found(), json!({"kind":"text","text":"Pressed home"}), not_found(), not_found()];
        let f = fixture(replies, results, None, false).await;
        // Four misses in total: a whole-task count of MAX_ELEMENT_MISSES would have halted.
        assert_eq!(f.task().run().await.unwrap(), "finished");
        assert_eq!(f.device.0.executed.lock().unwrap().len(), 5);
        let steps = f.tasks.snapshot().await["steps"].clone();
        let states: Vec<&str> = steps.as_array().unwrap().iter().map(|s| s["state"].as_str().unwrap()).collect();
        assert_eq!(states, ["missed", "missed", "succeeded", "missed", "missed"]);

        let replies = vec![missed_element("A"), missed_element("B"), missed_element("C")];
        let f = fixture(replies, vec![not_found(), not_found(), not_found()], None, false).await;
        let error = f.task().run().await.unwrap_err();
        assert_eq!((error.status, error.message.as_str()), (409, "Element tap missed; task halted"));
    }

    #[tokio::test]
    async fn rejected_actions_are_consecutive_too() {
        let invalid = || act("phone_press_button", json!({"button":"back"}), "Go back");
        let replies = vec![
            invalid(),
            invalid(),
            act("phone_press_button", json!({"button":"home"}), "Home"),
            invalid(),
            invalid(),
            json!({"type":"done","message":"finished"}),
        ];
        // The fake reports rejections like the gateway: an HTTP 400 that reached no device.
        struct Rejecting(FakeDevice);
        impl TaskDevice for Rejecting {
            fn device_id(&self) -> &str {
                self.0.device_id()
            }
            fn platform(&self) -> Platform {
                Platform::Ios
            }
            async fn observe(
                &self,
                elements: bool,
                guard: Option<crate::browser::GuardedRead>,
                cancel: CancellationToken,
            ) -> Result<Observation> {
                self.0.observe(elements, guard, cancel).await
            }
            async fn ready(&self, _cancel: CancellationToken) -> Result<bool> {
                Ok(true)
            }
            async fn execute(&self, command: Value, dispatch: StepDispatch) -> Result<Value> {
                if command["args"]["button"] == "back" {
                    return Err(ApiError::new(400, "Back is supported on Android only"));
                }
                self.0.execute(command, dispatch).await
            }
        }
        let f = fixture(replies, vec![], None, false).await;
        let task = TaskLoop::new(
            &f.tasks,
            "session",
            "task",
            Rejecting(f.device.clone()),
            f.planner.clone(),
            vec![],
            vec![],
            f.cancel.clone(),
        );
        assert_eq!(task.run().await.unwrap(), "finished");
    }

    #[tokio::test]
    async fn bridge_follow_ups_carry_only_what_happened_since_the_previous_plan() {
        let replies = vec![
            act("phone_press_button", json!({"button":"home"}), "Home"),
            act("phone_launch_app", json!({"app":"com.apple.Preferences"}), "Open Settings"),
            json!({"type":"done","message":"finished"}),
        ];
        let f = fixture(replies, vec![], None, false).await;
        f.task().run().await.unwrap();
        let follow_ups = f.planner.0.follow_ups.lock().unwrap().clone();
        assert_eq!(follow_ups.len(), 3);
        assert_eq!(follow_ups[0].instruction.as_deref(), Some("Play the game"));
        assert!(follow_ups[0].steps.is_empty());
        assert_eq!(follow_ups[1].instruction, None, "the thread already has the goal");
        assert_eq!(follow_ups[1].steps.len(), 1);
        assert_eq!(follow_ups[1].steps[0]["tool"], "phone_press_button");
        assert_eq!(follow_ups[2].steps.len(), 1);
        assert_eq!(follow_ups[2].steps[0]["tool"], "phone_launch_app");
    }

    #[tokio::test]
    async fn task_loop_resumes_asks_with_answers_and_new_references_without_replacing_the_goal() {
        let f = fixture(
            vec![
                json!({"type":"ask","question":"Which item?"}),
                json!({"type":"ask","question":"Which color?"}),
                json!({"type":"done","message":"Selected item verified"}),
            ],
            vec![],
            None,
            false,
        )
        .await;
        let answer = async {
            for (question, text) in [("Which item?", "the second item"), ("Which color?", "blue")] {
                loop {
                    let task = f.tasks.snapshot().await;
                    if task["state"] == "awaiting_reply" && task["question"] == question {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                assert!(f.device.0.executed.lock().unwrap().is_empty());
                let images = if text == "blue" {
                    vec![crate::attachments::ReferenceImage {
                        name: "color.png".into(),
                        url: "https://example.test/color.png".into(),
                        content: json!({"type":"image_url","image_url":{"url":"data:image/png;base64,aGk="}}),
                    }]
                } else {
                    vec![]
                };
                f.tasks.message("task", text, images).await.unwrap();
            }
        };
        let (result, ()) =
            tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(f.task().run(), answer) }).await.unwrap();
        assert_eq!(result.unwrap(), "Selected item verified");
        assert_eq!(f.tasks.snapshot().await["instruction"], "Play the game");
        let histories = f.planner.0.histories.lock().unwrap();
        assert!(histories[1].iter().any(|entry| entry["role"] == "user" && entry["text"] == "the second item"));
        assert!(histories[2].iter().any(|entry| entry["role"] == "user" && entry["text"] == "blue"));
        assert_eq!(*f.planner.0.image_counts.lock().unwrap(), [0, 0, 1]);
        assert_eq!(*f.planner.0.full_turns.lock().unwrap(), [false, false, true]);
    }

    #[tokio::test]
    async fn model_history_never_loses_a_step_between_the_step_log_and_detailed_entries() {
        let count = 15;
        let mut replies: Vec<Value> =
            (0..count).map(|_| act("phone_press_button", json!({"button":"home"}), "Home again")).collect();
        replies.push(json!({"type":"done","message":"finished"}));
        // Long results make the size cap, not the entry count, decide what history keeps.
        let results = (0..count).map(|_| json!({"kind":"text","text":"x".repeat(5000)})).collect();
        let f = fixture(replies, results, None, false).await;
        f.task().run().await.unwrap();
        for (done, history) in f.planner.0.histories.lock().unwrap().iter().enumerate() {
            let (logged, omitted) =
                history.first().filter(|first| first.get("stepLog").is_some()).map_or((0, 0), |first| {
                    (first["stepLog"].as_array().unwrap().len(), first["omittedSteps"].as_u64().unwrap() as usize)
                });
            let detailed = history.iter().filter(|entry| entry["tool"] == "phone_press_button").count();
            assert_eq!(logged + omitted + detailed, done, "plan {done}: {history:?}");
        }
    }

    #[tokio::test]
    async fn the_gate_asks_for_a_tap_on_a_payment_control_whatever_the_model_says() {
        let elements = "Button \"Details\" @(100,400) 80x40\nButton \"Pay now\" @(100,200) 80x40";
        let replies = vec![
            act("phone_tap", json!({"x":100,"y":400}), "Open details"),
            act("phone_tap", json!({"x":100,"y":200}), "Open details"),
            json!({"type":"done","message":"finished"}),
        ];
        // autoConfirm pre-approves sensitive steps, never payments.
        let f = fixture(replies, vec![], Some(elements), true).await;
        let approve = async {
            loop {
                let snapshot = f.tasks.snapshot().await;
                if snapshot["state"] == "awaiting_confirmation" {
                    assert_eq!(snapshot["confirmation"]["args"], json!({"x":100,"y":200}));
                    assert_eq!(snapshot["steps"].as_array().unwrap().len(), 2, "the first tap ran unasked");
                    let action = snapshot["confirmation"]["actionId"].as_str().unwrap().to_owned();
                    f.tasks.confirm("task", &action, true).await.unwrap();
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let (result, ()) = tokio::join!(f.task().run(), approve);
        assert_eq!(result.unwrap(), "finished");
        assert_eq!(f.device.0.executed.lock().unwrap().len(), 2);
    }

    #[test]
    fn the_gate_derives_confirmation_from_the_target_and_app_not_only_the_model() {
        let context = |elements: &str, app: Option<&str>| GateContext {
            elements: elements.into(),
            ocr: vec![("确认付款".into(), [10.0, 10.0, 60.0, 30.0])],
            foreground_app: app.map(str::to_owned),
        };
        let class = |action: &Value, context: &GateContext| {
            let request = command_request(action["tool"].as_str().unwrap(), &action["args"]).unwrap();
            gate(action, &request, context)
        };
        let none = context("", None);
        let elements =
            "Cell \"Inbox\" @(200,500) 390x600\nButton \"Delete\" @(200,520) 80x40\nButton \"Get ¥6\" @(300,100) 60x30";
        let screen = context(elements, None);
        // Innocuous model descriptions do not hide what the tapped control is.
        assert_eq!(class(&act("phone_tap", json!({"x":200,"y":520}), "Open the message"), &screen), Gate::Sensitive);
        assert_eq!(class(&act("phone_tap", json!({"x":200,"y":700}), "Open the message"), &screen), Gate::None);
        assert_eq!(class(&act("phone_tap", json!({"x":300,"y":100}), "Open app page"), &screen), Gate::Payment);
        assert_eq!(class(&act("phone_tap", json!({"x":30,"y":20}), "Continue"), &screen), Gate::Payment, "OCR label");
        assert_eq!(class(&act("phone_tap_element", json!({"text":"Delete"}), "Continue"), &screen), Gate::Sensitive);
        assert_eq!(class(&act("phone_tap_element", json!({"text":"Get"}), "Open"), &screen), Gate::Payment);
        // Foreground apps: anything that touches a wallet pays; a submit in a messenger sends.
        let wallet = context("", Some("com.apple.Passbook"));
        assert_eq!(class(&act("phone_tap", json!({"x":5,"y":5}), "Open card"), &wallet), Gate::Payment);
        let messages = context("", Some("com.apple.MobileSMS"));
        let submit = act("phone_type_text", json!({"text":"hello","submit":true}), "Type the text");
        assert_eq!(class(&submit, &messages), Gate::Sensitive);
        assert_eq!(class(&submit, &none), Gate::None);
        let settings = context("Button \"Reset All Settings\" @(100,100) 300x40", Some("com.apple.Preferences"));
        assert_eq!(class(&act("phone_tap", json!({"x":100,"y":100}), "Open"), &settings), Gate::Sensitive);
        // The model's flag only adds confirmation; it cannot lower a derived class.
        let mut flagged = act("phone_tap", json!({"x":200,"y":700}), "Open");
        flagged["requiresConfirmation"] = json!(true);
        assert_eq!(class(&flagged, &screen), Gate::Sensitive);
        let mut unflagged = act("phone_tap", json!({"x":300,"y":100}), "Open");
        unflagged["requiresConfirmation"] = json!(false);
        assert_eq!(class(&unflagged, &screen), Gate::Payment);
        let request = command_request("phone_tap", &json!({"x":300,"y":100})).unwrap();
        assert!(confirmation_required(&unflagged, &request, &screen, true), "payments ask even with autoConfirm");
        let request = command_request("phone_tap", &json!({"x":200,"y":520})).unwrap();
        assert!(!confirmation_required(&unflagged, &request, &screen, true));
        assert!(confirmation_required(&unflagged, &request, &screen, false));
    }

    #[test]
    fn the_foreground_app_follows_launches_home_and_status_results() {
        let mut context = GateContext::default();
        let launch = command_request("phone_launch_app", &json!({"app":"com.tencent.xin"})).unwrap();
        context.after_action(&launch, &json!({"kind":"text","text":"Launched"}));
        assert_eq!(context.foreground_app.as_deref(), Some("com.tencent.xin"));
        let home = command_request("phone_press_button", &json!({"button":"home"})).unwrap();
        context.after_action(&home, &json!({"kind":"text","text":"Pressed home"}));
        assert_eq!(context.foreground_app, None);
        let status = command_request("phone_status", &json!({})).unwrap();
        context.after_action(
            &status,
            &json!({"kind":"text","text":"WDA ready: yes\nForeground app: com.apple.Passbook\n"}),
        );
        assert_eq!(context.foreground_app.as_deref(), Some("com.apple.Passbook"));
        assert!(app_in(context.foreground_app.as_deref(), &PAYMENT_APPS));
    }

    #[test]
    fn snapshots_keep_a_bounded_tail_of_steps_with_their_task_numbers() {
        let mut state = TaskState::new("t".into(), "goal", None, vec![], false);
        for _ in 0..SNAPSHOT_STEPS + 50 {
            state.push_step(StepView {
                id: "s".into(),
                number: 0,
                tool: json!("phone_tap"),
                args: json!({}),
                reason: json!("r"),
                state: StepState::Succeeded,
                started_at: now(),
                finished_at: None,
                result: None,
                planned: false,
                timings: None,
            });
        }
        let value = state.to_value();
        assert_eq!(value["steps"].as_array().unwrap().len(), SNAPSHOT_STEPS);
        assert_eq!(value["totalSteps"], SNAPSHOT_STEPS + 50);
        assert_eq!(value["steps"][0]["number"], 51);
        assert!(value["steps"][0].get("timings").is_none());
    }

    #[test]
    fn the_typed_snapshot_keeps_the_task_wire_format() {
        let value = TaskState::new("id".into(), "goal", Some("model".into()), vec!["a.png".into()], true).to_value();
        let mut keys: Vec<_> = value.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "attachments",
                "autoConfirm",
                "confirmation",
                "discardedPlanActions",
                "error",
                "finishedAt",
                "id",
                "instruction",
                "instructionUpdates",
                "message",
                "model",
                "observationId",
                "plan",
                "question",
                "startedAt",
                "state",
                "steps",
                "timings",
                "totalSteps",
                "userMessages"
            ]
        );
        assert_eq!(value["state"], "observing");
        assert_eq!(value["timings"], json!({}));
        assert_eq!(value["confirmation"], Value::Null);
        assert_eq!(value["attachments"], json!(["a.png"]));
    }
    mod recovery_lease {
        include!("task_recovery_tests.rs");
    }
}
