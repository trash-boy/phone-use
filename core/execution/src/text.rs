//! Text policy: bind focus, insert once, await cleanup, reread the same field, then optionally submit.
//! Input futures must never be raced/dropped by the host. Reads may be cancelled; input/cleanup must quiesce.
use crate::{
    context::{DeliveryTracker, ExecutionContext, ExecutionError, LocalFuture},
    model::{Knowledge, SensitiveValue},
};
use phone_use_protocol::{Delivery, ErrorCode, FailureStage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
    Secure,
    Unreadable,
    Incomplete,
    Ambiguous,
    FocusChanged,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verification {
    Verified,
    Mismatch,
    Unavailable(Unavailable),
}

/// No Debug implementation: backend identities and foregrounds are device content too.
#[derive(Clone)]
pub struct TextField {
    pub identity: String,
    /// Backend epoch, control/geometry generation and foreground; never a display label.
    pub context: String,
    pub value: Option<SensitiveValue>,
    pub secure: Knowledge<bool>,
    pub unavailable: Unavailable,
}
#[derive(Clone, Copy)]
pub enum ClearKey {
    SelectAll,
    Delete,
}
pub trait TextBackend {
    /// Check known mechanism prerequisites before any destructive clear or insertion.
    fn preflight<'a>(
        &'a mut self,
        _text: &'a str,
        _cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async { Ok(()) })
    }
    /// Platform evidence may distinguish a confirmed insertion from a selection/formatting ambiguity.
    fn verification(&self, before: &TextField, after: Option<&TextField>, text: &str, replace: bool) -> Verification {
        verify_input(before, after, text, replace)
    }
    /// Opt in only to an exact, observed append prefix. The policy confirms it with another fresh read.
    fn repair_suffix<'t>(&self, _before: &TextField, _after: &TextField, _text: &'t str) -> Option<&'t str> {
        None
    }
    /// A fixed mechanism reason, never SDK messages or device content.
    fn clipboard_not_restorable(&self) -> bool {
        false
    }
    /// One atomic key primitive; the shared policy sequences selection, deletion and clear readback.
    fn clear_key<'a>(
        &'a mut self,
        _key: ClearKey,
        _cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
        Box::pin(async { Err(ExecutionError::Backend("Clear unsupported".into())) })
    }

    fn focus<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Option<TextField>, ExecutionError>>;
    /// One input attempt, never replay Unknown. Policy may complete a proven stable suffix; each send checks cx.
    fn insert<'a>(
        &'a mut self,
        text: &'a str,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Delivery, ExecutionError>>;
    /// Await even after cancellation/failure; only release existing keys and restore our clipboard transaction.
    /// Backend supplies an independent, bounded cleanup budget. Failure must quarantine further writes.
    fn cleanup(&mut self) -> LocalFuture<'_, Result<(), ExecutionError>>;
    fn submit<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Delivery, ExecutionError>>;
    /// Start a distinct primitive so earlier clear-key receipts cannot become primary text delivery.
    fn begin_input(&mut self) {}
    fn input_delivery(&self) -> Delivery {
        Delivery::NotSent
    }
    fn literal_controls(&self) -> bool {
        false
    }
}
#[derive(Debug)]
pub struct TextReport {
    pub verification: Verification,
    pub delivery: Delivery,
    pub side_effect_delivery: Option<Delivery>,
    pub submitted: bool,
    pub failure: Option<ErrorCode>,
    pub stage: FailureStage,
}
fn code(e: ExecutionError) -> ErrorCode {
    match e {
        ExecutionError::Cancelled => ErrorCode::Cancelled,
        ExecutionError::BudgetExhausted => ErrorCode::DeadlineExceeded,
        ExecutionError::ContextChanged => ErrorCode::ContextChanged,
        _ => ErrorCode::FieldUnreadable, // SDK error text is intentionally discarded.
    }
}
pub async fn type_and_verify<B: TextBackend>(
    b: &mut B,
    text: &str,
    submit: bool,
    cx: &ExecutionContext<'_>,
) -> TextReport {
    type_with_policy(b, text, submit, false, true, cx).await
}

