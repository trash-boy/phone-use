use std::{
    fmt,
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
    time::Duration,
};

use futures_util::{
    future::{Either, poll_fn, select},
    task::AtomicWaker,
};
use phone_use_protocol::Delivery;

use crate::model::ObservationStamp;
pub use phone_use_protocol::TraceContext;

pub type LocalFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Monotonic time and sleeping are injected; no policy depends on a native runtime or threads.
pub trait Clock {
    fn now(&self) -> Duration;
    fn sleep(&self, duration: Duration) -> LocalFuture<'_, ()>;
}

pub struct RuntimeClock(phone_use_runtime::time::Instant);
impl Default for RuntimeClock {
    fn default() -> Self {
        Self(phone_use_runtime::time::Instant::now())
    }
}
impl Clock for RuntimeClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
    fn sleep(&self, duration: Duration) -> LocalFuture<'_, ()> {
        Box::pin(phone_use_runtime::time::sleep(duration))
    }
}

#[derive(Default)]
struct CancelState {
    cancelled: AtomicBool,
    wake: AtomicWaker,
}

/// Local control handle, updated outside the actor's ordinary work queue.
#[derive(Clone, Default)]
pub struct CancelHandle(Arc<CancelState>);
impl CancelHandle {
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::SeqCst);
        self.0.wake.wake();
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::SeqCst)
    }
    pub async fn cancelled(&self) {
        poll_fn(|cx| {
            self.0.wake.register(cx.waker());
            if self.is_cancelled() { Poll::Ready(()) } else { Poll::Pending }
        })
        .await;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionError {
    Cancelled,
    BudgetExhausted,
    InvalidSelector,
    ContextChanged,
    AmbiguousIdentity,
    NoCheapEvidence,
    Backend(String),
    /// Backend proves no bytes for this primitive reached the transport.
    BeforeSend(Box<ExecutionError>),
}
impl fmt::Display for ExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("Execution cancelled"),
            Self::BudgetExhausted => f.write_str("Execution budget exhausted"),
            Self::NoCheapEvidence => f.write_str("No cheap evidence source"),
            Self::InvalidSelector => f.write_str("Give text, kind or id"),
            Self::ContextChanged => f.write_str("Execution context changed"),
            Self::AmbiguousIdentity => f.write_str("Element identity is ambiguous; take a fresh observation"),
            Self::BeforeSend(error) => error.fmt(f),
            Self::Backend(message) => f.write_str(message),
        }
    }
}
impl std::error::Error for ExecutionError {}

