//! One native HDC connection per actor. USB and TCP can both be live for the same serial.
#[cfg(test)]
mod tests;
use super::{Actor, Device, DeviceRecord, Executor, Platform};
use crate::core::{Daemon, Inner};
use phone_use_harmony::{
    Abort, HdcDevice, HdcKeypair, Host, Transport,
    native::{self, NativeHost, NativeUsbProvider, Session},
};
use phone_use_protocol::{Delivery, FailureStage, Request, Response, TransportKind};
use std::{cell::RefCell, collections::BTreeMap, path::PathBuf, rc::Rc, time::Duration};
use tokio::{sync::watch, time::Instant};

struct HarmonyExecutor<T: Transport> {
    connection: Rc<RefCell<Option<Session<T, NativeHost>>>>,
    identity: watch::Receiver<DeviceRecord>,
    task: tokio::task::JoinHandle<()>,
}
impl<T: Transport> Drop for HarmonyExecutor<T> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl<T: Transport + 'static> HarmonyExecutor<T> {
    fn new<F>(
        dir: PathBuf,
        status: watch::Sender<DeviceRecord>,
        open: impl FnOnce(HdcKeypair, NativeHost) -> F + 'static,
    ) -> Self
    where
        F: Future<Output = anyhow::Result<Session<T, NativeHost>>> + 'static,
    {
        let connection = Rc::new(RefCell::new(None));
        let saved = connection.clone();
        let identity = status.subscribe();
        let updates = status.clone();
        let host = NativeHost::new(move |message| {
            updates.send_modify(|i| {
                i.state =
                    if message.contains("允许 USB 调试") { "unauthorized".into() } else { "connecting".into() };
            });
        });
        let task = tokio::task::spawn_local(async move {
            let result = async {
                let key = tokio::task::spawn_blocking(move || native::load_or_create_key(&dir)).await??;
                open(key, host.clone()).await
            }
            .await;
            match result {
                Ok(session) => {
                    let device = session.device.clone();
                    *saved.borrow_mut() = Some(session);
                    status.send_modify(|i| {
                        i.id = device.device_id().into();
                        i.name = device.device_name();
                        i.model = i.name.clone();
                        i.state = "device".into();
                    });
                    Self::monitor(&device).await;
                    let reason = device.status_message();
                    host.trace(&reason);
                    status.send_modify(|i| i.state = reason);
                    saved.borrow_mut().take();
                }
                Err(e) => {
                    let reason = format!("{e:#}");
                    host.trace(&reason);
                    status.send_modify(|i| i.state = reason);
                }
            }
        });
        Self { connection, identity, task }
    }

    async fn monitor(device: &HdcDevice<T, NativeHost>) {
        let mut probe = Instant::now();
        while !device.is_closed() {
            tokio::time::sleep(Duration::from_millis(250)).await;
            if T::TCP && probe.elapsed() >= Duration::from_secs(20) && !device.is_closed() {
                // EOF alone cannot detect a phone that has silently left the LAN.
                let abort = Abort::new();
                let check = device.exec_shell_text("echo phone-use", 5000, &abort);
                if !matches!(tokio::time::timeout(Duration::from_secs(6), check).await, Ok(Ok(_))) {
                    device.fail("HDC TCP health check failed");
                }
                probe = Instant::now();
            }
        }
    }

    fn device(&self) -> Result<HdcDevice<T, NativeHost>, Response> {
        self.connection.borrow().as_ref().filter(|s| s.device.is_ready()).map(|s| s.device.clone()).ok_or_else(|| {
            Response::error(self.identity.borrow().hint()).with_failure(Delivery::NotSent, FailureStage::Preflight)
        })
    }
}

