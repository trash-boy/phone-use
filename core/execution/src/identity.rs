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

fn unique_anchor(nodes: &[TrackNode], index: usize) -> bool {
    nodes.get(index).is_some_and(|node| {
        if node.identifier.is_empty() {
            nodes.iter().filter(|other| other.key == node.key).count() == 1
        } else {
            nodes.iter().filter(|other| other.identifier == node.identifier).count() == 1
        }
    })
}
pub fn unique_target(nodes: &[TrackNode], index: usize) -> bool {
    let Some(node) = nodes.get(index) else {
        return false;
    };
    if !node.identifier.is_empty() || unique_anchor(nodes, index) {
        return unique_anchor(nodes, index);
    }
    // A repeated anonymous label is distinguishable only by an ordered unique adjacent anchor.
    [index.checked_sub(1), index.checked_add(1)].into_iter().flatten().any(|i| unique_anchor(nodes, i))
}

/// A fixed header still needs identity evidence; its position or label alone is insufficient.
pub fn same_row(before: &[TrackNode], after: &[TrackNode], i: usize, j: usize) -> bool {
    let Some((a, b)) = before.get(i).zip(after.get(j)) else { return false };
    if a.key != b.key || !unique_target(before, i) || !unique_target(after, j) {
        return false;
    }
    if !a.identifier.is_empty() || !b.identifier.is_empty() {
        return !a.identifier.is_empty() && a.identifier == b.identifier;
    }
    [i.checked_sub(1).zip(j.checked_sub(1)), i.checked_add(1).zip(j.checked_add(1))].into_iter().flatten().any(
        |(old, new)| {
            before.get(old).zip(after.get(new)).is_some_and(|(a, b)| {
                a.key == b.key
                    && a.identifier == b.identifier
                    && unique_anchor(before, old)
                    && unique_anchor(after, new)
            })
        },
    )
}

/// Bound short-lived association to a five-second window and at most 32 consecutive reads.
fn check_window(before: &IdentityFrame, after: &IdentityFrame) -> Result<(), ExecutionError> {
    if before.context != after.context
        || after.revision <= before.revision
        || after.revision - before.revision > 32
        || after.at < before.at
        || after.at - before.at > Duration::from_secs(5)
    {
        return Err(ExecutionError::ContextChanged);
    }
    Ok(())
}

/// Validate only the requested candidate. Other screen regions cannot veto a unique target.
pub fn associate_target(
    before: &IdentityFrame,
    after: &IdentityFrame,
    from: usize,
    to: usize,
) -> Result<Association, ExecutionError> {
    check_window(before, after)?;
    let (a, b) = before.nodes.get(from).zip(after.nodes.get(to)).ok_or(ExecutionError::ContextChanged)?;
    if !unique_target(&before.nodes, from) || !unique_target(&after.nodes, to) {
        return Err(ExecutionError::AmbiguousIdentity);
    }
    if a.key != b.key || !same_row(&before.nodes, &after.nodes, from, to) {
        return Err(ExecutionError::ContextChanged);
    }
    if before.nodes.iter().enumerate().filter(|(i, _)| same_row(&before.nodes, &after.nodes, *i, to)).count() != 1
        || after.nodes.iter().enumerate().filter(|(j, _)| same_row(&before.nodes, &after.nodes, from, *j)).count() != 1
    {
        return Err(ExecutionError::AmbiguousIdentity);
    }
    Ok(Association {
        before: from,
        after: to,
        track: TrackId { context: before.context.clone(), revision: before.revision, node: from },
    })
}

/// Best-effort frame association. Call associate_target when a particular target is required.
pub fn associate(before: &IdentityFrame, after: &IdentityFrame) -> Result<Vec<Association>, ExecutionError> {
    check_window(before, after)?;
    let mut result = Vec::new();
    let mut ambiguous = false;
    for (i, a) in before.nodes.iter().enumerate() {
        for (j, _) in after.nodes.iter().enumerate().filter(|(_, b)| a.key == b.key) {
            match associate_target(before, after, i, j) {
                Ok(track) => result.push(track),
                Err(ExecutionError::AmbiguousIdentity) => ambiguous = true,
                Err(_) => {}
            }
        }
    }
    if result.is_empty() && ambiguous {
        return Err(ExecutionError::AmbiguousIdentity);
    }
    Ok(result)
}

/// Sequence overlap must be one-to-one. A unique suffix/prefix row also identifies the cut.
/// Equal repeated rows are explicitly ambiguous, rather than silently dropped by longest-overlap.
pub fn overlap(before: &[TrackNode], after: &[TrackNode]) -> Result<usize, ExecutionError> {
    let mut matching_window = false;
    for n in (1..=before.len().min(after.len())).rev() {
        let start = before.len() - n;
        if !before[start..].iter().zip(&after[..n]).all(|(a, b)| a.key == b.key && a.identifier == b.identifier) {
            continue;
        }
        matching_window = true;
        let confident = (0..n).all(|j| {
            let i = start + j;
            let node = &before[i];
            if !unique_target(before, i) || !unique_target(after, j) {
                return false;
            }
            let repeated = before.iter().filter(|old| old.key == node.key).count() > 1
                || after.iter().filter(|new| new.key == node.key).count() > 1;
            // Unique text at a suffix/prefix boundary is enough. Repeated text needs a unique ordered pair.
            !repeated
                || (same_row(before, after, i, j)
                    && before.iter().enumerate().filter(|(old, _)| same_row(before, after, *old, j)).count() == 1
                    && after.iter().enumerate().filter(|(new, _)| same_row(before, after, i, *new)).count() == 1)
        });
        if confident {
            return Ok(n);
        }
    }
    if matching_window {
        return Err(ExecutionError::AmbiguousIdentity);
    }
    // No proven cut: reject shared indistinguishable repeats rather than counting recycled rows as new.
    for (j, node) in after.iter().enumerate() {
        if before.iter().any(|old| old.key == node.key)
            && (!unique_target(after, j)
                || before.iter().enumerate().any(|(i, old)| old.key == node.key && !unique_target(before, i)))
        {
            return Err(ExecutionError::AmbiguousIdentity);
        }
    }
    Ok(0)
}
