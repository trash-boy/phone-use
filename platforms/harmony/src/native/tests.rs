use super::*;
use crate::{
    Transport,
    tests::{local, spawn_fake_daemon},
};
use futures_channel::mpsc;
use futures_util::{StreamExt, lock::Mutex};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

#[derive(Clone)]
struct FakeUsb {
    out: mpsc::UnboundedSender<Vec<u8>>,
    input: Rc<Mutex<mpsc::UnboundedReceiver<Result<Vec<u8>>>>>,
    fail_write: bool,
}
impl Transport for FakeUsb {
    async fn write(&self, transfer: Vec<u8>) -> Result<()> {
        if self.fail_write {
            bail!("broken pipe");
        }
        self.out.unbounded_send(transfer)?;
        Ok(())
    }
}
impl Usb for FakeUsb {
    fn packet_size(&self) -> usize {
        512
    }
    async fn read(&self) -> Result<Vec<u8>> {
        self.input.lock().await.next().await.unwrap_or_else(|| Err(anyhow::anyhow!("USB disconnected")))
    }
}
#[derive(Default)]
struct FakeProvider {
    opens: RefCell<Vec<(String, bool)>>,
    seen: Rc<RefCell<Vec<String>>>,
    refuse: bool,
    drop_first: bool,
    fail_writes: usize,
    absent_after_drop: Cell<bool>,
}
impl UsbProvider for FakeProvider {
    type Pipe = FakeUsb;
    async fn open(&self, serial: &str, clear: bool) -> Result<FakeUsb> {
        self.opens.borrow_mut().push((serial.into(), clear));
        let attempt = self.opens.borrow().len();
        if self.absent_after_drop.replace(false) {
            bail!("USB function is re-enumerating");
        }
        let (out, rx) = mpsc::unbounded();
        let (incoming, input) = mpsc::unbounded();
        let drop_link = self.drop_first && attempt == 1;
        let seen = self.seen.clone();
        spawn_fake_daemon(rx, self.seen.clone(), 1, !self.refuse, move |piece| {
            let asking = seen.borrow().iter().any(|s| s == "unauthorized");
            let _ = incoming.unbounded_send(Ok(piece));
            if drop_link && asking {
                let _ = incoming.unbounded_send(Err(anyhow::anyhow!("link dropped during dialog")));
            }
            async {}
        });
        if drop_link {
            self.absent_after_drop.set(true);
        }
        Ok(FakeUsb { out, input: Rc::new(Mutex::new(input)), fail_write: attempt <= self.fail_writes })
    }
}
fn policy() -> ConnectPolicy {
    ConnectPolicy { timeout_ms: 5000, retry_ms: 1, recovery_ms: 1 }
}

