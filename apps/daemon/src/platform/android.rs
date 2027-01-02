//! Local ADB discovery and execution.
use super::*;
use phone_use_protocol::{Delivery, FailureStage, Response, TransportKind};
use std::collections::{BTreeMap, HashMap};

impl<S: phone_use_android::Shell + 'static, I: phone_use_android::Images + 'static> Executor
    for phone_use_android::AndroidExecutor<S, I>
{
    async fn handle(&mut self, request: Request) -> Response {
        if matches!(request, Request::AndroidUnlock { .. }) {
            return phone_use_android::AndroidExecutor::handle(self, request).await;
        }
        match serde_json::to_value(request) {
            Ok(json) => self.handle_json(json).await,
            Err(e) => Response::error(e.to_string()).with_failure(Delivery::NotSent, FailureStage::Preflight),
        }
    }
    fn take_timing(&self) -> String {
        self.take_timing()
    }
    fn reconcile_input(&mut self) {
        phone_use_android::AndroidExecutor::reconcile_input(self);
    }
    fn prepare_cancellation(&mut self) -> Option<phone_use_android::execution_core::context::CancelHandle> {
        self.prepare_cancellation()
    }
    async fn foreground(&mut self) -> Response {
        match self.foreground_package().await {
            Ok(package) => Response::text(package),
            Err(e) => Response::error(e.to_string()),
        }
    }
}

/// ADB names a connection, while leases, tasks and selection name a physical phone.
#[derive(Default)]
pub(super) struct AndroidDiscovery {
    hardware: HashMap<String, (Option<u64>, String)>,
    logical: HashMap<String, String>,
}

impl AndroidDiscovery {
    pub(super) fn hardware_serial(&self, transport: &str) -> Option<&str> {
        self.hardware.get(transport).map(|(_, id)| id.as_str())
    }

    /// Probe new transports concurrently outside the device lock. Never infer identity from a model name.
    pub(super) async fn identify(&mut self, server: &AdbServer, entries: &[DeviceEntry], selected: Option<&str>) {
        self.hardware.retain(|serial, (tid, _)| {
            tid.is_some() && entries.iter().any(|e| &e.serial == serial && &e.transport_id == tid)
        });
        let mut probes = tokio::task::JoinSet::new();
        for e in entries.iter().filter(|e| e.ready() && !self.hardware.contains_key(&e.serial)) {
            let (server, serial, tid) = (server.clone(), e.serial.clone(), e.transport_id);
            probes.spawn(async move {
                let hw = server.hardware_serial(&serial).await;
                (serial, tid, hw)
            });
        }
        while let Some(result) = probes.join_next().await {
            if let Ok((serial, tid, Some(hw))) = result {
                self.hardware.insert(serial, (tid, hw));
            }
        }
        // Honor a legacy pin (including a TCP address) when we learn its hardware ID.
        if let Some(serial) = selected.and_then(|id| id.strip_prefix("android:"))
            && let Some((_, hw)) = self.hardware.get(serial)
        {
            self.logical.entry(hw.clone()).or_insert_with(|| serial.to_owned());
        }
        // Keep the first logical ID across unplug/replug. Prefer the USB serial on initial dual discovery.
        for e in entries.iter().filter(|e| e.transport() == TransportKind::Usb) {
            if let Some((_, hw)) = self.hardware.get(&e.serial) {
                self.logical.entry(hw.clone()).or_insert_with(|| e.serial.clone());
            }
        }
        for (_, hw) in self.hardware.values() {
            self.logical.entry(hw.clone()).or_insert_with(|| hw.clone());
        }
    }

    pub(super) fn routes(&self, mut entries: Vec<DeviceEntry>) -> BTreeMap<String, DeviceEntry> {
        entries.sort_by_key(|e| (!e.ready(), e.transport() != TransportKind::Usb, e.serial.clone()));
        let mut routes = BTreeMap::new();
        for e in entries {
            let serial = self.hardware.get(&e.serial).and_then(|(_, hw)| self.logical.get(hw)).unwrap_or(&e.serial);
            routes.entry(format!("android:{serial}")).or_insert(e);
        }
        routes
    }

    pub(super) fn note_android(&self, g: &mut Inner, server: &AdbServer, found: Result<Vec<DeviceEntry>, ()>) {
        g.adb_available = found.is_ok();
        let entries = found.unwrap_or_default();
        g.adb_wifi = entries
            .iter()
            .filter(|e| e.transport() == TransportKind::Wifi)
            .map(|e| (e.serial.clone(), e.state.clone()))
            .collect();
        let routes = self.routes(entries);
        g.peers.retain(|id, d| d.identity.platform != Platform::Android || routes.contains_key(id));
        for (id, e) in routes {
            let ready = e.ready();
            let identity = DeviceRecord {
                platform: Platform::Android,
                transport: Some(e.transport()),
                adb_serial: Some(e.serial.clone()),
                id: id.clone(),
                name: e.model.clone(),
                model: e.model,
                state: e.state,
            };
            let device = g.peers.entry(id).or_insert_with(|| Device { identity: identity.clone(), actor: None });
            if device.identity.adb_serial != identity.adb_serial {
                device.actor = None;
                g.elements_cache = None;
            }
            device.identity = identity;
            if !ready {
                device.actor = None;
            } else if device.actor.as_ref().is_none_or(|a| a.0.is_closed()) {
                let shell = server.shell(e.serial.clone());
                match Actor::spawn(move || {
                    phone_use_android::AndroidExecutor::new(e.serial, shell, phone_use_android::NativeImages)
                }) {
                    Ok(actor) => device.actor = Some(actor),
                    Err(e) => tracing::warn!("starting Android actor: {e}"),
                }
            }
        }
    }
}
