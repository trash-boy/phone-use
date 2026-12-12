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

/// First changelog item, rendered as plain text, bounded even for malformed metadata.
pub(crate) fn update_excerpt(markdown: &str) -> String {
    let line = markdown
        .lines()
        .map(str::trim)
        .find(|s| !s.is_empty() && !s.starts_with(['#']) && !s.starts_with("---") && !s.starts_with("<!--"))
        .unwrap_or_default();
    let line =
        line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")).or_else(|| line.strip_prefix("+ ")).unwrap_or(line);
    let line = if let Some((number, rest)) = line.split_once(['.', ')']) {
        if !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()) { rest.trim_start() } else { line }
    } else {
        line
    };
    let mut text = line.replace("**", "").replace("__", "").replace('`', "");
    while let Some(start) = text.find('[') {
        let Some((label, tail)) = text[start + 1..].split_once("](") else { break };
        let Some(end) = tail.find(')') else { break };
        let end = start + 1 + label.len() + 2 + end + 1;
        let label = label.to_owned();
        let start = if start > 0 && text.as_bytes()[start - 1] == b'!' { start - 1 } else { start };
        text.replace_range(start..end, &label);
    }
    text.chars().take(600).collect()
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
    #[test]
    fn update_notes_are_a_bounded_plain_text_excerpt() {
        assert_eq!(
            update_excerpt("# Release\n\n---\n<!-- note -->\n- **Fix** [`input`](https://example.com)"),
            "Fix input"
        );
        assert_eq!(update_excerpt("1. __中文__ `text`"), "中文 text");
        assert_eq!(update_excerpt("# Only a header"), "");
        assert_eq!(update_excerpt(&"x".repeat(1000)).len(), 600);
    }
}
