use super::*;
use crate::core::CallCtx;
use phone_use_protocol::{Delivery, FailureStage, Response};
use std::sync::Mutex;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

mod wifi_tests;

struct FakeAdb {
    server: AdbServer,
    port: u16,
    list: Arc<Mutex<String>>,
    commands: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeAdb {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn request(s: &mut (impl tokio::io::AsyncRead + Unpin)) -> Option<String> {
    tokio::time::timeout(Duration::from_millis(500), async {
        let mut len = [0; 4];
        s.read_exact(&mut len).await.ok()?;
        if !len.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let n = usize::from_str_radix(std::str::from_utf8(&len).ok()?, 16).ok()?;
        if n == 0 {
            return None;
        }
        let mut bytes = vec![0; n];
        s.read_exact(&mut bytes).await.ok()?;
        String::from_utf8(bytes).ok()
    })
    .await
    .ok()
    .flatten()
}

impl FakeAdb {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = AdbServer::at("127.0.0.1", port).with_mdns(listener.local_addr().unwrap());
        let list = Arc::new(Mutex::new(String::new()));
        let commands = Arc::new(Mutex::new(Vec::new()));
        let (listed, ran) = (list.clone(), commands.clone());
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(120, 240).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let task = tokio::spawn(async move {
            loop {
                let (mut s, _) = listener.accept().await.unwrap();
                let Some(first) = request(&mut s).await else {
                    continue;
                };
                let reply = match first.as_str() {
                    "host:pair:012345:phone:42" => Some("Successfully paired to phone:42"),
                    "host:connect:10.0.0.9:5555" => Some("connected to 10.0.0.9:5555"),
                    "host:disconnect:10.0.0.9:5555" => Some("disconnected 10.0.0.9:5555"),
                    "host:connect:bad:1" => Some("failed to connect"),
                    _ => None,
                };
                if let Some(reply) = reply {
                    ran.lock().unwrap().push(first);
                    let _ = s.write_all(format!("OKAY{:04x}{reply}", reply.len()).as_bytes()).await;
                    continue;
                }
                if first != "host:devices-l" && !first.starts_with("host:transport:") {
                    continue;
                }
                if s.write_all(b"OKAY").await.is_err() {
                    continue;
                }
                if first == "host:devices-l" {
                    let list = listed.lock().unwrap().clone();
                    let _ = s.write_all(format!("{:04x}{list}", list.len()).as_bytes()).await;
                } else {
                    let Some(cmd) = request(&mut s).await else {
                        continue;
                    };
                    ran.lock().unwrap().push(cmd.clone());
                    if s.write_all(b"OKAY").await.is_err() {
                        continue;
                    }
                    let bytes = if cmd == "exec:getprop ro.serialno" {
                        if first.ends_with("OTHER") { b"UNKNOWN\n".to_vec() } else { b"HW-123\n".to_vec() }
                    } else if cmd == "exec:ip -4 addr show wlan0" {
                        b"inet 10.0.0.9/24\n".to_vec()
                    } else if cmd == "tcpip:5555" {
                        b"restarting in TCP mode port: 5555\n".to_vec()
                    } else if cmd.contains("screencap") {
                        ran.lock().unwrap().push(first);
                        png.get_ref().clone()
                    } else if cmd.contains("wm size") {
                        b"Physical size: 120x240\n".to_vec()
                    } else if cmd.contains("mCurrentFocus") {
                        b"mCurrentFocus=Window{a com.example/.Main}".to_vec()
                    } else {
                        Vec::new()
                    };
                    let _ = s.write_all(&bytes).await;
                }
            }
        });
        Self { server, port, list, commands, task }
    }
}

async fn scan(d: &Daemon, adb: &FakeAdb) {
    let found = discover(&adb.server).await;
    let mut g = d.inner.lock().await;
    AndroidDiscovery::default().note_android(&mut g, &adb.server, found);
    d.publish(&g);
}

async fn call(d: &Arc<Daemon>, req: Request) -> Response {
    phone_use_l10n::scope(phone_use_l10n::Lang::En, d.handle(req, Instant::now(), CallCtx::default())).await
}

fn text(r: Response) -> String {
    match r {
        Response::Text { text, .. } => text,
        r => panic!("{r:?}"),
    }
}

#[tokio::test]
async fn discovery_selection_and_dispatch_use_the_local_server() {
    tokio::task::LocalSet::new().run_until(async {
        let (d, dir) = crate::core::tests::test_daemon("android-dispatch");
        let adb = FakeAdb::new().await;
        *adb.list.lock().unwrap() = "SERIAL unauthorized model:Pixel_9\n".into();
        scan(&d, &adb).await;
        let listed = text(call(&d, Request::ListDevices).await);
        assert!(listed.contains("Android") && listed.contains("android:SERIAL") && listed.contains("RSA"), "{listed}");
        assert!(adb.commands.lock().unwrap().is_empty());
        assert!(text(call(&d, Request::SelectDevice { device: "SERIAL".into(), exact: false }).await).contains("RSA"));
        assert!(matches!(call(&d, Request::Tap { x: 10., y: 20., count: 1 }).await,
            Response::Error { failure: Some(phone_use_protocol::ActionFailure { delivery: Delivery::NotSent, .. }), .. }));

        *adb.list.lock().unwrap() = "SERIAL device model:Pixel_9\n".into();
        scan(&d, &adb).await;
        {
            let mut g = d.inner.lock().await;
            assert!(matches!(d.round_target(&mut g).await, crate::claim::Round::Peer(id) if id == "android:SERIAL"));
            d.online_peer(&mut g, "android:SERIAL").await;
            d.publish(&g);
        }
        assert!(matches!(call(&d, Request::Screenshot { region: None }).await, Response::Image { .. }));
        assert!(text(call(&d, Request::Tap { x: 10., y: 20., count: 1 }).await).contains("Tapped"));
        assert!(adb.commands.lock().unwrap().iter().any(|c| c.contains("input tap 10 20")));
        let count = adb.commands.lock().unwrap().len();
        for req in [Request::Resign { force: true }, Request::InstallApp { path: "/tmp/a.ipa".into() },
            Request::UninstallApp { app: "com.example".into() }, Request::WebTargets, Request::UnlockReset,
            Request::CrashReports { filter: String::new(), name: String::new() }] {
            let expected = if matches!(&req, Request::Resign { .. }) && !cfg!(feature = "ios-signing") {
                phone_use_l10n::with_lang(phone_use_l10n::Lang::En, phone_use_l10n::ios_signing_unavailable)
            } else { "is not supported on" };
            let r = call(&d, req).await;
            assert!(matches!(r, Response::Error { ref message, failure: Some(phone_use_protocol::ActionFailure { delivery: Delivery::NotSent, .. }), .. } if message.contains(expected)), "{r:?}");
        }
        assert_eq!(adb.commands.lock().unwrap().len(), count);
        let snapshot = text(call(&d, Request::Daemon).await);
        let snapshot: crate::Snapshot = serde_json::from_str(&snapshot).unwrap();
        assert_eq!(snapshot.device.unwrap().udid, "android:SERIAL");
        assert_eq!(snapshot.peer_devices[0].platform, Platform::Android);
        assert!(snapshot.adb_available);
        assert!(text(call(&d, Request::Doctor).await).contains("Android"));
        assert!(text(call(&d, Request::SelectDevice { device: "Pixel 9".into(), exact: false }).await).contains("selected"));
        // PinCurrent uses the same identity and lease as instance registration.
        d.pin_current("android:SERIAL", &d.selection_token()).await.unwrap();
        assert!(matches!(crate::lease::try_claim(&d.cfg.devices_dir(), "android:SERIAL", crate::lease::Holder::instance("other")).unwrap(), crate::lease::Claim::Held(_)));
        // A caller bound to an iPhone cannot act on this Android phone.
        let r = d.handle(Request::Tap { x: 10., y: 20., count: 1 }, Instant::now(), CallCtx { expect_udid: Some("ios-udid".into()), ..Default::default() }).await;
        assert!(matches!(r, Response::Error { .. }));
        // Closing the switch gate prevents actions on Android too.
        d.gate.close();
        assert!(matches!(call(&d, Request::Tap { x: 10., y: 20., count: 1 }).await, Response::Error { .. }));
        d.gate.reopen();
        assert_eq!(adb.commands.lock().unwrap().len(), count);
        *adb.list.lock().unwrap() = String::new();
        scan(&d, &adb).await;
        assert!(d.inner.lock().await.peers.is_empty());
        let mut g = d.inner.lock().await;
        assert!(matches!(d.round_target(&mut g).await, crate::claim::Round::Offline));
        drop(g);
        std::fs::remove_dir_all(dir).unwrap();
    }).await;
}

#[tokio::test]
async fn stalled_discovery_is_bounded_and_missing_server_is_quiet() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = AdbServer::at("127.0.0.1", listener.local_addr().unwrap().port());
    let began = Instant::now();
    assert!(discover(&server).await.is_err()); // TCP accepts but never answers OKAY
    assert!(began.elapsed() < Duration::from_secs(2));
    drop(listener);
    assert!(discover(&server).await.is_err());
    let (d, dir) = crate::core::tests::test_daemon("android-missing");
    let mut g = d.inner.lock().await;
    AndroidDiscovery::default().note_android(&mut g, &server, Err(()));
    assert!(!g.adb_available && g.peers.is_empty());
    assert!(adb_hint().contains("adb start-server"));
    drop(g);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn non_send_executors_stay_on_their_actor_thread_and_keep_language() {
    struct LocalShell(std::rc::Rc<std::cell::Cell<u32>>, std::thread::ThreadId);
    impl phone_use_android::Shell for LocalShell {
        async fn exec(&self, command: &str, _: Duration) -> anyhow::Result<Vec<u8>> {
            assert_eq!(std::thread::current().id(), self.1);
            self.0.set(self.0.get() + 1);
            assert!(command.contains("keyevent"));
            Ok(Vec::new())
        }
    }
    let caller = std::thread::current().id();
    let actor = Actor::spawn(move || {
        assert_ne!(std::thread::current().id(), caller);
        phone_use_android::AndroidExecutor::new(
            "LOCAL",
            LocalShell(Default::default(), std::thread::current().id()),
            phone_use_android::NativeImages,
        )
    })
    .unwrap();
    let r = phone_use_l10n::scope(
        phone_use_l10n::Lang::En,
        actor.handle_leased(Request::PressButton { button: "home".into() }, None),
    )
    .await;
    assert_eq!(text(r), "Pressed home");
}

/// No listening sockets required: the real AndroidExecutor + NativeImages, with an Rc-bearing shell.
#[tokio::test]
async fn fake_shell_routes_actions_and_preserves_tasks_leases_and_selection() {
    tokio::task::LocalSet::new().run_until(async {
        struct Shell {
            _local: std::rc::Rc<()>,
            commands: Arc<Mutex<Vec<String>>>,
            png: Vec<u8>,
        }
        impl phone_use_android::Shell for Shell {
            async fn exec(&self, command: &str, _: Duration) -> anyhow::Result<Vec<u8>> {
                self.commands.lock().unwrap().push(command.into());
                Ok(if command.contains("screencap") { self.png.clone() }
                    else if command.starts_with("dumpsys power ") { b"mWakefulness=Awake\nshowing=false\ninputRestricted=false\noccluded=false\nsecure=true".to_vec() }
                    else if command.contains("wm size") { b"Physical size: 120x240\n".to_vec() }
                    else if command.contains("mCurrentFocus") { b"mCurrentFocus=Window{a com.example/.Main}".to_vec() }
                    else { Vec::new() })
            }
        }
        let commands = Arc::new(Mutex::new(Vec::new()));
        let ran = commands.clone();
        let actor = Actor::spawn(move || {
            let mut png = std::io::Cursor::new(Vec::new());
            image::DynamicImage::new_rgb8(120, 240).write_to(&mut png, image::ImageFormat::Png).unwrap();
            phone_use_android::AndroidExecutor::new("SERIAL", Shell { _local: Default::default(), commands: ran, png: png.into_inner() }, phone_use_android::NativeImages)
        }).unwrap();
        let (d, dir) = crate::core::tests::test_daemon("android-fake-shell");
        let server = AdbServer::at("127.0.0.1", 1);
        let entry = |state: &str| DeviceEntry { transport_id: None, serial: "SERIAL".into(), state: state.into(), model: "Pixel".into(), product: "pixel".into() };
        {
            let mut g = d.inner.lock().await;
            AndroidDiscovery::default().note_android(&mut g, &server, Ok(vec![entry("unauthorized")]));
        }
        assert!(text(call(&d, Request::ListDevices).await).contains("RSA"));
        assert!(text(call(&d, Request::SelectDevice { device: "SERIAL".into(), exact: false }).await).contains("RSA"));
        {
            let mut g = d.inner.lock().await;
            AndroidDiscovery::default().note_android(&mut g, &server, Ok(vec![entry("device")]));
            g.peers.get_mut("android:SERIAL").unwrap().actor = Some(actor);
            d.online_peer(&mut g, "android:SERIAL").await;
            d.publish(&g);
        }
        assert!(matches!(call(&d, Request::Screenshot { region: None }).await, Response::Image { .. }));
        assert!(text(call(&d, Request::Tap { x: 10., y: 20., count: 1 }).await).contains("Tapped"));
        assert_eq!(text(call(&d, Request::PressButton { button: "back".into() }).await), "Pressed back");
        assert_eq!(text(call(&d, Request::PressButton { button: "power".into() }).await), "Pressed power");
        let count = commands.lock().unwrap().len();
        for req in [Request::Resign { force: true }, Request::InstallApp { path: "/tmp/a.ipa".into() },
            Request::UninstallApp { app: "com.example".into() }, Request::WebTargets, Request::UnlockReset,
            Request::CrashReports { filter: String::new(), name: String::new() }] {
            let expected = if matches!(&req, Request::Resign { .. }) && !cfg!(feature = "ios-signing") {
                phone_use_l10n::with_lang(phone_use_l10n::Lang::En, phone_use_l10n::ios_signing_unavailable)
            } else { "is not supported on" };
            let r = call(&d, req).await;
            assert!(matches!(r, Response::Error { ref message, failure: Some(phone_use_protocol::ActionFailure { delivery: Delivery::NotSent, .. }), .. } if message.contains(expected)), "{r:?}");
        }
        assert_eq!(commands.lock().unwrap().len(), count);
        let snapshot: crate::Snapshot = serde_json::from_str(&text(call(&d, Request::Daemon).await)).unwrap();
        assert_eq!(snapshot.device.unwrap().udid, "android:SERIAL");
        assert_eq!(snapshot.peer_devices[0].platform, Platform::Android);
        assert!(text(call(&d, Request::Doctor).await).contains("Android"));
        assert!(text(call(&d, Request::SelectDevice { device: "Pixel".into(), exact: false }).await).contains("selected"));
        d.pin_current("android:SERIAL", &d.selection_token()).await.unwrap();
        assert!(matches!(crate::lease::try_claim(&d.cfg.devices_dir(), "android:SERIAL", crate::lease::Holder::instance("other")).unwrap(), crate::lease::Claim::Held(_)));
        let tap = Request::Tap { x: 10., y: 20., count: 1 };
        let r = d.handle(tap.clone(), Instant::now(), CallCtx { expect_udid: Some("ios-udid".into()), ..Default::default() }).await;
        assert!(matches!(r, Response::Error { .. }));
        d.gate.close();
        assert!(matches!(call(&d, tap.clone()).await, Response::Error { .. }));
        d.gate.reopen();
        assert_eq!(commands.lock().unwrap().len(), count);
        // App scopes use the actor's foreground package, under the same task gates.
        let task = d.tasks.open("test", "test", Some("android:SERIAL"), vec!["com.example".into()], None).unwrap();
        let ctx = || CallCtx { task: Some(crate::tasks::Tasks::token_of(&task).to_owned()), ..Default::default() };
        let unlock = Request::AndroidUnlock { check_only: false };
        let bound = || CallCtx { expect_udid: Some("android:SERIAL".into()), ..ctx() };
        for denied in [ctx(), CallCtx{expect_udid:Some("android:OTHER".into()),..ctx()},
            CallCtx{background:true,..bound()}, CallCtx{watched:true,..bound()},
            CallCtx{relay_input_blocked:Some(false),..bound()}] {
            assert!(matches!(d.handle(unlock.clone(), Instant::now(), denied).await, Response::Error{..}));
        }
        assert_eq!(commands.lock().unwrap().len(), count);
        assert_eq!(text(d.handle(unlock, Instant::now(), bound()).await), "unlocked");
        let count = commands.lock().unwrap().len();
        task.control_as_user("pause").unwrap();
        let pending = d.handle(tap.clone(), Instant::now(), ctx());
        tokio::pin!(pending);
        assert!(tokio::time::timeout(Duration::from_millis(30), &mut pending).await.is_err());
        assert_eq!(commands.lock().unwrap().len(), count, "pause sends nothing");
        task.control_as_user("resume").unwrap();
        assert!(matches!(pending.await, Response::Text { .. }));
        task.control_as_user("takeover").unwrap();
        assert!(text(call(&d, tap.clone()).await).contains("Tapped"));
        task.control_as_user("handback").unwrap();
        assert!(matches!(d.handle(tap.clone(), Instant::now(), ctx()).await, Response::Error { .. }), "must observe after handback");
        assert!(matches!(d.handle(Request::Screenshot { region: None }, Instant::now(), ctx()).await, Response::Image { .. }));
        assert!(matches!(d.handle(tap, Instant::now(), ctx()).await, Response::Text { .. }));
        let before_confirm = commands.lock().unwrap().len();
        let confirmation = d.handle(Request::TaskConfirm { action: "test".into(), detail: "test".into() }, Instant::now(), ctx());
        tokio::pin!(confirmation);
        assert!(tokio::time::timeout(Duration::from_millis(30), &mut confirmation).await.is_err());
        assert_eq!(commands.lock().unwrap().len(), before_confirm);
        assert!(matches!(call(&d, Request::TaskControl {
            id: task.id.clone(), action: "confirm".into(), step: None, approve: true, by: None, for_pid: None,
        }).await, Response::Text { .. }));
        assert!(matches!(confirmation.await, Response::Text { .. }));
        task.end(crate::tasks::End::Completed, "done");
        {
            let mut g = d.inner.lock().await;
            AndroidDiscovery::default().note_android(&mut g, &server, Ok(Vec::new()));
            assert!(g.peers.is_empty());
            assert!(matches!(d.round_target(&mut g).await, crate::claim::Round::Offline));
            d.let_go(&mut g).await;
            d.publish(&g);
        }
        assert_eq!(d.controlled_udid(), None);
        // The same selection algorithm continues to choose an iOS device, with the original transport type.
        {
            let mut g = d.inner.lock().await;
            g.persisted.selected_udid = None;
            g.connected.push(phone_use_ios_device::UsbDevice::usb("IOS", 1));
            let mut info = crate::devices::CachedInfo::default();
            info.value = Some(phone_use_ios_device::DeviceInfo { udid: "IOS".into(), product_version: "27.0".into(), ..Default::default() });
            g.infos.insert("IOS".into(), info);
            assert!(matches!(d.round_target(&mut g).await, crate::claim::Round::Device(usb) if usb.udid == "IOS"));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }).await;
}

#[tokio::test]
async fn cancelling_an_actor_request_releases_its_pass_before_the_next_request() {
    struct Local {
        _rc: std::rc::Rc<()>,
        started: Arc<tokio::sync::Notify>,
        stopped: Arc<tokio::sync::Notify>,
    }
    struct Dropped(Arc<tokio::sync::Notify>);
    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.notify_one();
        }
    }
    impl Executor for Local {
        async fn handle(&mut self, request: Request) -> Response {
            if matches!(request, Request::Status) {
                let _guard = Dropped(self.stopped.clone());
                self.started.notify_one();
                std::future::pending::<()>().await;
            }
            Response::text("next")
        }
        fn take_timing(&self) -> String {
            "fake=1x1".into()
        }
    }
    let (started, stopped) = (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Notify::new()));
    let (a, b) = (started.clone(), stopped.clone());
    let actor = Actor::spawn(move || Local { _rc: Default::default(), started: a, stopped: b }).unwrap();
    let gate = Arc::new(crate::admission::Gate::default());
    let pass = gate.admit(None).unwrap();
    let copy = actor.clone();
    let pending = tokio::spawn(async move { copy.handle_leased(Request::Status, Some(pass)).await });
    started.notified().await;
    gate.close();
    assert_eq!(gate.in_progress(), 1);
    pending.abort();
    let _ = pending.await;
    tokio::time::timeout(Duration::from_secs(1), stopped.notified()).await.unwrap();
    gate.drain(Duration::from_secs(1)).await.unwrap();
    assert_eq!(text(actor.handle_leased(Request::PressButton { button: "home".into() }, None).await), "next");
}

