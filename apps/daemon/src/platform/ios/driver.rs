//! In-process iOS driver. Borrows the daemon's existing lock and stays on its LocalSet.

use std::time::Duration;

use crate::core::dispatch::with_unlock_note;
use crate::core::ios::{self, DispatchOptions};
use crate::core::{Daemon, Inner, hid_supported};
use phone_use_protocol::{Delivery, FailureStage, Request, Response};

pub(crate) struct IosDriver<'a> {
    d: &'a Daemon,
    g: &'a mut Inner,
    session_generation: Option<u64>,
}

impl<'a> IosDriver<'a> {
    pub(crate) fn new(d: &'a Daemon, g: &'a mut Inner) -> Self {
        Self { d, g, session_generation: None }
    }

    pub(crate) async fn before(&mut self, req: &Request) -> Result<(), Response> {
        let d = self.d;
        let g = &mut *self.g;
        if d.tasks.fence.snapshot().phase != phone_use_execution::control::ControlPhase::ActorOwned {
            g.ios.dev.core.text_readback = None;
        }
        // WDA 卡死（经 XCTest 的请求接连没有应答）：先重启它，这个请求按 WDA 正在启动处理。工具调用接连不断时巡检抢不到设备，
        // 等不到它来重启
        if !d.native(g) && g.ios.runner.as_ref().is_some_and(|r| !r.alive()) {
            d.wda_lost(g, "WDA runner exited");
            d.forget_detached_here(g);
            d.drop_session(g).await;
        }
        if g.ios.wda.as_ref().is_some_and(|w| w.stalled()) {
            d.restart_stalled_wda(g).await;
        }
        if d.wda_blocks_input(g, req) {
            return Err(Response::error(format!(
                "WDA unavailable ({}): input not sent; wait for Ready and observe again",
                g.ios.wda_supervisor.phase().as_str()
            ))
            .with_failure(Delivery::NotSent, FailureStage::Connect));
        }
        if let Some(wda) = g.ios.wda.as_mut() {
            if req.is_device_action() {
                // Resolve targets and geometry only after the launch animation.
                wda.wait_for_launch_input().await;
            }
            wda.guard_input_generation(req.is_device_action());
        }
        self.session_generation = g.ios.wda.as_ref().map(|w| w.session_generation());
        if req.is_device_action() {
            // A previous swipe's settled screen is no starting point after another action.
            g.ios.dev.core.stopped = None;
            g.ios.dev.core.text_readback = None;
            g.ios.dev.settled_frame = None;
        }
        Ok(())
    }

    pub(crate) async fn handle(
        &mut self,
        req: Request,
        admission: &crate::tasks::Admission,
        opts: DispatchOptions<'_>,
        may_continue: &mut dyn FnMut(&Request) -> bool,
    ) -> Response {
        // Keep the large execution futures boxed, as they were in core::dispatch.
        if ios::selected(&req) {
            Box::pin(self.d.dispatch_ios_core(self.g, &req, admission, opts, may_continue)).await
        } else {
            Box::pin(self.d.dispatch_ios_legacy(self.g, req, opts.view, opts.watched)).await
        }
    }

    pub(crate) fn after(&mut self, acted: bool, fresh_read: bool, invalidates: bool) {
        let d = self.d;
        let g = &mut *self.g;
        if let Some(wda) = g.ios.wda.as_mut() {
            wda.guard_input_generation(false);
        }
        let session_changed = self
            .session_generation
            .filter(|generation| *generation != 0)
            .zip(g.ios.wda.as_ref().map(|w| w.session_generation()))
            .is_some_and(|(before, after)| before != after);
        if session_changed {
            if acted
                || !fresh_read
                || d.tasks.fence.snapshot().phase != phone_use_execution::control::ControlPhase::NeedsReconciliation
            {
                d.wda_lost(g, "WDA session changed; observe after recovery");
            }
            g.ios.dev.core.invalidate();
        }
        if invalidates || session_changed {
            g.elements_cache = None;
        }
    }
}

impl Daemon {
    pub(crate) fn wda_blocks_input(&self, g: &Inner, req: &Request) -> bool {
        let cleanup = matches!(req, Request::Touch { phase: crate::protocol::TouchPhase::Up, .. });
        let hid_fallback = hid_supported(g.info.as_ref())
            && matches!(
                req,
                Request::Tap { .. }
                    | Request::TapSequence { .. }
                    | Request::LongPress { .. }
                    | Request::Swipe { .. }
                    | Request::PressButton { .. }
                    | Request::Touch { .. }
                    | Request::TypeText { .. }
            );
        g.is_ios_selected()
            && !self.native(g)
            && req.is_device_action()
            && !cleanup
            && !hid_fallback
            && !matches!(
                g.ios.wda_supervisor.phase(),
                phone_use_execution::wda_supervisor::Phase::Ready | phone_use_execution::wda_supervisor::Phase::Missing
            )
    }

