use crate::{context::*, model::SensitiveValue, test_support::FakeClock, text::*};
use phone_use_protocol::Delivery;
use std::{collections::VecDeque, time::Duration};

struct FakeBackend {
    fields: VecDeque<Option<TextField>>,
    reads: usize,
    inputs: usize,
    submits: usize,
    cleanups: usize,
    clears: usize,
    clipboard_dirty: bool,
    held: bool,
    cancel: CancelHandle,
    cancel_at: Option<&'static str>,
    delivery: Delivery,
    cleanup_failure: bool,
}
fn field(value: Option<&str>) -> Option<TextField> {
    Some(TextField {
        secure: crate::model::Knowledge::Known(false),
        identity: "field".into(),
        context: "app:epoch:geometry".into(),
        value: value.map(|s| SensitiveValue::new(s.into())),
        unavailable: Unavailable::Unreadable,
    })
}
impl FakeBackend {
    fn new(after: Option<&str>) -> Self {
        Self {
            fields: [field(Some("")), field(after)].into(),
            reads: 0,
            inputs: 0,
            submits: 0,
            cleanups: 0,
            clears: 0,
            clipboard_dirty: false,
            held: false,
            cancel: CancelHandle::default(),
            cancel_at: None,
            delivery: Delivery::Sent,
            cleanup_failure: false,
        }
    }
}
impl TextBackend for FakeBackend {
    fn clear_key<'a>(
        &'a mut self,
        _: ClearKey,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
        Box::pin(async move {
            cx.checkpoint()?;
            self.clears += 1;
            self.held = true;
            if self.cancel_at == Some("clear") {
                self.cancel.cancel();
            }
            Ok(self.delivery)
        })
    }
    fn input_delivery(&self) -> Delivery {
        if self.inputs > 0 || self.clears > 0 { self.delivery } else { Delivery::NotSent }
    }
    fn focus<'a>(
        &'a mut self,
        _: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Option<TextField>, ExecutionError>> {
        Box::pin(async move {
            self.reads += 1;
            if self.cancel_at == Some("before") {
                self.cancel.cancel();
            }
            Ok(self.fields.pop_front().flatten())
        })
    }
    fn insert<'a>(
        &'a mut self,
        _: &'a str,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
        Box::pin(async move {
            cx.checkpoint()?;
            self.clipboard_dirty = true;
            if self.cancel_at == Some("clipboard") {
                self.cancel.cancel();
            }
            cx.checkpoint()?;
            self.inputs += 1;
            self.held = true;
            if self.cancel_at == Some("after") {
                self.cancel.cancel();
            }
            Ok(self.delivery)
        })
    }
    fn cleanup(&mut self) -> LocalFuture<'_, Result<(), ExecutionError>> {
        Box::pin(async move {
            tokio::task::yield_now().await;
            self.cleanups += 1;
            if self.cleanup_failure {
                return Err(ExecutionError::Backend("sdk-secret-canary".into()));
            }
            self.clipboard_dirty = false;
            self.held = false;
            Ok(())
        })
    }
    fn submit<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
        Box::pin(async move {
            cx.checkpoint()?;
            self.submits += 1;
            Ok(Delivery::Sent)
        })
    }
}
async fn run(b: &mut FakeBackend, submit: bool) -> TextReport {
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, b.cancel.clone(), Duration::from_secs(8));
    type_and_verify(b, "secret-canary", submit, &cx).await
}
#[tokio::test]
async fn verified_uses_two_reads_and_only_then_submits() {
    for submit in [false, true] {
        let mut b = FakeBackend::new(Some("secret-canary"));
        let r = run(&mut b, submit).await;
        assert_eq!(r.verification, Verification::Verified);
        assert_eq!((b.reads, b.inputs, b.submits, b.cleanups), (2, 1, usize::from(submit), 1 + usize::from(submit)));
        assert!(!b.clipboard_dirty);
        assert!(!b.held);
    }
}
#[tokio::test]
async fn secure_or_unreadable_submit_is_rejected_before_input() {
    for reason in [Unavailable::Secure, Unavailable::Unreadable, Unavailable::Incomplete] {
        let mut b = FakeBackend::new(None);
        b.fields[0] = field(None);
        b.fields[0].as_mut().unwrap().unavailable = reason;
        let r = run(&mut b, true).await;
        assert_eq!(r.verification, Verification::Unavailable(reason));
        assert_eq!(r.delivery, Delivery::NotSent);
        assert_eq!((b.reads, b.inputs, b.submits), (1, 0, 0));
        let mut b = FakeBackend::new(None);
        b.fields[0] = field(None);
        let r = run(&mut b, false).await;
        assert_eq!(r.delivery, Delivery::Sent);
        assert_eq!((b.reads, b.inputs, b.submits), (2, 1, 0));
    }
}
#[tokio::test]
async fn mismatch_truncation_and_focus_loss_never_submit_or_repair() {
    for submit in [false, true] {
        for after in [Some("secret"), Some("different"), None] {
            let mut b = FakeBackend::new(after);
            let r = run(&mut b, submit).await;
            assert_ne!(r.verification, Verification::Verified);
            assert_eq!((b.reads, b.inputs, b.submits), (2, 1, 0));
            assert!(!format!("{r:?}").contains("secret"));
        }
        let mut b = FakeBackend::new(Some("secret-canary"));
        b.fields[1].as_mut().unwrap().identity = "another".into();
        assert_ne!(run(&mut b, submit).await.verification, Verification::Verified);
        assert_eq!(b.submits, 0);
    }
}
#[tokio::test]
async fn cancellation_always_awaits_cleanup_and_unknown_never_replays() {
    for (at, inputs) in [("before", 0), ("clipboard", 0), ("after", 1)] {
        let mut b = FakeBackend::new(Some("secret-canary"));
        b.cancel_at = Some(at);
        let r = run(&mut b, true).await;
        assert!(r.failure.is_some());
        assert_eq!((b.inputs, b.submits), (inputs, 0));
        assert!(!b.clipboard_dirty);
        assert!(!b.held);
        if at != "before" {
            assert_eq!(b.cleanups, 1);
        }
    }
    let mut b = FakeBackend::new(Some("secret-canary"));
    b.delivery = Delivery::Unknown;
    let r = run(&mut b, true).await;
    assert_eq!(r.delivery, Delivery::Unknown);
    assert_eq!((b.reads, b.inputs, b.submits, b.cleanups), (1, 1, 0, 1));
}