impl<T: Transport + 'static> Executor for HarmonyExecutor<T> {
    fn reconcile_input(&mut self) {
        if let Ok(device) = self.device() {
            device.reconcile_input();
        }
    }
    fn prepare_cancellation(&mut self) -> Option<phone_use_android::execution_core::context::CancelHandle> {
        self.device().ok().and_then(|device| device.prepare_cancellation())
    }
    async fn handle(&mut self, request: Request) -> Response {
        let mut device = match self.device() {
            Ok(d) => d,
            Err(r) => return r,
        };
        if let Request::WifiEnable { port, .. } = request {
            return match native::enable_tcp(&device, port, &Abort::new()).await {
                Ok(addr) => Response::text(addr),
                Err(e) => Response::error(format!("{e:#}")),
            };
        }
        device.handle(request).await
    }
    fn take_timing(&self) -> String {
        String::new()
    }
    async fn foreground(&mut self) -> Response {
        match self.device() {
            Ok(mut device) => device.foreground().await,
            Err(r) => r,
        }
    }
}

impl<T: phone_use_harmony::Transport + 'static, H: Host + 'static> Executor for HdcDevice<T, H> {
    fn reconcile_input(&mut self) {
        HdcDevice::reconcile_input(self);
    }
    fn prepare_cancellation(&mut self) -> Option<phone_use_android::execution_core::context::CancelHandle> {
        HdcDevice::prepare_cancellation(self)
    }
    async fn handle(&mut self, request: Request) -> Response {
        let request = match serde_json::to_value(request) {
            Ok(r) => r,
            Err(e) => return Response::error(e.to_string()),
        };
        let abort = Abort::new();
        // Cancellation drops this guard. Already-sent gestures must never be replayed.
        struct Cancel(Abort);
        impl Drop for Cancel {
            fn drop(&mut self) {
                self.0.abort();
            }
        }
        let _cancel = Cancel(abort.clone());
        let response = self.execute(request, &abort).await;
        serde_json::from_value(response).unwrap_or_else(|e| Response::error(format!("Invalid HDC response: {e}")))
    }
    fn take_timing(&self) -> String {
        String::new()
    }
    async fn foreground(&mut self) -> Response {
        match self.exec_shell_text("aa dump -l", 15_000, &Abort::new()).await {
            Ok(out) => Response::text(phone_use_harmony::parse::parse_foreground_bundle(&out).unwrap_or_default()),
            Err(e) => Response::error(e.to_string()),
        }
    }
}

/// Actors are keyed by endpoint, while the public peer table is keyed by authenticated serial.
#[derive(Default)]
pub(crate) struct HarmonyRoutes {
    wifi: BTreeMap<String, Link>,
    pending_usb: BTreeMap<String, Device>,
}

struct Link {
    actor: Actor,
    next: Option<Instant>,
    delay: Duration,
}

impl Link {
    fn new(actor: Actor) -> Self {
        Self { actor, next: None, delay: super::wifi::FIRST_RETRY }
    }

    fn status(&self) -> DeviceRecord {
        self.actor.1.as_ref().expect("HDC status").borrow().clone()
    }

    fn retry_due(&mut self, now: Instant) -> bool {
        let record = self.status();
        if !self.actor.0.is_closed() {
            match record.state.as_str() {
                "device" => {
                    self.delay = super::wifi::FIRST_RETRY;
                    return false;
                }
                "connecting" | "unauthorized" => return false,
                reason if reason.starts_with("HDC authorization refused") => return false,
                _ => {}
            }
        }
        let next = self.next.get_or_insert(now + self.delay);
        if now < *next {
            return false;
        }
        self.delay = (self.delay * 2).min(super::wifi::MAX_RETRY);
        self.next = None;
        true
    }
}

impl Inner {
    fn restore_harmony_usb(&mut self) -> Option<Actor> {
        let previous = self.current_id().and_then(|id| self.peers.get(id))
            .filter(|d| d.identity.platform == Platform::Harmony)
            .and_then(|d| d.actor.clone());
        self.peers.retain(|_, d| {
            d.identity.platform != Platform::Harmony || d.identity.transport != Some(TransportKind::Wifi)
        });
        self.peers.append(&mut self.harmony.pending_usb);
        previous
    }

