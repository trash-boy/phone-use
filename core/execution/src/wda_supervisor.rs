//! Host-owned WDA lifecycle policy. No transport, input replay, signing or resource ownership here.
use phone_use_protocol::{
    Availability, CapabilitySnapshot, CapabilitySource, CapabilityState, HealthSnapshot, Support,
};
use phone_use_runtime::time::Instant;
use std::time::Duration;

/// §8.3 specifies the delay, but no attempt count. Three automatic restarts is the conservative host default.
pub const MAX_RESTARTS: u32 = 3;
pub const MAX_BACKOFF: Duration = Duration::from_secs(30);
pub const MAX_PREREQUISITE_BACKOFF: Duration = Duration::from_secs(60);
pub const LAUNCH_TIMEOUT: Duration = Duration::from_secs(120);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Missing,
    Launching,
    Ready,
    Recovering,
    NeedsHuman,
    Failed,
    Stopped,
}
impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Launching => "launching",
            Self::Ready => "ready",
            Self::Recovering => "recovering",
            Self::NeedsHuman => "needs_human",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }
}
#[derive(Debug, Clone)]
pub struct Supervisor {
    phase: Phase,
    attempts: u32,
    revision: u64,
    generation: u64,
    due: Option<Instant>,
    reason: Option<String>,
    ready_since: Option<Instant>,
    restart_pending: bool,
    prerequisite_backoff: Duration,
}
impl Default for Supervisor {
    fn default() -> Self {
        Self {
            phase: Phase::Missing,
            attempts: 0,
            revision: 1,
            generation: 0,
            due: None,
            reason: None,
            ready_since: None,
            restart_pending: false,
            prerequisite_backoff: Duration::ZERO,
        }
    }
}
impl Supervisor {
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn attempts(&self) -> u32 {
        self.attempts
    }
    pub fn due(&self) -> Option<Instant> {
        self.due
    }
    pub fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }
    fn transition(&mut self, phase: Phase) {
        self.phase = phase;
        self.revision += 1;
    }
    /// Consumes the only launch slot. Success must still be verified by status AND XCTest probes.
    pub fn begin_launch(&mut self, now: Instant) -> bool {
        match self.phase {
            Phase::Missing => {}
            Phase::Recovering if self.due.is_some_and(|due| now >= due) => {}
            Phase::NeedsHuman if self.due.is_some_and(|due| now >= due) => {}
            _ => return false,
        }
        if self.restart_pending {
            self.attempts += 1;
        }
        self.due = None;
        self.generation += 1;
        self.transition(Phase::Launching);
        true
    }
    pub fn ready(&mut self, now: Instant) {
        if matches!(self.phase, Phase::Failed | Phase::Stopped) {
            return;
        }
        self.reset_healthy_budget(now);
        if self.phase == Phase::Ready {
            return;
        }
        self.restart_pending = false;
        self.prerequisite_backoff = Duration::ZERO;
        self.ready_since = Some(now);
        self.due = None;
        self.reason = None;
        self.transition(Phase::Ready);
    }
    /// Repeated unavailable samples do not move the deadline or consume more attempts.
    pub fn lost(&mut self, now: Instant, reason: impl Into<String>) {
        if matches!(self.phase, Phase::Recovering | Phase::Failed | Phase::Stopped | Phase::NeedsHuman) {
            return;
        }
        self.reset_healthy_budget(now);
        self.ready_since = None;
        self.reason = Some(reason.into());
        self.restart_pending = true;
        self.prerequisite_backoff = Duration::ZERO;
        if self.attempts >= MAX_RESTARTS {
            self.due = None;
            self.transition(Phase::Failed);
        } else {
            let delay = Duration::from_secs(1u64 << self.attempts).min(MAX_BACKOFF);
            self.due = Some(now + delay);
            self.transition(Phase::Recovering);
        }
    }
    fn reset_healthy_budget(&mut self, now: Instant) {
        if self.phase == Phase::Ready
            && self.ready_since.is_some_and(|since| now.saturating_duration_since(since) >= Duration::from_secs(60))
            && self.attempts != 0
        {
            self.attempts = 0;
            self.revision += 1;
        }
    }
    /// A replaced installation starts a new runner without charging a crash restart.
    pub fn replaced(&mut self) {
        if self.phase == Phase::Stopped {
            return;
        }
        self.attempts = 0;
        self.restart_pending = false;
        self.prerequisite_backoff = Duration::ZERO;
        self.ready_since = None;
        self.reason = None;
        self.due = None;
        self.transition(Phase::Missing);
    }
    /// Passcode/unlock gates keep probing with bounded delay and never consume crash attempts.
    pub fn prompt(&mut self, now: Instant, reason: impl Into<String>) {
        self.refund_preparation();
        self.needs_human(reason);
        if self.phase == Phase::NeedsHuman {
            self.due = Some(now + Duration::from_secs(5));
        }
    }
    /// Preparation failures retry indefinitely without spending the runner's crash budget.
    /// A late preparation result cannot revoke a verified Ready runner.
    pub fn prerequisite_failed(&mut self, now: Instant, reason: impl Into<String>) -> bool {
        if self.phase != Phase::Launching {
            return false;
        }
        self.refund_preparation();
        self.prerequisite_backoff = if self.prerequisite_backoff.is_zero() {
            Duration::from_secs(5)
        } else {
            (self.prerequisite_backoff * 2).min(MAX_PREREQUISITE_BACKOFF)
        };
        self.needs_human(reason);
        self.due = Some(now + self.prerequisite_backoff);
        true
    }
    fn refund_preparation(&mut self) {
        if self.phase == Phase::Launching && self.restart_pending {
            self.attempts -= 1;
        }
    }
    pub fn needs_human(&mut self, reason: impl Into<String>) {
        if matches!(self.phase, Phase::Stopped | Phase::Failed) {
            return;
        }
        self.ready_since = None;
        self.reason = Some(reason.into());
        self.due = None;
        self.transition(Phase::NeedsHuman);
    }
    /// Human Retry resets an exhausted budget; installed replacements use `replaced`.
    /// Neither transition clears the control fence.
    pub fn retry(&mut self) -> bool {
        if !matches!(self.phase, Phase::Failed | Phase::NeedsHuman) {
            return false;
        }
        self.attempts = 0;
        self.restart_pending = false;
        self.prerequisite_backoff = Duration::ZERO;
        self.due = None;
        self.reason = None;
        self.transition(Phase::Missing);
        true
    }
    pub fn stop(&mut self) {
        self.due = None;
        self.transition(Phase::Stopped);
    }
    /// Full M1 snapshot. This route has no independently verified screenshot/HID fallback.
    pub fn health(&self, epoch: u64) -> HealthSnapshot {
        let availability = if self.phase == Phase::Ready { Availability::Available } else { Availability::Unavailable };
        let mut capabilities = CapabilitySnapshot {
            device_epoch: epoch,
            revision: self.revision,
            execution_semantics: phone_use_protocol::VersionRange { min: 1, max: 1 },
            ..Default::default()
        };
        for id in ["screenshot", "elements", "coordinate_input", "element_input", "text_insert", "scroll_collect"] {
            capabilities.entries.insert(
                id.into(),
                CapabilityState {
                    support: Support::Native,
                    availability,
                    reason: self.reason.clone(),
                    source: CapabilitySource::Host,
                    dependencies: vec!["wda".into()],
                    ..Default::default()
                },
            );
        }
        capabilities.entries.insert(
            "wda".into(),
            CapabilityState {
                support: Support::Native,
                availability,
                reason: self.reason.clone(),
                source: CapabilitySource::Host,
                constraints: [
                    ("phase".into(), self.phase.as_str().into()),
                    ("generation".into(), self.generation.into()),
                    ("attempt".into(), self.attempts.into()),
                    ("maxRestarts".into(), MAX_RESTARTS.into()),
                ]
                .into(),
                ..Default::default()
            },
        );
        HealthSnapshot {
            device_epoch: epoch,
            revision: self.revision,
            transport: Availability::Available,
            device: availability,
            capabilities,
        }
    }
}
