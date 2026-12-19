//! Synthetic keyguard only. Unit tests never read or modify the macOS keychain.
use super::*;
use crate::{AndroidExecutor, NativeImages};
use phone_use_protocol::{Request, Response};
use std::{
    collections::HashMap,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::net::TcpListener;

type Slot = (String, String);
static STORE: LazyLock<Mutex<HashMap<Slot, Vec<u8>>>> = LazyLock::new(Default::default);
pub(super) struct SecKeychain;
pub(super) struct Item(Slot);
impl Item {
    pub fn delete(self) {
        STORE.lock().unwrap().remove(&self.0);
    }
}
pub(super) struct Error;
impl Error {
    pub fn code(&self) -> i32 {
        -25300
    }
}
impl SecKeychain {
    pub fn default() -> Result<Self, Error> {
        Ok(Self)
    }
    pub fn find_generic_password(&self, s: &str, a: &str) -> Result<(Vec<u8>, Item), Error> {
        let key = (s.into(), a.into());
        STORE.lock().unwrap().get(&key).cloned().map(|v| (v, Item(key))).ok_or(Error)
    }
    pub fn set_generic_password(&self, s: &str, a: &str, data: &[u8]) -> Result<(), Error> {
        STORE.lock().unwrap().insert((s.into(), a.into()), data.into());
        Ok(())
    }
    pub fn add_generic_password(&self, s: &str, a: &str, data: &[u8]) -> Result<(), Error> {
        let mut store = STORE.lock().unwrap();
        let key = (s.into(), a.into());
        if store.contains_key(&key) {
            return Err(Error);
        }
        store.insert(key, data.into());
        Ok(())
    }
}

const CONTEXT: &str = "user=0\nmWakefulness=Awake\nshowing=true\nsecure=true\noccluded=false\nmBouncerShowing=true\nDisplay: mDisplayId=0 (organized)\nmCurrentFocus=Window{ab23 u0 NotificationShade}\nViewport INTERNAL: displayId=0, valid=true, orientation=1, logicalFrame=[0, 0, 3048, 2032]\n";
const XML: &str = r#"<hierarchy rotation="1"><node package="com.android.systemui" enabled="true" resource-id="com.android.systemui:id/lockPatternView" bounds="[600,450][1500,1350]"/></hierarchy>"#;

#[test]
fn pattern_normalizes_midpoints_and_rejects_reused_nodes() {
    for (short, full) in [("139", "12369"), ("179", "14789"), ("198", "1598"), ("376", "3576"), ("2136", "2136")] {
        assert!(Pattern::new(short.as_bytes()).unwrap() == Pattern::new(full.as_bytes()).unwrap());
    }
    for bad in ["", "123", "1519", "1336", "1324", "0abc", "1234567891"] {
        assert!(Pattern::new(bad.as_bytes()).is_err());
    }
}
#[test]
fn pattern_requires_unique_system_grid_matching_rotation_and_focus() {
    let ctx = grid::context(CONTEXT).unwrap();
    let grid = grid::locate(XML, &ctx).unwrap();
    let stroke = grid.stroke(&Pattern::new(b"1598").unwrap());
    assert!(
        stroke.contains("DOWN 750 600\n") && stroke.contains("MOVE 1050 900\n") && stroke.contains("UP 1050 1200\n")
    );
    assert_eq!(stroke.matches(" DOWN ").count(), 1);
    assert_eq!(stroke.matches(" UP ").count(), 1);
    let portrait =
        grid::context(&CONTEXT.replace("3048, 2032", "2032, 3048").replace("orientation=1", "orientation=0")).unwrap();
    assert!(grid::locate(XML, &portrait).is_none());
    assert!(grid::locate(&XML.replace("rotation=\"1\"", "rotation=\"0\""), &portrait).is_some());
    for xml in [
        XML.replace("com.android.systemui", "com.other"),
        XML.replace("1500", "1300"),
        XML.replace("1500", "4500"),
        XML.replace("true", "false"),
        XML.replace("lockPatternView", "pinEntry"),
        XML.replace("</hierarchy>", ""),
        XML.replace("</hierarchy>", &XML[XML.find("<node").unwrap()..]),
    ] {
        assert!(grid::locate(&xml, &ctx).is_none());
    }
    for report in [
        CONTEXT.replace("secure=true", "secure=false"),
        CONTEXT.replace("occluded=false", "occluded=true"),
        CONTEXT.replace("NotificationShade", "com.other/.Main"),
        CONTEXT.replace("user=0", "user=10"),
        CONTEXT.replace("mBouncerShowing=true", "mBouncerShowing=false"),
        format!("{CONTEXT}Display: mDisplayId=1\n"),
    ] {
        assert!(grid::context(&report).is_none());
    }
    for line in [
        "A device transport_id:1",
        "B device usb:x transport_id:1",
        "A offline usb:x transport_id:1",
        "A device usb:x transport_id:1\nA device usb:y transport_id:2",
    ] {
        assert!(usb_transport(line, "A").is_none());
    }
}
#[test]
fn pattern_claim_is_per_device_and_fail_closed_across_restarts() {
    let a = "android:VAULT_A";
    let b = "android:VAULT_B";
    save(a, &Pattern::new(b"1236").unwrap()).unwrap();
    assert!(status(a).unwrap() == Status::Enabled && status(b).unwrap() == Status::Missing);
    let (_, old) = vault::claim(a).unwrap();
    assert!(status(a).unwrap() == Status::Suspended && vault::claim(a).is_err());
    save(a, &Pattern::new(b"3214").unwrap()).unwrap();
    let (_, new) = vault::claim(a).unwrap();
    assert!(vault::check_claim(a, old, true).is_err());
    assert!(status(a).unwrap() == Status::Suspended);
    vault::check_claim(a, new, true).unwrap();
    assert!(status(a).unwrap() == Status::Enabled);
    clear(a).unwrap();
    assert!(status(a).unwrap() == Status::Missing);
    assert!(status("android:remote:5555").is_err());
}

async fn service(stream: &mut TcpStream) -> Option<String> {
    let mut size = [0; 4];
    stream.read_exact(&mut size).await.ok()?;
    let n = usize::from_str_radix(std::str::from_utf8(&size).ok()?, 16).ok()?;
    if !(1..=4096).contains(&n) {
        return None;
    }
    let mut bytes = vec![0; n];
    stream.read_exact(&mut bytes).await.ok()?;
    stream.write_all(b"OKAY").await.ok()?;
    String::from_utf8(bytes).ok()
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Accept,
    Reject,
    Rotate,
    LostReply,
}
async fn round(serial: &'static str, mode: Mode) {
    let device = format!("android:{serial}");
    save(&device, &Pattern::new(b"1236").unwrap()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let adb = AdbServer::at("127.0.0.1", listener.local_addr().unwrap().port());
    let mut ex = AndroidExecutor::new(serial, adb.shell(serial), NativeImages);
    let strokes = Arc::new(AtomicUsize::new(0));
    let writes = strokes.clone();
    let server = tokio::spawn(async move {
        let mut trees = 0;
        loop {
            let (mut s, _) = listener.accept().await.unwrap();
            // Unrelated loopback probes aren't ADB transports.
            let Ok(Some(transport)) = tokio::time::timeout(Duration::from_millis(300), service(&mut s)).await else {
                continue;
            };
            if transport == "host:devices-l" {
                let data = format!("{serial} device usb:1 transport_id:27\n");
                s.write_all(format!("{:04x}{data}", data.len()).as_bytes()).await.unwrap();
                continue;
            }
            let pinned = transport == "host:transport-id:27";
            assert!(pinned || transport == format!("host:transport:{serial}"));
            let cmd = service(&mut s).await.expect("selected transport needs a service");
            if cmd == UI {
                assert!(pinned);
                trees += 1;
                let tree = if trees == 2 && mode == Mode::Rotate {
                    XML.replace("rotation=\"1\"", "rotation=\"0\"")
                } else {
                    XML.to_owned()
                };
                s.write_u8(1).await.unwrap();
                s.write_u32_le(tree.len() as u32).await.unwrap();
                s.write_all(tree.as_bytes()).await.unwrap();
                s.write_all(&[3, 1, 0, 0, 0, 0]).await.unwrap();
            } else if cmd == format!("exec:{LOCK}") {
                assert!(pinned);
                s.write_all(CONTEXT.as_bytes()).await.unwrap();
            } else if cmd == "shell,v2,raw:sh -s" {
                assert!(pinned && trees == 2);
                let writes = writes.clone();
                tokio::spawn(async move {
                    assert_eq!(s.read_u8().await.unwrap(), 0);
                    let length = s.read_u32_le().await.unwrap() as usize;
                    assert!((1..=1024).contains(&length));
                    let mut bytes = vec![0; length];
                    s.read_exact(&mut bytes).await.unwrap();
                    let script = String::from_utf8(bytes).unwrap();
                    assert!(script.contains("UP 1350 900") && script.ends_with("\n}\n"));
                    writes.fetch_add(1, Ordering::SeqCst);
                    s.write_all(b"\x01\x03\0\0\0OK\n").await.unwrap();
                    if mode != Mode::LostReply {
                        s.write_all(b"\x03\x01\0\0\0\0").await.unwrap();
                    }
                });
            } else if cmd.starts_with("exec:dumpsys power ") {
                let locked = mode != Mode::Accept || writes.load(Ordering::SeqCst) == 0;
                s.write_all(
                    format!(
                        "mWakefulness=Awake\nsecure=true\nshowing={locked}\ninputRestricted=false\noccluded=false\n"
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            } else if cmd.starts_with("exec:wm dismiss-keyguard ") {
                s.write_all(b"OK\n").await.unwrap();
            } else {
                panic!("unexpected ADB service");
            }
        }
    });
    let req = Request::AndroidUnlock { check_only: false };
    let res = ex.handle(req.clone()).await;
    if mode == Mode::Accept {
        assert!(matches!(res, Response::Text{text,..} if text=="unlocked"));
        assert!(status(&device).unwrap() == Status::Enabled);
    } else {
        assert!(matches!(res, Response::Error { .. }));
        assert!(status(&device).unwrap() == Status::Suspended);
        assert!(matches!(ex.handle(req).await, Response::Error { .. }));
    }
    assert_eq!(strokes.load(Ordering::SeqCst), usize::from(mode != Mode::Rotate));
    server.abort();
    clear(&device).unwrap();
}
#[tokio::test]
async fn android_pattern_needs_exact_raw_ack_and_successful_exit() {
    let mut split = &b"\x01\x01\0\0\0O\x01\x02\0\0\0K\n\x03\x01\0\0\0\0"[..];
    assert!(stroke_receipt(&mut split).await.unwrap());
    for mut invalid in [
        &b"\x01\x03\0\0\0OK\n"[..],                 // exit lost
        b"\x01\x03\0\0\0OK\n\x03\x01\0\0\0\x01",    // nonzero exit
        b"\x02\x03\0\0\0OK\n\x03\x01\0\0\0\0",      // stderr
        b"\x01\x08\0\0\0echo OK\n\x03\x01\0\0\0\0", // PTY echo
        b"\x03\x01\0\0\0\0",                        // no acknowledgment
        b"\x01\xff\xff\xff\xff",
    ] {
        assert!(!matches!(stroke_receipt(&mut invalid).await, Ok(true)));
    }
}

#[tokio::test]
async fn android_pattern_e2e_confirms_once_or_suspends_on_wrong_rotation_and_lost_reply() {
    for (serial, mode) in
        [("PASS", Mode::Accept), ("FAIL", Mode::Reject), ("TURN", Mode::Rotate), ("LOST", Mode::LostReply)]
    {
        tokio::time::timeout(Duration::from_secs(10), round(serial, mode)).await.unwrap();
    }
}