#[tokio::test]
async fn automatic_and_named_instances_choose_from_both_platforms() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let server = AdbServer::at("127.0.0.1", 1);
            let entry = || DeviceEntry {
                transport_id: None,
                serial: "SERIAL".into(),
                state: "unauthorized".into(),
                model: "Pixel".into(),
                product: String::new(),
            };
            let ios = || phone_use_ios_device::UsbDevice::usb("IOS", 1);
            let (d, dir) = crate::core::tests::test_daemon("android-auto");
            {
                let mut g = d.inner.lock().await;
                AndroidDiscovery::default().note_android(&mut g, &server, Ok(vec![entry()]));
                assert!(matches!(d.round_target(&mut g).await, crate::claim::Round::Peer(_)));
                d.online_peer(&mut g, "android:SERIAL").await;
                g.connected.push(ios());
                assert!(
                    matches!(d.round_target(&mut g).await, crate::claim::Round::Peer(_)),
                    "keeps the Android device when iOS appears"
                );
                AndroidDiscovery::default().note_android(&mut g, &server, Ok(Vec::new()));
                let mut cached = crate::devices::CachedInfo::default();
                cached.value = Some(phone_use_ios_device::DeviceInfo {
                    udid: "IOS".into(),
                    product_version: "27.0".into(),
                    ..Default::default()
                });
                g.infos.insert("IOS".into(), cached);
                assert!(
                    matches!(d.round_target(&mut g).await, crate::claim::Round::Device(usb) if usb.udid == "IOS"),
                    "automatic falls back to iOS after Android disconnects"
                );
            }
            drop(d);
            std::fs::remove_dir_all(dir).unwrap();
            let dir = std::env::temp_dir().join(format!("phone-use-named-android-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let mut cfg = crate::Config::from_env(&dir);
            cfg.instance = Some("pixel".into());
            cfg.udid = Some("android:SERIAL".into());
            let d = Daemon::new(cfg);
            {
                let mut g = d.inner.lock().await;
                g.connected.push(ios());
                AndroidDiscovery::default().note_android(&mut g, &server, Ok(vec![entry()]));
                assert!(matches!(d.round_target(&mut g).await, crate::claim::Round::Peer(_)));
                d.online_peer(&mut g, "android:SERIAL").await;
                d.publish(&g);
            }
            assert!(d.select("IOS", false, &mut None).await.is_err(), "named instance stays pinned to Android");
            assert!(d.select("auto", false, &mut None).await.is_err());
            assert_eq!(d.controlled_udid().as_deref(), Some("android:SERIAL"));
            drop(d);
            std::fs::remove_dir_all(dir).unwrap();
        })
        .await;
}

