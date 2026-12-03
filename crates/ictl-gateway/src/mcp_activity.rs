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
    closed: bool,
}

#[derive(Default)]
pub struct McpActivity(Mutex<State>);

fn truncate(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

impl McpActivity {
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
        if s.closed {
            return Err(ApiError::new(410, "Session closed"));
        }
        if s.takeover.is_some() {
            return Err(ApiError::new(409, "Another human takeover request is already pending for this device"));
        }
        let id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        s.revision += 1;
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
        if s.closed {
            return Err(ApiError::new(410, "Session closed"));
        }
        let matches = s.takeover.as_ref().is_some_and(|t| t.id == id);
        if !matches {
            return Err(ApiError::new(404, "Takeover request not found or already resolved"));
        }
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

    pub async fn cancel_takeover(&self, id: &str) {
        let mut s = self.0.lock().await;
        if s.takeover.as_ref().is_some_and(|t| t.id == id) {
            s.takeover = None;
            s.revision += 1;
        }
    }

    pub async fn close(&self) {
        let mut s = self.0.lock().await;
        s.closed = true;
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
        let events: Vec<&McpEvent> = s.events.iter().collect();
        json!({
            "revision": s.revision,
            "events": events,
            "takeover": takeover,
        })
    }
}
