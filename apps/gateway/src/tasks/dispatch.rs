//! A goal update can revoke an input up to (but not after) relay submission.
//! The two synchronous operations share a lock; no lock is held during I/O.
use phone_use_protocol::{Delivery, DeliveryFacts, Request};
use phone_use_tasks::StepState;
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

/// Stops (including fleet stops) linearize with the final relay submission.
/// The gate is per session, but the token always belongs to one specific task.
#[derive(Clone, Default)]
pub(crate) struct TaskSubmitGate(Arc<Mutex<()>>);

impl TaskSubmitGate {
    pub(crate) fn cancel(&self, token: &CancellationToken) {
        let _guard = self.0.lock().unwrap();
        token.cancel();
    }

    pub(super) fn step(&self, parent: &CancellationToken) -> StepDispatch {
        StepDispatch {
            frame_guard: None,
            require_receipt: false,
            warm_window_reader: false,
            cancel: parent.child_token(),
            gate: self.clone(),
            progress: Arc::default(),
        }
    }
}

/// The serial worker and planner must agree about the same receipt, even when
/// cancellation prevents the planner from waking up to consume it.
pub(super) struct StepReceipt {
    pub state: StepState,
    pub explicit_unknown: bool,
    pub not_sent: bool,
    pub recoverable: bool,
}

impl StepReceipt {
    pub fn classify(request: &Request, result: &Value, ios: bool, rejected: bool) -> Self {
        let mut facts = DeliveryFacts::reported(result);
        if result["deliveryInferred"] == true {
            facts.primary = None;
        }
        let explicit_unknown = facts.uncertain();
        let not_sent = facts.primary == Some(Delivery::NotSent) && !explicit_unknown;
        let failed = result["kind"] == "error";
        let recoverable =
            failed && ios && crate::error::recoverable_wda_error(result["message"].as_str().unwrap_or(""));
        // Normalizing a delivery-only envelope can create outcome.delivery on a
        // legacy miss. Only an explicit tapped_nothing flag replaces this fallback.
        let missed = matches!(request, Request::TapElement { .. })
            && result["outcome"]["tapped_nothing"].as_bool().unwrap_or_else(|| {
                let text = result["text"].as_str().unwrap_or("");
                ["没找到", "只匹配到", "被挡住", "Not found", "Only matched", "Covered"]
                    .iter()
                    .any(|p| text.starts_with(p))
            });
        // Some successful operations need no input. A field that already
        // matches is only a success if verified and no submit was requested.
        let requires_input = match request {
            Request::TypeText { text, submit: false } => !text.is_empty(),
            Request::ReplaceText { submit: false, .. } => result["outcome"]["field_verified"] != true,
            Request::ScrollCollect(_) => result["data"]["scrolls"] != 0,
            _ => request.is_device_action(),
        };
        let state = if explicit_unknown || (recoverable && !not_sent) {
            StepState::Uncertain
        } else if rejected {
            StepState::Rejected
        } else if failed {
            StepState::Failed
        } else if missed {
            StepState::Missed
        } else if not_sent && requires_input {
            StepState::Failed
        } else {
            StepState::Succeeded
        };
        Self { state, explicit_unknown, not_sent, recoverable }
    }
}

/// A shared device read has one immutable result, while each task waiting on
/// it has its own cancellation and step lifetime. Retain only the disposition.
#[derive(Clone, Default)]
pub(crate) struct ReadReply(Arc<std::sync::OnceLock<StepState>>);

impl ReadReply {
    pub(crate) fn record(&self, request: &Request, result: &Value, ios: bool) {
        self.0.get_or_init(|| StepReceipt::classify(request, result, ios, false).state);
    }
}

#[derive(Default)]
enum Progress {
    #[default]
    Pending,
    Submitted,
    Reading(ReadReply),
    Answered(StepState),
}

#[derive(Clone)]
pub(crate) struct StepDispatch {
    pub(crate) frame_guard: Option<uuid::Uuid>,
    pub(super) require_receipt: bool,
    pub(crate) warm_window_reader: bool,
    pub(crate) cancel: CancellationToken,
    gate: TaskSubmitGate,
    progress: Arc<Mutex<Progress>>,
}

