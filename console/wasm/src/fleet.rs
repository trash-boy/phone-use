//! Compare frame identities rather than their age: a poll can arrive long after the capture.

pub(crate) fn needs_frame(revision: Option<u64>, downloaded: Option<u64>) -> bool {
    revision.is_some_and(|r| downloaded.is_none_or(|d| r > d))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missed_poll_still_downloads_a_newer_frame_once() {
        assert!(!needs_frame(None, None));
        assert!(needs_frame(Some(1), None));
        // Even after a long outage, frame 2 is newer than the local frame 1.
        assert!(needs_frame(Some(2), Some(1)));
        assert!(!needs_frame(Some(2), Some(2)));
        assert!(!needs_frame(Some(1), Some(2)));
        // A failed download leaves the local revision unchanged and is retried.
        assert!(needs_frame(Some(2), Some(1)));
    }
}

/// Session/ready changes are card state, not device identity. The surrounding
/// authenticated component supplies the principal boundary.
pub(crate) fn device_key(device: &serde_json::Value) -> String {
    crate::continuity::item_key(
        "fleet:device",
        &[device["platform"].as_str().unwrap_or_default(), device["deviceId"].as_str().unwrap_or_default()],
    )
}

/// Preserve the user's spatial order; new devices append in snapshot order.
pub(crate) fn ordered_devices(
    previous: &[serde_json::Value],
    incoming: Vec<serde_json::Value>,
) -> Vec<serde_json::Value> {
    // Missing or duplicated physical identity is ambiguous, never an empty or
    // repeated keyed card. Wait for an unambiguous complete snapshot.
    let mut counts = std::collections::HashMap::new();
    for device in &incoming {
        *counts.entry(device_key(device)).or_insert(0) += 1;
    }
    let mut remaining: Vec<_> = incoming
        .into_iter()
        .filter(|d| d["deviceId"].as_str().is_some_and(|id| !id.is_empty()) && counts[&device_key(d)] == 1)
        .collect();
    let mut ordered = Vec::new();
    for old in previous {
        if let Some(index) = remaining.iter().position(|d| device_key(d) == device_key(old)) {
            let mut new = remaining.remove(index);
            // A late snapshot in the same session must not roll back its frame revision.
            if new["id"] == old["id"] && new["frameRevision"].as_u64() < old["frameRevision"].as_u64() {
                new["frameRevision"] = old["frameRevision"].clone();
                new["frameETag"] = old["frameETag"].clone();
                new["frameFresh"] = serde_json::Value::Bool(false);
                new["frameAgeMs"] = serde_json::Value::Null; // conservative stale, never refreshed by an old revision
            }
            ordered.push(new);
        }
    }
    ordered.extend(remaining);
    ordered
}

#[cfg(test)]
mod continuity_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn new_session_and_readiness_never_reorder_existing_devices() {
        let a = json!({"platform":"ios","deviceId":"a","id":"s1","ready":true});
        let b = json!({"platform":"ios","deviceId":"b","id":"s2"});
        // Build explicitly: session changes do not enter the device key.
        let mut next = a.clone();
        next["id"] = json!("s3");
        next["ready"] = json!(false);
        let c = json!({"platform":"ios","deviceId":"c","id":"s4"});
        let result = ordered_devices(&[a.clone(), b.clone()], vec![b.clone(), c.clone(), next.clone()]);
        assert_eq!(result, vec![next.clone(), b, c]);
        assert_eq!(device_key(&a), device_key(&next));
    }
    #[test]
    fn ambiguous_or_missing_device_identity_never_produces_duplicate_card_keys() {
        let a = json!({"platform":"ios","deviceId":"a","id":"s1"});
        let another = json!({"platform":"ios","deviceId":"a","id":"s2"});
        let b = json!({"platform":"ios","deviceId":"b","id":"s3"});
        assert_eq!(ordered_devices(&[], vec![a, another, json!({"id":"unknown"}), b.clone()]), vec![b]);
    }
    #[test]
    fn revision_never_regresses_but_a_new_session_starts_a_new_frame_epoch() {
        let old = json!({"deviceId":"a","id":"s1","frameRevision":9});
        let late = json!({"deviceId":"a","id":"s1","frameRevision":3});
        assert_eq!(ordered_devices(std::slice::from_ref(&old), vec![late])[0]["frameRevision"], 9);
        let new = json!({"deviceId":"a","id":"s2","frameRevision":1});
        assert_eq!(ordered_devices(&[old], vec![new.clone()]), vec![new]);
    }
}