/// Android may skip append readback when submit=false; replacement always verifies clear and final value.
pub async fn type_with_policy<B: TextBackend>(
    b: &mut B,
    text: &str,
    submit: bool,
    replace: bool,
    readback: bool,
    cx: &ExecutionContext<'_>,
) -> TextReport {
    let mut r = TextReport {
        verification: Verification::Unavailable(Unavailable::Unreadable),
        delivery: Delivery::NotSent,
        side_effect_delivery: None,
        submitted: false,
        failure: None,
        stage: FailureStage::Preflight,
    };
    if !b.literal_controls() && text.chars().any(char::is_control) {
        r.failure = Some(ErrorCode::UnsupportedParameter);
        return r;
    }
    let result = async {
        cx.checkpoint().map_err(code)?;
        let before = b.focus(cx).await.map_err(code)?;
        cx.checkpoint().map_err(code)?;
        let mut before = before.ok_or(ErrorCode::FieldUnreadable)?;
        if before.value.is_none() || field_masked(&before) {
            r.verification = Verification::Unavailable(if before.value.is_some() {
                Unavailable::Secure
            } else {
                before.unavailable
            });
            if submit {
                return Err(ErrorCode::SubmitNotVerified);
            }
        }
        if replace && (before.value.is_none() || field_masked(&before)) {
            return Err(ErrorCode::FieldUnreadable);
        }
        let already_equal = replace && before.value.as_ref().is_some_and(|v| v.expose() == text);
        if !text.is_empty() && !already_equal {
            b.preflight(text, cx).await.map_err(code)?;
        }
        if replace && !already_equal {
            let mut side = DeliveryTracker::default();
            for key in [ClearKey::SelectAll, ClearKey::Delete] {
                cx.checkpoint().map_err(code)?;
                r.stage = FailureStage::Send;
                b.begin_input();
                let sent = b.clear_key(key, cx).await;
                side.record(b.input_delivery());
                if let Ok(d) = sent {
                    side.record(d);
                }
                r.side_effect_delivery = Some(side.finish());
                if b.cleanup().await.is_err() {
                    r.side_effect_delivery = Some(Delivery::Unknown);
                    return Err(ErrorCode::OperationNeedsReconciliation);
                }
                if side.finish() == Delivery::Unknown {
                    return Err(ErrorCode::DeliveryUnknown);
                }
                sent.map_err(code)?;
            }
            r.stage = FailureStage::Readback;
            cx.checkpoint().map_err(code)?;
            let cleared = b.focus(cx).await.map_err(code)?.ok_or(ErrorCode::ContextChanged)?;
            cx.checkpoint().map_err(code)?;
            if before.identity != cleared.identity || before.context != cleared.context {
                return Err(ErrorCode::ContextChanged);
            }
            match cleared.value.as_ref().map(|v| v.expose()) {
                Some("") => before = cleared,
                Some(_) => {
                    r.verification = Verification::Mismatch;
                    return Err(ErrorCode::FieldMismatch);
                }
                None => return Err(ErrorCode::FieldUnreadable),
            }
        }
        if !text.is_empty() && !already_equal {
            cx.checkpoint().map_err(code)?;
            r.stage = FailureStage::Send;
            b.begin_input();
            let sent = b.insert(text, cx).await;
            let mut delivery = DeliveryTracker::default();
            delivery.record(r.delivery);
            delivery.record(b.input_delivery());
            if let Ok(d) = sent {
                delivery.record(d);
            }
            r.delivery = delivery.finish();
            // No cx.run here: cancellation must not drop cleanup or an in-flight paste/key sequence.
            let cleaned = b.cleanup().await;
            if cleaned.is_err() {
                r.delivery = Delivery::Unknown;
                return Err(ErrorCode::OperationNeedsReconciliation);
            }
            if r.delivery == Delivery::Unknown {
                return Err(ErrorCode::DeliveryUnknown);
            }
            if let Err(ExecutionError::BeforeSend(_)) = &sent {
                r.stage = FailureStage::Connect;
            }
            sent.map_err(code)?;
            r.stage = FailureStage::Readback;
            cx.checkpoint().map_err(code)?;
        }
        if !submit && !replace && !readback {
            if r.verification != Verification::Unavailable(Unavailable::Secure) {
                r.verification = Verification::Unavailable(before.unavailable);
            }
            return Ok(());
        }
        r.stage = FailureStage::Readback;
        let after = if text.is_empty() || already_equal {
            Some(before_value_copy(&before))
        } else {
            b.focus(cx).await.map_err(code)?
        };
        cx.checkpoint().map_err(code)?;
        r.verification = b.verification(&before, after.as_ref(), text, replace);
        if r.verification == Verification::Mismatch
            && let Some(first) = after.as_ref()
            && let Some(suffix) = b.repair_suffix(&before, first, text)
        {
            let suffix = suffix.to_owned();
            cx.sleep(std::time::Duration::from_millis(300)).await.map_err(code)?;
            let second = b.focus(cx).await.map_err(code)?;
            cx.checkpoint().map_err(code)?;
            r.verification = b.verification(&before, second.as_ref(), text, replace);
            if r.verification == Verification::Mismatch
                && let Some(second) = second.as_ref()
                && first.identity == second.identity
                && first.context == second.context
                && b.repair_suffix(&before, second, text) == Some(suffix.as_str())
            {
                r.stage = FailureStage::Send;
                b.begin_input();
                let sent = b.insert(&suffix, cx).await;
                let mut delivery = DeliveryTracker::default();
                delivery.record(r.delivery);
                delivery.record(b.input_delivery());
                if let Ok(d) = sent {
                    delivery.record(d);
                }
                r.delivery = delivery.finish();
                if b.cleanup().await.is_err() {
                    r.delivery = Delivery::Unknown;
                    return Err(ErrorCode::OperationNeedsReconciliation);
                }
                if r.delivery == Delivery::Unknown {
                    return Err(ErrorCode::DeliveryUnknown);
                }
                sent.map_err(code)?;
                r.stage = FailureStage::Readback;
                cx.checkpoint().map_err(code)?;
                let final_field = b.focus(cx).await.map_err(code)?;
                cx.checkpoint().map_err(code)?;
                r.verification = b.verification(&before, final_field.as_ref(), text, replace);
            }
        }
        match r.verification {
            Verification::Mismatch => return Err(ErrorCode::FieldMismatch),
            Verification::Unavailable(Unavailable::FocusChanged) => return Err(ErrorCode::ContextChanged),
            Verification::Unavailable(_) if submit => return Err(ErrorCode::SubmitNotVerified),
            Verification::Unavailable(_) if replace => return Err(ErrorCode::FieldUnreadable),
            _ => {}
        }
        if submit {
            cx.checkpoint().map_err(code)?;
            r.stage = FailureStage::Send;
            b.begin_input();
            let sent = b.submit(cx).await;
            let mut delivery = DeliveryTracker::default();
            delivery.record(r.delivery);
            delivery.record(b.input_delivery());
            if let Ok(d) = sent {
                delivery.record(d);
            }
            r.delivery = delivery.finish();
            if b.cleanup().await.is_err() {
                r.delivery = Delivery::Unknown;
                return Err(ErrorCode::OperationNeedsReconciliation);
            }
            if r.delivery == Delivery::Unknown {
                return Err(ErrorCode::DeliveryUnknown);
            }
            sent.map_err(code)?;
            r.submitted = true;
            cx.checkpoint().map_err(code)?;
        }
        Ok(())
    }
    .await;
    r.failure = result.err();
    if r.failure == Some(ErrorCode::ContextChanged) {
        r.verification = Verification::Unavailable(Unavailable::FocusChanged);
    }
    r
}
fn before_value_copy(f: &TextField) -> TextField {
    TextField {
        identity: f.identity.clone(),
        context: f.context.clone(),
        value: f.value.clone(),
        secure: f.secure,
        unavailable: f.unavailable,
    }
}
pub fn verify_input(before: &TextField, after: Option<&TextField>, text: &str, replace: bool) -> Verification {
    let Some(after) = after else {
        return Verification::Unavailable(Unavailable::FocusChanged);
    };
    if before.identity != after.identity || before.context != after.context {
        return Verification::Unavailable(Unavailable::FocusChanged);
    }
    let Some(old) = &before.value else {
        return Verification::Unavailable(before.unavailable);
    };
    let Some(now) = &after.value else {
        return Verification::Unavailable(after.unavailable);
    };
    let (old, now) = (old.expose(), now.expose());
    if field_masked(before) || field_masked(after) {
        return Verification::Unavailable(Unavailable::Secure);
    }
    if replace {
        return if now == text { Verification::Verified } else { Verification::Mismatch };
    }
    if text.is_empty() {
        return Verification::Verified;
    }
    // Repeated characters can describe several cursor positions for the same exact insertion.
    // The length increase and removal of one requested substring prove the insertion fact.
    let insertions = now
        .char_indices()
        .filter(|(i, _)| now[*i..].starts_with(text))
        .filter(|(i, _)| old.get(..*i) == now.get(..*i) && old.get(*i..) == now.get(*i + text.len()..))
        .count();
    match insertions {
        1.. if now.len() == old.len() + text.len() => Verification::Verified,
        _ if now.contains(text) && (old == now || !now.starts_with(old)) => {
            Verification::Unavailable(Unavailable::Ambiguous)
        }
        _ => Verification::Mismatch,
    }
}
fn field_masked(field: &TextField) -> bool {
    field.secure == Knowledge::Known(true)
        || (field.secure != Knowledge::Known(false) && field.value.as_ref().is_some_and(|v| masked(v.expose())))
}
fn masked(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|c| matches!(c, '•' | '●' | '◦' | '*'))
}
