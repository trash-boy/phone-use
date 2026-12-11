//! Local ADB discovery and execution.
use super::*;
use ictl_protocol::{Delivery, FailureStage, Response};

impl<S: ictl_adb::Shell + 'static, I: ictl_adb::Images + 'static> Executor for ictl_adb::AndroidExecutor<S, I> {
    async fn handle(&mut self, request: Request) -> Response {
        match serde_json::to_value(request) {
            Ok(json) => self.handle_json(json).await,
            Err(e) => Response::error(e.to_string()).with_failure(Delivery::NotSent, FailureStage::Preflight),
        }
    }
    fn take_timing(&self) -> String {
        self.take_timing()
    }
    fn reconcile_input(&mut self) {
        ictl_adb::AndroidExecutor::reconcile_input(self);
    }
    fn prepare_cancellation(&mut self) -> Option<ictl_adb::execution_core::context::CancelHandle> {
        self.prepare_cancellation()
    }
    async fn foreground(&mut self) -> Response {
        match self.foreground_package().await {
            Ok(package) => Response::text(package),
            Err(e) => Response::error(e.to_string()),
        }
    }
}

impl Daemon {
    pub(crate) fn note_android(&self, g: &mut Inner, server: &AdbServer, found: Result<Vec<DeviceEntry>, ()>) {
        g.adb_available = found.is_ok();
        let entries = found.unwrap_or_default();
        g.peers.retain(|id, d| {
            d.identity.platform != Platform::Android || entries.iter().any(|e| id == &format!("android:{}", e.serial))
        });
        for e in entries {
            let id = format!("android:{}", e.serial);
            let ready = e.ready();
            let identity = DeviceRecord {
                platform: Platform::Android,
                id: id.clone(),
                name: e.model.clone(),
                model: e.model,
                state: e.state,
            };
            let device = g.peers.entry(id).or_insert_with(|| Device { identity: identity.clone(), actor: None });
            device.identity = identity;
            if !ready {
                device.actor = None;
            } else if device.actor.as_ref().is_none_or(|a| a.0.is_closed()) {
                let shell = server.shell(e.serial.clone());
                match Actor::spawn(move || ictl_adb::AndroidExecutor::new(e.serial, shell, ictl_adb::NativeImages)) {
                    Ok(actor) => device.actor = Some(actor),
                    Err(e) => tracing::warn!("starting Android actor: {e}"),
                }
            }
        }
    }
}
