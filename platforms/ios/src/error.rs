//! What went wrong carrying out a request, with how far the input got ([`Delivery`], [`FailureStage`]) when that is
//! known: the same classification the daemon gives, so the MCP layer reports delivery the same way.

use phone_use_ios_device::DeviceError;
use phone_use_protocol::{Delivery, FailureStage, Response};

#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub message: String,
    pub failure: Option<(Delivery, FailureStage)>,
}

pub(crate) type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn action(delivery: Delivery, stage: FailureStage, message: impl std::fmt::Display) -> Self {
        Self { message: message.to_string(), failure: Some((delivery, stage)) }
    }

    pub fn preflight(message: impl std::fmt::Display) -> Self {
        Self::action(Delivery::NotSent, FailureStage::Preflight, message)
    }

    pub fn readback(message: impl std::fmt::Display) -> Self {
        Self::action(Delivery::Sent, FailureStage::Readback, message)
    }

    /// Another text, the classification kept
    pub fn with_message(self, message: String) -> Self {
        Self { message, ..self }
    }

    pub fn response(self) -> Response {
        let r = Response::error(self.message);
        match self.failure {
            Some((delivery, stage)) => r.with_failure(delivery, stage),
            None => r,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<String> for Error {
    fn from(message: String) -> Self {
        Self { message, failure: None }
    }
}

impl From<&str> for Error {
    fn from(m: &str) -> Self {
        m.to_owned().into()
    }
}

impl From<DeviceError> for Error {
    fn from(e: DeviceError) -> Self {
        e.to_string().into()
    }
}

impl From<Error> for String {
    fn from(e: Error) -> Self {
        e.message
    }
}