/// The HDC adapter uses exactly the same actor, selection, leases and capability guard as Android.
#[tokio::test]
async fn harmony_routes_through_peer_actor_and_reports_authorization_without_waiting() {
    tokio::task::LocalSet::new().run_until(async {
        use phone_use_harmony::{HdcDevice, HdcKeypair, Transport, native::NativeHost, proto::*};
        struct FakeUsb(tokio::sync::mpsc::UnboundedSender<Vec<u8>>);
        impl Transport for FakeUsb {
            async fn write(&self, bytes: Vec<u8>) -> anyhow::Result<()> {
                self.0.send(bytes)?;
                Ok(())
            }
        }
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let actor = Actor::spawn(move || {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let dev = HdcDevice::new("harmony:MATE".into(), 512, HdcKeypair::generate(2048).unwrap(), FakeUsb(tx), NativeHost::new(|_| {}));
            let phone = dev.clone();
            tokio::task::spawn_local(async move {
                let mut decoder = UsbStreamDecoder::default();
                while let Some(bytes) = rx.recv().await {
                    decoder.push(&bytes).unwrap();
                    while let Some(message) = decoder.pop() {
                        if message.command != CMD_UNITY_EXECUTE { continue; }
                        for (cmd, data) in [(CMD_KERNEL_ECHO_RAW, b"ok\n".to_vec()), (CMD_KERNEL_CHANNEL_CLOSE, vec![0])] {
                            for bytes in encode_usb_message(phone.session_id(), message.channel_id, cmd, &data, 512) {
                                phone.feed(&bytes).await.unwrap();
                            }
                        }
                    }
                }
            });
            // An already-authorized fake daemon, to exercise real HDC request framing in the actor.
            let ready = dev.clone();
            tokio::task::spawn_local(async move {
                let hs = SessionHandShake { banner: HANDSHAKE_MESSAGE.into(), auth_type: AUTH_OK, session_id: ready.session_id(), connect_key: "MATE".into(), buf: format!("{:<16}{:<16}HUAWEI Mate{:<16}{:<16}SUCCESS", TAG_DEVNAME, "11", TAG_DAEMON_AUTHSTATUS, "7"), version: HDC_HOST_VERSION.into() };
                for bytes in encode_usb_message(ready.session_id(), 0, CMD_KERNEL_HANDSHAKE, &hs.encode(), 512) { ready.feed(&bytes).await.unwrap(); }
                let _ = ready_tx.send(());
            });
            dev
        }).unwrap();
        ready_rx.await.unwrap();
        let (d, dir) = crate::core::tests::test_daemon("harmony-routing");
        {
            let mut g = d.inner.lock().await;
            g.peers.insert("harmony:MATE".into(), Device {
                identity: DeviceRecord {
                    transport: Some(phone_use_protocol::TransportKind::Usb),
                    adb_serial: None,
                    platform: Platform::Harmony,
                    id: "harmony:MATE".into(),
                    name: "HUAWEI Mate".into(),
                    model: "Mate".into(),
                    state: "unauthorized".into(),
                },
                actor: Some(actor),
            });
        }
        let list = text(call(&d, Request::ListDevices).await);
        assert!(list.contains("HarmonyOS NEXT") && list.contains("允许 USB 调试"), "{list}");
        call(&d, Request::SelectDevice { device: "MATE".into(), exact: false }).await;
        let error = tokio::time::timeout(Duration::from_millis(200), call(&d, Request::Screenshot { region: None })).await.unwrap();
        assert!(matches!(error, Response::Error { message, .. } if message.contains("允许 USB 调试")));
        {
            let mut g = d.inner.lock().await;
            g.peers.get_mut("harmony:MATE").unwrap().identity.state = "device".into();
            d.online_peer(&mut g, "harmony:MATE").await;
            d.publish(&g);
        }
        // This routing fixture supplies a fresh observation after authorization.
        assert!(d.tasks.fence.observation().observed());
        assert!(text(call(&d, Request::PressButton { button: "home".into() }).await).contains("home"));
        let expected = if cfg!(feature = "ios-signing") { "is not supported on" } else { phone_use_l10n::with_lang(phone_use_l10n::Lang::En, phone_use_l10n::ios_signing_unavailable) };
        assert!(matches!(call(&d, Request::Resign { force: true }).await, Response::Error { message, .. } if message.contains(expected)));
        call(&d, Request::SelectDevice { device: "HUAWEI Mate".into(), exact: false }).await;
        assert_eq!(d.controlled_udid().as_deref(), Some("harmony:MATE"));
        std::fs::remove_dir_all(dir).unwrap();
    }).await;
}

