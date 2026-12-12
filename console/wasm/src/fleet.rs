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

pub(crate) fn selected_sessions(
    devices: &[serde_json::Value],
    selected: &std::collections::HashSet<String>,
) -> Vec<String> {
    devices
        .iter()
        .filter(|d| d["ready"] == true && selected.contains(&device_key(d)))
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
        unavailable["ready"] = json!(false);
        assert!(selected_sessions(&[unavailable], &selected).is_empty());
    }
    #[test]
    fn p2_reconnected_device_keeps_old_frame_and_fetches_new_revision_epoch() {
        let device = json!({"id":"s2","deviceId":"d1","frameRevision":1});
        assert!(needs_device_frame(&device, Some(("s1", 9))));
        assert!(!needs_device_frame(&device, Some(("s2", 1))));
    }
}
