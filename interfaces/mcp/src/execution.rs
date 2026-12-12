//! Execution after contract conversion. Authentication, device selection and host tools belong to the server.

use std::{future::Future, time::Duration};

use super::*;

/// Identity and readback capabilities pinned by the server for the whole call.
#[derive(Clone, Copy)]
pub struct CallCx<'a> {
    pub udid: Option<&'a str>,
    pub alert_checks: bool,
}

/// Transport and lifecycle hooks. The native rmcp handlers require Send futures; this module is server-only.
pub trait ToolBackend: Send + Sync {
    /// Execute with the server's cancellation/admission policy, including checking cancellation before sending.
    /// Local calls are cancelled by dropping the enclosing future; relay calls retain their cancellation token.
    fn execute(&self, req: Request, cx: &CallCx<'_>) -> impl Future<Output = Response> + Send;

    /// Additional backend validation, performed for every batch step before any step is sent.
    fn validate(&self, _req: &Request) -> Result<(), String> {
        Ok(())
    }

    /// Cancellation while waiting between inputs, with the server's existing wait-stop wording.
    /// A server that drops the whole call on cancellation can use the default pending signal.
    fn cancelled(&self) -> impl Future<Output = &'static str> + Send {
        std::future::pending()
    }

    /// Per-step delivery ledger, including NotSent for waits and every unexecuted suffix step.
    /// Also called when execution is dropped: an in-flight request is Unknown, its suffix is NotSent.
    /// Kept out of MCP content to preserve existing result shapes. Backends may use it for activity logging.
    fn batch_finished(&self, _deliveries: &[Delivery]) {}
}

async fn wait(backend: &impl ToolBackend, duration: Duration) -> Result<(), &'static str> {
    tokio::select! {
        biased;
        reason = backend.cancelled() => Err(reason),
        _ = tokio::time::sleep(duration) => Ok(()),
    }
}

struct BatchProgress<'a, B: ToolBackend> {
    backend: &'a B,
    deliveries: Vec<Delivery>,
}

impl<B: ToolBackend> Drop for BatchProgress<'_, B> {
    fn drop(&mut self) {
        self.backend.batch_finished(&self.deliveries);
    }
}

/// The legacy servers differ in wording and followups. Keep these choices explicit during convergence.
#[derive(Clone, Copy)]
pub struct BatchOptions {
    /// Require a nonempty device identity and retain it for every input and final readback.
    pub require_device_guard: bool,
    pub local_wording: bool,
    pub tap_element_miss_only: bool,
    pub settle_after_failure: bool,
    pub action_alert_checks: bool,
}

impl BatchOptions {
    pub const LOCAL: Self = Self {
        require_device_guard: true,
        local_wording: true,
        tap_element_miss_only: true,
        settle_after_failure: true,
        action_alert_checks: true,
    };
    pub const GATEWAY: Self = Self {
        require_device_guard: false,
        local_wording: false,
        tap_element_miss_only: false,
        settle_after_failure: false,
        action_alert_checks: false,
    };
}

/// Execute one converted request and compose delivery facts and `then` through the same backend.
pub async fn execute_request(
    backend: &impl ToolBackend,
    req: &Request,
    then: ThenOpts,
    cx: &CallCx<'_>,
) -> CallToolResult {
    if let Err(e) = backend.validate(req) {
        let response = Response::error(e);
        return to_result(if matches!(req, Request::SelectDevice { .. }) {
            response.with_select_device_failure()
        } else {
            response
        });
    }
    let resp = backend.execute(req.clone(), cx).await;
    finish_response(req, resp, then, cx.alert_checks, cx.udid, |read| backend.execute(read, cx)).await
}

