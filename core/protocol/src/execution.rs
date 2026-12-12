//! Additive execution facts. Missing legacy fields never advertise an available capability.
use crate::{Delivery, FailureStage};
pub use phone_use_capabilities::*;
use serde::{Deserialize, Serialize};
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
    fn conflicting_delivery_facts_are_unknown_in_both_wire_formats() {
        let request = crate::Request::Tap { x: 1., y: 1., count: 1 };
        for mut value in [
            serde_json::json!({"kind":"text","text":"ok","delivery":"unknown","outcome":{"delivery":"sent"}}),
            serde_json::json!({"kind":"error","message":"x","delivery":"sent","failure":{"delivery":"not_sent","stage":"reply"}}),
        ] {
            DeliveryFacts::normalize(&mut value);
            assert_eq!(value["delivery"], "unknown");
            let response: crate::Response = serde_json::from_value(value).unwrap();
            assert!(DeliveryFacts::from_response(&response).uncertain());
            assert_eq!(response.delivery(&request), Delivery::Unknown);
        }
    }

    #[test]
    fn legacy_read_error_and_envelope_have_the_same_delivery() {
        let response = crate::Response::error("Timed out");
        let facts = ExecutionResponse::new(response, &crate::Request::Status, TraceContext::default());
        assert_eq!(facts.delivery, Delivery::NotSent);
        assert_eq!(facts.error.unwrap().delivery, Delivery::NotSent);
    }

    #[test]
    fn legacy_read_receipt_requires_the_exact_old_adapter_and_no_native_failure() {
        use crate::{Request, Response};
        use serde_json::json;
        let trace = TraceContext {
            trace_id: "ab".into(),
            operation_id: "cd".into(),
            span_id: "ef".into(),
            ..Default::default()
        };
        let legacy = json!({"kind":"error","message":"timeout","operationId":"cd","trace":trace,
            "delivery":"not_sent","error":ExecutionError::legacy_error_adapter(None, trace.clone())});
        let decode = |request: &Request, value: &serde_json::Value| {
            ExecutionResponse::decode_daemon(request, &value.to_string()).unwrap()
        };
        let read = Request::Status;
        let action = Request::Tap { x: 1., y: 2., count: 1 };
        assert_eq!(decode(&read, &legacy).delivery(&read), Delivery::NotSent);
        assert_eq!(decode(&action, &legacy).delivery(&action), Delivery::Unknown);
        let mut bare = legacy.clone();
        bare.as_object_mut().unwrap().remove("delivery");
        assert_eq!(decode(&read, &bare).delivery(&read), Delivery::Unknown);
        for (pointer, replacement) in [
            ("/delivery", json!("unknown")),
            ("/error/code", json!("DELIVERY_UNKNOWN")),
            ("/error/stage", json!("send")),
            ("/error/reason", json!("contact_release_unknown")),
            ("/error/traceId", json!("01")),
        ] {
            let mut wire = legacy.clone();
            *wire.pointer_mut(pointer).unwrap() = replacement;
            assert_eq!(decode(&read, &wire).delivery(&read), Delivery::Unknown, "{wire}");
        }
        let mut native = legacy.clone();
        native["failure"] = json!({"delivery":"unknown","stage":"reply"});
        assert_eq!(decode(&read, &native).delivery(&read), Delivery::Unknown);
        let mut side = legacy;
        side["error"]["sideEffectDelivery"] = json!("unknown");
        let response = decode(&read, &side);
        assert_eq!(response.delivery(&read), Delivery::Unknown);
        assert_eq!(DeliveryFacts::from_response(&response).side_effect, Some(Delivery::Unknown));
        let explicit = decode(&read, &json!({"kind":"error","message":"timeout","delivery":"unknown"}));
        assert!(matches!(explicit, Response::Error { .. }));
        assert_eq!(explicit.delivery(&read), Delivery::Unknown);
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

/// Explicit delivery evidence from the wire, before any request-based fallback.
/// A target tap and the scrolling used to find it may have different outcomes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeliveryFacts {
    pub primary: Option<Delivery>,
    pub side_effect: Option<Delivery>,
}

impl DeliveryFacts {
    pub fn from_response(response: &crate::Response) -> Self {
        match response {
            crate::Response::Text { outcome, data, .. } => {
                let o = outcome.unwrap_or_default();
                let mut facts = Self { primary: o.delivery, side_effect: o.side_effect_delivery };
                if let Some(crate::Data::ScrollCollection { scrolls, .. }) = data
                    && !o.tapped_nothing
                {
                    facts.collect_scrolls(*scrolls);
                }
                facts
            }
            crate::Response::Error { failure, error, .. } => Self {
                primary: Self::resolve(
                    failure.map(|f| f.delivery).into_iter().chain(error.as_ref().map(|e| e.delivery)),
                ),
                side_effect: error.as_ref().and_then(|e| e.side_effect_delivery),
            },
            _ => Self::default(),
        }
    }