#[tokio::test]
async fn ambiguous_masked_and_changed_context_are_not_verified() {
    for submit in [false, true] {
        let clock = FakeClock::default();
        for (old, after, input) in [("same", "same", "same"), ("", "••", "••")] {
            let mut b = FakeBackend::new(Some(after));
            b.fields[0] = field(Some(old));
            if after == "••" {
                for f in b.fields.iter_mut().flatten() {
                    f.secure = crate::model::Knowledge::Unknown;
                }
            }
            let cx = ExecutionContext::new(&clock, b.cancel.clone(), Duration::from_secs(8));
            let r = type_and_verify(&mut b, input, submit, &cx).await;
            assert!(matches!(r.verification, Verification::Unavailable(_)));
            assert_eq!((b.reads, b.inputs, b.submits), (2, 1, 0));
        }
        let mut b = FakeBackend::new(Some("secret-canary"));
        b.fields[1].as_mut().unwrap().context = "another-foreground-or-generation".into();
        let r = run(&mut b, submit).await;
        assert_eq!(r.verification, Verification::Unavailable(Unavailable::FocusChanged));
        assert_eq!((b.reads, b.inputs, b.submits), (2, 1, 0));
    }
}

#[tokio::test]
async fn cancellation_and_budget_before_start_have_zero_io() {
    for cancel in [false, true] {
        let mut b = FakeBackend::new(Some("secret-canary"));
        if cancel {
            b.cancel.cancel();
        }
        let clock = FakeClock::default();
        let cx = ExecutionContext::new(
            &clock,
            b.cancel.clone(),
            if cancel { Duration::from_secs(8) } else { Duration::ZERO },
        );
        let r = type_and_verify(&mut b, "secret-canary", true, &cx).await;
        assert!(r.failure.is_some());
        assert_eq!((b.reads, b.inputs, b.submits), (0, 0, 0));
    }
}

#[tokio::test]
async fn cleanup_failure_quarantines_before_any_readback_or_submit() {
    let mut b = FakeBackend::new(Some("secret-canary"));
    b.cleanup_failure = true;
    let r = run(&mut b, true).await;
    assert_eq!(r.delivery, Delivery::Unknown);
    assert_eq!(r.failure, Some(phone_use_protocol::ErrorCode::OperationNeedsReconciliation));
    assert_eq!((b.reads, b.inputs, b.submits, b.cleanups), (1, 1, 0, 1));
    assert!(!format!("{r:?}").contains("canary"));
}