    fn prefer_ready_usb(&mut self, previous: Option<Actor>) {
        for link in self.harmony.wifi.values() {
            let identity = link.status();
            if identity.state != "device" || link.actor.0.is_closed() {
                continue;
            }
            let id = identity.id.clone();
            if self.peers.get(&id).is_some_and(|d| d.identity.state == "device" && d.actor.is_some()) {
                continue;
            }
            if let Some(usb) = self.peers.insert(id.clone(), Device { identity, actor: Some(link.actor.clone()) }) {
                self.harmony.pending_usb.insert(id, usb);
            }
        }
        if let Some(previous) = previous {
            let current = self.current_id().and_then(|id| self.peers.get(id)).and_then(|d| d.actor.as_ref());
            if current.is_none_or(|actor| !previous.0.same_channel(&actor.0)) {
                self.elements_cache = None;
            }
        }
    }

    pub(super) fn set_harmony_wifi(&mut self, addr: String, actor: Option<Actor>) {
        let previous = self.restore_harmony_usb();
        if let Some(actor) = actor {
            self.harmony.wifi.insert(addr, Link::new(actor));
        } else {
            self.harmony.wifi.remove(&addr);
        }
        self.prefer_ready_usb(previous);
    }

    /// Match the active actor, since multiple endpoints can authenticate as the same serial.
    pub(crate) fn harmony_endpoint(&self, actor: &Actor) -> Option<&str> {
        self.harmony.wifi.iter().find_map(|(addr, link)| {
            actor.0.same_channel(&link.actor.0).then_some(addr.as_str())
        })
    }

    pub(crate) fn harmony_wifi_state(&self, addr: &str) -> Option<String> {
        let link = self.harmony.wifi.get(addr)?;
        let state = link.status().state;
        Some(if state == "device" && link.actor.0.is_closed() { "offline".into() } else { state })
    }

    pub(super) fn has_harmony_wifi(&self, addr: &str) -> bool {
        self.harmony.wifi.contains_key(addr)
    }

    pub(super) fn harmony_actor(&self, addr: &str) -> Option<Actor> {
        let link = self.harmony.wifi.get(addr)?;
        (matches!(link.status().state.as_str(), "connecting" | "unauthorized" | "device") && !link.actor.0.is_closed())
            .then(|| link.actor.clone())
    }
}

