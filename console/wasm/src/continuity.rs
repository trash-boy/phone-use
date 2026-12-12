//! Presentation evidence only. No phase grants a device lease or resumes a task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecoveryPhase {
    Reconnect,
    Hello,
    Capabilities,
    Observe,
    Review,
    Actionable,
}

#[derive(Default, Clone, Copy)]
pub(crate) struct RecoveryEvidence {
    pub connected: bool,
    pub hello: bool,
    pub capabilities: bool,
    pub fresh: bool,
    pub review: bool,
    pub authorized: bool,
}

impl RecoveryEvidence {
    pub fn phase(self) -> RecoveryPhase {
        match self {
            Self { connected: false, .. } => RecoveryPhase::Reconnect,
            Self { hello: false, .. } => RecoveryPhase::Hello,
            Self { capabilities: false, .. } => RecoveryPhase::Capabilities,
            Self { fresh: false, .. } => RecoveryPhase::Observe,
            Self { review: true, .. } | Self { authorized: false, .. } => RecoveryPhase::Review,
            _ => RecoveryPhase::Actionable,
        }
    }
}

impl RecoveryPhase {
    pub fn id(self) -> &'static str {
        match self {
            Self::Reconnect => "reconnect",
            Self::Hello => "hello",
            Self::Capabilities => "capabilities",
            Self::Observe => "observe",
            Self::Review => "review",
            Self::Actionable => "actionable",
        }
    }
}

/// One key vocabulary for keyed rendering, DOM attributes and reading anchors.
/// Escape each identity segment independently, so delimiters inside IDs cannot
/// alias another entity or scope. Never use the current array position.
pub(crate) fn item_key(namespace: &str, parts: &[&str]) -> String {
    use std::fmt::Write;
    let mut key = namespace.to_owned();
    for part in parts {
        key.push(':');
        for byte in part.bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
                key.push(char::from(byte));
            } else {
                write!(key, "%{byte:02X}").expect("writing to String");
            }
        }
    }
    key
}

/// Gateway steps/messages have string IDs; MCP logs have session-local u64
/// sequence IDs. A legacy step's domain number is stable, unlike its array index.
pub(crate) fn row_key(namespace: &str, scope: &[&str], row: &serde_json::Value) -> Option<String> {
    if scope.iter().any(|part| part.is_empty()) {
        return None;
    }
    let (kind, identity) = if let Some(id) = row["id"].as_str().filter(|id| !id.is_empty()) {
        ("id", id.to_owned())
    } else if let Some(seq) = row["id"].as_u64() {
        ("seq", seq.to_string())
    } else {
        if !namespace.ends_with(":step") {
            return None;
        }
        let number = row["number"].as_u64()?;
        ("number", number.to_string())
    };
    let mut parts = scope.to_vec();
    parts.extend([kind, identity.as_str()]);
    Some(item_key(namespace, &parts))
}

/// Exclude unidentifiable/ambiguous rows rather than give them a shared empty
/// key. Both the renderer and its reactive lookup use this same `_key` field.
pub(crate) fn keyed_rows(namespace: &str, scope: &[&str], rows: Vec<serde_json::Value>) -> Vec<serde_json::Value> {
    let mut keyed = Vec::new();
    for mut row in rows {
        if let Some(key) = row_key(namespace, scope, &row) {
            row["_key"] = serde_json::Value::String(key);
            keyed.push(row);
        }
    }
    unique_rows(keyed)
}

fn unique_rows(mut rows: Vec<serde_json::Value>) -> Vec<serde_json::Value> {
    let mut counts = std::collections::HashMap::new();
    for row in &rows {
        *counts.entry(row["_key"].as_str().unwrap().to_owned()).or_insert(0) += 1;
    }
    rows.retain(|row| counts[row["_key"].as_str().unwrap()] == 1);
    rows
}

