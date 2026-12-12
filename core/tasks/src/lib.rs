//! Gateway model task lifecycle and the deliberately smaller, durable receipt.
//! The storage adapter accepts only a Receipt, never a conversation or TaskState.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::VecDeque;

pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Steps kept in the polled task snapshot. Long tasks (games) run for hundreds of
/// steps; older entries drop off the front while `totalSteps` keeps the count.
pub const SNAPSHOT_STEPS: usize = 200;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskPhase {
    Observing,
    Thinking,
    AwaitingConfirmation,
    AwaitingReply,
    Executing,
    Recovering,
    Completed,
    Failed,
    Stopped,
}
impl TaskPhase {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Stopped)
    }
}
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    Pending,
    AwaitingConfirmation,
    Executing,
    Succeeded,
    Failed,
    Missed,
    Rejected,
    Uncertain,
    Cancelled,
}
impl StepState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::AwaitingConfirmation => "awaiting_confirmation",
            Self::Executing => "executing",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Missed => "missed",
            Self::Rejected => "rejected",
            Self::Uncertain => "uncertain",
            Self::Cancelled => "cancelled",
        }
    }
}
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct StepView {
    pub id: String,
    /// 1-based position in the whole task, stable after older steps leave the snapshot.
    pub number: usize,
    pub tool: Value,
    pub args: Value,
    pub reason: Value,
    pub state: StepState,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub result: Option<Value>,
    pub planned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timings: Option<Value>,
}
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmationView {
    pub action_id: String,
    pub tool: Value,
    pub args: Value,
    pub reason: Value,
}
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct InstructionUpdate {
    pub at: String,
    pub instruction: String,
    pub previous: String,
    pub after_step: usize,
}
#[derive(Serialize, Clone, Debug)]
pub struct PlanView {
    pub tool: Value,
    pub reason: Value,
}
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Recovery {
    pub attempt: u32,
    pub max_attempts: u32,
    pub max_wait_seconds: u64,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub elapsed_ms: u64,
}
/// The task as the browser polls it. Serialized only when a snapshot is read;
/// the JSON shape is the gateway's public task wire format.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct TaskState {
    pub id: String,
    pub instruction: String,
    pub model: Option<String>,
    pub state: TaskPhase,
    /// The latest `SNAPSHOT_STEPS` steps, oldest first.
    pub steps: VecDeque<StepView>,
    pub total_steps: usize,
    pub confirmation: Option<ConfirmationView>,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub message: Option<String>,
    pub error: Option<String>,
    pub timings: Value,
    pub observation_id: Option<String>,
    pub attachments: Vec<String>,
    pub instruction_updates: Vec<InstructionUpdate>,
    pub user_messages: Vec<Value>,
    pub question: Option<String>,
    pub plan: Vec<PlanView>,
    pub discarded_plan_actions: u64,
    pub auto_confirm: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Recovery>,
}
impl TaskState {
    pub fn new(
        id: String,
        instruction: &str,
        model: Option<String>,
        attachments: Vec<String>,
        auto_confirm: bool,
    ) -> Self {
        Self {
            id,
            instruction: instruction.to_owned(),
            model,
            state: TaskPhase::Observing,
            steps: VecDeque::new(),
            total_steps: 0,
            confirmation: None,
            started_at: now(),
            finished_at: None,
            message: None,
            error: None,
            timings: json!({}),
            observation_id: None,
            attachments,
            instruction_updates: Vec::new(),
            user_messages: Vec::new(),
            question: None,
            plan: Vec::new(),
            discarded_plan_actions: 0,
            auto_confirm,
            recovery: None,
        }
    }
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("task state serializes")
    }
    pub fn push_step(&mut self, mut step: StepView) {
        self.total_steps += 1;
        step.number = self.total_steps;
        self.steps.push_back(step);
        while self.steps.len() > SNAPSHOT_STEPS {
            self.steps.pop_front();
        }
    }
    pub fn current_step(&mut self) -> Option<&mut StepView> {
        self.steps.back_mut()
    }
}

/// Deliberately not a serialized TaskState: prompts, model output, filenames,
/// images and even error strings and tool arguments can contain secrets.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Receipt {
    pub id: String,
    device_key: String,
    pub state: TaskPhase,
    started_at: String,
    finished_at: Option<String>,
    total_steps: usize,
    last_step: Option<StepState>,
    pub last_uncertain_step: Option<usize>,
    interrupted: bool,
}

impl Receipt {
    pub fn capture(device_key: &str, task: &TaskState) -> Self {
        Self {
            id: task.id.clone(),
            device_key: device_key.to_owned(),
            state: task.state,
            started_at: task.started_at.clone(),
            finished_at: task.finished_at.clone(),
            total_steps: task.total_steps,
            last_step: task.steps.back().map(|step| step.state),
            last_uncertain_step: task.steps.iter().rev().find(|s| s.state == StepState::Uncertain).map(|s| s.number),
            interrupted: false,
        }
    }

    /// Recovery may run more than once; a finished receipt is immutable.
    pub fn interrupt(&mut self) {
        if self.state.terminal() {
            return;
        }
        self.interrupted = true;
        self.state = TaskPhase::Stopped;
        self.finished_at = Some(now());
        match self.last_step {
            Some(StepState::Executing) => {
                self.last_step = Some(StepState::Uncertain);
                self.last_uncertain_step = Some(self.total_steps);
            }
            Some(StepState::Pending | StepState::AwaitingConfirmation) => self.last_step = Some(StepState::Cancelled),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_only_interrupts_unfinished_tasks_and_keeps_private_fields_out() {
        let mut task = TaskState::new("id".into(), "private-goal", None, vec!["private-image".into()], false);
        for phase in [TaskPhase::Observing, TaskPhase::Failed, TaskPhase::Completed, TaskPhase::Stopped] {
            task.state = phase;
            let mut receipt = Receipt::capture("device-hash", &task);
            receipt.interrupt();
            assert_eq!(receipt.interrupted, !phase.terminal());
            assert_eq!(receipt.state, if phase.terminal() { phase } else { TaskPhase::Stopped });
            let first = serde_json::to_string(&receipt).unwrap();
            assert!(!first.contains("private-"));
            receipt.interrupt();
            assert_eq!(serde_json::to_string(&receipt).unwrap(), first);
        }
    }
}
