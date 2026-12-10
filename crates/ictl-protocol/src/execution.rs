//! Additive execution facts. Missing legacy fields never advertise an available capability.
use crate::{Delivery, FailureStage};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
pub const HEALTH_PROBE_MS: u64 = 2_000;
pub const HEALTH_TTL_MS: u64 = 10_000;
pub const TRACE_CONTEXT: &str = "trace";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TraceContext {
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub operation_id: String,
    pub task_id: Option<String>,
    pub step_id: Option<String>,
}

impl TraceContext {
    /// Trace metadata is diagnostic, never a place to carry arbitrary caller content.
    pub fn is_valid(&self) -> bool {
        let id = |s: &str| !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
        id(&self.trace_id)
            && id(&self.span_id)
            && id(&self.operation_id)
            && self.parent_span_id.as_deref().is_none_or(id)
    }
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidArgument,
    UnsupportedParameter,
    UnsupportedCapability,
    CapabilityUnavailable,
    CapabilityStale,
    ObservationStale,
    GeometryChanged,
    ContextChanged,
    ControlBusy,
    LeaseRevoked,
    HumanTakeoverPending,
    DeviceDisconnected,
    WdaUnreachable,
    WdaStalled,
    WaitTimeout,
    InsufficientObservation,
    TargetNotFound,
    TargetCovered,
    FieldMismatch,
    FieldUnreadable,
    SubmitNotVerified,
    Cancelled,
    DeadlineExceeded,
    DeliveryUnknown,
    OperationNeedsReconciliation,
    OperationIdConflict,
    OperationExpired,
    StoreUnavailable,
    AppleAuthRequired,
    AppleChallengeExpired,
    CredentialGenerationChanged,
    Internal,
}
impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidArgument => "INVALID_ARGUMENT",
            Self::UnsupportedParameter => "UNSUPPORTED_PARAMETER",
            Self::UnsupportedCapability => "UNSUPPORTED_CAPABILITY",
            Self::CapabilityUnavailable => "CAPABILITY_UNAVAILABLE",
            Self::CapabilityStale => "CAPABILITY_STALE",
            Self::ObservationStale => "OBSERVATION_STALE",
            Self::GeometryChanged => "GEOMETRY_CHANGED",
            Self::ContextChanged => "CONTEXT_CHANGED",
            Self::ControlBusy => "CONTROL_BUSY",
            Self::LeaseRevoked => "LEASE_REVOKED",
            Self::HumanTakeoverPending => "HUMAN_TAKEOVER_PENDING",
            Self::DeviceDisconnected => "DEVICE_DISCONNECTED",
            Self::WdaUnreachable => "WDA_UNREACHABLE",
            Self::WdaStalled => "WDA_STALLED",
            Self::WaitTimeout => "WAIT_TIMEOUT",
            Self::InsufficientObservation => "INSUFFICIENT_OBSERVATION",
            Self::TargetNotFound => "TARGET_NOT_FOUND",
            Self::TargetCovered => "TARGET_COVERED",
            Self::FieldMismatch => "FIELD_MISMATCH",
            Self::FieldUnreadable => "FIELD_UNREADABLE",
            Self::SubmitNotVerified => "SUBMIT_NOT_VERIFIED",
            Self::Cancelled => "CANCELLED",
            Self::DeadlineExceeded => "DEADLINE_EXCEEDED",
            Self::DeliveryUnknown => "DELIVERY_UNKNOWN",
            Self::OperationNeedsReconciliation => "OPERATION_NEEDS_RECONCILIATION",
            Self::OperationIdConflict => "OPERATION_ID_CONFLICT",
            Self::OperationExpired => "OPERATION_EXPIRED",
            Self::StoreUnavailable => "STORE_UNAVAILABLE",
            Self::AppleAuthRequired => "APPLE_AUTH_REQUIRED",
            Self::AppleChallengeExpired => "APPLE_CHALLENGE_EXPIRED",
            Self::CredentialGenerationChanged => "CREDENTIAL_GENERATION_CHANGED",
            Self::Internal => "INTERNAL",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryClass {
    FixArguments,
    Unsupported,
    RefreshObservation,
    WaitForCapability,
    RestoreTransport,
    NeedsHuman,
    Reconcile,
    Cancelled,
    Internal,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionError {
    pub code: ErrorCode,
    pub message: String,
    pub retryable: bool,
    pub recovery: RecoveryClass,
    pub delivery: Delivery,
    pub stage: FailureStage,
    pub operation_id: String,
    pub trace_id: String,
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side_effect_delivery: Option<Delivery>,
}
impl ExecutionError {
    /// Fixed diagnostics only. Recovery never grants permission to replay an input.
    pub fn new(code: ErrorCode, delivery: Delivery, stage: FailureStage, trace: TraceContext) -> Self {
        let recovery = match code {
            ErrorCode::InvalidArgument | ErrorCode::OperationIdConflict => RecoveryClass::FixArguments,
            ErrorCode::UnsupportedParameter | ErrorCode::UnsupportedCapability => RecoveryClass::Unsupported,
            ErrorCode::CapabilityUnavailable | ErrorCode::CapabilityStale => RecoveryClass::WaitForCapability,
            ErrorCode::DeviceDisconnected | ErrorCode::WdaUnreachable | ErrorCode::WdaStalled => {
                RecoveryClass::RestoreTransport
            }
            ErrorCode::Cancelled | ErrorCode::DeadlineExceeded => RecoveryClass::Cancelled,
            ErrorCode::ControlBusy
            | ErrorCode::LeaseRevoked
            | ErrorCode::HumanTakeoverPending
            | ErrorCode::AppleAuthRequired
            | ErrorCode::AppleChallengeExpired
            | ErrorCode::CredentialGenerationChanged
            | ErrorCode::FieldUnreadable => RecoveryClass::NeedsHuman,
            ErrorCode::Internal | ErrorCode::StoreUnavailable => RecoveryClass::Internal,
            ErrorCode::DeliveryUnknown | ErrorCode::OperationNeedsReconciliation | ErrorCode::OperationExpired => {
                RecoveryClass::Reconcile
            }
            _ => RecoveryClass::RefreshObservation,
        };
        Self {
            code,
            message: code.as_str().into(),
            retryable: false,
            recovery,
            delivery,
            stage,
            operation_id: trace.operation_id,
            trace_id: trace.trace_id,
            reason: None,
            side_effect_delivery: None,
        }
    }
    /// Legacy messages are intentionally not copied or guessed from free text.
    pub fn legacy_error_adapter(failure: Option<crate::ActionFailure>, trace: TraceContext) -> Self {
        let failure =
            failure.unwrap_or(crate::ActionFailure { delivery: Delivery::Unknown, stage: FailureStage::Reply });
        Self::new(ErrorCode::OperationNeedsReconciliation, failure.delivery, failure.stage, trace)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
    #[test]
    fn stable_errors_survive_native_envelope_without_duplicate_keys() {
        let trace = TraceContext {
            trace_id: "a".repeat(32),
            span_id: "b".repeat(32),
            operation_id: "c".repeat(32),
            ..Default::default()
        };
        let error =
            ExecutionError::new(ErrorCode::CapabilityStale, Delivery::NotSent, FailureStage::Preflight, trace.clone());
        let response = crate::Response::execution_error(error.clone());
        let envelope = ExecutionResponse::new(response, &crate::Request::Status, trace);
        let wire = serde_json::to_string(&envelope).unwrap();
        assert_eq!(wire.matches("\"error\":").count(), 1, "{wire}");
        let native: crate::Response = serde_json::from_str(&wire).unwrap();
        assert!(matches!(native, crate::Response::Error { error: Some(e), .. } if *e == error));
        assert!(serde_json::from_str::<crate::Response>(r#"{"kind":"error","message":"legacy"}"#).is_ok());
        let legacy: ExecutionResponse = serde_json::from_str(r#"{"kind":"error","message":"legacy"}"#).unwrap();
        assert_eq!(legacy.delivery, Delivery::Unknown);
        assert!(legacy.operation_id.is_empty());
    }

    #[test]
    fn unknown_delivery_never_grants_retry_and_envelope_has_no_sdk_content() {
        let error = ExecutionError::legacy_error_adapter(None, TraceContext::default());
        assert_eq!(error.delivery, Delivery::Unknown);
        assert!(!error.retryable);
        assert_eq!(error.recovery, RecoveryClass::Reconcile);
        assert_eq!(serde_json::to_value(error).unwrap()["code"], "OPERATION_NEEDS_RECONCILIATION");
    }
}

/// Additive native wire envelope; old Request/Response readers ignore these fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionResponse {
    #[serde(flatten)]
    pub response: crate::Response,
    #[serde(default)]
    pub operation_id: String,
    #[serde(default)]
    pub trace: TraceContext,
    #[serde(default = "unknown_delivery")]
    pub delivery: Delivery,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ExecutionError>,
}
fn unknown_delivery() -> Delivery {
    Delivery::Unknown
}
impl ExecutionResponse {
    pub fn new(mut response: crate::Response, request: &crate::Request, trace: TraceContext) -> Self {
        let delivery = response.delivery(request);
        let error = if let crate::Response::Error { failure, error, .. } = &mut response {
            Some(
                error
                    .take()
                    .map(|e| *e)
                    .unwrap_or_else(|| ExecutionError::legacy_error_adapter(*failure, trace.clone())),
            )
        } else {
            None
        };
        Self { response, operation_id: trace.operation_id.clone(), trace, delivery, error }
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
}
