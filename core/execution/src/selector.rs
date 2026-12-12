use crate::{
    context::ExecutionError,
    model::{Knowledge, Snapshot, UiNode},
};
use phone_use_protocol::{ElementSelector, MatchMode};

#[derive(Clone, Copy)]
pub enum MatchPurpose {
    Tap,
    Wait,
}
#[derive(Debug)]
pub struct MatchSet {
    pub indices: Vec<usize>,
    pub fallback: bool,
}
impl MatchSet {
    pub fn select_index(&self, index: usize) -> Option<usize> {
        self.indices.get(index).copied()
    }
}

pub fn rank_matches(
    snapshot: &Snapshot,
    text: &str,
    selector: &ElementSelector,
    purpose: MatchPurpose,
) -> Result<MatchSet, ExecutionError> {
    let kind = selector.kind.as_deref().filter(|s| !s.is_empty());
    let id = selector.id.as_deref().filter(|s| !s.is_empty());
    if text.trim().is_empty() && kind.is_none() && id.is_none() {
        return Err(ExecutionError::InvalidSelector);
    }
    let eligible = |n: &UiNode| {
        if n.visible == Knowledge::Known(false) || n.covered == Knowledge::Known(true) {
            return false;
        }
        if matches!(purpose, MatchPurpose::Tap) && n.enabled == Knowledge::Known(false) {
            return false;
        }
        if matches!(purpose, MatchPurpose::Wait) && !text.is_empty() && n.editable == Knowledge::Known(true) {
            return false;
        }
        if kind.is_some_and(|k| {
            !n.raw_type.eq_ignore_ascii_case(k)
                && !n.type_aliases.iter().any(|a| a.eq_ignore_ascii_case(k))
                && !n.role.as_deref().is_some_and(|r| r.eq_ignore_ascii_case(k))
        }) {
            return false;
        }
        if id.is_some_and(|id| n.identifier.as_deref() != Some(id) && !n.identifier_aliases.iter().any(|a| a == id)) {
            return false;
        }
        true
    };
    let collect = |exact: bool| {
        let mut found: Vec<_> = snapshot
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| eligible(n))
            .filter(|(_, n)| {
                if text.is_empty() {
                    return true;
                }
                // Field provenance is preserved. Editable input text is never wait evidence.
                // Preserve legacy tap targeting; editable values never become text-wait evidence.
                let value = if matches!(purpose, MatchPurpose::Tap) || n.editable == Knowledge::Known(false) {
                    n.value.as_ref().map(|v| v.expose())
                } else {
                    None
                };
                let fields = [n.label.as_deref(), n.description.as_deref(), n.identifier.as_deref(), value];
                fields
                    .into_iter()
                    .flatten()
                    .chain(n.identifier_aliases.iter().map(String::as_str))
                    .any(|f| if exact { f == text } else { f.to_lowercase().contains(&text.to_lowercase()) })
            })
            .map(|(i, _)| i)
            .collect();
        found.sort_by_key(|i| snapshot.nodes[*i].order);
        found
    };
    if selector.mode == MatchMode::Auto {
        let exact = collect(true);
        if !exact.is_empty() {
            return Ok(MatchSet { indices: exact, fallback: false });
        }
    }
    Ok(MatchSet { indices: collect(selector.mode == MatchMode::Exact), fallback: selector.mode == MatchMode::Auto })
}
