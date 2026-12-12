use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
    pub contract_code: Option<phone_use_protocol::ErrorCode>,
    pub execution: Option<Box<phone_use_protocol::ExecutionError>>,
}
impl ApiError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self { status, message: message.into(), contract_code: None, execution: None }
    }
    pub fn contract(error: &phone_use_mcp::contract::ToolContractError) -> Self {
        Self {
            status: 400,
            message: error.to_string(),
            contract_code: Some(error.code),
            execution: Some(Box::new(error.envelope(crate::mcp::CallTrace::capture().context.clone()))),
        }
    }
    /// Only for refusals known to precede submission. A missing or evicted
    /// receipt cannot tell us whether an earlier request reached the device.
    pub(crate) fn preflight(self, code: phone_use_protocol::ErrorCode) -> Self {
        self.with_execution(phone_use_protocol::ExecutionError::new(
            code,
            phone_use_protocol::Delivery::NotSent,
            phone_use_protocol::FailureStage::Preflight,
            crate::mcp::CallTrace::capture().context.clone(),
        ))
    }
    pub fn with_execution(mut self, error: phone_use_protocol::ExecutionError) -> Self {
        self.contract_code = Some(error.code);
        self.execution = Some(Box::new(error));
        self
    }
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(503, message)
    }
}
impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.message.fmt(f)
    }
}
impl std::error::Error for ApiError {}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut value = json!({"error":self.message});
        if let Some(code) = self.contract_code {
            value["code"] = json!(code);
        }
        if let Some(error) = self.execution {
            value["executionError"] = json!(error);
        }
        let mut response =
            (StatusCode::from_u16(self.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE), Json(value)).into_response();
        response.headers_mut().insert("cache-control", "no-store".parse().unwrap());
        response
    }
}
pub type Result<T> = std::result::Result<T, ApiError>;

pub(crate) fn recoverable_wda_error(message: &str) -> bool {
    [
        "WDA request timed out (",
        "WDA disconnected after the request was sent (",
        "WDA unavailable:",
        "WDA unavailable (",
        "WDA 请求超时（",
        "WDA 在请求发出后断开（",
        "WDA 不可用：",
        "WDA 不可用(",
    ]
    .iter()
    .any(|prefix| message.starts_with(prefix))
        || matches!(
            message,
            "Device request timeout; sent action is not retried"
                | "Device response interrupted; sent action is not retried"
                | "Device response unavailable; action result is uncertain"
                | "WDA observation unavailable"
        )
}

pub(crate) fn recoverable_observation_error(message: &str) -> bool {
    recoverable_wda_error(message) || matches!(message, "Observation unavailable" | "Screenshot unavailable")
}

/// These exact legacy preflight replies already define the task focus-recovery contract.
/// Explicit delivery facts always win; arbitrary transport/error text is never downgraded from Unknown.
pub(crate) fn typing_preflight_not_sent(result: &serde_json::Value) -> bool {
    result["kind"] == "error"
        && matches!(
            result["message"].as_str(),
            Some(
                "No keyboard on screen (no text field has focus), nothing typed; tap a text field first and check with a screenshot that the keyboard is up"
                    | "屏幕上没有键盘(没有输入框获得焦点),什么都没输;先点一下输入框,截图确认键盘出来了再输入"
            )
        )
        && (result["failure"]["delivery"] == "not_sent"
            || (result.get("failure").is_none_or(serde_json::Value::is_null)
                && result.get("error").is_none_or(serde_json::Value::is_null)))
}
pub(crate) fn normalize_legacy_typing_failure(result: &mut serde_json::Value) {
    if typing_preflight_not_sent(result) && result.get("failure").is_none_or(serde_json::Value::is_null) {
        result["failure"] = json!({"delivery":"not_sent", "stage":"preflight"});
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_observations_are_retryable_without_loosening_action_errors() {
        assert!(recoverable_observation_error("Observation unavailable"));
        assert!(recoverable_observation_error("Screenshot unavailable"));
        assert!(!recoverable_wda_error("Observation unavailable"));
        assert!(!recoverable_observation_error("Invalid native observation identity or image"));
    }

    #[test]
    fn recovery_only_accepts_known_device_transport_errors() {
        for message in [
            "WDA request timed out (it was sent): WDA request timed out",
            "WDA disconnected after the request was sent (check screen): interrupted",
            "WDA unavailable (starting)",
            "WDA 请求超时（请截图确认）：timeout",
            "WDA 在请求发出后断开（请核对）：interrupted",
            "WDA 不可用(正在启动 WDA)",
            "Device response interrupted; sent action is not retried",
            "Device request timeout; sent action is not retried",
        ] {
            assert!(recoverable_wda_error(message), "{message}");
        }
        for message in [
            "Task cancelled",
            "Observation device identity mismatch",
            "Invalid x",
            "WDA invalid element",
            "Model request timed out",
            "Native operation failed; sent actions are not retried",
        ] {
            assert!(!recoverable_wda_error(message), "{message}");
        }
    }
}