impl StepDispatch {
    #[cfg(test)]
    pub(crate) fn new(parent: &CancellationToken) -> Self {
        TaskSubmitGate::default().step(parent)
    }

    /// The caller must already have a relay slot. Publish exactly once.
    pub(crate) fn submit(&self, send: impl FnOnce()) -> bool {
        let _guard = self.gate.0.lock().unwrap();
        let mut progress = self.progress.lock().unwrap();
        if !matches!(*progress, Progress::Pending) || self.cancel.is_cancelled() {
            return false;
        }
        send();
        *progress = Progress::Submitted;
        true
    }

    /// Before legacy normalization can copy a relay envelope into the
    /// executor's outcome, preserve missing positive evidence as uncertain.
    pub(crate) fn check_wire_receipt(&self, result: &mut Value) {
        if self.require_receipt
            && result["kind"] == "text"
            && result["outcome"]["delivery"].is_null()
            && DeliveryFacts::reported(result).primary != Some(Delivery::NotSent)
        {
            result["delivery"] = Value::from("unknown");
        }
    }

    /// Record the receipt before the first await after device execution. A stop
    /// that gets the task lock before the checkpoint must still see this fact.
    pub(crate) fn record_reply(&self, request: &Request, result: &Value, ios: bool) {
        self.answered(self.receipt(request, result, ios, false).state);
    }

    pub(super) fn receipt(&self, request: &Request, result: &Value, ios: bool, rejected: bool) -> StepReceipt {
        let mut receipt = StepReceipt::classify(request, result, ios, rejected);
        // Legacy compatibility may synthesize top-level delivery based on
        // the operation name. Only an actual executor acknowledgment can
        // advance a local sequence, including during a concurrent stop.
        if self.require_receipt
            && receipt.state == StepState::Succeeded
            && (result["outcome"]["delivery"] != "sent" || result["deliveryInferred"] == true)
        {
            receipt.state = StepState::Uncertain;
            receipt.explicit_unknown = true;
        }
        receipt
    }

    pub(crate) fn follow_read(&self, read: &ReadReply) {
        *self.progress.lock().unwrap() = Progress::Reading(read.clone());
    }

    pub(super) fn answered(&self, state: StepState) {
        *self.progress.lock().unwrap() = Progress::Answered(state);
    }

    pub(super) fn on_stop(&self) -> StepState {
        match *self.progress.lock().unwrap() {
            Progress::Pending => StepState::Cancelled,
            Progress::Submitted => StepState::Uncertain,
            Progress::Reading(ref read) => read.0.get().copied().unwrap_or(StepState::Cancelled),
            Progress::Answered(state) => state,
        }
    }

    fn supersede(&self) {
        let progress = self.progress.lock().unwrap();
        if matches!(*progress, Progress::Pending | Progress::Reading(_)) {
            self.cancel.cancel();
        }
    }
}

