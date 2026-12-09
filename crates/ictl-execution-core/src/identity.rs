//! Conservative, short-lived candidates. A TrackId is evidence, never an input grant.
use crate::context::ExecutionError;
use std::time::Duration;

#[derive(Clone)]
pub struct TrackNode {
    /// Only a backend identifier in this app/window/session; an empty string means unavailable.
    pub identifier: String,
    /// Role, raw type and text provenance, including parent/window information when available.
    pub key: String,
}
#[derive(Clone)]
pub struct IdentityFrame {
    pub context: String,
    pub revision: u64,
    pub at: Duration,
    pub nodes: Vec<TrackNode>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackId {
    context: String,
    revision: u64,
    node: usize,
}
pub struct Association {
    pub before: usize,
    pub after: usize,
    pub track: TrackId,
}

pub fn unique_target(nodes: &[TrackNode], index: usize) -> bool {
    nodes.get(index).is_some_and(|node| {
        nodes.iter().filter(|other| other.key == node.key).count() == 1
            && (node.identifier.is_empty()
                || nodes.iter().filter(|other| other.identifier == node.identifier).count() == 1)
    })
}

/// A fixed header still needs identity evidence; its position or label alone is insufficient.
pub fn same_row(before: &[TrackNode], after: &[TrackNode], i: usize, j: usize) -> bool {
    let Some((a, b)) = before.get(i).zip(after.get(j)) else { return false };
    if a.key != b.key || !unique_target(before, i) || !unique_target(after, j) {
        return false;
    }
    if !a.identifier.is_empty() && a.identifier == b.identifier {
        return true;
    }
    [i.checked_sub(1).zip(j.checked_sub(1)), i.checked_add(1).zip(j.checked_add(1))].into_iter().flatten().any(
        |(old, new)| {
            before
                .get(old)
                .zip(after.get(new))
                .is_some_and(|(a, b)| a.key == b.key && unique_target(before, old) && unique_target(after, new))
        },
    )
}

/// At most three consecutive observations / five seconds. No ordinal or coordinate-only match.
/// Confidence is categorical: only unique identifier or an ordered neighbouring pair qualifies.
/// We deliberately do not manufacture a calibrated probability from an unmeasured heuristic.
pub fn associate(before: &IdentityFrame, after: &IdentityFrame) -> Result<Vec<Association>, ExecutionError> {
    if before.context != after.context
        || after.revision <= before.revision
        || after.revision - before.revision > 2
        || after.at < before.at
        || after.at - before.at > Duration::from_secs(5)
    {
        return Err(ExecutionError::ContextChanged);
    }
    let mut result = Vec::new();
    for (i, a) in before.nodes.iter().enumerate() {
        let candidates: Vec<_> = after.nodes.iter().enumerate().filter(|(_, b)| a.key == b.key).collect();
        if candidates.is_empty() {
            continue;
        }
        if candidates.len() != 1 || !unique_target(&before.nodes, i) || !unique_target(&after.nodes, candidates[0].0) {
            return Err(ExecutionError::AmbiguousIdentity);
        }
        let (j, b) = candidates[0];
        let identifier = !a.identifier.is_empty() && a.identifier == b.identifier;
        let neighbour = |left: bool| {
            let old = if left { i.checked_sub(1) } else { i.checked_add(1) };
            let new = if left { j.checked_sub(1) } else { j.checked_add(1) };
            old.zip(new).is_some_and(|(old, new)| {
                before.nodes.get(old).zip(after.nodes.get(new)).is_some_and(|(a, b)| {
                    a.key == b.key && unique_target(&before.nodes, old) && unique_target(&after.nodes, new)
                })
            })
        };
        if identifier || neighbour(true) || neighbour(false) {
            result.push(Association {
                before: i,
                after: j,
                track: TrackId { context: before.context.clone(), revision: before.revision, node: i },
            });
        }
    }
    Ok(result)
}

/// Sequence overlap must be one-to-one, with a unique ID or an ordered pair as evidence.
/// Equal repeated rows are explicitly ambiguous, rather than silently dropped by longest-overlap.
pub fn overlap(before: &[TrackNode], after: &[TrackNode]) -> Result<usize, ExecutionError> {
    for (j, node) in after.iter().enumerate() {
        if let Some(i) = before.iter().position(|old| old.key == node.key)
            && (before.iter().filter(|old| old.key == node.key).count() > 1
                || after.iter().filter(|new| new.key == node.key).count() > 1
                || (!node.identifier.is_empty()
                    && (before.iter().filter(|old| old.identifier == node.identifier).count() > 1
                        || after.iter().filter(|new| new.identifier == node.identifier).count() > 1))
                || !same_row(before, after, i, j))
        {
            return Err(ExecutionError::AmbiguousIdentity);
        }
    }
    let overlap = (1..=before.len().min(after.len()))
        .rev()
        .find(|&n| before[before.len() - n..].iter().zip(&after[..n]).all(|(a, b)| a.key == b.key))
        .unwrap_or(0);
    if overlap == 1 && !same_row(before, after, before.len() - 1, 0) {
        return Err(ExecutionError::AmbiguousIdentity);
    }
    Ok(overlap)
}