#[tokio::test]
async fn harmony_discovery_keeps_pending_actor_across_reset_and_keeps_refusal_final() {
    struct Idle(std::rc::Rc<()>);
    impl Executor for Idle {
        async fn handle(&mut self, _: Request) -> Response {
            let _ = &self.0;
            Response::text("idle")
        }
        fn take_timing(&self) -> String {
            String::new()
        }
    }
    let (d, dir) = crate::core::tests::test_daemon("harmony-discovery");
    let identity = DeviceRecord {
        transport: Some(phone_use_protocol::TransportKind::Usb),
        adb_serial: None,
        platform: Platform::Harmony,
        id: "harmony:MATE".into(),
        name: "Mate".into(),
        model: "Mate".into(),
        state: "unauthorized".into(),
    };
    let (status, rx) = tokio::sync::watch::channel(identity.clone());
    let mut actor = Actor::spawn(|| Idle(Default::default())).unwrap();
    actor.1 = Some(rx);
    let original = actor.clone();
    let mut g = d.inner.lock().await;
    g.peers.insert(identity.id.clone(), Device { identity, actor: Some(actor) });
    d.note_harmony(&mut g, Vec::new());
    assert!(g.peers["harmony:MATE"].actor.as_ref().unwrap().0.same_channel(&original.0));
    status.send_modify(|i| {
        i.name = "HUAWEI Mate".into();
        i.state = "拒绝 USB 调试 E000003".into();
    });
    d.note_harmony(
        &mut g,
        vec![phone_use_harmony::native::DeviceInfo { serial: "MATE".into(), product: "localhost".into() }],
    );
    assert_eq!(g.peers["harmony:MATE"].identity.name, "HUAWEI Mate");
    assert!(g.peers["harmony:MATE"].actor.as_ref().unwrap().0.same_channel(&original.0));
    d.note_harmony(&mut g, Vec::new());
    assert!(!g.peers.contains_key("harmony:MATE"));
    drop(g);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn harmony_discovery_does_not_claim_another_instances_usb_interface() {
    let (d, dir) = crate::core::tests::test_daemon("harmony-held-elsewhere");
    let crate::lease::Claim::Got(_lease) =
        crate::lease::try_claim(&d.cfg.devices_dir(), "harmony:OTHER", crate::lease::Holder::instance("other"))
            .unwrap()
    else {
        panic!("free lease");
    };
    let mut g = d.inner.lock().await;
    d.note_harmony(
        &mut g,
        vec![phone_use_harmony::native::DeviceInfo { serial: "OTHER".into(), product: "Mate".into() }],
    );
    assert!(g.peers["harmony:OTHER"].actor.is_none());
    assert!(g.peers["harmony:OTHER"].identity.hint().contains("实例"));
    drop(g);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn m2b_actor_cancel_waits_for_cleanup_before_next_request() {
    use phone_use_android::execution_core::context::{CancelHandle, ExecutionContext, RuntimeClock};
    use std::sync::atomic::{AtomicBool, Ordering};
    struct CleanupExecutor {
        cancel: CancelHandle,
        released: Arc<AtomicBool>,
        events: mpsc::UnboundedSender<&'static str>,
    }
    impl Executor for CleanupExecutor {
        fn prepare_cancellation(&mut self) -> Option<CancelHandle> {
            self.cancel = CancelHandle::default();
            Some(self.cancel.clone())
        }
        async fn handle(&mut self, req: Request) -> Response {
            if matches!(req, Request::Status) {
                assert!(self.released.load(Ordering::SeqCst));
                self.events.send("next").unwrap();
                return Response::text("released");
            }
            self.events.send("started").unwrap();
            let clock = RuntimeClock::default();
            let cx = ExecutionContext::new(&clock, self.cancel.clone(), Duration::from_secs(2));
            let _ = cx
                .run(std::future::pending::<Result<(), phone_use_android::execution_core::context::ExecutionError>>())
                .await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            self.released.store(true, Ordering::SeqCst);
            self.events.send("released").unwrap();
            Response::text("cancelled after release")
        }
        fn take_timing(&self) -> String {
            String::new()
        }
    }
    let (tx, mut rx) = mpsc::unbounded_channel();
    let released = Arc::new(AtomicBool::new(false));
    let actor = Actor::spawn(move || CleanupExecutor { cancel: Default::default(), released, events: tx }).unwrap();
    let first = actor.clone();
    let call =
        tokio::spawn(async move { first.handle_leased(Request::LongPress { x: 1., y: 1., seconds: 1. }, None).await });
    assert_eq!(rx.recv().await, Some("started"));
    call.abort();
    let _ = call.await;
    assert_eq!(text(actor.handle_leased(Request::Status, None).await), "released");
    assert_eq!(rx.recv().await, Some("released"));
    assert_eq!(rx.recv().await, Some("next"));
}

#[tokio::test]
async fn fake_adb_ignores_invalid_scanner_frames_and_keeps_accepting() {
    let adb = FakeAdb::new().await;
    for bytes in [
        b"GET / HTTP/1.1\r\nUser-Agent: persona-ports\r\n\r\n".as_slice(),
        b"zzzz",
        b"0002\xff\xff",
        b"0000",
        b"0004nope",
    ] {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", adb.port)).await.unwrap();
        stream.write_all(bytes).await.unwrap();
        let mut byte = [0];
        let result = tokio::time::timeout(Duration::from_secs(1), stream.read(&mut byte)).await.unwrap();
        assert!(matches!(result, Ok(0) | Err(_)), "invalid frame was answered: {result:?}");
    }
    assert!(adb.server.devices().await.is_ok(), "scanner must not terminate the accept loop");
}

#[tokio::test]
async fn fake_adb_frame_parser_rejects_noise_without_tcp() {
    for bytes in [
        b"GET / HTTP/1.1\r\nUser-Agent: persona-ports\r\n\r\n".as_slice(),
        b"zzzz",
        b"0002\xff\xff",
        b"0000",
        b"0004ab",
    ] {
        let (mut writer, mut reader) = tokio::io::duplex(256);
        writer.write_all(bytes).await.unwrap();
        drop(writer);
        assert!(request(&mut reader).await.is_none());
    }
    let (mut writer, mut reader) = tokio::io::duplex(256);
    writer.write_all(b"000ehost:devices-l").await.unwrap();
    assert_eq!(request(&mut reader).await.as_deref(), Some("host:devices-l"));
}

#[tokio::test]
async fn p0a_cancelled_peer_waiter_keeps_flight_until_executor_stops() {
    tokio::task::LocalSet::new()
        .run_until(async {
            struct Slow {
                began: Arc<tokio::sync::Notify>,
                end: Arc<tokio::sync::Notify>,
            }
            impl Executor for Slow {
                async fn handle(&mut self, req: Request) -> Response {
                    if matches!(req, Request::Status) {
                        return Response::text("idle");
                    }
                    self.began.notify_one();
                    self.end.notified().await;
                    Response::text("stopped")
                }
                fn take_timing(&self) -> String {
                    String::new()
                }
            }
            let began = Arc::new(tokio::sync::Notify::new());
            let end = Arc::new(tokio::sync::Notify::new());
            let (a, b) = (began.clone(), end.clone());
            let actor = Actor::spawn(move || Slow { began: a, end: b }).unwrap();
            let (d, dir) = crate::core::tests::test_daemon("peers-flight");
            {
                let mut g = d.inner.lock().await;
                let id = "android:TEST";
                g.selected = Some(DeviceRef { platform: Platform::Android, id: id.into() });
                g.peers.insert(
                    id.into(),
                    Device {
                        identity: DeviceRecord {
                            transport: None,
                            adb_serial: None,
                            platform: Platform::Android,
                            id: id.into(),
                            name: "Test".into(),
                            model: "Test".into(),
                            state: "device".into(),
                        },
                        actor: Some(actor.clone()),
                    },
                );
                d.tasks.device_is(Some(id));
                d.publish(&g);
            }
            let (gone, rx) = oneshot::channel();
            let request = {
                let d = d.clone();
                tokio::task::spawn_local(async move {
                    d.handle(
                        Request::Tap { x: 1., y: 2., count: 1 },
                        Instant::now(),
                        CallCtx { gone: Some(rx), ..Default::default() },
                    )
                    .await
                })
            };
            tokio::time::timeout(Duration::from_secs(2), began.notified()).await.unwrap();
            gone.send(()).unwrap();
            tokio::time::timeout(Duration::from_secs(2), request).await.unwrap().unwrap();
            assert_eq!(d.tasks.fence.snapshot().in_flight, 1, "thread still owns the executor");
            assert!(d.tasks.fence.reconcile(d.tasks.fence.snapshot().generation).is_err());
            end.notify_one();
            actor.handle_leased(Request::Status, None).await;
            assert_eq!(d.tasks.fence.snapshot().in_flight, 0);
            std::fs::remove_dir_all(dir).unwrap();
        })
        .await;
}

#[test]
fn capabilities_preserve_actor_request_support_for_every_variant() {
    use phone_use_protocol::{ElementSelector, ScrollCollect, SetupStepKind, TouchPhase};
    let requests = [
        Request::Status,
        Request::ScreenStream,
        Request::MjpegStream,
        Request::Screenshot { region: None },
        Request::Observe { limit: 1, snapshot_timeout_ms: 100 },
        Request::ListElements { filter: String::new(), limit: 1, max_age_ms: 0, keep_locked: false },
        Request::ScrollCollect(ScrollCollect {
            down: true,
            max_scrolls: 1,
            filter: String::new(),
            until: String::new(),
            limit: 1,
            x: None,
        }),
        Request::Tap { x: 1., y: 1., count: 1 },
        Request::TapSequence { points: vec![(1., 1.)] },
        Request::TapElement {
            text: "a".into(),
            index: 0,
            max_age_ms: 0,
            scroll: None,
            selector: ElementSelector::default(),
        },
        Request::LongPress { x: 1., y: 1., seconds: 1. },
        Request::Swipe { from: (1., 1.), to: (2., 2.), seconds: 1., hold: 0. },
        Request::TypeText { text: "a".into(), submit: false },
        Request::ReplaceText { text: "a".into(), submit: false },
        Request::PressButton { button: "home".into() },
        Request::Touch { phase: TouchPhase::Prepare, x: 1., y: 1. },
        Request::ListApps { include_system: false },
        Request::LaunchApp { app: "com.example".into() },
        Request::TerminateApp { app: "com.example".into() },
        Request::OpenUrl { url: "https://example.com".into() },
        Request::Settle { max_ms: 100, automatic: false, scope: None },
        Request::AlertCheck,
        Request::WaitFor { text: "a".into(), timeout_ms: 100, selector: ElementSelector::default() },
        Request::WaitForDisappearance { text: "a".into(), timeout_ms: 100, selector: ElementSelector::default() },
        Request::Daemon,
        Request::Doctor,
        Request::Resign { force: false },
        Request::UnlockReset,
        Request::UnlockResetDevice { udid: None },
        Request::SetupStep { udid: "id".into(), step: SetupStepKind::PairStatus },
        Request::PinCurrent { udid: "id".into(), expect_token: "token".into() },
        Request::WdaForward { udid: "id".into() },
        Request::ListDevices,
        Request::WifiPair { addr: "phone:1".into(), code: "012345".into() },
        Request::WifiPairQr { name: "studio-a".into(), password: "test".into(), timeout: 120 },
        Request::WifiConnect { addr: "phone:2".into(), platform: None },
        Request::WifiDisconnect { addr: "phone:2".into(), platform: None },
        Request::WifiEnable { port: 5555, platform: None },
        Request::WifiList,
        Request::SelectDevice { device: "auto".into(), exact: false },
        Request::AppLogs { process: String::new(), grep: String::new(), since_secs: 1, limit: 1, errors_only: false },
        Request::CrashReports { filter: String::new(), name: String::new() },
        Request::InstallApp { path: "app.ipa".into() },
        Request::UninstallApp { app: "com.example".into() },
        Request::WebTargets,
        Request::WebEval { target: String::new(), expression: "1".into(), timeout_ms: 100 },
        Request::TaskOpen { title: "task".into(), owner: String::new(), apps: vec![] },
        Request::TaskEvents { id: "id".into() },
        Request::TaskList,
        Request::TaskControl {
            id: "id".into(),
            action: "pause".into(),
            step: None,
            approve: false,
            by: None,
            for_pid: None,
        },
        Request::TaskAgent,
        Request::TaskCheck,
        Request::TaskStep { tool: "phone_status".into(), args: serde_json::Value::Null },
        Request::TaskStepDone { step: 1, ok: true, ms: 0, text: String::new() },
        Request::TaskConfirm { action: "action".into(), detail: String::new() },
        Request::TaskNote { text: String::new() },
        Request::TaskFinish { ok: true, summary: String::new() },
    ];
    for req in requests {
        let capability = capability_of(&req);
        for platform in [Platform::Android, Platform::Harmony] {
            assert_eq!(
                capability.is_some_and(|c| platform.supports(c)),
                legacy_actor_supported(&req),
                "{platform}: {req:?}"
            );
        }
        assert!(capability.is_none_or(|c| Platform::Ios.supports(c)), "{req:?}");
    }
}

#[tokio::test]
async fn selection_helpers_keep_the_legacy_ios_truth_table() {
    let (d, dir) = crate::core::tests::test_daemon("selection-helpers");
    let mut g = d.inner.lock().await;
    for has_device in [false, true] {
        g.ios.device = has_device.then(|| {
            phone_use_ios_device::Device::from_usb(&phone_use_ios_device::UsbDevice::usb("ios-id", 1))
        });
        for selected in [None, Some(Platform::Ios), Some(Platform::Android), Some(Platform::Harmony)] {
            g.selected = selected.map(|platform| DeviceRef { platform, id: "selected-id".into() });
            let ios_path = matches!(selected, None | Some(Platform::Ios));
            assert_eq!(g.is_ios_selected(), ios_path);
            assert_eq!(g.non_ios_selected().is_none(), ios_path);
            assert_eq!(g.selected_platform(), selected.unwrap_or(Platform::Ios));
            for (id, target) in [
                ("ios-id", Platform::Ios),
                ("android:SERIAL", Platform::Android),
                ("harmony:MATE", Platform::Harmony),
                ("other:ID", Platform::Android),
            ] {
                assert_eq!(g.request_platform(Some(id)), if ios_path { target } else { selected.unwrap() });
            }
            assert_eq!(
                g.current_id(),
                if has_device {
                    Some("ios-id")
                } else if ios_path {
                    None
                } else {
                    Some("selected-id")
                }
            );
        }
    }
    drop(g);
    drop(d);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn unsupported_requests_have_uniform_localized_preflight_errors_on_both_peers() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (d, dir) = crate::core::tests::test_daemon("capability-errors");
            for (platform, id) in [(Platform::Android, "android:SERIAL"), (Platform::Harmony, "harmony:MATE")] {
                {
                    let mut g = d.inner.lock().await;
                    g.selected = Some(DeviceRef { platform, id: id.into() });
                    d.publish(&g);
                }
                for (req, capability) in [
                    (Request::UnlockReset, Capability::Unlock),
                    (Request::Resign { force: true }, Capability::Signing),
                    (Request::InstallApp { path: "/tmp/app.ipa".into() }, Capability::InstallApp),
                    (Request::UninstallApp { app: "com.example".into() }, Capability::UninstallApp),
                    (Request::WebTargets, Capability::WebInspector),
                    (
                        Request::AppLogs {
                            process: String::new(),
                            grep: String::new(),
                            since_secs: 1,
                            limit: 1,
                            errors_only: false,
                        },
                        Capability::AppLogs,
                    ),
                    (Request::CrashReports { filter: String::new(), name: String::new() }, Capability::CrashReports),
                    (
                        Request::SetupStep { udid: id.into(), step: phone_use_protocol::SetupStepKind::PairStatus },
                        Capability::Setup,
                    ),
                    (
                        Request::Touch { phase: phone_use_protocol::TouchPhase::Prepare, x: 0., y: 0. },
                        Capability::Touch,
                    ),
                ] {
                    for lang in [phone_use_l10n::Lang::En, phone_use_l10n::Lang::Zh] {
                        let response =
                            phone_use_l10n::scope(lang, d.handle(req.clone(), Instant::now(), CallCtx::default()))
                                .await;
                        let expected = phone_use_l10n::scope(lang, async {
                            if capability == Capability::Signing && !cfg!(feature = "ios-signing") {
                                crate::error::Error::preflight(phone_use_l10n::ios_signing_unavailable()).response()
                            } else {
                                unsupported_on(platform, capability).response()
                            }
                        })
                        .await;
                        assert_eq!(
                            serde_json::to_value(&response).unwrap(),
                            serde_json::to_value(expected).unwrap(),
                            "{req:?}"
                        );
                        if capability == Capability::Unlock {
                            let expected = match lang {
                                phone_use_l10n::Lang::En => format!("Unlock is not supported on {platform}"),
                                phone_use_l10n::Lang::Zh => format!("{platform} 设备不支持：解锁"),
                            };
                            assert!(matches!(&response, Response::Error { message, .. } if message == &expected));
                        }
                        assert_eq!(response.delivery(&req), Delivery::NotSent);
                        assert_eq!(response.failure_stage(), Some(FailureStage::Preflight));
                    }
                }
            }
            drop(d);
            let _ = std::fs::remove_dir_all(dir);
        })
        .await;
}

