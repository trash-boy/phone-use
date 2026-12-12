//! Bridge transport-neutral admission to gateway status codes and the node lifecycle.
use crate::{
    browser::BrowserController,
    error::{ApiError, Result},
};
use phone_use_scheduler::AdmissionError;
pub(crate) use phone_use_scheduler::{Admission, Control, InputIntent, TaskLease};

impl From<AdmissionError> for ApiError {
    fn from(error: AdmissionError) -> Self {
        use phone_use_protocol::ErrorCode;
        let (status, code) = match error {
            AdmissionError::Closed => (410, ErrorCode::DeviceDisconnected),
            AdmissionError::AdmissionLimit | AdmissionError::GenerationLimit => (429, ErrorCode::ControlBusy),
            AdmissionError::Owned | AdmissionError::Busy => (409, ErrorCode::ControlBusy),
            AdmissionError::Stale => (409, ErrorCode::LeaseRevoked),
            AdmissionError::ObservationRequired => (409, ErrorCode::OperationNeedsReconciliation),
        };
        Self::new(status, error.to_string()).preflight(code)
    }
}

/// A cancelled HTTP waiter must not orphan a lease partway through acquisition.
pub(crate) async fn bind_node(mut lease: TaskLease, node: BrowserController) -> Result<TaskLease> {
    tokio::spawn(async move {
        match node.task_lease(true).await {
            Ok(false) => return Err(ApiError::new(409, "Local device control is busy")),
            Err(_) => {
                node.close().await;
                return Err(ApiError::unavailable("Local device lease interrupted"));
            }
            Ok(true) => {}
        }
        let backend = node.clone();
        if let Err(error) = lease.release_after(async move {
            if !matches!(backend.task_lease(false).await, Ok(true)) {
                backend.close().await;
            }
        }) {
            node.close().await;
            return Err(error.into());
        }
        Ok(lease)
    })
    .await
    .map_err(|_| ApiError::unavailable("Local device lease interrupted"))?
}
