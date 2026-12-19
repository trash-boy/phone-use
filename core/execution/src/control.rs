//! The control authority shared by admission, send reservation and handoff.
//! A reservation covers the executor through its stopped receipt, not the lifetime of an HTTP waiter.
use crate::context::{CancelHandle, ExecutionError};
pub use crate::gesture::ContactRelease;
use phone_use_protocol::Delivery;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Actor,
    Human,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ControlPhase {
    #[default]
    ActorOwned,
    Quiescing,
    HumanOwned,
    Reobserving,
    NeedsReconciliation,
    Closed,
}
#[derive(Clone, Copy, Debug)]
pub struct ControlSnapshot {
    pub phase: ControlPhase,
    pub generation: u64,
    pub in_flight: usize,
}
#[derive(Default)]
struct State {
    phase: ControlPhase,
    generation: u64,
    in_flight: usize,
    unknown: bool,
    human_takeover: bool,
    reconcile_on_observation: bool,
    contact: bool,
    revoked: CancelHandle,
}
#[derive(Clone, Default)]
pub struct ControlFence(Arc<Mutex<State>>);
/// Host-created; never parsed from client JSON. The holder and generation cannot be refreshed in a queue.
#[derive(Clone)]
pub struct ControlLease {
    fence: ControlFence,
    generation: u64,
    owner: Owner,
    revoked: CancelHandle,
}
/// No async Drop: an abandoned executor is Unknown, never a stopped confirmation.
pub struct InFlight {
    fence: ControlFence,
    finished: bool,
    exclusive: bool,
}
/// Captured before a trusted fresh read. Reads begun before an Unknown receipt cannot reconcile it.
pub struct ControlObservation {
    fence: ControlFence,
    generation: u64,
    revoked: CancelHandle,
}
impl State {
    fn advance(&mut self) -> Result<(), ExecutionError> {
        self.generation = self.generation.checked_add(1).ok_or(ExecutionError::ContextChanged)?;
        self.revoked.cancel();
        self.revoked = CancelHandle::default();
        Ok(())
    }
    fn settle(&mut self) {
        if self.phase == ControlPhase::Closed {
            return;
        }
        if self.unknown {
            self.phase = ControlPhase::NeedsReconciliation;
        } else if self.phase == ControlPhase::Quiescing && self.in_flight == 0 && !self.contact {
            self.phase = ControlPhase::HumanOwned;
        }
    }
    fn owns(&self, owner: Owner) -> bool {
        matches!(
            (self.phase, owner),
            (ControlPhase::ActorOwned, Owner::Actor) | (ControlPhase::HumanOwned, Owner::Human)
        )
    }
}
impl ControlFence {
    pub fn snapshot(&self) -> ControlSnapshot {
        let s = self.0.lock().unwrap();
        ControlSnapshot { phase: s.phase, generation: s.generation, in_flight: s.in_flight }
    }
    pub fn lease(&self, owner: Owner) -> Result<ControlLease, ExecutionError> {
        let s = self.0.lock().unwrap();
        if !s.owns(owner) {
            return Err(ExecutionError::ContextChanged);
        }
        Ok(ControlLease { fence: self.clone(), generation: s.generation, owner, revoked: s.revoked.clone() })
    }
    /// One linearization point with revocation; no lock is held over transport I/O.
    pub fn start(&self, lease: &ControlLease) -> Result<InFlight, ExecutionError> {
        self.start_continuation(lease, false)
    }
    pub fn start_continuation(&self, lease: &ControlLease, contact_sample: bool) -> Result<InFlight, ExecutionError> {
        let mut s = self.0.lock().unwrap();
        if !Arc::ptr_eq(&self.0, &lease.fence.0)
            || s.generation != lease.generation
            || lease.revoked.is_cancelled()
            || !s.owns(lease.owner)
            || (s.contact && !contact_sample)
        {
            return Err(ExecutionError::ContextChanged);
        }
        s.in_flight = s.in_flight.checked_add(1).ok_or(ExecutionError::ContextChanged)?;
        Ok(InFlight { fence: self.clone(), finished: false, exclusive: false })
    }
    /// An opaque raw bridge cannot share a device or provide per-command/contact receipts.
    pub fn start_exclusive(&self, lease: &ControlLease) -> Result<InFlight, ExecutionError> {
        let mut s = self.0.lock().unwrap();
        if !Arc::ptr_eq(&self.0, &lease.fence.0)
            || s.generation != lease.generation
            || lease.revoked.is_cancelled()
            || !s.owns(lease.owner)
            || s.in_flight != 0
            || s.contact
        {
            return Err(ExecutionError::ContextChanged);
        }
        s.contact = true;
        s.in_flight = 1;
        Ok(InFlight { fence: self.clone(), finished: false, exclusive: true })
    }
    pub fn request_takeover(&self) -> Result<(), ExecutionError> {
        let mut s = self.0.lock().unwrap();
        if !matches!(s.phase, ControlPhase::ActorOwned | ControlPhase::Reobserving) {
            return Err(ExecutionError::ContextChanged);
        }
        s.advance()?;
        s.human_takeover = true;
        s.phase = ControlPhase::Quiescing;
        s.settle();
        Ok(())
    }
    pub fn return_control(&self) -> Result<(), ExecutionError> {
        let mut s = self.0.lock().unwrap();
        if !matches!(s.phase, ControlPhase::HumanOwned | ControlPhase::Quiescing)
            || s.in_flight != 0
            || s.contact
            || s.unknown
        {
            return Err(ExecutionError::ContextChanged);
        }
        s.advance()?;
        s.human_takeover = false;
        s.phase = ControlPhase::Reobserving;
        Ok(())
    }
    /// Only trusted approval code may call this after checking executor stopped AND old contacts released.
    /// Actor recovery still requires a new observation; a pending takeover returns to HumanOwned.
    /// This never retries unknown business input.
    pub fn reconcile(&self, generation: u64) -> Result<(), ExecutionError> {
        let mut s = self.0.lock().unwrap();
        if s.phase != ControlPhase::NeedsReconciliation || s.generation != generation || s.in_flight != 0 {
            return Err(ExecutionError::ContextChanged);
        }
        s.advance()?;
        s.unknown = false;
        s.contact = false;
        s.phase = if s.human_takeover { ControlPhase::HumanOwned } else { ControlPhase::Reobserving };
        Ok(())
    }
    pub fn observed(&self, generation: u64) -> bool {
        self.mark_observed(generation, None)
    }
    pub fn observation(&self) -> ControlObservation {
        let s = self.0.lock().unwrap();
        ControlObservation { fence: self.clone(), generation: s.generation, revoked: s.revoked.clone() }
    }
    fn mark_observed(&self, generation: u64, read: Option<&CancelHandle>) -> bool {
        let mut s = self.0.lock().unwrap();
        if (s.phase == ControlPhase::Reobserving
            || (s.phase == ControlPhase::NeedsReconciliation && s.reconcile_on_observation && read.is_some()))
            && read.is_none_or(|read| !read.is_cancelled())
            && s.generation == generation
            && s.in_flight == 0
            && !s.contact
        {
            s.unknown = false;
            s.reconcile_on_observation = false;
            s.phase = ControlPhase::ActorOwned;
            true
        } else {
            false
        }
    }
    /// Backend identity was lost. Keep holder/generation, retire every input grant and old observation.
    /// A returned executor plus fresh evidence can reconcile; a held contact still needs explicit cleanup.
    pub fn backend_lost(&self) {
        let mut s = self.0.lock().unwrap();
        if s.phase == ControlPhase::Closed {
            return;
        }
        s.revoked.cancel();
        s.revoked = CancelHandle::default();
        if s.in_flight > 0 || s.unknown || s.contact {
            if !s.unknown {
                s.reconcile_on_observation = s.phase == ControlPhase::ActorOwned;
            }
            s.unknown = true;
            s.settle();
        } else if matches!(s.phase, ControlPhase::ActorOwned | ControlPhase::Reobserving) {
            s.phase = ControlPhase::Reobserving;
        } else {
            s.unknown = true;
            s.reconcile_on_observation = false;
            s.settle();
        }
    }
    /// Stops a task/owner without granting anyone else an uncertain executor.
    pub fn revoke(&self) {
        let mut s = self.0.lock().unwrap();
        if s.phase == ControlPhase::Closed {
            return;
        }
        if s.advance().is_err() {
            s.phase = ControlPhase::Closed;
            return;
        }
        s.reconcile_on_observation = false;
        if s.human_takeover {
            s.settle();
        } else if s.in_flight > 0 || s.contact || s.unknown {
            s.phase = ControlPhase::NeedsReconciliation;
        } else if s.phase == ControlPhase::ActorOwned {
            s.phase = ControlPhase::Reobserving;
        }
    }
    /// A narrow old-contact cleanup reservation, never a grant for ordinary input.
    pub fn cleanup_contact(&self) -> Result<InFlight, ExecutionError> {
        let mut s = self.0.lock().unwrap();
        if !s.contact || s.in_flight != 0 || s.phase == ControlPhase::Closed {
            return Err(ExecutionError::ContextChanged);
        }
        s.in_flight = 1;
        Ok(InFlight { fence: self.clone(), finished: false, exclusive: false })
    }
    pub fn contact_held(&self) -> bool {
        self.0.lock().unwrap().contact
    }
    pub fn close(&self) {
        let mut s = self.0.lock().unwrap();
        s.revoked.cancel();
        s.phase = ControlPhase::Closed;
    }
}
impl ControlObservation {
    /// Call only after validating fresh evidence and device identity; never for cached previews or readiness.
    pub fn observed(self) -> bool {
        self.fence.mark_observed(self.generation, Some(&self.revoked))
    }
}
impl ControlLease {
    /// Holder identity survives a same-generation write barrier. This grants no input permission.
    pub fn current(&self) -> bool {
        let s = self.fence.0.lock().unwrap();
        s.generation == self.generation && s.phase != ControlPhase::Closed
    }
    pub fn check(&self) -> Result<(), ExecutionError> {
        let s = self.fence.0.lock().unwrap();
        if s.generation == self.generation && s.owns(self.owner) && !self.revoked.is_cancelled() {
            Ok(())
        } else {
            Err(ExecutionError::ContextChanged)
        }
    }
    pub fn cancellation(&self) -> CancelHandle {
        self.revoked.clone()
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn owner(&self) -> Owner {
        self.owner
    }
}
impl InFlight {
    pub fn finish(mut self, delivery: Delivery, release: ContactRelease) {
        let mut s = self.fence.0.lock().unwrap();
        s.in_flight -= 1;
        if delivery == Delivery::Unknown || matches!(release, ContactRelease::Unknown | ContactRelease::Unreported) {
            if !s.unknown {
                // The executor returned, but the action outcome is uncertain. A fresh, validated
                // observation may reconcile it without revoking the same holder's identity.
                s.reconcile_on_observation = s.phase == ControlPhase::ActorOwned;
            }
            s.unknown = true;
            // Retire every queued input grant permanently, even if observation later clears the barrier.
            s.revoked.cancel();
            s.revoked = CancelHandle::default();
        }
        if release == ContactRelease::Released || (self.exclusive && release == ContactRelease::NotNeeded) {
            s.contact = false;
        }
        if release == ContactRelease::Held {
            s.contact = true;
        }
        if release == ContactRelease::Unknown {
            // Even the first Down may have reached the device. Pixels are not release proof.
            s.contact = true;
            s.reconcile_on_observation = false;
        }
        s.settle();
        self.finished = true;
    }
}
impl Drop for InFlight {
    fn drop(&mut self) {
        if !self.finished {
            let mut s = self.fence.0.lock().unwrap();
            s.in_flight -= 1;
            s.unknown = true;
            s.reconcile_on_observation = false;
            s.revoked.cancel();
            s.revoked = CancelHandle::default();
            s.settle();
        }
    }
}
#[cfg(test)]
#[path = "control_tests.rs"]
mod tests;

/// Conservative stopped facts for the existing finite executor contract. Error text is never release proof.
pub fn response_facts(
    req: &phone_use_protocol::Request,
    response: &phone_use_protocol::Response,
) -> (Delivery, ContactRelease) {
    use phone_use_protocol::{DeliveryFacts, Request, Response, TouchPhase};
    let facts = DeliveryFacts::from_response(response);
    match response {
        Response::Error { error, .. } => {
            let mut delivery = crate::context::DeliveryTracker::default();
            delivery.record(response.delivery(req));
            if let Some(side) = facts.side_effect {
                delivery.record(side);
            }
            let delivery = delivery.finish();
            let release = if error.as_ref().and_then(|e| e.reason.as_deref()) == Some(CONTACT_RELEASE_UNKNOWN) {
                ContactRelease::Unknown
            } else if delivery == Delivery::Sent
                && error.as_ref().and_then(|e| e.reason.as_deref()) == Some(CONTACT_RELEASED)
            {
                ContactRelease::Released
            } else if delivery == Delivery::NotSent {
                ContactRelease::NotNeeded
            } else if matches!(req, Request::Touch { .. }) {
                ContactRelease::Unknown
            } else {
                ContactRelease::Unreported
            };
            (delivery, release)
        }
        // A text reply need not acknowledge the requested input. In particular,
        // a missed tap can still have an unconfirmed scroll side effect.
        Response::Text { .. } if facts.uncertain() => {
            let release =
                if matches!(req, Request::Touch { .. }) { ContactRelease::Unknown } else { ContactRelease::Unreported };
            (Delivery::Unknown, release)
        }
        Response::Text { .. }
            if facts.primary == Some(Delivery::NotSent) && facts.side_effect != Some(Delivery::Sent) =>
        {
            (Delivery::NotSent, ContactRelease::NotNeeded)
        }
        _ if matches!(req, Request::Touch { phase: TouchPhase::Down | TouchPhase::Move, .. }) => {
            (Delivery::Sent, ContactRelease::Held)
        }
        _ => (Delivery::Sent, ContactRelease::Released),
    }
}

pub const CONTACT_RELEASED: &str = "contact_released";

pub const CONTACT_RELEASE_UNKNOWN: &str = "contact_release_unknown";

/// Attach explicit stopped/released receipt to a readback failure after completed input.
/// Call only when the mechanism has confirmed all contacts released.
pub fn released_response(mut response: phone_use_protocol::Response) -> phone_use_protocol::Response {
    use phone_use_protocol::{ErrorCode, ExecutionError, FailureStage, Response, TraceContext};
    if let Response::Error { error, failure: Some(failure), .. } = &mut response
        && failure.delivery == Delivery::Sent
        && failure.stage == FailureStage::Readback
    {
        let e = error.get_or_insert_with(|| {
            Box::new(ExecutionError::new(
                ErrorCode::InsufficientObservation,
                Delivery::Sent,
                FailureStage::Readback,
                TraceContext::default(),
            ))
        });
        e.reason = Some(CONTACT_RELEASED.into());
    }
    response
}

/// Carry a backend's explicit release failure through existing error metadata. This is set only
/// by migrated mechanisms, never inferred from error prose or ordinary business outcome Unknown.
pub fn release_unknown_response(mut response: phone_use_protocol::Response) -> phone_use_protocol::Response {
    use phone_use_protocol::{ErrorCode, ExecutionError, FailureStage, Response, TraceContext};
    if let Response::Error { error, failure, .. } = &mut response {
        let e = error.get_or_insert_with(|| {
            Box::new(ExecutionError::new(
                ErrorCode::OperationNeedsReconciliation,
                failure.map_or(Delivery::Unknown, |f| f.delivery),
                failure.map_or(FailureStage::Reply, |f| f.stage),
                TraceContext::default(),
            ))
        });
        e.reason = Some(CONTACT_RELEASE_UNKNOWN.into());
    }
    response
}

/// Per-executor projection of a host grant, carried through queues rather than reconstructed at dispatch.
/// Remote grants remain in flight at the authority until the executor replies; cancellation revokes the projection.
#[derive(Clone)]
pub struct InputScope {
    identity: Arc<()>,
    lease: Option<ControlLease>,
    cancel: CancelHandle,
    writable: bool,
}
tokio::task_local! { static INPUT_SCOPE: InputScope; }
impl InputScope {
    pub fn local(lease: ControlLease) -> Self {
        Self { identity: Arc::new(()), cancel: lease.cancellation(), lease: Some(lease), writable: true }
    }
    pub fn read_only() -> Self {
        Self { identity: Arc::new(()), lease: None, cancel: CancelHandle::default(), writable: false }
    }
    pub fn remote(cancel: CancelHandle, writable: bool) -> Self {
        Self { identity: Arc::new(()), lease: None, cancel, writable }
    }
    pub async fn run<T>(&self, work: impl std::future::Future<Output = T>) -> T {
        INPUT_SCOPE.scope(self.clone(), work).await
    }
    pub(crate) fn same_cleanup_scope(captured: Option<&Self>) -> bool {
        match (captured, Self::current()) {
            (None, None) => true,
            (Some(old), Some(current)) => {
                old.writable && current.writable && Arc::ptr_eq(&old.identity, &current.identity)
            }
            _ => false,
        }
    }
    pub fn current() -> Option<Self> {
        INPUT_SCOPE.try_with(Clone::clone).ok()
    }
    pub fn revoked(&self) -> bool {
        self.cancel.is_cancelled() || self.lease.as_ref().is_some_and(|lease| lease.check().is_err())
    }
    pub(crate) fn generation(&self) -> Option<u64> {
        self.lease.as_ref().map(ControlLease::generation)
    }
    pub fn check(&self) -> Result<(), ExecutionError> {
        if !self.writable || self.cancel.is_cancelled() {
            return Err(ExecutionError::ContextChanged);
        }
        if let Some(lease) = &self.lease {
            lease.check()?;
        }
        Ok(())
    }
}
tokio::task_local! { static CLEANUP_SCOPE: Option<String>; }
pub async fn cleanup_scope<T>(
    permit: crate::gesture::CleanupPermit,
    work: impl std::future::Future<Output = T>,
) -> Result<T, ExecutionError> {
    // Consume the unforgeable permit and bind the exception to this old contact's exact Up command.
    let point = permit.point();
    if !permit.validate() {
        return Err(ExecutionError::ContextChanged);
    }
    let command = Some(format!("input motionevent UP {:.0} {:.0} 2>&1", point.0, point.1));
    Ok(CLEANUP_SCOPE.scope(command, work).await)
}
// A WebUSB task can lose visual evidence while an executor prepares its first
// write. Check at that boundary, then latch the decision for the whole gesture.
// A screen change caused by Down must not interrupt its matching Up.
#[cfg(any(target_arch = "wasm32", test))]
tokio::task_local! {
    static FIRST_INPUT: (std::cell::OnceCell<bool>, Box<dyn Fn() -> bool>);
}
#[cfg(any(target_arch = "wasm32", test))]
pub async fn with_input_preflight<T>(
    check: impl Fn() -> bool + 'static,
    work: impl std::future::Future<Output = T>,
) -> T {
    FIRST_INPUT.scope((Default::default(), Box::new(check)), work).await
}
/// Check after connection preparation and immediately before ordinary raw input.
pub fn input_boundary() -> std::io::Result<()> {
    if CLEANUP_SCOPE.try_with(|_| ()).is_ok() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Cleanup allows only the old contact's Up",
        ));
    }
    INPUT_SCOPE
        .try_with(InputScope::check)
        .unwrap_or(Ok(()))
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))?;
    #[cfg(any(target_arch = "wasm32", test))]
    if !FIRST_INPUT.try_with(|(decision, check)| *decision.get_or_init(check)).unwrap_or(true) {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, ExecutionError::ContextChanged));
    }
    Ok(())
}
/// Only the canonical Up for the consumed permit may cross a revoked ordinary shell boundary.
pub fn shell_input_boundary(command: &str) -> std::io::Result<()> {
    if let Ok(valid) = CLEANUP_SCOPE.try_with(|expected| expected.as_deref() == Some(command)) {
        return if valid {
            Ok(())
        } else {
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "Invalid contact cleanup command"))
        };
    }
    input_boundary()
}

/// Input-producing shell programs used by the Android/HDC adapters. Read-only probes stay available.
pub fn shell_changes_device(command: &str) -> bool {
    [
        "input ",
        "wm dismiss-keyguard",
        "am start ",
        "am force-stop ",
        "am broadcast ",
        "monkey ",
        "ime ",
        "uitest uiInput ",
        "aa start ",
        "aa force-stop ",
    ]
    .iter()
    .any(|prefix| command.starts_with(prefix))
}