/// Only cancellation and one total deadline; reusable identity/authority/trace live elsewhere.
pub struct ExecutionContext<'a> {
    clock: &'a dyn Clock,
    cancel: CancelHandle,
    deadline: Duration,
}
impl<'a> ExecutionContext<'a> {
    pub fn new(clock: &'a dyn Clock, cancel: CancelHandle, budget: Duration) -> Self {
        Self { clock, cancel, deadline: clock.now().saturating_add(budget) }
    }
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_sub(self.clock.now())
    }
    pub fn checkpoint(&self) -> Result<(), ExecutionError> {
        if self.cancel.is_cancelled() {
            Err(ExecutionError::Cancelled)
        } else if self.remaining().is_zero() {
            Err(ExecutionError::BudgetExhausted)
        } else {
            Ok(())
        }
    }
    pub fn now(&self) -> Duration {
        self.clock.now()
    }
    pub fn child(&self, budget: Duration) -> ExecutionContext<'_> {
        ExecutionContext {
            clock: self.clock,
            cancel: self.cancel.clone(),
            deadline: self.clock.now().saturating_add(budget).min(self.deadline),
        }
    }
    /// Only used for releasing an existing contact; ordinary work keeps the original cancellation.
    pub(crate) fn cleanup(&self) -> ExecutionContext<'_> {
        ExecutionContext::new(self.clock, CancelHandle::default(), Duration::from_millis(500))
    }
    /// Bounds the entire operation, including backend fallback reads. Dropping a read is not input delivery.
    pub async fn run<T>(&self, future: impl Future<Output = Result<T, ExecutionError>>) -> Result<T, ExecutionError> {
        self.checkpoint()?;
        let stop = async {
            let cancel = Box::pin(self.cancel.cancelled());
            let deadline = self.clock.sleep(self.remaining());
            match select(cancel, deadline).await {
                Either::Left(_) => ExecutionError::Cancelled,
                Either::Right(_) => ExecutionError::BudgetExhausted,
            }
        };
        // Poll the operation first so immediately ready fake reads don't advance a virtual timer.
        let result = match select(Box::pin(future), Box::pin(stop)).await {
            Either::Left((result, _)) => result,
            Either::Right((error, _)) => Err(error),
        };
        // A completed receipt wins the deadline race; a post-I/O time check cannot undo it.
        if self.cancel.is_cancelled() {
            return Err(ExecutionError::Cancelled);
        }
        result
    }
    pub async fn sleep(&self, duration: Duration) -> Result<(), ExecutionError> {
        self.checkpoint()?;
        // One timer is sufficient: the requested sleep is already capped to the remaining deadline.
        // Registering another deadline for every short poll compounds timers on WASM's shared wheel.
        let sleep = self.clock.sleep(duration.min(self.remaining()));
        match select(sleep, Box::pin(self.cancel.cancelled())).await {
            Either::Left(_) => self.checkpoint(),
            Either::Right(_) => Err(ExecutionError::Cancelled),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExecutionBinding {
    pub operation_id: String,
    pub expected: ObservationStamp,
}

/// Future input seam. M2a has no raw input method and never requests an input permit.
/// Hosts must reauthorize at the actual transport send, serialized with fence revocation.
pub trait PermitSource {
    fn authorize_input(&self, binding: &ExecutionBinding) -> Result<InputPermit, ExecutionError>;
}

pub struct InputPermit {
    stamp: ObservationStamp,
    lease: Option<crate::control::ControlLease>,
}
impl InputPermit {
    /// Called by the trusted host authority after its own lease check, never by a wire DTO parser.
    pub fn checked(binding: &ExecutionBinding, current: ObservationStamp) -> Result<Self, ExecutionError> {
        if binding.expected != current {
            return Err(ExecutionError::ContextChanged);
        }
        Ok(Self { stamp: current, lease: None })
    }
    pub fn fenced(
        binding: &ExecutionBinding,
        current: ObservationStamp,
        lease: crate::control::ControlLease,
    ) -> Result<Self, ExecutionError> {
        lease.check()?;
        if lease.generation() != current.control_generation {
            return Err(ExecutionError::ContextChanged);
        }
        let mut permit = Self::checked(binding, current)?;
        permit.lease = Some(lease);
        Ok(permit)
    }
    /// Recheck the same source at the actual transport boundary, including after preparation awaits.
    pub fn recheck(&self) -> Result<(), ExecutionError> {
        if let Some(lease) = &self.lease {
            lease.check()?;
        }
        Ok(())
    }
    pub fn stamp(&self) -> ObservationStamp {
        self.stamp
    }
}

/// Stack-local delivery accumulation, returned in reports rather than hidden in cx.
#[derive(Clone, Copy)]
pub struct DeliveryTracker(Delivery);
impl Default for DeliveryTracker {
    fn default() -> Self {
        Self(Delivery::NotSent)
    }
}
impl DeliveryTracker {
    pub fn record(&mut self, delivery: Delivery) {
        self.0 = match (self.0, delivery) {
            (Delivery::Unknown, _) | (_, Delivery::Unknown) => Delivery::Unknown,
            (Delivery::Sent, _) | (_, Delivery::Sent) => Delivery::Sent,
            _ => Delivery::NotSent,
        };
    }
    pub fn finish(self) -> Delivery {
        self.0
    }
}
