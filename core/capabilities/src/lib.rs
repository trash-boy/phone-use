//! Platform-neutral capability declarations and health snapshot freshness rules.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
pub const HEALTH_PROBE_MS: u64 = 2_000;
pub const HEALTH_TTL_MS: u64 = 10_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    #[default]
    Unknown,
    Unsupported,
    Native,
    Emulated,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    #[default]
    Unknown,
    Available,
    Degraded,
    Unavailable,
    Stale,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilitySource {
    #[default]
    Unknown,
    Backend,
    Host,
    Runtime,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct VersionRange {
    pub min: u32,
    pub max: u32,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CapabilityState {
    pub support: Support,
    pub availability: Availability,
    pub reason: Option<String>,
    pub semantics: u32,
    pub constraints: BTreeMap<String, serde_json::Value>,
    pub dependencies: Vec<String>,
    pub source: CapabilitySource,
    pub valid_for_ms: u64,
}
impl Default for CapabilityState {
    fn default() -> Self {
        Self {
            support: Support::Unknown,
            availability: Availability::Unknown,
            reason: None,
            semantics: 1,
            constraints: BTreeMap::new(),
            dependencies: Vec::new(),
            source: CapabilitySource::Unknown,
            valid_for_ms: HEALTH_TTL_MS,
        }
    }
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CapabilitySnapshot {
    pub device_epoch: u64,
    pub revision: u64,
    /// Producer wall-clock milliseconds, for display only; freshness uses local receipt time.
    pub observed_at: u64,
    pub execution_semantics: VersionRange,
    pub entries: BTreeMap<String, CapabilityState>,
}
impl CapabilitySnapshot {
    pub fn availability(&self, id: &str, age_ms: u64) -> Availability {
        self.entries.get(id).map_or(Availability::Unknown, |e| {
            if age_ms >= e.valid_for_ms { Availability::Stale } else { e.availability }
        })
    }
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HealthSnapshot {
    pub device_epoch: u64,
    pub revision: u64,
    pub transport: Availability,
    pub device: Availability,
    pub capabilities: CapabilitySnapshot,
}
impl HealthSnapshot {
    /// A connection pins its epoch; reconnect must establish a new full snapshot explicitly.
    pub fn accept_full(&mut self, incoming: Self) -> bool {
        if incoming.device_epoch != self.device_epoch
            || incoming.revision < self.revision
            || incoming.capabilities.device_epoch != incoming.device_epoch
            || incoming.capabilities.revision < self.capabilities.revision
        {
            return false;
        }
        if incoming.revision == self.revision {
            let mut business = incoming.clone();
            business.capabilities.observed_at = self.capabilities.observed_at;
            if business != *self {
                return false;
            }
        }
        *self = incoming;
        true
    }
}

#[cfg(test)]
mod heartbeat_regressions {
    use super::*;
    #[test]
    fn p0a_equal_revision_heartbeat_refreshes_time_but_rejects_mutation() {
        let mut h = HealthSnapshot::default();
        let mut next = h.clone();
        next.capabilities.observed_at = 2000;
        assert!(h.accept_full(next.clone()));
        assert_eq!(h.capabilities.observed_at, 2000);
        next.device = Availability::Available;
        assert!(!h.accept_full(next));
    }
    #[test]
    fn legacy_health_is_unknown_and_revisions_never_regress() {
        let mut health: HealthSnapshot = serde_json::from_str("{}").unwrap();
        assert_eq!(health.transport, Availability::Unknown);
        assert_eq!(health.capabilities.availability("streaming_touch", 0), Availability::Unknown);
        let mut next = health.clone();
        next.revision = 2;
        next.capabilities.revision = 2;
        assert!(health.accept_full(next.clone()));
        assert!(health.accept_full(next.clone()));
        next.revision = 1;
        assert!(!health.accept_full(next.clone()));
        next.device_epoch = 1;
        next.revision = 3;
        assert!(!health.accept_full(next));
        let entry = CapabilityState { availability: Availability::Available, ..Default::default() };
        health.capabilities.entries.insert("screenshot".into(), entry);
        assert_eq!(health.capabilities.availability("screenshot", HEALTH_TTL_MS), Availability::Stale);
    }
}