/// Execute the converted steps in order, stopping at the first failure or tap miss.
/// Cancellation is honored at each backend boundary (request or wait); no subsequent input is sent.
pub async fn execute_batch(
    backend: &impl ToolBackend,
    steps: Vec<Step>,
    then: ThenOpts,
    options: BatchOptions,
    cx: &CallCx<'_>,
) -> CallToolResult {
    let mut progress = BatchProgress { backend, deliveries: vec![Delivery::NotSent; steps.len()] };
    if options.require_device_guard && cx.udid.is_none_or(str::is_empty) {
        return input_error(
            phone_use_l10n::tr!(
                "无法确认当前控制的设备，批量操作未执行",
                "Could not confirm the controlled device; batch not run"
            ),
            "phone_batch",
            Delivery::NotSent,
            Some(FailureStage::Preflight),
        );
    }
    for (i, step) in steps.iter().enumerate() {
        if let Step::Request { req, .. } = step
            && let Err(e) = backend.validate(req)
        {
            return to_result(Response::error(format!("Step {}: {e}", i + 1)));
        }
    }
    let total = steps.len();
    let mut delivery = BatchDelivery::default();
    let mut lines = Vec::with_capacity(total);
    let mut failed = false;
    let mut missed = false;
    let mut check = false;
    let mut last_outcome = None;
    for (i, step) in steps.iter().enumerate() {
        let n = i + 1;
        match step {
            Step::Wait(duration) => match wait(backend, *duration).await {
                Ok(()) => lines.push(if options.local_wording {
                    phone_use_l10n::trf!("{n}. wait → 等了 {} 秒", "{n}. wait → waited {} s", duration.as_secs_f64())
                } else {
                    format!("{n}. waited {:.1}s", duration.as_secs_f64())
                }),
                Err(reason) => {
                    lines.push(format!("{n}. wait: {reason}"));
                    failed = true;
                    break;
                }
            },
            Step::Request { tool, req } => {
                progress.deliveries[i] = Delivery::Unknown;
                let response = backend.execute(req.clone(), cx).await;
                progress.deliveries[i] = response.delivery(req);
                delivery.record(req, &response);
                match response {
                    Response::Text { text, outcome, .. } => {
                        lines.push(if options.local_wording {
                            format!("{n}. {tool} → {text}")
                        } else {
                            format!("{n}. {tool}: {text}")
                        });
                        last_outcome = outcome;
                        missed = tap_missed(outcome) && (!options.tap_element_miss_only || tool == "phone_tap_element");
                        if missed {
                            failed = true;
                        } else {
                            check = wants_alert_check(req) && !outcome.is_some_and(|o| o.alert_reported);
                        }
                    }
                    Response::Image { caption, .. } => {
                        lines.push(if options.local_wording {
                            format!("{n}. {tool} → {caption}")
                        } else {
                            format!("{n}. {tool}: {caption}")
                        });
                        last_outcome = None;
                    }
                    Response::Error { message, .. } => {
                        lines.push(if options.local_wording {
                            phone_use_l10n::trf!("{n}. {tool} → 出错:{message}", "{n}. {tool} → error: {message}")
                        } else {
                            format!("{n}. {tool} failed: {message}")
                        });
                        failed = true;
                    }
                }
                if failed {
                    if options.local_wording && n < total {
                        lines.push(if missed {
                            phone_use_l10n::trf!(
                                "第 {n} 步没点到,后面 {} 步没有执行",
                                "Step {n} tapped nothing, the remaining {} step(s) didn't run",
                                total - n
                            )
                        } else {
                            phone_use_l10n::trf!(
                                "第 {n} 步出错,后面 {} 步没有执行",
                                "Step {n} failed, the remaining {} step(s) didn't run",
                                total - n
                            )
                        });
                    }
                    break;
                }
            }
        }
    }
    let check = cx.alert_checks
        && if options.action_alert_checks {
            if failed { !missed } else { check }
        } else {
            !failed && !last_outcome.is_some_and(|o| o.alert_reported)
        };
    let settle = options.settle_after_failure || (!failed && !tap_missed(last_outcome));
    // Local readbacks must use the same EXPECT_UDID as the input steps. Gateway routing remains session-scoped.
    let readback_cx = CallCx { udid: if options.require_device_guard { cx.udid } else { None }, ..*cx };
    delivery.finish(
        finish_action(lines.join("\n"), failed, then, check, settle, None, None, |req| {
            backend.execute(req, &readback_cx)
        })
        .await,
    )
}

#[cfg(test)]
mod tests;
