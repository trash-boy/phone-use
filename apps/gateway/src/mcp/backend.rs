//! Relay transport, platform validation and cancellation policy for the shared MCP executor.

use super::{CancellationToken, Platform, Request, Response, Session, validate_remote_request};
use phone_use_mcp::{CallCx, ToolBackend};

pub(super) struct GatewayBackend<'a> {
    pub session: &'a Session,
    pub observer: &'a crate::mcp_activity::McpObserver,
    pub cancel: CancellationToken,
}

impl GatewayBackend<'_> {
    pub fn context(&self) -> CallCx<'_> {
        CallCx { udid: None, alert_checks: self.session.device.platform == Platform::Ios }
    }
}

impl ToolBackend for GatewayBackend<'_> {
    async fn execute(&self, req: Request, _cx: &CallCx<'_>) -> Response {
        match self.session.execute_mcp_for(&req, self.cancel.clone(), self.observer).await {
            Ok(resp) => resp,
            Err(api_err) => {
                if let Some(error) = api_err.execution {
                    let mut response = Response::execution_error(*error);
                    if let Response::Error { message, .. } = &mut response {
                        *message = api_err.message;
                    }
                    response
                } else {
                    Response::error(api_err.message)
                }
            }
        }
    }

    fn validate(&self, req: &Request) -> Result<(), String> {
        validate_remote_request(req, self.session.device.platform)
    }

    async fn cancelled(&self) -> &'static str {
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => "cancelled",
            _ = self.session.cancel.cancelled() => "session closed",
        }
    }
}
