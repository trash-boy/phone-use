//! Per-session external MCP activity log and human-in-the-loop takeover state.

use crate::error::{ApiError, Result};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::VecDeque;
use tokio::sync::{Mutex, oneshot};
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

struct PendingTakeover {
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

    pub async fn request_takeover(&self, reason: String) -> Result<(String, oneshot::Receiver<TakeoverResolution>)> {
        let mut s = self.0.lock().await;
        if self.1.fence().snapshot().phase == phone_use_execution::control::ControlPhase::Closed {
            return Err(ApiError::new(410, "Session closed"));
        }
        if s.takeover.is_some() {
            return Err(ApiError::new(409, "Another human takeover request is already pending for this device"));
        }
        let id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        s.revision += 1;
        self.1.fence().request_takeover().map_err(|_| ApiError::new(409, "Control is not available for takeover"))?;
        s.takeover = Some(PendingTakeover {
            id: id.clone(),
            reason,
            requested_at: chrono::Utc::now().to_rfc3339(),
            responder: Some(tx),
        });
        Ok((id, rx))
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
        let mut pending = s.takeover.take().unwrap();
        s.revision += 1;
        if let Some(tx) = pending.responder.take() {
            let _ = tx.send(TakeoverResolution { approved, note: clean_note.to_owned() });
        }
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
        if s.takeover.as_ref().is_some_and(|t| t.id == id) {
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
