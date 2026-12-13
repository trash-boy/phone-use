//! Shared transition handling for the USB daemon and WebUSB WDA executors.
use super::*;
use phone_use_runtime::time::{Instant as Clock, sleep, sleep_until, timeout_at};

#[derive(Debug, PartialEq, Eq)]
pub enum Home {
    Confirmed { via_xctest: bool },
    StillIn(String),
    Unconfirmed,
}

fn has_content(xml: &str) -> bool {
    let source = elements::Source::from_xml(xml);
    let mut surface = false;
    let mut content = false;
    for node in source.nodes() {
        if matches!(node.kind.as_str(), "ActivityIndicator" | "Alert") {
            return false;
        }
        if node.frame.w > 0. && node.frame.h > 0. {
            if matches!(node.kind.as_str(), "Application" | "Window") {
                surface = true;
            } else if !node.label.is_empty() || !node.name.is_empty() {
                content = true;
            }
        }
    }
    surface && content && !source.incomplete
}

/// Probe responsive transitions promptly, then back off while the OS catches up.
pub(super) async fn next_probe(deadline: Clock, delay: &mut Duration, cap: Duration) {
    sleep((*delay).min(deadline.saturating_duration_since(Clock::now()))).await;
    *delay = (*delay * 2).min(cap);
}

impl<T: Transport> WdaClient<T> {
    /// Keep the full launch protection for input. A read never consumes or resets it.
    pub async fn wait_for_launch_input(&self) {
        if let Some(until) = self.input_after_launch.filter(|until| *until > Clock::now()) {
            sleep_until(until).await;
        }
    }

    /// Only release reads early for two identical, complete trees with UI content,
    /// and verify the target still owns the foreground after those snapshots.
    pub(super) async fn settle_launch(&mut self, started: Clock, target: Option<&str>) -> bool {
        let deadline = Clock::now() + Duration::from_secs(1);
        let mut previous = None;
        while Clock::now() < deadline {
            let Ok(Ok(xml)) = timeout_at(deadline, self.source_xml()).await else { break };
            if previous.as_ref() == Some(&xml) {
                if let Some(bundle) = target
                    && self.snapshot_read == 0
                    && started.elapsed() < LAUNCH_MIN
                    && has_content(&xml)
                {
                    let left = deadline.saturating_duration_since(Clock::now());
                    return matches!(timeout_at(deadline, self.active_app_within(left)).await, Ok(Ok(app)) if app == bundle);
                }
                break;
            }
            previous = Some(xml);
            // Do not spin on a cheap snapshot while the UI keeps changing.
            sleep(Duration::from_millis(32).min(deadline.saturating_duration_since(Clock::now()))).await;
        }
        if let Some(left) = LAUNCH_MIN.checked_sub(started.elapsed()) {
            sleep(left).await;
        }
        true
    }

    /// Callers handle unlock and system-alert policy. WDA normally waits for
    /// animations too. During Home use the actual foreground as our completion
    /// signal, restoring the previous polling settings in the same session.
    pub async fn home_confirmed(&mut self, xctest_first: bool, settle: Duration) -> Result<Home> {
        self.wait_for_launch_input().await;
        let quick = match self.begin_polling().await {
            Ok(()) => true,
            Err(WdaError::Remote { kind, message }) if unknown_route(&kind, &message) => false,
            Err(e) => return Err(WdaError::BeforeInput(Box::new(e))),
        };
        let generation = self.prepared_session_generation();
        let result = self.send_home(xctest_first, settle).await;
        if quick && generation.is_some() && self.prepared_session_generation() == generation {
            self.end_polling().await;
        }
        result
    }

    async fn send_home(&mut self, xctest_first: bool, settle: Duration) -> Result<Home> {
        // Some devices ignore one of the two buttons. iPadOS may ignore
        // both during transitions. Only try another after positive evidence.
        let mut prior = None;
        for via_xctest in [xctest_first, !xctest_first, xctest_first] {
            let result = if via_xctest { self.press_button("home").await } else { self.press_home_hid().await };
            if let Err(e) = result {
                // Once a button was sent, do not let the host treat a later
                // connection failure as permission for a fresh HID injection.
                if prior.is_some() && matches!(e, WdaError::Unavailable(_) | WdaError::BeforeInput(_)) {
                    return Ok(Home::Unconfirmed);
                }
                return Err(e);
            }
            let deadline = Clock::now() + settle;
            let mut delay = Duration::from_millis(40);
            loop {
                // After the last sleep, probe once more before switching methods.
                // Reusing a pre-sleep observation could press Home twice.
                let final_probe = Clock::now() >= deadline;
                let end = if final_probe { Clock::now() + Duration::from_millis(300) } else { deadline };
                let remaining = end.saturating_duration_since(Clock::now());
                let Ok(Ok(app)) = timeout_at(end, self.active_app_within(remaining)).await else {
                    return Ok(Home::Unconfirmed);
                };
                if app == SPRINGBOARD {
                    return Ok(Home::Confirmed { via_xctest });
                }
                if app.is_empty() || prior.as_ref().is_some_and(|old| *old != app) {
                    return Ok(Home::Unconfirmed);
                }
                prior = Some(app);
                if final_probe {
                    break;
                }
                next_probe(deadline, &mut delay, Duration::from_millis(150)).await;
            }
        }
        Ok(prior.map_or(Home::Unconfirmed, Home::StillIn))
    }
}