/// Validate replacement snapshots before touching the previous devices, stop
/// targets, selection or epoch. Older gateways omit epoch and registration data.
pub(crate) fn valid_snapshot(value: &serde_json::Value) -> bool {
    use serde_json::Value;
    use std::collections::HashSet;
    let nonempty = |v: &Value| v.as_str().is_some_and(|s| !s.trim().is_empty());
    let Some(devices) = value["devices"].as_array() else { return false };
    let mut sessions = HashSet::new();
    let mut keys = HashSet::new();
    value.get("taskEpoch").is_none_or(nonempty)
        && value.get("registeredTasks").is_none_or(Value::is_u64)
        && devices.iter().all(|d| {
            nonempty(&d["id"])
                && nonempty(&d["deviceId"])
                && nonempty(&d["platform"])
                && sessions.insert(d["id"].as_str())
                && keys.insert(device_key(d))
                && d["ready"].is_boolean()
                && ["busy", "stale", "taskRegistered", "frameFresh"]
                    .iter()
                    .all(|k| d.get(*k).is_none_or(Value::is_boolean))
                && (d["task"].is_null() || (nonempty(&d["task"]["id"]) && nonempty(&d["task"]["state"])))
                && (d["frameRevision"].is_null() || d["frameRevision"].is_u64())
                && (d["frameETag"].is_null() || (d["frameRevision"].is_u64() && nonempty(&d["frameETag"])))
        })
}

pub(crate) fn available(device: &serde_json::Value) -> bool {
    device["ready"] == true && device["stale"] != true && device["id"].as_str().is_some_and(|id| !id.is_empty())
}

pub(crate) fn task_running(task: &serde_json::Value) -> bool {
    task.is_object() && !matches!(task["state"].as_str().unwrap_or(""), "completed" | "failed" | "stopped")
}

/// A busy phone can still accept approvals or a stop for its current task.
/// Only submission and recipient selection require an unoccupied session.
pub(crate) fn can_start_task(device: &serde_json::Value) -> bool {
    available(device)
        && device["busy"] != true
        && device["mcpActivity"]["control"].get("phase").is_none_or(|phase| phase == "ActorOwned")
        && device["taskRegistered"] != true
        && !task_running(&device["task"])
}

pub(crate) fn stop_receipt(out: &serde_json::Value, previous: &str) -> Option<(String, u64)> {
    let epoch = out["taskEpoch"].as_str()?;
    if epoch.trim().is_empty() || epoch == previous {
        return None;
    }
    Some((epoch.to_owned(), out["stopRequested"].as_u64()?))
}

