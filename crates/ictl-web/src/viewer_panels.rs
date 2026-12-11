//! Data selection for the embedded viewer panels. Never parse localized tool text.
use serde_json::{Value, json};

pub(crate) fn app_rows(user: &Value, system: &Value) -> Vec<Value> {
    let mut seen = std::collections::HashSet::new();
    [user, system]
        .into_iter()
        .flat_map(|v| v["apps"].as_array().into_iter().flatten())
        .filter(|a| a["bundle_id"].as_str().is_some_and(|id| !id.is_empty() && seen.insert(id.to_owned())))
        .cloned()
        .collect()
}

/// Preserve the occurrence in the unfiltered list; filtering must not redirect duplicate labels.
pub(crate) fn element_rows(data: &Value) -> Vec<Value> {
    let mut counts = std::collections::HashMap::<String, usize>::new();
    data["elements"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let label = e["label"].as_str().filter(|s| !s.is_empty())?;
            let index = counts.entry(label.to_owned()).or_default();
            let mut row = e.clone();
            row["tapArgs"] = json!({"text": label, "index": *index});
            *index += 1;
            Some(row)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn system_apps_extend_user_apps_without_duplicates_or_invalid_ids() {
        let user = json!({"apps":[{"name":"User","bundle_id":"a"}]});
        let system =
            json!({"apps":[{"name":"duplicate","bundle_id":"a"},{"name":"Settings","bundle_id":"b"},{"name":"bad"}]});
        let rows = app_rows(&user, &system);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["name"], "User");
        assert_eq!(rows[1]["bundle_id"], "b");
    }
    #[test]
    fn duplicate_element_names_keep_their_original_occurrence() {
        let rows = element_rows(
            &json!({"elements":[{"label":"Save","type":"Button"},{"label":""},{"label":"Save","type":"Text"}]}),
        );
        assert_eq!(rows[0]["tapArgs"], json!({"text":"Save","index":0}));
        assert_eq!(rows[1]["tapArgs"], json!({"text":"Save","index":1}));
        assert!(element_rows(&Value::Null).is_empty());
    }
}
