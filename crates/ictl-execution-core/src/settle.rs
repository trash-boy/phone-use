//! Evidence acquisition is capability gated. A completed request is not proof of stability.
use crate::{
    context::{ExecutionContext, ExecutionError},
    model::{DeviceBackend, Knowledge, ObservationStamp},
};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EvidenceSource {
    AxSnapshot,
    Frame,
    Screenshot,
    Tree,
}
#[derive(Debug, Clone)]
pub struct StabilityEvidence {
    pub sequence: u64,
    pub captured_at: Duration,
    pub stamp: ObservationStamp,
    pub foreground: Knowledge<String>,
    pub fingerprint: u64,
    pub reliable: bool,
    pub loading: Knowledge<bool>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unverified {
    NoCheapEvidence,
    BudgetExceeded,
    Disabled,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleStatus {
    Stable,
    Unverified(Unverified),
    TimedOut,
}
pub struct SettleReport {
    pub status: SettleStatus,
    pub samples: u32,
    pub source: Option<EvidenceSource>,
}
#[derive(Clone, Copy)]
pub struct SettlePolicy {
    budget: Duration,
    explicit: bool,
    probe_budget: Duration,
}
impl SettlePolicy {
    /// A requested observation may pay for slow captures; background automatic probes stay cheap.
    pub fn observation(max: Duration, automatic: bool) -> Self {
        Self { budget: max.min(Duration::from_secs(30)), explicit: !automatic, probe_budget: Duration::from_secs(3) }
    }
    pub fn automatic() -> Self {
        Self { budget: Duration::from_millis(400), explicit: false, probe_budget: Duration::from_millis(200) }
    }
    pub fn explicit(max: Duration) -> Self {
        Self { budget: max.min(Duration::from_secs(30)), explicit: true, probe_budget: Duration::from_millis(200) }
    }
}
fn same_context(a: &StabilityEvidence, b: &StabilityEvidence, source: EvidenceSource) -> bool {
    a.stamp.device_epoch == b.stamp.device_epoch
        && a.stamp.control_generation == b.stamp.control_generation
        && a.stamp.geometry_generation == b.stamp.geometry_generation
        && (matches!((&a.foreground, &b.foreground), (Knowledge::Known(a), Knowledge::Known(b)) if a == b)
            || (matches!(source, EvidenceSource::Screenshot | EvidenceSource::Frame)
                && a.foreground == Knowledge::Unknown
                && b.foreground == Knowledge::Unknown))
}

/// Hash decoded pixels, excluding PNG/JPEG metadata. The evidence scope is visual only.
pub fn pixel_fingerprint(width: u32, height: u32, rgba: &[u8]) -> Option<u64> {
    if width == 0 || height == 0 || (u64::from(width) * u64::from(height)).checked_mul(4)? != rgba.len() as u64 {
        return None;
    }
    let mut hash = 0xcbf29ce484222325u64;
    for byte in width.to_le_bytes().iter().chain(height.to_le_bytes().iter()).chain(rgba) {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
    }
    Some(hash)
}
pub async fn settle<B: DeviceBackend>(
    backend: &mut B,
    policy: SettlePolicy,
    parent: &ExecutionContext<'_>,
) -> Result<SettleReport, ExecutionError> {
    if policy.budget.is_zero() {
        return Ok(SettleReport { status: SettleStatus::Unverified(Unverified::Disabled), samples: 0, source: None });
    }
    parent.checkpoint()?;
    let mut sources = backend.stability_sources();
    sources.sort();
    sources.dedup();
    if sources.is_empty() {
        return Ok(SettleReport {
            status: SettleStatus::Unverified(Unverified::NoCheapEvidence),
            samples: 0,
            source: None,
        });
    }
    let cx = parent.child(policy.budget);
    let started = cx.now();
    let mut anchor: Option<(EvidenceSource, StabilityEvidence)> = None;
    let mut samples = 0;
    let mut last_source = None;
    while cx.checkpoint().is_ok() {
        let mut pause = Duration::from_millis(100);
        for &source in &sources {
            let probe = cx.child(policy.probe_budget);
            let result = probe.run(backend.stability_probe(source, &probe)).await;
            if matches!(result, Err(ExecutionError::Cancelled)) {
                return Err(ExecutionError::Cancelled);
            }
            if result.as_ref().is_err_and(|e| *e == ExecutionError::NoCheapEvidence) && sources.len() == 1 {
                return Ok(SettleReport {
                    status: SettleStatus::Unverified(Unverified::NoCheapEvidence),
                    samples,
                    source: last_source,
                });
            }
            let Ok(Some(sample)) = result else {
                anchor = None;
                continue;
            };
            // Cached pre-action frames are not observations of this action. Try another source.
            if sample.captured_at < started {
                continue;
            }
            samples += 1;
            last_source = Some(source);
            if !sample.reliable
                || sample.captured_at > cx.now()
                || (sample.loading != Knowledge::Known(false)
                    && !(matches!(source, EvidenceSource::Screenshot | EvidenceSource::Frame)
                        && sample.loading == Knowledge::Unknown))
            {
                anchor = None;
                break;
            }
            if let Some((previous_source, previous)) = &anchor {
                if *previous_source == source
                    && same_context(previous, &sample, source)
                    && sample.sequence > previous.sequence
                    && sample.captured_at > previous.captured_at
                    && sample.fingerprint == previous.fingerprint
                {
                    if sample.captured_at.saturating_sub(previous.captured_at) >= Duration::from_millis(250) {
                        return Ok(SettleReport { status: SettleStatus::Stable, samples, source: Some(source) });
                    }
                } else {
                    anchor = Some((source, sample));
                }
            } else {
                anchor = Some((source, sample));
            }
            pause = if source == EvidenceSource::Screenshot {
                Duration::from_millis(250)
            } else {
                backend.stability_poll_interval(source)
            };
            // A usable cheap source wins; do not read a tree as extra confirmation.
            break;
        }
        // Two consecutive screenshot acquisitions straddle the movement window; no four-PNG polling loop.
        if let Err(e) = cx.sleep(pause).await {
            if e == ExecutionError::Cancelled {
                return Err(e);
            }
            break;
        }
    }
    if parent.checkpoint() == Err(ExecutionError::Cancelled) {
        return Err(ExecutionError::Cancelled);
    }
    Ok(SettleReport {
        status: if policy.explicit {
            SettleStatus::TimedOut
        } else {
            SettleStatus::Unverified(Unverified::BudgetExceeded)
        },
        samples,
        source: last_source,
    })
}
