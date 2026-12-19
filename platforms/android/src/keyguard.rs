//! Local ADB only. Ask Android to dismiss keyguard first. Only an explicit
//! local enrollment can answer a verified system pattern challenge.
use super::*;

const PROBE: &str = concat!(
    "dumpsys power | grep -E '^[[:space:]]*mWakefulness='; ",
    "dumpsys window policy | grep -E '^[[:space:]]*(showing|inputRestricted|secure|occluded)='"
);
const WAKE: &str = "input keyevent KEYCODE_WAKEUP 2>&1 && echo OK";
const DISMISS: &str = "wm dismiss-keyguard 2>&1 && echo OK";

#[derive(Debug, PartialEq)]
struct State {
    awake: bool,
    showing: bool,
    restricted: bool,
    occluded: bool,
    secure: bool,
}

impl State {
    fn parse(report: &str) -> Option<Self> {
        let one = |name: &str| {
            let mut values = report.lines().filter_map(|l| l.trim().strip_prefix(name));
            let value = values.next()?;
            values.next().is_none().then_some(value)
        };
        Some(Self {
            awake: match one("mWakefulness=")? {
                "Awake" => true,
                "Asleep" | "Dozing" | "Dreaming" => false,
                _ => return None,
            },
            showing: one("showing=")?.parse().ok()?,
            restricted: one("inputRestricted=")?.parse().ok()?,
            occluded: one("occluded=")?.parse().ok()?,
            secure: one("secure=")?.parse().ok()?,
        })
    }
    fn ready(&self) -> bool {
        self.awake && !self.showing && !self.restricted && !self.occluded
    }
}

impl<S: Shell, I: Images> AndroidExecutor<S, I> {
    async fn keyguard_state(&self) -> Option<State> {
        if self.core_cancel.is_cancelled() {
            return None;
        }
        let report = self.exec_text(PROBE, DISPLAY).await.ok()?;
        State::parse(&report)
    }

    #[cfg(target_os = "macos")]
    async fn enrolled_pattern(&mut self, host: &crate::server::AdbShell) -> Option<Response> {
        use crate::server::pattern::Attempt;
        let suspended = || {
            Response::error(phone_use_l10n::tr!("九宫格解锁未确认或已停用，请手动解锁并用 phone-use android-pattern set 重新配置", "Pattern unlock unverified or suspended. Unlock manually and re-enroll with phone-use android-pattern set."))
            .with_failure(Delivery::Sent, FailureStage::Readback)
        };
        let (transport, generation) = match host.unlock_pattern(&self.core_cancel).await {
            Attempt::Manual => return None,
            Attempt::Suspended => return Some(suspended()),
            Attempt::Unknown => {
                self.core_input_unknown = true;
                return Some(
                    Response::error(phone_use_l10n::tr!(
                        "九宫格手势送达状态未知，自动解锁已停用",
                        "Pattern gesture delivery unknown. Automatic unlock suspended."
                    ))
                    .with_failure(Delivery::Unknown, FailureStage::Send),
                );
            }
            Attempt::Sent { transport, generation } => (transport, generation),
        };
        let mut ready = false;
        for _ in 0..8 {
            tokio::time::sleep(Duration::from_millis(150)).await;
            let Some(state) = self.keyguard_state().await else { break };
            if self.core_cancel.is_cancelled() || phone_use_execution::control::input_boundary().is_err() {
                break;
            }
            if ready && state.ready() {
                if host.pattern_verified(transport, generation).await {
                    return Some(Response::text("unlocked"));
                }
                break;
            }
            ready = state.ready();
        }
        Some(suspended())
    }

    /// A successful shell exit only acknowledges the request. Require fresh OS
    /// state after it, including when the device was already trusted.
    pub(super) async fn android_unlock(&mut self, check_only: bool) -> Response {
        let mut sent = false;
        let mut woke = false;
        let mut dismissed = false;
        let mut previous_ready = false;
        let bad_state = |sent| {
            Response::error(phone_use_l10n::tr!(
                "无法确认安卓锁屏状态，请在设备上检查",
                "Could not verify the Android lock state. Check the device."
            ))
            .with_failure(if sent { Delivery::Sent } else { Delivery::NotSent }, FailureStage::Readback)
        };
        // A bounded settle window. Any longer wait is handled by the CLI with
        // independent read-only calls, releasing the daemon lock between them.
        for _ in 0..7 {
            let Some(state) = self.keyguard_state().await else { return bad_state(sent) };
            if self.core_cancel.is_cancelled() {
                return bad_state(sent);
            }
            if state.ready() && previous_ready {
                return Response::text("unlocked");
            }
            #[cfg(target_os = "macos")]
            if !check_only
                && dismissed
                && !previous_ready
                && state.awake
                && state.showing
                && state.secure
                && !state.occluded
                && let Some(host) = self.shell.pattern_host().cloned()
                && host.serial() == self.serial
                && let Some(reply) = self.enrolled_pattern(&host).await
            {
                return reply;
            }
            // Never counter a new lock while confirming that the device is ready.
            if !state.ready() && (check_only || state.occluded || dismissed || previous_ready) {
                return Response::text(if state.secure { "authentication_required" } else { "locked" });
            }
            previous_ready = state.ready();
            let action = if !state.awake && !woke {
                woke = true;
                Some(WAKE)
            } else if state.awake && state.showing && !dismissed {
                dismissed = true;
                Some(DISMISS)
            } else {
                None
            };
            if let Some(command) = action {
                if phone_use_execution::control::input_boundary().is_err() {
                    return bad_state(sent);
                }
                self.view = None;
                self.core_geometry = None;
                let Ok(ack) = self.exec_text(command, DISPLAY).await else {
                    return Response::error(phone_use_l10n::tr!(
                        "安卓解锁请求送达状态未知，请检查设备",
                        "Android unlock delivery unknown. Check the device."
                    ))
                    .with_failure(Delivery::Unknown, FailureStage::Send);
                };
                sent = true;
                if ack.trim() != "OK" {
                    return bad_state(true);
                }
            }
            tokio::time::sleep(Duration::from_millis(if previous_ready { 80 } else { 150 })).await;
        }
        bad_state(sent)
    }
}