    // Harmony reports the unused target tap as NotSent and the actual swipes
    // as side effects. Only a scroll collection makes those swipes the input.
    // Resolve this before comparing with the envelope's whole-operation fact.
    fn collect_scrolls(&mut self, scrolls: u32) {
        let counted = if scrolls == 0 { Delivery::NotSent } else { Delivery::Sent };
        if self.primary == Some(Delivery::NotSent) && self.side_effect == Some(Delivery::Sent) {
            self.primary = Some(Delivery::Sent);
        }
        self.primary = Self::resolve([Some(counted), self.primary, self.side_effect].into_iter().flatten());
    }

    fn resolve(fields: impl Iterator<Item = Delivery>) -> Option<Delivery> {
        fields.reduce(|a, b| if a == b { a } else { Delivery::Unknown })
    }

    pub fn uncertain(self) -> bool {
        self.primary == Some(Delivery::Unknown) || self.side_effect == Some(Delivery::Unknown)
    }

    /// Old executors put evidence in `failure` / `outcome`, newer ones may
    /// include the execution envelope. Contradictory facts are never success.
    pub fn reported(value: &serde_json::Value) -> Self {
        let read = |fields: &[&serde_json::Value]| {
            Self::resolve(
                fields.iter().filter(|v| !v.is_null()).map(|v| Delivery::deserialize(*v).unwrap_or(Delivery::Unknown)),
            )
        };
        let mut facts = Self {
            primary: read(&[&value["outcome"]["delivery"]]),
            side_effect: read(&[&value["error"]["sideEffectDelivery"], &value["outcome"]["side_effect_delivery"]]),
        };
        if value["kind"] == "text"
            && value["data"]["type"] == "scroll_collection"
            && value["outcome"]["tapped_nothing"] != true
            && let Ok(scrolls) = u32::deserialize(&value["data"]["scrolls"])
        {
            facts.collect_scrolls(scrolls);
        }
        let envelope = read(&[&value["delivery"], &value["failure"]["delivery"], &value["error"]["delivery"]]);
        facts.primary = Self::resolve(facts.primary.into_iter().chain(envelope));
        facts
    }

    /// Preserve envelope-only fields through conversion to a legacy `Response`.
    /// Call on a validated response, before adapting legacy error messages.
    pub fn normalize(value: &mut serde_json::Value) {
        let facts = Self::reported(value);
        let Some(primary) = facts.primary else { return };
        let delivery = serde_json::json!(primary);
        value["delivery"] = delivery.clone();
        match value["kind"].as_str() {
            Some("text") if value["outcome"].is_null() || value["outcome"].is_object() => {
                value["outcome"]["delivery"] = delivery;
            }
            Some("error") => {
                if value["failure"].is_null() {
                    let stage = FailureStage::deserialize(&value["error"]["stage"]).unwrap_or(FailureStage::Reply);
                    value["failure"] = serde_json::json!({"delivery": primary, "stage": stage});
                } else if value["failure"].is_object() {
                    value["failure"]["delivery"] = delivery.clone();
                }
                if value["error"].is_object() {
                    value["error"]["delivery"] = delivery;
                }
            }
            _ => {}
        }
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
    /// The daemon can return either a bare response or a flattened execution envelope.
    /// Reconcile the envelope before deserializing into a Response, which drops its fields.
    pub fn decode_daemon(request: &crate::Request, line: &str) -> serde_json::Result<crate::Response> {
        let mut wire: serde_json::Value = serde_json::from_str(line)?;
        if wire.get("delivery").is_some() {
            // Old daemons wrapped a plain read failure with legacy_error_adapter(None),
            // independently of the request-aware NotSent on the envelope. Match the
            // complete generated diagnostic, never the localized response message.
            if !request.is_device_action()
                && wire["kind"] == "error"
                && wire["delivery"] == "not_sent"
                && wire.get("failure").is_none()
                && let Ok(trace) = TraceContext::deserialize(&wire["trace"])
                && wire["operationId"] == trace.operation_id
                && wire["error"] == serde_json::to_value(ExecutionError::legacy_error_adapter(None, trace))?
            {
                wire["error"]["delivery"] = wire["delivery"].clone();
            }
            DeliveryFacts::normalize(&mut wire);
        }
        serde_json::from_value(wire)
    }

    pub fn new(mut response: crate::Response, request: &crate::Request, trace: TraceContext) -> Self {
        let delivery = response.delivery(request);
        let error = if let crate::Response::Error { failure, error, .. } = &mut response {
            // Keep the generated diagnostic in sync with the envelope. In particular,
            // a legacy read-only timeout must not acquire an invented Unknown input.
            let fallback = failure.unwrap_or(crate::ActionFailure { delivery, stage: FailureStage::Reply });
            Some(
                error
                    .take()
                    .map(|e| *e)
                    .unwrap_or_else(|| ExecutionError::legacy_error_adapter(Some(fallback), trace.clone())),
            )
        } else {
            None
        };
        Self { response, operation_id: trace.operation_id.clone(), trace, delivery, error }
    }
}