pub(crate) fn selected_sessions(
    devices: &[serde_json::Value],
    selected: &std::collections::HashSet<String>,
) -> Vec<String> {
    devices
        .iter()
        .filter(|d| can_start_task(d) && selected.contains(&device_key(d)))
        .filter_map(|d| d["id"].as_str().map(str::to_owned))
        .collect()
}
pub(crate) fn needs_device_frame(device: &serde_json::Value, downloaded: Option<(&str, u64)>) -> bool {
    let downloaded = downloaded.filter(|(session, _)| device["id"].as_str() == Some(*session)).map(|(_, r)| r);
    needs_frame(device["frameRevision"].as_u64(), downloaded)
}
#[cfg(test)]
mod p2_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn p2_fleet_selection_resolves_stable_device_to_current_ready_session() {
        let old = json!({"id":"s1","deviceId":"d1","platform":"ios","ready":true});
        let selected = std::collections::HashSet::from([device_key(&old)]);
        let new = json!({"id":"s2","deviceId":"d1","platform":"ios","ready":true});
        assert_eq!(selected_sessions(std::slice::from_ref(&new), &selected), vec!["s2"]);
        let mut unavailable = new;
        unavailable["stale"] = json!(true);
        assert!(selected_sessions(std::slice::from_ref(&unavailable), &selected).is_empty());
        unavailable["stale"] = json!(false);
        unavailable["ready"] = json!(false);
        assert!(selected_sessions(&[unavailable], &selected).is_empty());
    }
    #[test]
    fn invalid_snapshots_cannot_replace_stop_targets_with_an_empty_fleet() {
        let d = json!({"id":"a", "deviceId":"phone", "platform":"ios", "ready":true});
        assert!(valid_snapshot(&json!({"devices":[]})));
        assert!(valid_snapshot(&json!({"devices":[d], "taskEpoch":"e", "registeredTasks":0})));
        for bad in [
            json!(null),
            json!({}),
            json!({"devices":null}),
            json!({"devices":[null]}),
            json!({"devices":[d,d]}),
            json!({"devices":[],"taskEpoch":null}),
            json!({"devices":[d],"registeredTasks":-1}),
        ] {
            assert!(!valid_snapshot(&bad), "{bad}");
        }
        for (key, value) in [
            ("ready", json!("yes")),
            ("busy", json!(0)),
            ("task", json!({})),
            ("deviceId", json!("")),
            ("frameETag", json!("tag-without-revision")),
        ] {
            let mut bad = d.clone();
            bad[key] = value;
            assert!(!valid_snapshot(&json!({"devices":[bad]})), "{key}");
        }
    }

    #[test]
    fn stop_all_needs_a_new_epoch_and_explicit_count() {
        for invalid in [
            json!(null),
            json!({}),
            json!({"taskEpoch":"new"}),
            json!({"stopRequested":1}),
            json!({"taskEpoch":" ","stopRequested":1}),
            json!({"taskEpoch":"old","stopRequested":1}),
            json!({"taskEpoch":"new","stopRequested":-1}),
            json!({"taskEpoch":"new","stopRequested":"0"}),
        ] {
            assert_eq!(stop_receipt(&invalid, "old"), None);
        }
        assert_eq!(stop_receipt(&json!({"taskEpoch":"new","stopRequested":0}), "old"), Some(("new".into(), 0)));
    }
    #[test]
    fn a_reserved_or_running_phone_keeps_its_controls_but_is_excluded_from_new_batches() {
        let mut device = json!({"id":"s1","deviceId":"d1","platform":"ios","ready":true,"taskRegistered":true});
        let selected = std::collections::HashSet::from([device_key(&device)]);
        assert!(available(&device));
        assert!(selected_sessions(std::slice::from_ref(&device), &selected).is_empty());
        device["taskRegistered"] = json!(false);
        device["task"] = json!({"state":"awaiting_confirmation"});
        assert!(available(&device));
        assert!(selected_sessions(std::slice::from_ref(&device), &selected).is_empty());
        device["task"]["state"] = json!("stopped");
        assert!(can_start_task(&device));
        device["busy"] = json!(true);
        assert!(available(&device));
        assert!(!can_start_task(&device));
        device["busy"] = json!(false);
        device["mcpActivity"] = json!({"control":{"phase":"HumanOwned"}});
        assert!(available(&device));
        assert!(!can_start_task(&device));
        device["mcpActivity"]["control"]["phase"] = json!("ActorOwned");
        assert_eq!(selected_sessions(&[device], &selected), vec!["s1"]);
    }
    #[test]
    fn p2_reconnected_device_keeps_old_frame_and_fetches_new_revision_epoch() {
        let device = json!({"id":"s2","deviceId":"d1","frameRevision":1});
        assert!(needs_device_frame(&device, Some(("s1", 9))));
        assert!(!needs_device_frame(&device, Some(("s2", 1))));
    }
}
