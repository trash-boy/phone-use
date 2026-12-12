//! Per-session external MCP activity log and human-in-the-loop takeover state.

use crate::error::{ApiError, Result};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Weak},
};
use tokio::sync::{Mutex, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MAX_EVENTS: usize = 50;
const MAX_ERROR_CHARS: usize = 200;
const MAX_NOTE_CHARS: usize = 500;

#[derive(Clone, Debug, Serialize)]
pub struct TouchOverlay {
    pub x: f64,
    pub y: f64,
    #[serde(rename = "toX", skip_serializing_if = "Option::is_none")]
    pub to_x: Option<f64>,
    #[serde(rename = "toY", skip_serializing_if = "Option::is_none")]
    pub to_y: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct McpEvent {
    pub id: u64,
    pub tool: String,
    pub summary: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub point: Option<TouchOverlay>,
    #[serde(rename = "startedAt")]
    pub started_at: String,
    #[serde(rename = "durationMs", skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct TakeoverResolution {
    pub approved: bool,
    pub note: String,
}

/// Identity shared only by clones of a single MCP conversation. A device
/// remembers observers weakly, so closing a conversation drops its authority.
#[derive(Clone, Default)]
pub(crate) struct McpObserver(Arc<()>);

struct TakeoverRequester {
    observer: Weak<()>,
    interrupted: CancellationToken,
}

struct PendingTakeover {
    requester: Option<TakeoverRequester>,
    id: String,
    reason: String,
    requested_at: String,
    responder: Option<oneshot::Sender<TakeoverResolution>>,
}

#[derive(Default)]
struct State {
    revision: u64,
    next_id: u64,
    events: VecDeque<McpEvent>,
    takeover: Option<PendingTakeover>,
    // Each return requires new evidence from the MCP conversation, not a
    // background capture. The ID stays valid only for this handback.
    handback: Option<Arc<str>>,
    observers: Vec<Weak<()>>,
    awaiting_agent: bool,
    requester: Option<TakeoverRequester>,
}

impl State {
    fn register_takeover(
        &mut self,
        reason: String,
        requester: Option<TakeoverRequester>,
    ) -> (String, oneshot::Receiver<TakeoverResolution>) {
        let id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.revision += 1;
        self.takeover = Some(PendingTakeover {
            requester,
            id: id.clone(),
            reason,
            requested_at: chrono::Utc::now().to_rfc3339(),
            responder: Some(tx),
        });
        (id, rx)
    }
}

#[derive(Default)]
pub struct McpActivity(Mutex<State>, crate::control::Control);

fn truncate(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

impl McpActivity {
    pub(crate) fn new(control: crate::control::Control) -> Self {
        Self(Mutex::default(), control)
    }
    pub(crate) async fn handback(&self, observer: &McpObserver) -> (Option<Arc<str>>, bool) {
        let state = self.0.lock().await;
        let needs_evidence =
            state.handback.is_some() && !state.observers.iter().any(|seen| seen.as_ptr() == Arc::as_ptr(&observer.0));
        (state.handback.clone(), needs_evidence)
    }
    pub(crate) async fn observed_by_mcp(
        &self,
        stamp: phone_use_execution::control::ControlObservation,
        handback: Option<Arc<str>>,
        observer: &McpObserver,
        cancel: &tokio_util::sync::CancellationToken,
    ) {
        let mut state = self.0.lock().await;
        if cancel.is_cancelled() || state.handback != handback {
            return;
        }
        if stamp.observed() {
            state.awaiting_agent = false;
        }
        if handback.is_some()
            && !state.awaiting_agent
            && self.1.fence().snapshot().phase == phone_use_execution::control::ControlPhase::ActorOwned
        {
            let current = Arc::downgrade(&observer.0);
            state.observers.retain(|seen| seen.strong_count() > 0 && !seen.ptr_eq(&current));
            state.observers.push(current);
        }
    }
    pub(crate) async fn observed_elsewhere(&self, stamp: phone_use_execution::control::ControlObservation) {
        // Manual recovery and model tasks still use their existing observation
        // rules, but cannot acknowledge a pending MCP handback for the agent.
        let mut state = self.0.lock().await;
        if state
            .requester
            .as_ref()
            .is_some_and(|requester| requester.observer.strong_count() == 0 || requester.interrupted.is_cancelled())
        {
            state.awaiting_agent = false;
        }
        if !state.awaiting_agent {
            stamp.observed();
        }
    }
    pub async fn needs_reobserve(&self) -> bool {
        use phone_use_execution::control::ControlPhase;
        matches!(self.1.fence().snapshot().phase, ControlPhase::Reobserving | ControlPhase::NeedsReconciliation)
    }
    pub async fn observation_generation(&self) -> u64 {
        self.1.fence().snapshot().generation
    }
    pub async fn observed(&self, generation: u64) {
        self.1.fence().observed(generation);
    }
    pub async fn action_blocked(&self) -> Option<&'static str> {
        use phone_use_execution::control::ControlPhase;
        (self.1.fence().snapshot().phase != ControlPhase::ActorOwned).then_some(
            "Control unavailable; wait for stopped/contact release confirmation, reconcile unknown input and take a fresh observation"
        )
    }

    pub async fn begin(&self, tool: &str, summary: String, point: Option<TouchOverlay>) -> u64 {
        let mut s = self.0.lock().await;
        s.next_id += 1;
        s.revision += 1;
        let id = s.next_id;
        let status = if tool == "phone_request_human_takeover" { "waiting_human" } else { "running" };
        s.events.push_back(McpEvent {
            id,
            tool: tool.to_owned(),
            summary,
            status: status.to_owned(),
            point,
            started_at: chrono::Utc::now().to_rfc3339(),
            duration_ms: None,
            error: None,
        });
        while s.events.len() > MAX_EVENTS {
            s.events.pop_front();
        }
        id
    }

    pub async fn finish(&self, id: u64, ok: bool, duration_ms: u64, error: Option<&str>) {
        let mut s = self.0.lock().await;
        s.revision += 1;
        if let Some(ev) = s.events.iter_mut().rev().find(|e| e.id == id) {
            ev.status = if ok { "ok" } else { "error" }.to_owned();
            ev.duration_ms = Some(duration_ms);
            ev.error = error.map(|e| truncate(e.trim(), MAX_ERROR_CHARS)).filter(|e| !e.is_empty());
        }
    }

    async fn takeover_state(&self) -> Result<tokio::sync::MutexGuard<'_, State>> {
        let s = self.0.lock().await;
        if self.1.fence().snapshot().phase == phone_use_execution::control::ControlPhase::Closed {
            return Err(ApiError::new(410, "Session closed"));
        }
        if s.takeover.is_some() {
            return Err(ApiError::new(409, "Another human takeover request is already pending for this device"));
        }
        Ok(s)
    }

    pub(crate) async fn request_mcp_takeover(
        &self,
        reason: String,
        observer: &McpObserver,
        interrupted: CancellationToken,
    ) -> Result<(String, oneshot::Receiver<TakeoverResolution>)> {
        let mut s = self.takeover_state().await?;
        self.1.request_external_takeover()?;
        let requester = TakeoverRequester { observer: Arc::downgrade(&observer.0), interrupted };
        Ok(s.register_takeover(reason, Some(requester)))
    }

    pub async fn request_takeover(&self, reason: String) -> Result<(String, oneshot::Receiver<TakeoverResolution>)> {
        let mut s = self.takeover_state().await?;
        self.1.request_external_takeover()?;
        Ok(s.register_takeover(reason, None))
    }

    /// Only the stale-grant test forces revocation while a task owns the device.
    #[cfg(test)]
    pub(crate) async fn force_takeover_for_test(
        &self,
        reason: String,
    ) -> Result<(String, oneshot::Receiver<TakeoverResolution>)> {
        let mut s = self.takeover_state().await?;
        self.1.fence().request_takeover().map_err(|_| ApiError::new(409, "Control is not available for takeover"))?;
        Ok(s.register_takeover(reason, None))
    }

    pub async fn resolve_takeover(&self, id: &str, approved: bool, note: &str) -> Result<Value> {
        let clean_note = note.trim();
        if clean_note.chars().count() > MAX_NOTE_CHARS || clean_note.contains('\0') {
            return Err(ApiError::new(400, "Invalid takeover note"));
        }
        let mut s = self.0.lock().await;
        if self.1.fence().snapshot().phase == phone_use_execution::control::ControlPhase::Closed {
            return Err(ApiError::new(410, "Session closed"));
        }
        let matches = s.takeover.as_ref().is_some_and(|t| t.id == id);
        if !matches {
            return Err(ApiError::new(404, "Takeover request not found or already resolved"));
        }
        self.1.fence().return_control().map_err(|_| {
            ApiError::new(409, "Executor not stopped or contact release unknown; reconcile before returning control")
        })?;
        // Every handback invalidates previous MCP reads, even when the caller
        // abandoned its wait. Only a live, approved handoff must also hold the
        // device-wide recovery fence for an MCP read.
        s.handback = Some(Arc::from(id));
        s.observers.clear();
        let pending = s.takeover.take().unwrap();
        s.revision += 1;
        let delivered = pending
            .responder
            .is_some_and(|tx| tx.send(TakeoverResolution { approved, note: clean_note.to_owned() }).is_ok());
        s.awaiting_agent = approved && delivered;
        s.requester = pending.requester;
        Ok(json!({
            "id": pending.id,
            "approved": approved,
            "note": clean_note,
            "state": if approved { "resumed" } else { "cancelled" }
        }))
    }

    pub async fn reconcile(&self, id: &str, generation: u64) -> Result<Value> {
        let mut s = self.0.lock().await;
        if id != "current" && !id.is_empty() && !s.takeover.as_ref().is_some_and(|t| t.id == id) {
            return Err(ApiError::new(404, "Takeover request not found"));
        }
        self.1
            .fence()
            .reconcile(generation)
            .map_err(|_| ApiError::new(409, "Stale reconciliation or executor still in flight"))?;
        s.revision += 1;
        Ok(
            json!({ "state": if s.takeover.is_some() { "human_owned" } else { "reobserving" }, "generation": self.1.fence().snapshot().generation }),
        )
    }

    pub async fn cancel_takeover(&self, id: &str) {
        let mut s = self.0.lock().await;
        if s.handback.as_deref() == Some(id) {
            // The cancellation branch may win just after oneshot delivery.
            s.awaiting_agent = false;
        } else if s.takeover.as_ref().is_some_and(|t| t.id == id) {
            // Only detach the MCP waiter. Human ownership survives timeout/cancellation.
            if let Some(pending) = s.takeover.as_mut() {
                pending.responder = None;
            }
        }
    }

    pub async fn close(&self) {
        let mut s = self.0.lock().await;
        self.1.fence().close();
        if let Some(mut pending) = s.takeover.take() {
            s.revision += 1;
            if let Some(tx) = pending.responder.take() {
                let _ = tx.send(TakeoverResolution { approved: false, note: "Session closed".into() });
            }
        }
    }

    pub async fn snapshot(&self) -> Value {
        let s = self.0.lock().await;
        let takeover = s.takeover.as_ref().map(|t| {
            json!({
                "id": t.id,
                "reason": t.reason,
                "requestedAt": t.requested_at,
            })
        });
        let control = self.1.fence().snapshot();
        let events: Vec<&McpEvent> = s.events.iter().collect();
        json!({
            "control": { "phase": format!("{:?}", control.phase), "generation": control.generation, "inFlight": control.in_flight },
            "revision": s.revision,
            "events": events,
            "takeover": takeover,
        })
    }
}

#[cfg(test)]
mod handoff_tests {
    use super::*;

    #[tokio::test]
    async fn an_observation_started_before_handoff_cannot_clear_reobserve() {
        let activity = McpActivity::default();
        let before = activity.observation_generation().await;
        let (id, _wait) = activity.request_takeover("Inspect".into()).await.unwrap();
        activity.observed(before).await;
        assert!(activity.action_blocked().await.is_some());
        activity.resolve_takeover(&id, true, "").await.unwrap();
        activity.observed(before).await;
        assert!(activity.action_blocked().await.is_some());
        let current = activity.observation_generation().await;
        activity.observed(current).await;
        assert!(activity.action_blocked().await.is_none());
    }
}

#[cfg(test)]
mod waiter_regressions {
    use super::*;
    use phone_use_execution::control::{ContactRelease, ControlPhase, Owner};
    use phone_use_protocol::Delivery;

    #[tokio::test]
    async fn abandoned_handback_recovers_locally_without_granting_mcp_input() {
        for cause in ["declined", "receiver dropped", "late cancel", "conversation ended"] {
            let a = McpActivity::default();
            let client = McpObserver::default();
            let other = McpObserver::default();
            let (id, wait) = a.request_mcp_takeover("Inspect".into(), &client, CancellationToken::new()).await.unwrap();
            let before = a.1.fence().observation();
            let mut receiver = Some(wait);
            if cause == "receiver dropped" {
                drop(receiver.take());
            }
            a.resolve_takeover(&id, cause != "declined", "").await.unwrap();
            if cause == "late cancel" {
                a.cancel_takeover(&id).await;
            }
            if cause == "conversation ended" {
                drop(client);
            }
            a.observed_elsewhere(before).await;
            assert!(a.needs_reobserve().await, "{cause}");
            a.observed_elsewhere(a.1.fence().observation()).await;
            assert!(!a.needs_reobserve().await, "{cause}");
            let (handback, needs_evidence) = a.handback(&other).await;
            assert!(needs_evidence, "{cause}");
            a.observed_by_mcp(a.1.fence().observation(), handback, &other, &Default::default()).await;
            assert!(!a.handback(&other).await.1, "{cause}");
        }
    }

    #[tokio::test]
    async fn interrupting_an_old_call_cannot_release_a_new_handback_for_the_same_client() {
        let a = McpActivity::default();
        let client = McpObserver::default();
        let old = CancellationToken::new();
        let (first, _wait) = a.request_mcp_takeover("First".into(), &client, old.clone()).await.unwrap();
        a.resolve_takeover(&first, true, "").await.unwrap();
        let current = CancellationToken::new();
        let (second, _wait) = a.request_mcp_takeover("Second".into(), &client, current.clone()).await.unwrap();
        a.resolve_takeover(&second, true, "").await.unwrap();
        old.cancel();
        a.cancel_takeover(&first).await;
        a.observed_elsewhere(a.1.fence().observation()).await;
        assert!(a.needs_reobserve().await);
        current.cancel();
        a.observed_elsewhere(a.1.fence().observation()).await;
        assert!(!a.needs_reobserve().await);
        assert!(a.handback(&client).await.1);
    }

    #[tokio::test]
    async fn cancelled_mcp_waiter_preserves_human_takeover_and_approval() {
        for inflight in [false, true] {
            let a = McpActivity::default();
            let flight = inflight.then(|| a.1.fence().start(&a.1.fence().lease(Owner::Actor).unwrap()).unwrap());
            let (id, wait) = a.request_takeover("Inspect".into()).await.unwrap();
            drop(wait);
            a.cancel_takeover(&id).await;
            assert_eq!(a.snapshot().await["takeover"]["id"], id);
            if let Some(flight) = flight {
                flight.finish(Delivery::Sent, ContactRelease::Released);
            }
            assert_eq!(a.1.fence().snapshot().phase, ControlPhase::HumanOwned);
            assert!(!a.1.fence().observation().observed());
            a.resolve_takeover(&id, true, "done").await.unwrap();
            assert!(a.1.fence().observation().observed());
        }
    }
}