#[test]
fn reader_authenticates_same_session_and_routes_shell_bytes() {
    local(async {
        let usb = FakeProvider::default();
        let statuses = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = statuses.clone();
        let host = NativeHost::new(move |s| log.lock().unwrap().push(s.to_owned()));
        let session =
            connect(&usb, "SERIAL", HdcKeypair::generate(2048).unwrap(), host, &Abort::new(), policy()).await.unwrap();
        assert_eq!(usb.opens.borrow().as_slice(), &[("SERIAL".into(), false)]);
        assert!(statuses.lock().unwrap().iter().any(|s| s == UNAUTHORIZED_STATUS));
        assert_eq!(session.device.device_name(), "Mate70Pro");
        assert_eq!(session.device.exec_shell_text("echo hi", 1000, &Abort::new()).await.unwrap(), "ok\n");
        assert_eq!(usb.seen.borrow().iter().filter(|s| *s == "unauthorized").count(), 1);
    });
}
#[test]
fn refusal_is_final_without_reopening() {
    local(async {
        let usb = FakeProvider { refuse: true, ..Default::default() };
        let result = connect(
            &usb,
            "SERIAL",
            HdcKeypair::generate(2048).unwrap(),
            NativeHost::new(|_| {}),
            &Abort::new(),
            policy(),
        )
        .await;
        assert!(result.err().unwrap().to_string().contains("E000003"));
        assert_eq!(usb.opens.borrow().len(), 1);
    });
}
#[test]
fn dropped_authorization_link_reenumerates_same_serial() {
    local(async {
        let usb = FakeProvider { drop_first: true, ..Default::default() };
        let session = connect(
            &usb,
            "SERIAL",
            HdcKeypair::generate(2048).unwrap(),
            NativeHost::new(|_| {}),
            &Abort::new(),
            policy(),
        )
        .await
        .unwrap();
        assert!(session.device.is_ready());
        assert_eq!(usb.opens.borrow().len(), 3); // dropped link, absent, new device
        assert!(usb.opens.borrow().iter().all(|(serial, clear)| serial == "SERIAL" && !clear));
    });
}
#[test]
fn clears_halts_only_after_two_failed_plain_opens() {
    local(async {
        let usb = FakeProvider { fail_writes: 2, ..Default::default() };
        let _session = connect(
            &usb,
            "SERIAL",
            HdcKeypair::generate(2048).unwrap(),
            NativeHost::new(|_| {}),
            &Abort::new(),
            policy(),
        )
        .await
        .unwrap();
        assert_eq!(usb.opens.borrow().iter().map(|(_, clear)| *clear).collect::<Vec<_>>(), [false, false, true]);
    });
}
#[cfg(unix)]
#[test]
fn key_is_persistent_private_and_not_replaced_when_corrupt() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!(
        "phone-use-hdc-key-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    let first = load_or_create_key(&dir).unwrap().to_pkcs8_pem().unwrap();
    assert_eq!(load_or_create_key(&dir).unwrap().to_pkcs8_pem().unwrap(), first);
    assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
    let path = dir.join("hdckey.pem");
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    std::fs::write(&path, "broken").unwrap();
    assert!(load_or_create_key(&dir).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "broken");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn jpeg_crop_scale_uses_browser_budget() {
    local(async {
        let mut source = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(200, 400).write_to(&mut source, image::ImageFormat::Jpeg).unwrap();
        let out = NativeHost::new(|_| {})
            .render_jpeg(source.into_inner(), crate::Rect { x: 10.0, y: 20.0, width: 100.0, height: 200.0 }, 50, 100)
            .await
            .unwrap();
        assert!(out.len() <= 480 * 1024);
        let decoded = image::load_from_memory(&out).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (50, 100));
    });
}

#[test]
fn descriptors_require_hdc_triple_and_bulk_pair_in_the_same_alternate() {
    // Config 2, interface 3, alternate 1, 512-byte bulk IN 0x82 and OUT 0x04.
    let mut bytes = vec![
        9, 2, 32, 0, 1, 2, 0, 0x80, 50, 9, 4, 3, 1, 2, 0xff, 0x50, 1, 0, 7, 5, 0x82, 2, 0, 2, 0, 7, 5, 0x04, 2, 0, 2, 0,
    ];
    let descriptor =
        |bytes: &[u8]| usb::find_interface(nusb::descriptors::ConfigurationDescriptor::new(bytes).unwrap());
    let found = descriptor(&bytes).unwrap();
    assert!(format!("{found:?}").contains("packet: 512"));
    bytes[16] = 2; // another protocol on the same vendor-specific interface
    assert!(descriptor(&bytes).is_none());
    bytes[16] = 1;
    bytes[28] = 3; // interrupt OUT does not qualify
    assert!(descriptor(&bytes).is_none());
}

#[test]
fn even_a_stuck_open_has_a_deadline_and_can_be_cancelled() {
    struct Never;
    impl UsbProvider for Never {
        type Pipe = FakeUsb;
        async fn open(&self, _: &str, _: bool) -> Result<FakeUsb> {
            std::future::pending().await
        }
    }
    local(async {
        let key = HdcKeypair::generate(2048).unwrap();
        let result = connect(
            &Never,
            "SERIAL",
            key.clone(),
            NativeHost::new(|_| {}),
            &Abort::new(),
            ConnectPolicy { timeout_ms: 20, ..policy() },
        )
        .await;
        assert!(result.err().unwrap().to_string().contains("超时"));
        let abort = Abort::new();
        let cancel = abort.clone();
        tokio::task::spawn_local(async move {
            tokio::task::yield_now().await;
            cancel.abort();
        });
        let result = connect(&Never, "SERIAL", key, NativeHost::new(|_| {}), &abort, policy()).await;
        assert!(result.err().unwrap().to_string().contains("取消"));
    });
}
