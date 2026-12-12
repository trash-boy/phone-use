use crate::{
    context::{DeliveryTracker, ExecutionContext, ExecutionError, TraceContext},
    model::{DeviceBackend, Knowledge, Snapshot, SnapshotQuality},
    selector::{MatchPurpose, rank_matches},
};
use phone_use_protocol::{Delivery, ElementSelector};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitEvidence {
    Pending,
    Appeared,
    Disappeared,
    InsufficientEvidence,
}
#[derive(Debug)]
pub struct WaitMatch {
    pub snapshot: Snapshot,
    pub index: Option<usize>,
    pub fallback: bool,
}
pub struct WaitReport {
    pub result: Result<WaitMatch, ExecutionError>,
    pub evidence: WaitEvidence,
    pub delivery: Delivery,
    pub trace: TraceContext,
    pub observations: u32,
}

pub async fn wait_for<B: DeviceBackend>(
    backend: &mut B,
    text: &str,
    present: bool,
    selector: &ElementSelector,
    cx: &ExecutionContext<'_>,
    trace: &TraceContext,
) -> WaitReport {
    let tracker = DeliveryTracker::default();
    let mut evidence = WaitEvidence::Pending;
    let mut observations = 0;
    let result = async {
        // Validate before any device I/O.
        if text.trim().is_empty()
            && selector.kind.as_deref().is_none_or(str::is_empty)
            && selector.id.as_deref().is_none_or(str::is_empty)
        {
            return Err(ExecutionError::InvalidSelector);
        }
        loop {
            cx.checkpoint()?;
            let snapshot = cx.run(backend.snapshot(cx)).await?;
            observations += 1;
            let matches = rank_matches(&snapshot, text, selector, MatchPurpose::Wait)?;
            cx.checkpoint()?;
            let index = matches.select_index(0);
            evidence = if present && index.is_some() {
                WaitEvidence::Appeared
            } else if !present
                && (snapshot.quality != SnapshotQuality::Complete
                    || snapshot.raw_node_count == 0
                    || snapshot.full_screen_cover != Knowledge::Known(false))
            {
                WaitEvidence::InsufficientEvidence
            } else if !present && index.is_none() {
                WaitEvidence::Disappeared
            } else {
                WaitEvidence::Pending
            };
            if matches!(evidence, WaitEvidence::Appeared | WaitEvidence::Disappeared) {
                return Ok(WaitMatch { snapshot, index, fallback: matches.fallback });
            }
            cx.sleep(Duration::from_millis(400)).await?;
        }
    }
    .await;
    WaitReport { result, evidence, delivery: tracker.finish(), trace: trace.clone(), observations }
}