/// A folded action run is identified by its task and preceding conversation
/// boundary, not its first step (which can change on prepend/reorder).
pub(crate) fn conversation_groups(conversation: Vec<serde_json::Value>) -> Vec<serde_json::Value> {
    use serde_json::{Value, json};
    let mut groups: Vec<Value> = Vec::new();
    for mut message in conversation {
        if message["kind"] == "action" {
            if let Some(last) =
                groups.last_mut().filter(|g| g["kind"] == "operations" && g["taskId"] == message["taskId"])
            {
                last["actions"].as_array_mut().unwrap().push(message);
            } else {
                let task = message["taskId"].as_str().unwrap_or_default();
                let boundary = groups.last().and_then(|g| g["_key"].as_str()).unwrap_or("start");
                let key = item_key("chat:operations", &[task, boundary]);
                groups.push(json!({"_key":key,"taskId":message["taskId"],"kind":"operations","role":"assistant","actions":[message]}));
            }
        } else if let Some(key) = row_key("chat:msg", &[], &message) {
            message["_key"] = Value::String(key);
            groups.push(message);
        }
    }
    unique_rows(groups)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_evidence_combination_preserves_observation_and_authority_gates() {
        for flags in 0..64 {
            let e = RecoveryEvidence {
                connected: flags & 1 != 0,
                hello: flags & 2 != 0,
                capabilities: flags & 4 != 0,
                fresh: flags & 8 != 0,
                review: flags & 16 != 0,
                authorized: flags & 32 != 0,
            };
            let expected = e.connected && e.hello && e.capabilities && e.fresh && !e.review && e.authorized;
            assert_eq!(e.phase() == RecoveryPhase::Actionable, expected);
        }
    }
    #[test]
    fn recovery_renders_each_wait_without_treating_human_time_as_readiness() {
        let mut e = RecoveryEvidence::default();
        assert_eq!(e.phase().id(), "reconnect");
        e.connected = true;
        assert_eq!(e.phase().id(), "hello");
        e.hello = true;
        assert_eq!(e.phase().id(), "capabilities");
        e.capabilities = true;
        assert_eq!(e.phase().id(), "observe");
        e.fresh = true;
        e.review = true;
        e.authorized = true;
        assert_eq!(e.phase().id(), "review");
        e.review = false;
        assert_eq!(e.phase().id(), "actionable");
        e.fresh = false;
        assert_eq!(e.phase().id(), "observe");
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn keys_separate_entities_lists_tasks_sessions_and_typed_ids() {
        let step = json!({"id":"step","number":1});
        let keys = [
            row_key("chat:msg", &[], &step).unwrap(),
            row_key("chat:step", &["task"], &step).unwrap(),
            row_key("chat:step", &["other-task"], &step).unwrap(),
            row_key("fleet:step", &["ios", "phone", "task"], &step).unwrap(),
            row_key("mcp:log", &["session-1"], &json!({"id":1})).unwrap(),
            row_key("mcp:log", &["session-1"], &json!({"id":2})).unwrap(),
            row_key("mcp:log", &["session-2"], &json!({"id":1})).unwrap(),
            row_key("mcp:log", &["session-1"], &json!({"id":"1"})).unwrap(),
        ];
        assert_eq!(keys.iter().collect::<std::collections::HashSet<_>>().len(), keys.len());
        assert_ne!(item_key("chat:step", &["a:b", "c"]), item_key("chat:step", &["a", "b:c"]));
        assert_ne!(item_key("chat:msg", &["%3A"]), item_key("chat:msg", &[":"]));
    }

    #[test]
    fn reorder_prepend_and_status_updates_preserve_each_entity_key_and_folded_card() {
        let message = json!({"id":"message","kind":"start","taskId":"task"});
        let first = json!({"id":"step","kind":"action","taskId":"task","number":1,"state":"pending"});
        let second = json!({"id":"step-2","kind":"action","taskId":"task","number":2});
        let third = json!({"id":"step-3","kind":"action","taskId":"task","number":3});
        let before = conversation_groups(vec![message.clone(), first.clone(), second.clone()]);
        let mut updated = first.clone();
        updated["state"] = json!("executing");
        let after = conversation_groups(vec![message, third, second, updated.clone()]);
        assert_eq!(before[1]["_key"], after[1]["_key"]);
        let keys = |group: &Value| {
            keyed_rows("chat:step", &["task"], group["actions"].as_array().unwrap().clone())
                .into_iter()
                .map(|row| (row["id"].clone(), row["_key"].clone()))
                .collect::<Vec<_>>()
        };
        let old = keys(&before[1]);
        let new = keys(&after[1]);
        for pair in old {
            assert!(new.contains(&pair));
        }
        assert_eq!(row_key("chat:step", &["task"], &first), row_key("chat:step", &["task"], &updated));
    }

    #[test]
    fn missing_or_duplicate_identity_never_becomes_a_shared_empty_key() {
        assert!(row_key("chat:step", &[""], &json!({"number":7})).is_none());
        let rows = keyed_rows(
            "chat:step",
            &["task"],
            vec![json!({}), json!({"id":"same"}), json!({"id":"same"}), json!({"number":7})],
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["_key"], "chat:step:task:number:7");
        let logs = keyed_rows("mcp:log", &["session"], vec![json!({"id":1}), json!({"id":2})]);
        assert_eq!(logs.len(), 2);
        assert_ne!(logs[0]["_key"], logs[1]["_key"]);
    }
}
