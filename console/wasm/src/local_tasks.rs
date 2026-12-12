//! Projection of the unchanged daemon task list/events. Never used for gateway tasks.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

pub fn active(task: &Value) -> bool {
    matches!(task["state"].as_str(), Some("running" | "paused" | "waiting" | "takeover"))
}

/// A strict allowlist keeps host-only APIs out of remote session routing.
pub fn route_allowed(route: &str, write: bool) -> bool {
    if write && matches!(route, "agent/tasks" | "reconcile") {
        return true;
    }
    if !write && matches!(route, "agent/backends" | "agent/tasks" | "daemon") {
        return true;
    }
    let Some(rest) = route.strip_prefix("agent/tasks/") else { return false };
    let Some((id, action)) = rest.split_once('/') else { return false };
    !id.is_empty()
        && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        && if write {
            matches!(action, "pause" | "resume" | "stop" | "confirm" | "takeover" | "handback")
        } else {
            action == "events"
        }
}

// Gateway iOS IDs are canonical; daemon history may retain the original casing/hyphenation.
// Android/Harmony serials are case-sensitive and must never be folded.
pub(crate) fn same_device(raw: &str, device: &str) -> bool {
    match (crate::identity::canonical_uid(raw), crate::identity::canonical_uid(device)) {
        (Ok(raw), Ok(device)) => raw == device,
        _ => raw == device,
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct History {
    pub records: Vec<Value>,
    #[serde(default)]
    hidden: HashSet<String>,
}
impl History {
    pub fn merge(&mut self, list: &Value, device: &str) {
        let Some(list) = list.as_array() else { return };
        for row in list.iter().filter(|t| same_device(t["udid"].as_str().unwrap_or_default(), device)) {
            let Some(id) = row["id"].as_str() else { continue };
            if self.hidden.contains(id) {
                continue;
            }
            if let Some(old) = self.records.iter_mut().find(|t| t["id"] == id) {
                // Step count in TaskInfo is metadata, not the event log.
                for field in ["title", "owner", "udid", "state", "started", "ended", "apps"] {
                    old[field] = row[field].clone();
                }
            } else {
                let mut task = row.clone();
                task["steps"] = json!([]);
                self.records.push(task);
            }
        }
        for task in &mut self.records {
            if active(task) && !list.iter().any(|t| t["id"] == task["id"]) {
                task["state"] = json!("interrupted");
                task["summary"] = json!("任务已不在守护进程中，无法继续跟踪。");
            }
        }
        self.records.sort_by_key(|t| t["started"].as_u64().unwrap_or(0));
        // Retain active tasks even when many historical tasks are returned.
        while self.records.len() > 50 {
            let Some(i) = self.records.iter().position(|t| !active(t)) else { break };
            self.records.remove(i);
        }
    }
    pub fn event(&mut self, id: &str, event: &str, data: Value) {
        let Some(t) = self.records.iter_mut().find(|t| t["id"] == id) else { return };
        match event {
            "step" | "confirm" => {
                let mut step = data.clone();
                if event == "confirm" {
                    step = json!({"id":data["step"], "status":"waiting", "confirm":data});
                }
                let Some(steps) = t["steps"].as_array_mut() else { return };
                if let Some(old) = steps.iter_mut().find(|s| s["id"] == step["id"]) {
                    if let (Some(old), Some(patch)) = (old.as_object_mut(), step.as_object()) {
                        old.extend(patch.clone());
                    }
                } else {
                    steps.push(step);
                }
                if event == "confirm" && t["state"] != "takeover" {
                    t["state"] = json!("waiting");
                }
            }
            "state" => {
                if active(&data) {
                    t["state"] = data["state"].clone();
                }
            }
            "done" => {
                t["state"] = json!(if data["ok"] == true {
                    "completed"
                } else if data["stopped"] == true {
                    "cancelled"
                } else {
                    "failed"
                });
                t["summary"] = data["summary"].clone();
                for step in t["steps"].as_array_mut().into_iter().flatten() {
                    if matches!(step["status"].as_str(), Some("running" | "waiting")) {
                        step["status"] = json!("stopped");
                    }
                }
            }
            _ => {}
        }
    }
    /// Delete browser records only. The daemon has no delete endpoint.
    pub fn hide(&mut self, id: &str) {
        if self.records.iter().any(|t| t["id"] == id && !active(t)) {
            self.hidden.insert(id.to_owned());
            self.records.retain(|t| t["id"] != id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_allowlist_excludes_agent_lease_and_path_injection() {
        for id in ["claude", "codex", "external-123"] {
            assert!(route_allowed(&format!("agent/tasks/{id}/confirm"), true));
        }
        for route in [
            "agent/tasks/open",
            "agent/tasks/finish",
            "agent/tasks/../stop",
            "agent/tasks/a/events?x",
            "https://host/api/agent/tasks",
        ] {
            assert!(!route_allowed(route, true));
            assert!(!route_allowed(route, false));
        }
        assert!(route_allowed("agent/tasks/a/events", false));
        assert!(!route_allowed("reconcile", false));
    }
    #[test]
    fn replay_scope_history_and_local_deletion() {
        let mut h = History::default();
        let list = json!([{"id":"a","udid":"phone","state":"running","owner":"external","apps":["allowed"]}, {"id":"b","udid":"other","state":"running"}]);
        h.merge(&list, "phone");
        h.event("a", "step", json!({"id":1,"status":"running","thought":"look"}));
        h.event("a", "step", json!({"id":1,"status":"ok"}));
        h.event("a", "confirm", json!({"step":2,"action":"send"}));
        h.event("a", "state", json!({"state":"takeover"}));
        h.event("a", "confirm", json!({"step":2,"action":"send"}));
        assert_eq!(h.records.len(), 1);
        assert_eq!(h.records[0]["state"], "takeover");
        assert_eq!(h.records[0]["steps"].as_array().unwrap().len(), 2);
        assert_eq!(h.records[0]["steps"][0]["thought"], "look");
        h.hide("a");
        assert_eq!(h.records.len(), 1, "cannot hide active tasks");
        h.event("a", "done", json!({"ok":true,"summary":"done"}));
        assert_eq!(h.records[0]["summary"], "done");
        h.hide("a");
        let mut restored: History = serde_json::from_str(&serde_json::to_string(&h).unwrap()).unwrap();
        restored.merge(&list, "phone");
        assert!(restored.records.is_empty());
    }
    #[test]
    fn daemon_history_matches_canonical_ios_but_preserves_android_identity() {
        assert!(same_device("00008140001234567890abcd", "00008140-001234567890ABCD"));
        assert!(same_device("android:AbC", "android:AbC"));
        assert!(!same_device("android:AbC", "android:abc"));
        assert!(!same_device("harmony:AbC", "harmony:abc"));
    }
    #[test]
    fn successful_list_detects_lost_task() {
        let mut h = History::default();
        h.merge(&json!([{"id":"a","udid":"p","state":"running"}]), "p");
        h.merge(&json!([]), "p");
        assert_eq!(h.records[0]["state"], "interrupted");
    }
}