#[tokio::test]
async fn append_without_submit_can_skip_readback_but_never_claim_verification() {
    let clock = FakeClock::default();
    let mut b = FakeBackend::new(Some("secret-canary"));
    let cx = ExecutionContext::new(&clock, b.cancel.clone(), Duration::from_secs(8));
    let r = type_with_policy(&mut b, "secret-canary", false, false, false, &cx).await;
    assert!(r.failure.is_none());
    assert_ne!(r.verification, Verification::Verified);
    assert_eq!((b.reads, b.inputs, b.submits, b.cleanups), (1, 1, 0, 1));
}

#[tokio::test]
async fn replace_confirms_clear_before_inserting_and_uses_three_reads() {
    for submit in [false, true] {
        let clock = FakeClock::default();
        let mut b = FakeBackend::new(None);
        b.fields = [field(Some("old")), field(Some("")), field(Some("new"))].into();
        let cx = ExecutionContext::new(&clock, b.cancel.clone(), Duration::from_secs(8));
        let r = type_with_policy(&mut b, "new", submit, true, true, &cx).await;
        assert_eq!(r.verification, Verification::Verified);
        assert_eq!((b.reads, b.clears, b.inputs, b.submits), (3, 2, 1, usize::from(submit)));
        assert!(!b.held);
    }
    for after in [field(Some("old")), field(None), None] {
        let clock = FakeClock::default();
        let mut b = FakeBackend::new(None);
        b.fields = [field(Some("old")), after].into();
        let cx = ExecutionContext::new(&clock, b.cancel.clone(), Duration::from_secs(8));
        let r = type_with_policy(&mut b, "new", true, true, true, &cx).await;
        assert!(r.failure.is_some());
        assert_eq!(r.delivery, Delivery::NotSent);
        assert_eq!(r.side_effect_delivery, Some(Delivery::Sent));
        assert_eq!((b.reads, b.clears, b.inputs, b.submits), (2, 2, 0, 0));
    }
}

#[tokio::test]
async fn replace_cancel_and_unknown_stop_after_clear_and_await_release() {
    for unknown in [false, true] {
        let clock = FakeClock::default();
        let mut b = FakeBackend::new(None);
        b.fields = [field(Some("old"))].into();
        if unknown {
            b.delivery = Delivery::Unknown;
        } else {
            b.cancel_at = Some("clear");
        }
        let cx = ExecutionContext::new(&clock, b.cancel.clone(), Duration::from_secs(8));
        let r = type_with_policy(&mut b, "new", true, true, true, &cx).await;
        assert!(r.failure.is_some());
        assert_eq!(r.delivery, Delivery::NotSent);
        assert_eq!(r.side_effect_delivery, Some(if unknown { Delivery::Unknown } else { Delivery::Sent }));
        assert_eq!((b.reads, b.clears, b.inputs, b.submits, b.cleanups), (1, 1, 0, 0, 1));
        assert!(!b.held);
    }
}

#[tokio::test]
async fn p1a_repeated_character_insertion_is_verified() {
    for (old, input, after) in [("10", "0", "100"), ("hel", "l", "hell"), ("a", "aa", "aaa")] {
        let mut b = FakeBackend::new(Some(after));
        b.fields[0] = field(Some(old));
        let clock = FakeClock::default();
        let cx = ExecutionContext::new(&clock, b.cancel.clone(), Duration::from_secs(8));
        let r = type_and_verify(&mut b, input, true, &cx).await;
        assert_eq!(r.verification, Verification::Verified);
        assert_eq!(b.submits, 1);
    }
}
#[tokio::test]
async fn p1a_failed_clear_does_not_claim_primary_text_delivery() {
    let mut b = FakeBackend::new(Some("old"));
    b.fields[0] = field(Some("old"));
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, b.cancel.clone(), Duration::from_secs(8));
    let r = type_with_policy(&mut b, "new", true, true, true, &cx).await;
    assert_eq!(r.delivery, Delivery::NotSent);
    assert_eq!(r.side_effect_delivery, Some(Delivery::Sent));
    assert_eq!((b.clears, b.inputs, b.submits), (2, 0, 0));
}

#[tokio::test]
async fn p1a_readable_mask_symbols_can_submit_and_replace() {
    let mut b = FakeBackend::new(Some("*"));
    let clock = FakeClock::default();
    let cx = ExecutionContext::new(&clock, b.cancel.clone(), Duration::from_secs(8));
    assert_eq!(type_and_verify(&mut b, "*", true, &cx).await.verification, Verification::Verified);
    b.fields = [field(Some("*")), field(Some("")), field(Some("new"))].into();
    assert_eq!(type_with_policy(&mut b, "new", true, true, true, &cx).await.verification, Verification::Verified);
}