    async fn dispatch_ios_legacy(&self, g: &mut Inner, req: Request, view: Option<&str>, watched: bool) -> Response {
        // what the text reports, for clients that act on it (Response::Text.outcome)
        let mut outcome = crate::protocol::Outcome::default();
        // the same facts as data, for programs (Response::Text.data)
        let mut data = None;
        g.ios.dev.unlocked = None;
        let r = match req {
            Request::Observe { limit, snapshot_timeout_ms } => {
                return self
                    .observe(g, limit, snapshot_timeout_ms)
                    .await
                    .map(Response::text)
                    .unwrap_or_else(crate::error::Error::response);
            }
            Request::Status => {
                let (mut text, status) = self.status(g).await;
                if !g.adb_available {
                    text.push_str(&format!("\n{}", crate::platform::adb_hint()));
                }
                data = Some(crate::protocol::Data::Status(status));
                Ok(text)
            }
            // streams on its own connection (`lib::serve_conn` hands it to `screen::stream`); never queued here
            Request::ScreenStream => {
                Err("screen_stream is a streaming request: open it with open_screen_stream".into())
            }
            Request::MjpegStream => Err("mjpeg_stream is a streaming request: open it with open_mjpeg_stream".into()),
            Request::Screenshot { region } => {
                let r = self.screenshot(g, region).await.unwrap_or_else(crate::error::Error::response);
                return with_unlock_note(r, g.ios.dev.unlocked.take());
            }
            Request::ListElements { filter, limit, max_age_ms, keep_locked } => self
                .list_elements(g, &filter, limit, Duration::from_millis(max_age_ms), keep_locked)
                .await
                .map(|(text, elements)| {
                    data = Some(elements);
                    text
                }),

            Request::Tap { .. }
            | Request::TapSequence { .. }
            | Request::LongPress { .. }
            | Request::Swipe { .. }
            | Request::TapElement { .. }
            | Request::ScrollCollect(_)
            | Request::TypeText { .. }
            | Request::ReplaceText { .. }
            | Request::WaitFor { .. }
            | Request::WaitForDisappearance { .. }
            | Request::Settle { .. } => unreachable!("iOS execution core owns this request"),

            Request::PressButton { button } => self.press_button(g, &button, watched).await.map(|(t, alert)| {
                outcome.alert_reported = alert;
                t
            }),
            Request::Touch { phase, x, y } => {
                return self
                    .touch(g, phase, x, y, view)
                    .await
                    .map(|()| Response::text_with("", outcome))
                    .unwrap_or_else(|e| e);
            }
            Request::ListApps { include_system } => self.list_apps(g, include_system).await.map(|a| {
                let apps = a
                    .iter()
                    .map(|a| crate::protocol::AppData { name: a.name.clone(), bundle_id: a.bundle_id.clone() })
                    .collect();
                data = Some(crate::protocol::Data::Apps { apps });
                a.iter().map(|a| format!("{}\t{}", a.name, a.bundle_id)).collect::<Vec<_>>().join("\n")
            }),
            Request::LaunchApp { app } => self.launch_app(g, &app).await.map(|(t, alert)| {
                outcome.alert_reported = alert;
                t
            }),
            Request::TerminateApp { app } => self.terminate_app(g, &app).await,
            Request::OpenUrl { url } => self.open_url(g, &url).await.map(|(t, alert)| {
                outcome.alert_reported = alert;
                t
            }),
            Request::AlertCheck => self.alert_check(g).await.map(|(text, alert)| {
                data = Some(crate::protocol::Data::Alert { text: alert });
                text
            }),

            // answered before the device lock is waited for (`Daemon::unlock_reset_now`)
            Request::UnlockReset | Request::UnlockResetDevice { .. } => unreachable!("unlock_reset_now"),
            Request::ListDevices => return self.dispatch_host(g, req),
            // its own lane: a switch lets go of the device lock while it waits ([`crate::switch`])
            Request::AppLogs { process, grep, since_secs, limit, errors_only } => {
                self.app_logs(g, &process, &grep, Duration::from_secs(since_secs), limit, errors_only).await
            }
            Request::Daemon
            | Request::AndroidUnlock { .. }
            | Request::Resign { .. }
            | Request::InstallApp { .. }
            | Request::Doctor
            | Request::WifiPair { .. }
            | Request::WifiIosPair { .. }
            | Request::WifiIosPin { .. }
            | Request::WifiIosList
            | Request::WifiPairQr { .. }
            | Request::WifiConnect { .. }
            | Request::WifiDisconnect { .. }
            | Request::WifiEnable { .. }
            | Request::WifiList
            | Request::CrashReports { .. }
            | Request::UninstallApp { .. }
            | Request::WebTargets
            | Request::WebEval { .. }
            | Request::TaskOpen { .. }
            | Request::TaskEvents { .. }
            | Request::TaskList
            | Request::TaskControl { .. }
            | Request::TaskAgent
            | Request::TaskCheck
            | Request::TaskStep { .. }
            | Request::TaskStepDone { .. }
            | Request::TaskConfirm { .. }
            | Request::TaskNote { .. }
            | Request::TaskFinish { .. }
            | Request::SelectDevice { .. }
            | Request::SetupStep { .. }
            | Request::WdaForward { .. }
            | Request::PinCurrent { .. } => unreachable!("other lanes"),
        };
        let r = r.map(|t| Response::text_data(t, outcome, data)).unwrap_or_else(crate::error::Error::response);
        with_unlock_note(r, g.ios.dev.unlocked.take())
    }
}
