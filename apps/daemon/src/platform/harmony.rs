//! One native HDC connection owned by the shared device LocalSet actor.
use super::{Actor, Device, DeviceRecord, Executor, Platform};
use crate::core::{Daemon, Inner};
use phone_use_harmony::{
    Abort, HdcDevice, Host,
    native::{self, NativeHost, NativeUsb, NativeUsbProvider, Session},
};
use phone_use_protocol::{Delivery, FailureStage, Request, Response};
use std::{cell::RefCell, path::PathBuf, rc::Rc};
use tokio::sync::watch;

type Connection = Session<NativeUsb, NativeHost>;

pub(super) struct HarmonyExecutor {
    connection: Rc<RefCell<Option<Connection>>>,
    identity: watch::Receiver<DeviceRecord>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for HarmonyExecutor {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl HarmonyExecutor {
    fn new(serial: String, dir: PathBuf, status: watch::Sender<DeviceRecord>) -> Self {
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
                native::connect(&NativeUsbProvider, &serial, key, host.clone(), &Abort::new(), Default::default()).await
            }
            .await;
            match result {
                Ok(session) => {
                    status.send_modify(|i| {
                        i.name = session.device.device_name();
                        i.model = i.name.clone();
                        i.state = "device".into();
                    });
                    *saved.borrow_mut() = Some(session);
                    loop {
                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                        let reason =
                            saved.borrow().as_ref().filter(|s| s.device.is_closed()).map(|s| s.device.status_message());
                        if let Some(reason) = reason {
                            host.trace(&reason);
                            status.send_modify(|i| i.state = reason);
                            saved.borrow_mut().take();
                            break;
                        }
                    }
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

    fn device(&self) -> Result<HdcDevice<NativeUsb, NativeHost>, Response> {
        self.connection.borrow().as_ref().filter(|s| s.device.is_ready()).map(|s| s.device.clone()).ok_or_else(|| {
            Response::error(self.identity.borrow().hint()).with_failure(Delivery::NotSent, FailureStage::Preflight)
        })
    }
}

impl Executor for HarmonyExecutor {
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

impl Daemon {
    pub(super) fn note_harmony(&self, g: &mut Inner, found: Vec<native::DeviceInfo>) {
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
                match Actor::spawn(move || HarmonyExecutor::new(e.serial, dir, tx)) {
                    Ok(mut actor) => {
                        actor.1 = Some(rx);
                        device.actor = Some(actor);
                    }
                    Err(e) => device.identity.state = format!("无法启动鸿蒙设备执行线程：{e}"),
                }
            }
        }
    }
}