impl Daemon {
    pub(super) fn spawn_harmony_tcp(&self, addr: String, enabling: bool) -> std::io::Result<Actor> {
        let (tx, rx) = watch::channel(DeviceRecord {
            id: format!("harmony:{addr}"), platform: Platform::Harmony, transport: Some(TransportKind::Wifi),
            name: addr.clone(), model: String::new(), state: "connecting".into(), adb_serial: None,
        });
        let dir = self.cfg.data_dir.join("hdc");
        let mut actor = Actor::spawn(move || {
            HarmonyExecutor::new(dir, tx, move |key, host| async move {
                // tmode can restart hdcd. Only retry a refused socket, never authentication.
                let mut delays = [250, 500, 1000, 2000].into_iter();
                loop {
                    let result = native::connect_tcp(&addr, key.clone(), host.clone(), &Abort::new(), Default::default()).await;
                    let refused = result.as_ref().err().and_then(|e| e.downcast_ref::<std::io::Error>())
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::ConnectionRefused);
                    let Some(ms) = delays.next().filter(|_| enabling && refused) else { return result };
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                }
            })
        })?;
        actor.1 = Some(rx);
        Ok(actor)
    }

    pub(super) fn refresh_harmony_wifi(&self, g: &mut Inner) {
        let previous = g.restore_harmony_usb();
        self.update_harmony_links(g, previous);
    }

    fn update_harmony_links(&self, g: &mut Inner, previous: Option<Actor>) {
        // Both new attempts and retries use the same non-pending targets. A busy management
        // queue defers dialing without hiding a live route or delaying USB failover.
        for addr in self.wifi.harmony_targets() {
            if let Some(link) = g.harmony.wifi.get_mut(&addr) {
                if link.retry_due(Instant::now()) && let Ok(actor) = self.spawn_harmony_tcp(addr, false) {
                    link.actor = actor;
                }
            } else if let Ok(actor) = self.spawn_harmony_tcp(addr.clone(), false) {
                g.harmony.wifi.insert(addr, Link::new(actor));
            }
        }
        g.prefer_ready_usb(previous);
    }

    pub(super) fn note_harmony(&self, g: &mut Inner, found: Vec<native::DeviceInfo>) {
        let previous = g.restore_harmony_usb();
        for device in g.peers.values_mut().filter(|d| d.identity.platform == Platform::Harmony) {
            if let Some(status) = device.actor.as_ref().and_then(|a| a.1.as_ref()) {
                device.identity = status.borrow().clone();
            }
            if device.actor.as_ref().is_some_and(|a| a.0.is_closed()) {
                device.identity.state = "设备执行线程已停止".into();
                device.actor = None;
            }
        }
        g.peers.retain(|id, d| {
            d.identity.platform != Platform::Harmony
                || found.iter().any(|e| id == &format!("harmony:{}", e.serial))
                // Keep the actor and its original authorization deadline across a USB function reset.
                || matches!(d.identity.state.as_str(), "connecting" | "unauthorized")
        });
        // Claiming HDC is exclusive for the lifetime of a session. Do not let discovery in a named
        // instance (or a default instance beside it) steal another instance's USB interface.
        let ids: Vec<_> = found.iter().map(|e| format!("harmony:{}", e.serial)).collect();
        let switchable = self.switchable(g.current_id(), ids.iter().map(String::as_str));
        for e in found {
            let id = format!("harmony:{}", e.serial);
            let blocked = self.cfg.udid.as_ref().is_some_and(|p| !p.eq_ignore_ascii_case(&id))
                || switchable.no_switch
                || switchable.elsewhere.contains_key(&id);
            let identity = DeviceRecord {
                platform: Platform::Harmony,
                transport: Some(phone_use_protocol::TransportKind::Usb),
                adb_serial: None,
                id: id.clone(),
                name: e.product.clone(),
                model: e.product,
                state: "connecting".into(),
            };
            let device = g.peers.entry(id).or_insert_with(|| Device { identity, actor: None });
            if blocked {
                device.actor = None;
                device.identity.state = "USB 接口留给控制此设备的实例".into();
                continue;
            }
            // A reset can detach and reattach between two polls. The old endpoint handles are dead even
            // when this serial never disappeared from a discovery snapshot. Refusal/timeouts stay final.
            if device.identity.state.starts_with("鸿蒙 USB 连接已断开")
                || device.identity.state.starts_with("无法独占鸿蒙 USB 调试接口")
            {
                device.actor = None;
                device.identity.state = "connecting".into();
            }
            if let Some(actor) = &device.actor {
                if let Some(status) = &actor.1 {
                    device.identity = status.borrow().clone();
                }
            } else {
                device.identity.state = "connecting".into();
                let (tx, rx) = watch::channel(device.identity.clone());
                let dir = self.cfg.data_dir.join("hdc");
                match Actor::spawn(move || HarmonyExecutor::new(dir, tx, move |key, host| async move {
                    native::connect(&NativeUsbProvider, &e.serial, key, host, &Abort::new(), Default::default()).await
                })) {
                    Ok(mut actor) => {
                        actor.1 = Some(rx);
                        device.actor = Some(actor);
                    }
                    Err(e) => device.identity.state = format!("无法启动鸿蒙设备执行线程：{e}"),
                }
            }
        }
        self.update_harmony_links(g, previous);
    }
}