#[tokio::test]
async fn registry_serialization_keeps_legacy_platform_strings_and_snapshot_key() {
    let (d, dir) = crate::core::tests::test_daemon("registry-wire");
    for (platform, label) in
        [(Platform::Ios, "iOS"), (Platform::Android, "Android"), (Platform::Harmony, "HarmonyOS NEXT")]
    {
        let expected = format!(r#"{{"platform":"{label}","id":"id","name":"name","model":"model","state":"device"}}"#);
        let record: DeviceRecord = serde_json::from_str(&expected).unwrap();
        assert_eq!(record.platform, platform);
        assert_eq!(serde_json::to_string(&record).unwrap(), expected);
        let mut snapshot: crate::Snapshot = serde_json::from_str(&text(call(&d, Request::Daemon).await)).unwrap();
        snapshot.peer_devices = vec![record];
        let json = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(json["foreign_devices"][0]["platform"], label);
        assert!(json.get("peer_devices").is_none());
        assert_eq!(
            serde_json::to_string(&serde_json::from_value::<crate::Snapshot>(json).unwrap()).unwrap(),
            serde_json::to_string(&snapshot).unwrap()
        );
    }
    drop(d);
    let _ = std::fs::remove_dir_all(dir);
}

// The pre-refactor actor whitelist is an independent compatibility oracle.
fn legacy_actor_supported(req: &Request) -> bool {
    matches!(
        req,
        Request::Status
            | Request::Screenshot { .. }
            | Request::ListElements { .. }
            | Request::Observe { .. }
            | Request::Tap { .. }
            | Request::TapSequence { .. }
            | Request::TapElement { .. }
            | Request::Swipe { .. }
            | Request::LongPress { .. }
            | Request::TypeText { .. }
            | Request::ReplaceText { .. }
            | Request::PressButton { .. }
            | Request::ListApps { .. }
            | Request::LaunchApp { .. }
            | Request::TerminateApp { .. }
            | Request::OpenUrl { .. }
            | Request::WaitFor { .. }
            | Request::WaitForDisappearance { .. }
            | Request::ScrollCollect(..)
            | Request::Settle { .. }
            | Request::AlertCheck
    )
}

/// Exercise the driver polling path after the actor has started, rather than cancelling a queued request.
#[tokio::test]
async fn peer_driver_interrupts_with_unknown_reply_and_releases_the_actor_pass() {
    struct Pending(Arc<tokio::sync::Notify>);
    impl Executor for Pending {
        async fn handle(&mut self, _: Request) -> Response {
            self.0.notify_one();
            std::future::pending().await
        }
        fn take_timing(&self) -> String {
            String::new()
        }
    }
    for platform in [Platform::Android, Platform::Harmony] {
        let (d, dir) = crate::core::tests::test_daemon(&format!("driver-interrupt-{platform}"));
        let started = Arc::new(tokio::sync::Notify::new());
        let signal = started.clone();
        let actor = Actor::spawn(move || Pending(signal)).unwrap();
        let mut g = d.inner.lock().await;
        let id = "peer:TEST".to_owned();
        g.selected = Some(DeviceRef { platform, id: id.clone() });
        g.peers.insert(
            id.clone(),
            Device {
                identity: DeviceRecord {
                    transport: None,
                    adb_serial: None,
                    platform,
                    id,
                    name: "test".into(),
                    model: String::new(),
                    state: "device".into(),
                },
                actor: Some(actor),
            },
        );
        let keep_going = std::cell::Cell::new(true);
        let polls = std::cell::Cell::new(0);
        let polled = tokio::sync::Notify::new();
        let mut may_continue = |_: &Request| {
            polls.set(polls.get() + 1);
            if keep_going.get() {
                polled.notify_one();
            }
            keep_going.get()
        };
        let work = PeerDriver::handle(&d, &mut g, Request::Status, &mut may_continue);
        let interrupt = async {
            started.notified().await;
            polled.notified().await;
            assert_eq!(d.gate.in_progress(), 1);
            keep_going.set(false);
        };
        let (response, ()) =
            tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(work, interrupt) }).await.unwrap();
        assert!(
            matches!(
                response,
                Response::Error {
                    failure: Some(phone_use_protocol::ActionFailure {
                        delivery: Delivery::Unknown,
                        stage: FailureStage::Reply
                    }),
                    ..
                }
            ),
            "{response:?}"
        );
        assert!(polls.get() >= 2, "initial tick and the interruption tick");
        d.gate.close();
        d.gate.drain(Duration::from_secs(1)).await.unwrap();
        drop(g);
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