pub(super) enum Interrupt {
    /// Planning, waiting for confirmation, or a read-only wait.
    Immediate(CancellationToken),
    /// A write may already have reached the phone. Do not lose its receipt.
    BeforeSend(StepDispatch),
}
impl Interrupt {
    pub(super) fn cancel(self) {
        match self {
            Self::Immediate(cancel) => cancel.cancel(),
            Self::BeforeSend(step) => step.supersede(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        browser::{BrowserController, Dispatch},
        identity::Platform,
        relay::{self, Frame},
    };
    use serde_json::json;
    use std::time::Duration;
    use tokio::sync::mpsc;

    #[test]
    fn calculator_stop_preserves_missing_or_contradictory_receipts_as_uncertain() {
        let tap = Request::Tap { x: 12., y: 30., count: 1 };
        for (mut reply, expected) in [
            (json!({"kind":"text","delivery":"sent"}), StepState::Uncertain),
            (json!({"kind":"text","delivery":"not_sent"}), StepState::Failed),
            (json!({"kind":"text","delivery":"unknown","outcome":{"delivery":"sent"}}), StepState::Uncertain),
            (json!({"kind":"text","outcome":{"delivery":"sent"}}), StepState::Succeeded),
        ] {
            let mut step = StepDispatch::new(&CancellationToken::new());
            step.require_receipt = true;
            assert!(step.submit(|| {}));
            step.check_wire_receipt(&mut reply);
            DeliveryFacts::normalize(&mut reply);
            step.record_reply(&tap, &reply, false);
            assert_eq!(step.on_stop(), expected);
            assert_eq!(step.receipt(&tap, &reply, false, false).state, expected);
        }
    }

    #[test]
    fn legacy_read_receipt_fails_the_wait_without_an_uncertain_input() {
        use phone_use_protocol::{ExecutionError, ExecutionResponse, TraceContext};
        let wait = serde_json::from_value(json!({"op":"wait_for","text":"item","timeout_ms":1000})).unwrap();
        let trace = TraceContext {
            trace_id: "ab".into(),
            operation_id: "cd".into(),
            span_id: "ef".into(),
            ..Default::default()
        };
        let mut wire = json!({"kind":"error","message":"Timed out","delivery":"not_sent",
            "operationId":"cd","trace":trace,"error":ExecutionError::legacy_error_adapter(None, trace.clone())});
        let classify = |value: &Value| {
            let response = ExecutionResponse::decode_daemon(&wait, &value.to_string()).unwrap();
            StepReceipt::classify(&wait, &json!(response), true, false)
        };
        let receipt = classify(&wire);
        assert!(receipt.not_sent);
        assert_eq!(receipt.state, StepState::Failed);
        wire["error"]["sideEffectDelivery"] = json!("unknown");
        assert_eq!(classify(&wire).state, StepState::Uncertain);
    }

    #[test]
    fn scroll_receipt_counts_swipes_but_not_a_missed_tap() {
        let scan: Request = serde_json::from_value(json!({
            "op":"scroll_collect","down":true,"max_scrolls":2,"filter":"","until":"","limit":10
        }))
        .unwrap();
        let mut reply = json!({"kind":"text","text":"ok",
            "outcome":{"delivery":"not_sent","side_effect_delivery":"sent"},
            "data":{"type":"scroll_collection","scrolls":2,"stop_reason":"end","rows":[]}});
        for delivery in [Value::Null, json!("sent"), json!("not_sent"), json!("unknown")] {
            let mut wire = reply.clone();
            if !delivery.is_null() {
                wire["delivery"] = delivery.clone();
            }
            let expected =
                if delivery.is_null() || delivery == "sent" { StepState::Succeeded } else { StepState::Uncertain };
            for _ in 0..2 {
                let receipt = StepReceipt::classify(&scan, &wire, false, false);
                assert_eq!(receipt.state, expected, "{wire}");
                assert!(!receipt.not_sent);
                DeliveryFacts::normalize(&mut wire);
            }
        }
        let tap = serde_json::from_value(json!({"op":"tap_element","text":"item","index":0})).unwrap();
        reply["data"] = Value::Null;
        reply["outcome"]["tapped_nothing"] = json!(true);
        let miss = StepReceipt::classify(&tap, &reply, false, false);
        assert!(miss.not_sent);
        assert_eq!(miss.state, StepState::Missed);
        reply["outcome"]["side_effect_delivery"] = json!("unknown");
        assert_eq!(StepReceipt::classify(&tap, &reply, false, false).state, StepState::Uncertain);
    }

    #[test]
    fn no_input_can_still_be_a_valid_read_or_verified_noop() {
        let mut reply = json!({"kind":"text","text":"ok","delivery":"not_sent"});
        let state = |req: Request, response: &Value| StepReceipt::classify(&req, response, false, false).state;
        assert_eq!(state(Request::Status, &reply), StepState::Succeeded);
        assert_eq!(state(Request::TypeText { text: String::new(), submit: false }, &reply), StepState::Succeeded);
        assert_eq!(state(Request::TypeText { text: String::new(), submit: true }, &reply), StepState::Failed);
        let replace = Request::ReplaceText { text: "same".into(), submit: false };
        assert_eq!(state(replace.clone(), &reply), StepState::Failed);
        reply["outcome"]["field_verified"] = json!(true);
        assert_eq!(state(replace, &reply), StepState::Succeeded);
        assert_eq!(state(Request::ReplaceText { text: "same".into(), submit: true }, &reply), StepState::Failed);
        let scan = Request::ScrollCollect(phone_use_protocol::ScrollCollect {
            down: true,
            max_scrolls: 1,
            filter: String::new(),
            until: String::new(),
            limit: 10,
            x: None,
        });
        reply["data"] = json!({"type":"scroll_collection","scrolls":0});
        assert_eq!(state(scan.clone(), &reply), StepState::Succeeded);
        reply["outcome"]["side_effect_delivery"] = json!("unknown");
        assert_eq!(state(scan, &reply), StepState::Uncertain);
    }

    #[test]
    fn stopped_ticket_cannot_submit_or_cancel_a_later_task() {
        let gate = TaskSubmitGate::default();
        let old = CancellationToken::new();
        let pending = gate.step(&old);
        gate.cancel(&old);
        assert!(!pending.submit(|| panic!("sent after stop")));
        assert_eq!(pending.on_stop(), StepState::Cancelled);
        let new = CancellationToken::new();
        let live = gate.step(&new);
        gate.cancel(&old);
        assert!(live.submit(|| assert!(gate.0.try_lock().is_err())));
        gate.cancel(&new);
        assert_eq!(live.on_stop(), StepState::Uncertain);
        live.answered(StepState::Succeeded);
        assert_eq!(live.on_stop(), StepState::Succeeded);
    }

    #[tokio::test]
    async fn revocation_while_waiting_for_an_outbound_slot_prevents_send() {
        let (tx, mut rx) = mpsc::channel(1);
        let hold = tx.reserve().await.unwrap();
        let session = CancellationToken::new();
        let node = BrowserController::new(Platform::Android, "android:fixture".into(), tx.clone(), session.clone());
        let step = StepDispatch::new(&session);
        let mut dispatch = Dispatch { step: Some(step.clone()), ..Default::default() };
        // Keep the transport's outer cancellation branch live: the final submission
        // check must reject this even when the send future wins the polling race.
        let call = node.request_with_fence(
            json!({"op":"tap","x":1,"y":1}),
            Duration::from_secs(2),
            session.clone(),
            &mut dispatch,
        );
        tokio::pin!(call);
        assert!(futures_util::poll!(&mut call).is_pending());
        step.supersede();
        drop(hold);
        assert!(call.await.unwrap_err().to_string().contains("goal changed"));
        assert!(rx.try_recv().is_err());
        assert!(!session.is_cancelled());
    }

    #[tokio::test]
    async fn revocation_after_submission_does_not_discard_the_real_receipt() {
        let (tx, mut rx) = mpsc::channel(1);
        let session = CancellationToken::new();
        let node = BrowserController::new(Platform::Android, "android:fixture".into(), tx, session.clone());
        let step = StepDispatch::new(&session);
        let mut dispatch = Dispatch { step: Some(step.clone()), ..Default::default() };
        let call = node.request_with_fence(
            json!({"op":"tap","x":1,"y":1}),
            Duration::from_secs(2),
            step.cancel.clone(),
            &mut dispatch,
        );
        tokio::pin!(call);
        assert!(futures_util::poll!(&mut call).is_pending());
        let frame = rx.try_recv().unwrap();
        assert_eq!(frame.kind, relay::REQUEST);
        step.supersede();
        assert!(!step.cancel.is_cancelled());
        node.handle_result(Frame::json(
            relay::RESULT,
            frame.request_id,
            &json!({"deviceId":"android:fixture","result":{"kind":"text","text":"sent"}}),
        ))
        .await
        .unwrap();
        assert_eq!(call.await.unwrap()["text"], "sent");
        assert!(rx.try_recv().is_err());
    }
}
