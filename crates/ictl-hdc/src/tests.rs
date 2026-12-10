use crate::{
    Abort, HdcDevice, HdcKeypair, Host, Rect, Transport, View,
    parse::{
        Layout, collect_layout_elements, jpeg_dimensions, parse_bounds, parse_foreground_bundle, parse_launch_ability,
    },
    proto::*,
};
use anyhow::Result;
use base64::Engine;
use futures_channel::mpsc;
use futures_util::StreamExt;
use rsa::{RsaPublicKey, pkcs8::DecodePublicKey, pss::VerifyingKey, sha2::Sha512, signature::Verifier};
use serde_json::{Value, json};
use std::{cell::RefCell, io::Cursor, rc::Rc, time::Instant};

// ---------- test I/O ----------

struct ChanTransport(mpsc::UnboundedSender<Vec<u8>>);
impl Transport for ChanTransport {
    async fn write(&self, transfer: Vec<u8>) -> Result<()> {
        self.0.unbounded_send(transfer).map_err(|_| anyhow::anyhow!("usb closed"))
    }
}

struct TokioHost(Instant);
impl Host for TokioHost {
    async fn sleep(&self, ms: u64) {
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await
    }
    fn now_ms(&self) -> f64 {
        self.0.elapsed().as_secs_f64() * 1000.0
    }
    async fn render_jpeg(&self, jpeg: Vec<u8>, s: Rect, width: u32, height: u32) -> Result<Vec<u8>> {
        let img = image::load_from_memory(&jpeg)?;
        let cropped = img.crop_imm(s.x as u32, s.y as u32, s.width.round() as u32, s.height.round() as u32);
        let scaled = cropped.resize_exact(width, height, image::imageops::FilterType::Triangle);
        let mut out = Vec::new();
        scaled.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Jpeg)?;
        Ok(out)
    }
}

type Dev = HdcDevice<ChanTransport, TokioHost>;

fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb([12, 34, 56]));
    let mut buf = Vec::new();
    image::DynamicImage::ImageRgb8(img).write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Jpeg).unwrap();
    buf
}

fn layout() -> Vec<u8> {
    json!({
        "attributes": {"type": "root", "bounds": "[0,0][1260,2720]"},
        "children": [
            {"attributes": {"type": "Button", "text": "搜索", "bounds": "[100,200][300,260]"}},
            {"attributes": {"type": "Text", "text": "隐藏", "bounds": "[0,0][10,10]", "visible": "false"}}
        ]
    })
    .to_string()
    .into_bytes()
}

/// A simulated HarmonyOS NEXT hdcd: AUTH_NONE → AUTH_PUBLICKEY (TLV authtype=1) → verifies the RSA-PSS-SHA512
/// signature → AUTH_OK, then answers shell commands. Commands containing `hang` never complete. The first
/// `refuse_first` public keys are answered like a real hdcd showing "Allow USB debugging?": `[E000002]
/// DAEMON_UNAUTH`, then (after the user's tap) the `AUTH_SIGNATURE` challenge on the same session when `allow`,
/// else `[E000003]` (refused).
fn spawn_daemon(
    dev: Dev,
    out: mpsc::UnboundedReceiver<Vec<u8>>,
    seen: Rc<RefCell<Vec<String>>>,
    refuse_first: usize,
    allow: bool,
) {
    spawn_fake_daemon(out, seen, refuse_first, allow, move |piece| {
        let dev = dev.clone();
        async move {
            dev.feed(&piece).await.unwrap();
        }
    });
}

/// Shared fake hdcd, with bytes delivered through either feed directly or a fake USB IN pipe.
pub(crate) fn spawn_fake_daemon<F, Fut>(
    mut out: mpsc::UnboundedReceiver<Vec<u8>>,
    seen: Rc<RefCell<Vec<String>>>,
    mut refuse_first: usize,
    allow: bool,
    sink: F,
) where
    F: Fn(Vec<u8>) -> Fut + 'static,
    Fut: std::future::Future<Output = ()>,
{
    tokio::task::spawn_local(async move {
        let mut dec = UsbStreamDecoder::default();
        let mut client_pubkey: Option<RsaPublicKey> = None;
        let challenge = "harmony-challenge-token-01234567";
        let mut session_id = 0;
        while let Some(transfer) = out.next().await {
            dec.push(&transfer).unwrap();
            while let Some(msg) = dec.pop() {
                match msg.command {
                    CMD_KERNEL_HANDSHAKE => {
                        let hs = SessionHandShake::decode(&msg.payload).unwrap();
                        session_id = hs.session_id;
                        let reply = |auth_type, buf: String| SessionHandShake {
                            banner: HANDSHAKE_MESSAGE.into(),
                            auth_type,
                            session_id: hs.session_id,
                            connect_key: hs.connect_key.clone(),
                            buf,
                            version: HDC_HOST_VERSION.into(),
                        };
                        let answer = match hs.auth_type {
                            AUTH_NONE => reply(AUTH_PUBLICKEY, format!("{:<16}{:<16}1", TAG_AUTH_TYPE, "1")),
                            AUTH_PUBLICKEY => {
                                let (host, pem) = hs.buf.split_once('\x0C').expect("hostname\\x0Cpem");
                                assert_eq!(host, "phone-use");
                                client_pubkey = Some(RsaPublicKey::from_public_key_pem(pem).unwrap());
                                let unauth = |emg: &str| {
                                    reply(
                                        AUTH_OK,
                                        format!(
                                            "{:<16}{:<16}{}{:<16}{:<16}DAEMON_UNAUTH",
                                            TAG_EMGMSG,
                                            emg.len(),
                                            emg,
                                            TAG_DAEMON_AUTHSTATUS,
                                            "13"
                                        ),
                                    )
                                };
                                if refuse_first > 0 {
                                    refuse_first -= 1;
                                    seen.borrow_mut().push("unauthorized".into());
                                    let asking = unauth("[E000002]:The device unauthorized.");
                                    send_fake(&sink, session_id, 0, CMD_KERNEL_HANDSHAKE, asking.encode()).await;
                                    send_fake(&sink, session_id, 0, CMD_KERNEL_CHANNEL_CLOSE, vec![1]).await;
                                    // the user looks at the dialog for a moment
                                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                                    if allow {
                                        reply(AUTH_SIGNATURE, challenge.into())
                                    } else {
                                        unauth("[E000003]:The device unauthorized. The user denied the access.")
                                    }
                                } else {
                                    reply(AUTH_SIGNATURE, challenge.into())
                                }
                            }
                            AUTH_SIGNATURE => {
                                let sig = base64::engine::general_purpose::STANDARD.decode(&hs.buf).unwrap();
                                let vk = VerifyingKey::<Sha512>::new(client_pubkey.clone().unwrap());
                                let sig = rsa::pss::Signature::try_from(sig.as_slice()).unwrap();
                                vk.verify(challenge.as_bytes(), &sig).expect("daemon verifies PSS-SHA512 signature");
                                reply(
                                    AUTH_OK,
                                    format!(
                                        "{:<16}{:<16}Mate70Pro{:<16}{:<16}SUCCESS",
                                        TAG_DEVNAME, "9", TAG_DAEMON_AUTHSTATUS, "7"
                                    ),
                                )
                            }
                            _ => continue,
                        };
                        send_fake(&sink, session_id, 0, CMD_KERNEL_HANDSHAKE, answer.encode()).await;
                    }
                    CMD_UNITY_EXECUTE => {
                        let cmd = String::from_utf8_lossy(&msg.payload).trim_end_matches('\0').to_owned();
                        seen.borrow_mut().push(cmd.clone());
                        if cmd.contains("hang") {
                            continue;
                        }
                        let scripted = UI.with(|ui| ui.borrow_mut().as_mut().and_then(|ui| ui.answer(&cmd)));
                        let body: Vec<u8> = if let Some(body) = scripted {
                            body
                        } else if cmd.contains("snapshot_display") {
                            jpeg(1260, 2720)
                        } else if cmd.contains("dumpLayout") {
                            layout()
                        } else if cmd.starts_with("bm dump -n") {
                            br#"{"entryModuleName":"entry","hapModuleInfos":[{"moduleName":"entry","mainElementName":"EntryAbility"}]}"#.to_vec()
                        } else if cmd == "aa dump -l" {
                            b"Mission ID #1\n  app name [com.huawei.hmos.settings]\n  state #FOREGROUND\n".to_vec()
                        } else {
                            b"ok\n".to_vec()
                        };
                        send_fake(&sink, session_id, msg.channel_id, CMD_KERNEL_ECHO_RAW, body).await;
                        send_fake(&sink, session_id, msg.channel_id, CMD_KERNEL_CHANNEL_CLOSE, vec![0]).await;
                    }
                    _ => {}
                }
            }
        }
    });
}

async fn send_fake<F, Fut>(sink: &F, session: u32, cid: u32, cmd: u32, payload: Vec<u8>)
where
    F: Fn(Vec<u8>) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let wire: Vec<u8> = encode_usb_message(session, cid, cmd, &payload, 512).into_iter().flatten().collect();
    for piece in wire.chunks(4093) {
        sink(piece.to_vec()).await;
    }
}

/// A scripted phone screen for one test (thread-local: each test runs on its own thread). `layout` is the dump;
/// a node with `"id": "field"` is the input, showing `field`. Typing appends (digits only when `digits_only`, as
/// a calculator); select-all + Delete empties it only when `select_all`, else Delete removes the last character.
#[derive(Default)]
struct FakeUi {
    layout: Value,
    layouts: std::collections::VecDeque<Value>,
    field: String,
    digits_only: bool,
    select_all: bool,
    selected: bool,
    /// `aa start` answers per ability
    launch: Vec<(&'static str, &'static str)>,
    bm: Option<&'static str>,
    apps: Option<&'static str>,
    params: Option<&'static str>,
}

thread_local! {
    static UI: RefCell<Option<FakeUi>> = const { RefCell::new(None) };
}

fn script(ui: FakeUi) {
    UI.with(|u| *u.borrow_mut() = Some(ui));
}

fn field_text() -> String {
    UI.with(|u| u.borrow().as_ref().map(|ui| ui.field.clone()).unwrap_or_default())
}

impl FakeUi {
    fn with_field(&self, node: &Value) -> Value {
        let mut node = node.clone();
        if node["attributes"]["id"] == "field" {
            node["attributes"]["text"] = json!(self.field);
        }
        if let Some(children) = node["children"].as_array() {
            node["children"] = Value::Array(children.iter().map(|c| self.with_field(c)).collect());
        }
        node
    }

    fn answer(&mut self, cmd: &str) -> Option<Vec<u8>> {
        if cmd.contains("dumpLayout") {
            if self.layouts.len() > 1 {
                self.layout = self.layouts.pop_front().unwrap();
            } else if let Some(layout) = self.layouts.front() {
                self.layout = layout.clone();
            }
            return Some(self.with_field(&self.layout).to_string().into_bytes());
        }
        if cmd.starts_with("bm dump -n") {
            return self.bm.map(|b| b.as_bytes().to_vec());
        }
        if cmd == "bm dump -a" {
            return self.apps.map(|b| b.as_bytes().to_vec());
        }
        if cmd.starts_with("param get") {
            return self.params.map(|b| b.as_bytes().to_vec());
        }
        if cmd.starts_with("aa start -a") {
            let answer = self.launch.iter().find(|(ability, _)| cmd.contains(&format!("-a '{ability}'")));
            return Some(answer.map_or("start ability successfully.", |(_, out)| out).as_bytes().to_vec());
        }
        if !cmd.starts_with("uitest uiInput") {
            return None;
        }
        for part in cmd.split("; ") {
            let part = part.trim_start_matches("uitest uiInput ");
            if let Some(text) = part.strip_prefix("text '").and_then(|t| t.strip_suffix('\'')) {
                self.field.extend(text.chars().filter(|c| !self.digits_only || c.is_ascii_digit()));
            } else if part == "keyEvent 2072 2017" {
                self.selected = self.select_all;
            } else if part == "keyEvent 2055" {
                if std::mem::take(&mut self.selected) {
                    self.field.clear();
                } else {
                    self.field.pop();
                }
            }
        }
        Some(b"ok\n".to_vec())
    }
}

async fn connected() -> (Dev, Rc<RefCell<Vec<String>>>) {
    let (tx, rx) = mpsc::unbounded();
    let key = HdcKeypair::generate(2048).unwrap();
    let dev = HdcDevice::new("harmony:MATE70PRO".into(), 512, key, ChanTransport(tx), TokioHost(Instant::now()));
    let seen = Rc::new(RefCell::new(Vec::new()));
    spawn_daemon(dev.clone(), rx, seen.clone(), 0, true);
    dev.connect(5000, &Abort::new()).await.expect("HDC handshake");
    assert!(dev.is_ready());
    assert_eq!(dev.device_name(), "Mate70Pro");
    (dev, seen)
}

pub(crate) fn local<F: std::future::Future>(f: F) -> F::Output {
    let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
    tokio::task::LocalSet::new().block_on(&rt, f)
}

fn as_protocol(v: &Value) -> ictl_protocol::Response {
    serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("not an ictl_protocol::Response: {e}: {v}"))
}

// ---------- tests ----------

#[test]
fn handshake_screenshot_downscales_and_taps_map_to_native_pixels() {
    local(async {
        let (dev, seen) = connected().await;
        let abort = Abort::new();

        let shot = dev.execute(json!({"op":"screenshot","region":null}), &abort).await;
        assert_eq!(shot["kind"], "image", "{shot}");
        let geometry = &shot["geometry"];
        // 1260x2720 → long edge 1280.
        assert_eq!((geometry["width"].as_u64(), geometry["height"].as_u64()), (Some(593), Some(1280)));
        assert_eq!(geometry["point_width"], 593.0);
        let bytes = base64::engine::general_purpose::STANDARD.decode(shot["jpeg_base64"].as_str().unwrap()).unwrap();
        assert_eq!(jpeg_dimensions(&bytes), Some((593, 1280)));
        as_protocol(&shot);

        let tap = dev.execute(json!({"op":"tap","x":100.0,"y":200.0}), &abort).await;
        assert_eq!(tap["kind"], "text", "{tap}");
        assert!(seen.borrow().iter().any(|c| c == "uitest uiInput click 212 425"), "{:?}", seen.borrow());

        let outside = dev.execute(json!({"op":"tap","x":593.0,"y":10.0}), &abort).await;
        assert_eq!(outside["kind"], "error");

        let region = dev.execute(json!({"op":"screenshot","region":[10.0,20.0,100.0,50.0]}), &abort).await;
        assert_eq!(region["kind"], "image", "{region}");
        assert_eq!(region["geometry"]["region"]["x"], 10.0);
        // zoomed at the phone's own density (1260 px native over 593 in the screenshot)
        assert_eq!(
            (region["geometry"]["width"].as_u64(), region["geometry"]["height"].as_u64()),
            (Some(212), Some(106))
        );
        as_protocol(&region);

        let swipe =
            dev.execute(json!({"op":"swipe","from":[100.0,1000.0],"to":[100.0,200.0],"seconds":0.5}), &abort).await;
        assert_eq!(swipe["kind"], "text", "{swipe}");
        assert!(
            seen.borrow().iter().any(|c| c.starts_with("uitest uiInput swipe 212 2125 212 425 ")),
            "{:?}",
            seen.borrow()
        );
        dev.close();
        assert_eq!(dev.execute(json!({"op":"status"}), &abort).await["kind"], "error");
    });
}

#[test]
fn elements_input_and_apps_produce_protocol_responses() {
    local(async {
        let (dev, seen) = connected().await;
        let abort = Abort::new();

        // No screenshot yet: the layout root's bounds set the coordinate space.
        let els = dev.execute(json!({"op":"list_elements","filter":"","limit":20,"max_age_ms":0}), &abort).await;
        let text = els["text"].as_str().unwrap();
        assert!(text.contains("搜索") && !text.contains("隐藏"), "{els}");
        assert_eq!(els["data"]["type"], "elements");
        let first = &els["data"]["elements"][0];
        assert_eq!(
            (first["x"].as_f64(), first["y"].as_f64(), first["width"].as_f64()),
            (Some(47.0), Some(94.0), Some(94.0))
        );
        as_protocol(&els);
        assert_eq!(dev.view(), Some(View::for_native(1260.0, 2720.0)));

        let tapped = dev.execute(json!({"op":"tap_element","text":"搜索","index":0}), &abort).await;
        assert!(tapped["text"].as_str().unwrap().contains("搜索"), "{tapped}");
        assert!(seen.borrow().iter().any(|c| c == "uitest uiInput click 200 230"), "{:?}", seen.borrow());
        let missing = dev.execute(json!({"op":"tap_element","text":"不存在","index":0}), &abort).await;
        assert_eq!(missing["outcome"]["tapped_nothing"], true);
        as_protocol(&missing);

        let typed = dev.execute(json!({"op":"type_text","text":"你好鸿蒙","submit":true}), &abort).await;
        assert_eq!(typed["kind"], "text", "{typed}");
        let launched = dev.execute(json!({"op":"launch_app","app":"com.huawei.hmos.settings"}), &abort).await;
        assert!(launched["text"].as_str().unwrap().contains("EntryAbility"), "{launched}");
        let status = dev.execute(json!({"op":"status"}), &abort).await;
        assert!(status["text"].as_str().unwrap().contains("com.huawei.hmos.settings"), "{status}");
        let waited = dev.execute(json!({"op":"wait_for","text":"搜索","timeout_ms":1000}), &abort).await;
        assert!(waited["text"].as_str().unwrap().starts_with("已出现"), "{waited}");

        let observed = dev.execute(json!({"op":"observe","limit":10,"snapshot_timeout_ms":2000}), &abort).await;
        let obs: Value = serde_json::from_str(observed["text"].as_str().unwrap()).unwrap();
        assert!(obs["elementsText"].as_str().unwrap().contains("搜索"));
        assert!(obs["imageBase64"].as_str().unwrap().len() > 100);
        assert_eq!(obs["deviceId"], "harmony:MATE70PRO");

        let unsupported = dev.execute(json!({"op":"screen_stream"}), &abort).await;
        assert_eq!(unsupported["kind"], "error");
        assert!(unsupported["message"].as_str().unwrap().contains("screen_stream"));
        // a request HarmonyOS has no way to do, and one outside the bounds every executor holds requests to
        let touch = dev.execute(json!({"op":"touch","phase":"down","x":1.0,"y":1.0}), &abort).await;
        assert_eq!(touch["message"], "HarmonyOS 不支持操作 touch", "{touch}");
        let link = dev.execute(json!({"op":"open_url","url":"weixin://"}), &abort).await;
        assert_eq!(link["kind"], "error", "{link}");
        assert_eq!(link["failure"]["delivery"], "not_sent", "{link}");
        let taps = dev.execute(json!({"op":"tap","x":1.0,"y":1.0,"count":11}), &abort).await;
        assert_eq!(taps["failure"]["stage"], "preflight", "{taps}");

        let cmds = seen.borrow().clone();
        assert!(cmds.iter().any(|c| c == "uitest uiInput text '你好鸿蒙'"), "{cmds:?}");
        assert!(cmds.iter().any(|c| c == "uitest uiInput keyEvent 2054"), "{cmds:?}");
        assert!(
            cmds.iter().any(|c| c == "aa start -a 'EntryAbility' -b 'com.huawei.hmos.settings' -m 'entry'"),
            "{cmds:?}"
        );
    });
}

#[test]
fn abort_and_timeout_retire_shell_channels() {
    local(async {
        let (dev, _) = connected().await;
        let abort = Abort::new();
        let pending = {
            let dev = dev.clone();
            let abort = abort.clone();
            tokio::task::spawn_local(async move { dev.exec_shell("hang forever", 10_000, &abort).await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        abort.abort();
        let err = pending.await.unwrap().unwrap_err().to_string();
        assert!(err.contains("取消"), "{err}");
        let err = dev.exec_shell("hang again", 50, &Abort::new()).await.unwrap_err().to_string();
        assert!(err.contains("timed out"), "{err}");
        // The session is still usable.
        assert_eq!(dev.exec_shell_text("echo ok", 2000, &Abort::new()).await.unwrap(), "ok\n");
        // An aborted signal stops a request before anything is sent.
        assert_eq!(dev.execute(json!({"op":"press_button","button":"home"}), &abort).await["kind"], "error");
    });
}

#[test]
fn unauthorized_phone_finishes_authentication_on_the_same_session_once_the_user_allows() {
    local(async {
        let key = HdcKeypair::generate(2048).unwrap();
        // the phone doesn't trust the key yet, asks the user, who allows it: same session, no reconnect
        let (tx, rx) = mpsc::unbounded();
        let dev = HdcDevice::new("harmony:NEW".into(), 512, key.clone(), ChanTransport(tx), TokioHost(Instant::now()));
        let seen = Rc::new(RefCell::new(Vec::new()));
        spawn_daemon(dev.clone(), rx, seen.clone(), 1, true);
        dev.connect(5000, &Abort::new()).await.expect("connects once the user allowed it");
        assert!(dev.is_ready());
        assert!(dev.was_unauthorized());
        assert_eq!(seen.borrow().iter().filter(|s| *s == "unauthorized").count(), 1);
        // the user refuses: reported at once, and not as "still asking"
        let (tx, rx) = mpsc::unbounded();
        let dev = HdcDevice::new("harmony:NEW".into(), 512, key, ChanTransport(tx), TokioHost(Instant::now()));
        spawn_daemon(dev.clone(), rx, seen.clone(), 1, false);
        let err = dev.connect(5000, &Abort::new()).await.unwrap_err().to_string();
        assert!(err.contains("拒绝") && err.contains("E000003"), "{err}");
        assert!(!dev.was_unauthorized());
        assert!(dev.is_closed());
    });
}

#[test]
fn failure_wakes_pending_handshake() {
    local(async {
        let (tx, _rx) = mpsc::unbounded();
        let dev = HdcDevice::new(
            "harmony:X".into(),
            512,
            HdcKeypair::generate(1024).unwrap(),
            ChanTransport(tx),
            TokioHost(Instant::now()),
        );
        let waiting = {
            let dev = dev.clone();
            tokio::task::spawn_local(async move { dev.connect(10_000, &Abort::new()).await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        dev.fail("USB 已断开");
        assert!(waiting.await.unwrap().unwrap_err().to_string().contains("USB 已断开"));
        assert!(dev.is_closed());
    });
}

#[test]
fn parsers_handle_bounds_layout_foreground_bm_dump_and_jpeg_headers() {
    assert_eq!(parse_bounds("[10,20][110,70]"), Some((10.0, 20.0, 100.0, 50.0)));
    assert_eq!(parse_bounds("[10,20][10,20]"), None);

    let layout = json!({
        "attributes": {"type": "root", "bounds": "[0,0][1080,2340]"},
        "children": [
            {"attributes": {"type": "Button", "text": "设置", "bounds": "[40,100][240,180]", "visible": "true"}},
            {"attributes": {"type": "Text", "text": "隐藏项", "bounds": "[0,0][10,10]", "visible": "false"}}
        ]
    });
    let mut items = Vec::new();
    collect_layout_elements(&layout, &mut items);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].label, "设置");
    assert_eq!((items[0].x, items[0].y, items[0].width, items[0].height), (40.0, 100.0, 200.0, 80.0));

    let aa_out = "Mission ID #12\n  app name [com.huawei.hmos.settings]\n  state #FOREGROUND\n";
    assert_eq!(parse_foreground_bundle(aa_out).as_deref(), Some("com.huawei.hmos.settings"));

    let bm_out = r#"com.demo.app:
{"entryModuleName":"entry","hapModuleInfos":[{"moduleName":"entry","mainElementName":"EntryAbility"}]}"#;
    assert_eq!(parse_launch_ability(bm_out, "com.demo.app").unwrap(), ("EntryAbility".into(), Some("entry".into())));
    // whatever `bm dump` prints after the JSON doesn't spoil it
    let trailing = format!("{bm_out}\n{{\"another\":1}}\ndump done\n");
    assert_eq!(parse_launch_ability(&trailing, "com.demo.app").unwrap(), ("EntryAbility".into(), Some("entry".into())));

    assert_eq!(jpeg_dimensions(&jpeg(40, 80)), Some((40, 80)));
    assert_eq!(jpeg_dimensions(b"not a jpeg"), None);
    assert_eq!(jpeg_dimensions(&[0xff, 0xd8, 0xff, 0xe0, 0x00]), None);
}

#[test]
fn keypair_pkcs8_roundtrip() {
    let kp = HdcKeypair::generate(1024).unwrap();
    let pem = kp.to_pkcs8_pem().unwrap();
    let again = HdcKeypair::from_pkcs8_pem(&pem).unwrap();
    assert_eq!(kp.public_key_pem().unwrap(), again.public_key_pem().unwrap());
    let der_b64: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(der_b64).unwrap();
    assert_eq!(HdcKeypair::from_pkcs8_der(&der).unwrap().public_key_pem().unwrap(), kp.public_key_pem().unwrap());
}

// ---------- the HarmonyOS test report (HM-01…HM-12) ----------

/// A calculator-like screen: an input showing `field`, a "7" key, a settings row "系统" (id `sys`).
fn calculator(extra: Vec<Value>) -> Value {
    let mut children = vec![
        json!({"attributes": {"type": "TextInput", "id": "field", "focused": "true", "clickable": "true",
            "bounds": "[0,300][1260,500]"}}),
        json!({"attributes": {"type": "Button", "clickable": "true", "focused": "false", "bounds": "[100,1500][300,1700]"},
            "children": [{"attributes": {"type": "Text", "text": "7", "bounds": "[150,1550][250,1650]"}}]}),
        json!({"attributes": {"type": "Row", "clickable": "true", "bounds": "[0,780][1260,880]"},
            "children": [{"attributes": {"type": "Text", "text": "系统", "id": "sys", "bounds": "[100,800][400,860]"}}]}),
    ];
    children.extend(extra);
    json!({"attributes": {"type": "root", "bounds": "[0,0][1260,2720]"}, "children": children})
}

fn clicks(seen: &Rc<RefCell<Vec<String>>>) -> Vec<String> {
    seen.borrow().iter().filter(|c| c.contains("uiInput click")).cloned().collect()
}

#[test]
fn ids_filter_matches_and_an_unknown_id_taps_nothing() {
    local(async {
        let (dev, seen) = connected().await;
        script(FakeUi { layout: calculator(vec![]), ..FakeUi::default() });
        let abort = Abort::new();
        let exact = json!({"id": "__不存在的控件ID__", "mode": "exact"});
        let r = dev.execute(json!({"op":"tap_element","text":"系统","index":0,"selector": exact}), &abort).await;
        assert_eq!(r["outcome"]["tapped_nothing"], true, "{r}");
        let r = dev
            .execute(json!({"op":"tap_element","text":"","index":0,"selector": {"id": "__不存在的控件ID__"}}), &abort)
            .await;
        assert_eq!(r["outcome"]["tapped_nothing"], true, "{r}");
        let r = dev
            .execute(
                json!({"op":"wait_for","text":"系统","timeout_ms":300,"selector": {"id": "__不存在的控件ID__"}}),
                &abort,
            )
            .await;
        assert_eq!(r["kind"], "error", "{r}");
        assert!(clicks(&seen).is_empty(), "{:?}", clicks(&seen));
        // the right id alone finds it; an empty selector is refused before anything happens
        let r = dev.execute(json!({"op":"tap_element","text":"","index":0,"selector": {"id": "sys"}}), &abort).await;
        assert!(r["text"].as_str().unwrap().contains("系统"), "{r}");
        let r = dev.execute(json!({"op":"tap_element","text":" ","index":0}), &abort).await;
        assert_eq!(r["failure"]["delivery"], "not_sent", "{r}");
        // index past the matches says so
        let r = dev.execute(json!({"op":"tap_element","text":"7","index":1}), &abort).await;
        assert!(r["text"].as_str().unwrap().contains("没有第 2 个"), "{r}");
        assert_eq!(clicks(&seen).len(), 1);
    });
}

#[test]
fn wait_for_ignores_what_was_typed_into_an_input() {
    local(async {
        let (dev, _) = connected().await;
        script(FakeUi { layout: calculator(vec![]), field: "7,777".into(), ..FakeUi::default() });
        let abort = Abort::new();
        let r = dev
            .execute(json!({"op":"wait_for","text":"7,777","timeout_ms":300,"selector":{"mode":"exact"}}), &abort)
            .await;
        assert_eq!(r["kind"], "error", "{r}");
        let gone = dev.execute(json!({"op":"wait_for_disappearance","text":"7,777","timeout_ms":300}), &abort).await;
        assert!(gone["text"].as_str().unwrap().starts_with("已消失"), "{gone}");
    });
}

#[test]
fn typing_needs_a_focused_input_and_is_read_back() {
    local(async {
        let (dev, seen) = connected().await;
        let abort = Abort::new();
        // no input has the focus: nothing is typed
        let mut unfocused = calculator(vec![]);
        unfocused["children"][0]["attributes"]["focused"] = json!("false");
        script(FakeUi { layout: unfocused, ..FakeUi::default() });
        let r = dev.execute(json!({"op":"type_text","text":"NoFocusTest","submit":false}), &abort).await;
        assert_eq!(r["failure"]["delivery"], "not_sent", "{r}");
        assert!(!seen.borrow().iter().any(|c| c.contains("uiInput text")), "{:?}", seen.borrow());

        // a calculator field: select-all doesn't take, letters are dropped
        script(FakeUi { layout: calculator(vec![]), field: "77".into(), digits_only: true, ..FakeUi::default() });
        let r = dev.execute(json!({"op":"replace_text","text":"42","submit":false}), &abort).await;
        assert_eq!(r["kind"], "text", "{r}");
        assert_eq!(field_text(), "42", "cleared from the end, then typed");
        let r = dev.execute(json!({"op":"replace_text","text":"12abc34","submit":true}), &abort).await;
        assert_eq!(r["kind"], "error", "{r}");
        assert!(r["message"].as_str().unwrap().contains("1234"), "{r}");
        assert!(!seen.borrow().iter().any(|c| c.ends_with("keyEvent 2054")), "no Enter after a mismatch");
        // empty text clears it
        let r = dev.execute(json!({"op":"replace_text","text":"","submit":false}), &abort).await;
        assert_eq!(r["kind"], "text", "{r}");
        assert_eq!(field_text(), "");
        // appending checks the text arrived (grouping commas are fine)
        script(FakeUi { layout: calculator(vec![]), field: "7,77".into(), select_all: true, ..FakeUi::default() });
        let r = dev.execute(json!({"op":"type_text","text":"7","submit":false}), &abort).await;
        assert_eq!(r["kind"], "text", "{r}");
    });
}

/// BRE-AL80 launcher geometry: 1224×2700 native pixels, shown as 580×1280.
fn launcher_cell(clickable: bool) -> Value {
    json!({"attributes": {"type": "root", "bounds": "[0,0][1224,2700]"}, "children": [
        {"attributes": {"type": "Column", "clickable": clickable, "bounds": "[330,860][600,1160]"}, "children": [
            {"attributes": {"type": "Image", "bounds": "[380,900][550,1080]"}},
            {"attributes": {"type": "Text", "text": "实用工具", "bounds": "[350,1082][582,1146]"}}
        ]}
    ]})
}

#[test]
fn launcher_labels_tap_icons_with_or_without_a_clickable_cell() {
    for clickable in [true, false] {
        let layout = Layout::parse(&launcher_cell(clickable));
        let label = layout.labelled().next().unwrap();
        assert_eq!(label.in_clickable, clickable);
        assert_eq!(layout.tap_point(label), (465.0, 990.0));
    }
}

#[test]
fn list_row_and_button_text_keep_their_own_centres() {
    let layout = Layout::parse(&json!({"attributes": {"type": "root", "bounds": "[0,0][600,1000]"}, "children": [
        {"attributes": {"type": "Row", "clickable": true, "bounds": "[0,100][600,200]"}, "children": [
            {"attributes": {"type": "Image", "bounds": "[20,120][80,180]"}},
            {"attributes": {"type": "Text", "text": "系统", "bounds": "[100,130][300,170]"}}
        ]},
        {"attributes": {"type": "Button", "clickable": true, "text": "确认", "bounds": "[100,400][300,500]"},
            "children": [{"attributes": {"type": "Text", "text": "确认", "bounds": "[150,430][250,470]"}}]}
    ]}));
    for node in layout.labelled() {
        assert_eq!(layout.tap_point(node), node.center(), "{}", node.kind);
    }
}

#[test]
fn calculator_grid_labels_stay_inside_their_own_buttons() {
    let buttons: Vec<Value> = (1..=9)
        .map(|digit| {
            let x = ((digit - 1) % 3) * 68;
            let y = ((digit - 1) / 3) * 68;
            json!({"attributes": {"type": "Button", "clickable": true,
                "bounds": format!("[{x},{y}][{},{}]", x + 60, y + 60)}, "children": [
                {"attributes": {"type": "Text", "text": digit.to_string(),
                    "bounds": format!("[{},{}][{},{}]", x + 20, y + 20, x + 40, y + 40)}}
            ]})
        })
        .collect();
    // A clickable outer container ensures that each Button replaces the inherited clickable area.
    let layout = Layout::parse(&json!({"attributes": {"type": "Column", "clickable": true,
        "bounds": "[0,0][240,240]"}, "children": buttons}));
    for label in layout.labelled() {
        assert!(std::ptr::eq(layout.tap_target(label), label), "digit {}", label.label);
    }
    let seven = layout.labelled().find(|n| n.label == "7").unwrap();
    assert_eq!(seven.clickable_area, Some((0.0, 136.0, 60.0, 60.0)));
    assert_eq!(layout.tap_point(seven), (30.0, 166.0));
    let button = layout.nodes.iter().find(|n| n.kind == "Button").unwrap();
    assert_eq!(button.clickable_area, Some((0.0, 0.0, 60.0, 60.0)));
}

#[test]
fn clickable_labels_only_use_icons_fully_inside_the_innermost_area() {
    for (kind, bounds, expected) in [
        ("Image", "[130,195][170,215]", (150.0, 205.0)),
        ("Image", "[130,170][170,200]", (150.0, 230.0)), // partly outside
        ("Icon", "[130,140][170,180]", (150.0, 230.0)),  // outside, but inside outer area
        ("Button", "[130,195][170,215]", (150.0, 230.0)), // clickable non-icon
    ] {
        let layout = Layout::parse(&json!({"attributes": {"type": "Column", "clickable": true,
            "bounds": "[0,0][600,600]"}, "children": [
            {"attributes": {"type": kind, "clickable": true, "bounds": bounds}},
            {"attributes": {"type": "Column", "clickable": true, "bounds": "[100,190][200,260]"}, "children": [
                {"attributes": {"type": "Text", "text": "label", "bounds": "[120,220][180,240]"}}
            ]}
        ]}));
        let label = layout.labelled().next().unwrap();
        assert_eq!(label.clickable_area, Some((100.0, 190.0, 100.0, 70.0)));
        assert_eq!(layout.tap_point(label), expected, "{kind} {bounds}");
    }
}

#[test]
fn clickable_row_background_images_do_not_redirect_label_taps() {
    for bounds in ["[0,100][600,220]", "[130,140][170,180]"] {
        let layout = Layout::parse(&json!({"attributes": {"type": "Row", "clickable": true,
            "bounds": "[0,100][600,220]"}, "children": [
            {"attributes": {"type": "Image", "bounds": bounds}},
            {"attributes": {"type": "Text", "text": "label", "bounds": "[100,160][200,200]"}}
        ]}));
        let label = layout.labelled().next().unwrap();
        // Check both a large background and an overlapping image small enough to pass the size cap.
        assert!(std::ptr::eq(layout.tap_target(label), label), "{bounds}");
    }
}

#[test]
fn neighbour_selection_respects_geometry_size_and_clickable_ties() {
    // Label centre (150, 210), height 20: minimum reference height is 24, reach 36, icon limit 96.
    let candidate =
        |kind, clickable, bounds| json!({"attributes": {"type": kind, "clickable": clickable, "bounds": bounds}});
    let cases = [
        (vec![candidate("customIMAGE", false, "[130,150][170,190]")], (150.0, 170.0)),
        (vec![candidate("appIcon", false, "[130,230][170,270]")], (150.0, 250.0)),
        // Partial overlap and containing backgrounds must never count as neighbours.
        (vec![candidate("Image", false, "[130,180][170,210]")], (150.0, 210.0)),
        (vec![candidate("Column", true, "[90,100][210,240]")], (150.0, 210.0)),
        (vec![candidate("Image", false, "[100,100][200,190]")], (150.0, 210.0)),
        (vec![candidate("Image", false, "[130,90][170,190]")], (150.0, 210.0)),
        (vec![candidate("Image", false, "[130,100][170,163]")], (150.0, 210.0)),
        (vec![candidate("Image", false, "[20,150][60,190]")], (150.0, 210.0)),
        (vec![candidate("Row", true, "[0,150][600,190]")], (150.0, 210.0)),
        (vec![candidate("Stack", false, "[130,150][170,190]")], (150.0, 210.0)),
        (vec![candidate("Image", false, "[130,124][170,164]")], (150.0, 144.0)),
        (
            vec![candidate("Image", false, "[130,150][170,190]"), candidate("Button", true, "[130,230][170,270]")],
            (150.0, 250.0),
        ),
        (
            vec![candidate("Button", true, "[130,140][170,180]"), candidate("Image", false, "[130,230][170,270]")],
            (150.0, 250.0),
        ),
    ];
    for (mut children, expected) in cases {
        children.push(json!({"attributes": {"type": "Text", "text": "label", "bounds": "[100,200][200,220]"}}));
        let layout = Layout::parse(&json!({"children": children}));
        assert_eq!(layout.tap_point(layout.labelled().next().unwrap()), expected, "{:?}", layout.nodes);
    }
    // Explicit clickability and editability take priority even with an adjacent icon.
    for (kind, clickable) in [("Text", true), ("TextInput", false)] {
        let layout = Layout::parse(&json!({"children": [
            candidate("Image", false, "[130,150][170,190]"),
            {"attributes": {"type": kind, "clickable": clickable, "text": "label", "bounds": "[100,200][200,220]"}}
        ]}));
        assert_eq!(layout.tap_point(layout.labelled().next().unwrap()), (150.0, 210.0));
    }
}

#[test]
fn launcher_tap_message_reports_the_neighbour_in_screenshot_pixels() {
    local(async {
        let (dev, seen) = connected().await;
        script(FakeUi { layout: launcher_cell(true), ..FakeUi::default() });
        let abort = Abort::new();
        let r = dev.execute(json!({"op":"tap_element","text":"实用工具","index":0}), &abort).await;
        assert_eq!(r["text"], "已点击 Text \"实用工具\" 上方的图标 @(220,469)", "{r}");
        assert_eq!(clicks(&seen), vec!["uitest uiInput click 465 990"]);

        // Put the icon below the label to check the direction in the success message too.
        let mut desktop = launcher_cell(true);
        desktop["children"][0]["attributes"]["bounds"] = json!("[330,860][600,1350]");
        desktop["children"][0]["children"][0]["attributes"]["bounds"] = json!("[380,1150][550,1330]");
        script(FakeUi { layout: desktop, ..FakeUi::default() });
        let r = dev.execute(json!({"op":"tap_element","text":"实用工具","index":0}), &abort).await;
        assert_eq!(r["text"], "已点击 Text \"实用工具\" 下方的图标 @(220,588)", "{r}");

        script(FakeUi { layout: calculator(vec![]), ..FakeUi::default() });
        let r = dev.execute(json!({"op":"tap_element","text":"7","index":0}), &abort).await;
        assert_eq!(r["text"], "已点击 Text \"7\" @(94,752)", "{r}");
    });
}

#[test]
fn a_tap_under_an_open_menu_is_refused_and_a_folder_label_taps_its_icon() {
    local(async {
        let (dev, seen) = connected().await;
        let abort = Abort::new();
        let menu = json!({"attributes": {"type": "Menu", "bounds": "[700,100][1200,400]"},
            "children": [{"attributes": {"type": "MenuItem", "text": "科学计算器", "clickable": "true",
                "bounds": "[720,120][1180,200]"}}]});
        script(FakeUi { layout: calculator(vec![menu]), ..FakeUi::default() });
        let r = dev
            .execute(json!({"op":"tap_element","text":"7","index":0,"selector":{"kind":"Text","mode":"exact"}}), &abort)
            .await;
        assert_eq!(r["kind"], "error", "{r}");
        assert!(r["message"].as_str().unwrap().contains("Menu"), "{r}");
        assert!(clicks(&seen).is_empty());
        let r = dev.execute(json!({"op":"tap_element","text":"科学计算器","index":0}), &abort).await;
        assert_eq!(r["kind"], "text", "{r}");

        // a desktop folder: its name sits under the clickable icon, outside it
        let desktop = json!({"attributes": {"type": "root", "bounds": "[0,0][1260,2720]"}, "children": [
            {"attributes": {"type": "Stack", "clickable": "true", "bounds": "[100,1000][300,1200]"}},
            {"attributes": {"type": "Text", "text": "实用工具", "bounds": "[80,1210][320,1260]"}}
        ]});
        script(FakeUi { layout: desktop, ..FakeUi::default() });
        seen.borrow_mut().clear();
        let r = dev.execute(json!({"op":"tap_element","text":"实用工具","index":0}), &abort).await;
        assert_eq!(r["text"], "已点击 Text \"实用工具\" 上方的可点元素 @(94,518)", "{r}");
        assert_eq!(clicks(&seen), vec!["uitest uiInput click 200 1100".to_owned()]);
    });
}

#[test]
fn launch_tries_the_next_ability_and_reports_a_locked_phone() {
    local(async {
        let (dev, seen) = connected().await;
        let abort = Abort::new();
        let bm = r#"{"entryModuleName":"phone","hapModuleInfos":[{"moduleName":"phone","mainElementName":"MainAbility",
            "abilityInfos":[{"name":"MainAbility"},{"name":"CalculatorAbility","skills":[{"entities":["entity.system.home"],
            "actions":["ohos.want.action.home"]}]}]}]}"#;
        let missing = "error: failed to start ability.\nerror: 10104001 The specified ability does not exist.";
        script(FakeUi { bm: Some(bm), launch: vec![("MainAbility", missing)], ..FakeUi::default() });
        let r = dev.execute(json!({"op":"launch_app","app":"com.huawei.hmos.calculator"}), &abort).await;
        assert!(r["text"].as_str().unwrap().contains("CalculatorAbility"), "{r}");
        assert!(seen.borrow().iter().any(|c| c.contains("-a 'MainAbility'")));
        // the working ability is remembered
        seen.borrow_mut().clear();
        dev.execute(json!({"op":"launch_app","app":"com.huawei.hmos.calculator"}), &abort).await;
        assert_eq!(seen.borrow().iter().filter(|c| c.starts_with("aa start")).count(), 1);

        let locked = "error: failed to start ability.\nerror: 10106102 The current device screen is locked.";
        script(FakeUi { bm: Some(bm), launch: vec![("Main", ""), ("MainAbility", locked)], ..FakeUi::default() });
        let r = dev.execute(json!({"op":"launch_app","app":"com.ss.hm.ugc.aweme"}), &abort).await;
        assert!(r["message"].as_str().unwrap().contains("锁屏"), "{r}");
    });
}

#[test]
fn apps_hide_system_bundles_unless_asked_and_regions_explain_the_scale() {
    local(async {
        let (dev, _) = connected().await;
        let abort = Abort::new();
        script(FakeUi {
            layout: calculator(vec![]),
            apps: Some("ID: 100:\n\tcom.huawei.hmos.calculator\n\tcom.ohos.launcher\n\tcom.ss.hm.ugc.aweme\n"),
            ..FakeUi::default()
        });
        let user = dev.execute(json!({"op":"list_apps","include_system":false}), &abort).await;
        let text = user["text"].as_str().unwrap();
        assert!(
            text.contains("com.ss.hm.ugc.aweme") && !text.contains("calculator") && text.contains("2 个系统包"),
            "{text}"
        );
        let all = dev.execute(json!({"op":"list_apps","include_system":true}), &abort).await;
        assert!(all["text"].as_str().unwrap().contains("com.huawei.hmos.calculator"), "{all}");

        dev.execute(json!({"op":"screenshot"}), &abort).await;
        let zoom = dev.execute(json!({"op":"screenshot","region":[10.0,20.0,100.0,50.0]}), &abort).await;
        let caption = zoom["caption"].as_str().unwrap();
        assert!(caption.contains("x + u /") && caption.contains("y + v /"), "{caption}");
    });
}

#[test]
fn scroll_collect_reads_rows_until_the_list_stops_moving() {
    local(async {
        let (dev, _) = connected().await;
        let abort = Abort::new();
        script(FakeUi { layout: calculator(vec![]), ..FakeUi::default() });
        let r = dev
            .execute(
                json!({"op":"scroll_collect","down":true,"max_scrolls":3,"filter":"","until":"","limit":50}),
                &abort,
            )
            .await;
        assert_eq!(r["data"]["stop_reason"], "end", "{r}");
        assert_eq!(r["data"]["scrolls"], 1, "{r}");
        let labels: Vec<&str> =
            r["data"]["rows"].as_array().unwrap().iter().map(|r| r["label"].as_str().unwrap()).collect();
        assert_eq!(labels, vec!["系统", "7"], "{r}");
        let found = dev
            .execute(
                json!({"op":"scroll_collect","down":true,"max_scrolls":3,"filter":"","until":"系统","limit":50}),
                &abort,
            )
            .await;
        assert_eq!(found["data"]["stop_reason"], "found", "{found}");
        assert!(found["data"]["matched"]["point"].is_array(), "{found}");
    });
}

#[test]
fn a_host_named_phone_takes_its_marketing_name() {
    local(async {
        let (dev, _) = connected().await;
        script(FakeUi { params: Some("HUAWEI Mate 40E\nNOH-AN00\n"), ..FakeUi::default() });
        // the handshake named it already: kept
        dev.load_product_name(&Abort::new()).await;
        assert_eq!(dev.device_name(), "Mate70Pro");
        dev.0.state.borrow_mut().dev_name = "localhost".into();
        dev.load_product_name(&Abort::new()).await;
        assert_eq!(dev.device_name(), "HUAWEI Mate 40E");
    });
}

#[test]
fn auto_prefers_exact_label_before_contains() {
    local(async {
        let (dev, seen) = connected().await;
        script(FakeUi {
            layout: calculator(vec![
                json!({"attributes":{"type":"Button","text":"Cancel subscription","bounds":"[0,1800][100,1900]"}}),
                json!({"attributes":{"type":"Button","text":"Cancel","bounds":"[0,2000][100,2100]"}}),
            ]),
            ..Default::default()
        });
        let abort = Abort::new();
        let r = dev.execute(json!({"op":"tap_element","text":"Cancel","index":0}), &abort).await;
        assert!(clicks(&seen).last().unwrap().contains("click 50 2050"), "{r}");
        let r = dev.execute(json!({"op":"tap_element","text":"Cancel","index":1}), &abort).await;
        assert!(r["text"].as_str().unwrap().contains("没有第 2 个"), "{r}");
        let r = dev.execute(json!({"op":"wait_for","text":"Cancel","timeout_ms":1000}), &abort).await;
        assert!(!r["text"].as_str().unwrap().contains("subscription"), "{r}");
        for op in ["tap_element", "wait_for"] {
            let r = dev.execute(json!({"op":op,"text":"subscription","index":0,"timeout_ms":1000}), &abort).await;
            assert!(r["text"].as_str().unwrap().contains("包含"), "{r}");
        }
    });
}

#[test]
fn a_turn_refuses_every_coordinate_action_until_a_new_screenshot() {
    local(async {
        let (dev, seen) = connected().await;
        let abort = Abort::new();
        let shot = dev.execute(json!({"op":"screenshot"}), &abort).await;
        assert_eq!(shot["kind"], "image", "{shot}");
        script(FakeUi {
            layout: json!({"attributes":{"type":"root","bounds":"[0,0][2720,1260]"}}),
            ..Default::default()
        });
        let els = dev.execute(json!({"op":"list_elements","filter":"","limit":20}), &abort).await;
        assert_eq!(els["kind"], "text", "{els}");
        for _ in 0..2 {
            let r = dev.execute(json!({"op":"tap","x":50,"y":50}), &abort).await;
            assert_eq!(r["kind"], "error", "{r}");
        }
        assert!(clicks(&seen).is_empty());
        dev.execute(json!({"op":"screenshot"}), &abort).await;
        let r = dev.execute(json!({"op":"tap","x":50,"y":50}), &abort).await;
        assert_ne!(r["kind"], "error", "{r}");
        assert_eq!(clicks(&seen).len(), 1);
    });
}

#[test]
fn scroll_search_defers_contains_until_exact_search_finishes() {
    local(async {
        let (dev, seen) = connected().await;
        script(FakeUi {
            layout: calculator(vec![
                json!({"attributes":{"type":"Button","text":"Cancel subscription","bounds":"[0,1800][100,1900]"}}),
            ]),
            ..Default::default()
        });
        let r = dev
            .execute(
                json!({"op":"tap_element","text":"Cancel","index":0,"scroll":{"down":true,"max":2}}),
                &Abort::new(),
            )
            .await;
        let commands = seen.borrow();
        assert_eq!(commands.iter().filter(|c| c.contains("uiInput swipe")).count(), 2, "{r}: {commands:?}");
        assert!(commands.iter().any(|c| c.contains("uiInput click")));
    });
}

fn search_page(label: &str, y: u32) -> Value {
    calculator(vec![
        json!({"attributes":{"type":"Button","clickable":true,"text":label,"bounds":format!("[100,{y}][300,{}]", y + 100)}}),
    ])
}

#[test]
fn scroll_search_prefers_later_exact_and_backtracks_only_without_one() {
    local(async {
        for (pages, expected_swipes, expected_click) in [
            (vec![search_page("Cancel subscription", 1800), search_page("Cancel", 2000)], 1, "click 200 2050"),
            (
                vec![
                    search_page("Cancel subscription", 1800),
                    search_page("Other", 2000),
                    search_page("Last", 2100),
                    search_page("Other", 2000),
                    search_page("Cancel subscription", 1800),
                ],
                4,
                "click 200 1850",
            ),
        ] {
            let (dev, seen) = connected().await;
            script(FakeUi { layouts: pages.into(), ..Default::default() });
            let r = dev
                .execute(
                    json!({"op":"tap_element","text":"Cancel","index":0,"scroll":{"down":true,"max":2}}),
                    &Abort::new(),
                )
                .await;
            let commands = seen.borrow();
            let swipes: Vec<_> = commands.iter().filter(|c| c.contains("uiInput swipe")).collect();
            assert_eq!(swipes.len(), expected_swipes, "{r}: {commands:?}");
            assert!(commands.iter().any(|c| c.ends_with(expected_click)), "{commands:?}");
            if expected_swipes == 4 {
                assert_ne!(swipes[0], swipes[2], "backtracking reverses the swipe");
                assert!(r["text"].as_str().unwrap().contains("back") || r["text"].as_str().unwrap().contains("往回"));
            }
        }
    });
}

#[test]
fn explicit_contains_scroll_search_taps_without_looking_for_exact() {
    local(async {
        let (dev, seen) = connected().await;
        script(FakeUi { layout: search_page("Cancel subscription", 1800), ..Default::default() });
        let r = dev.execute(json!({"op":"tap_element","text":"Cancel","index":0,"selector":{"mode":"contains"},"scroll":{"down":true,"max":2}}), &Abort::new()).await;
        let commands = seen.borrow();
        assert_eq!(r["kind"], "text", "{r}");
        assert!(!commands.iter().any(|c| c.contains("uiInput swipe")));
        assert!(commands.iter().any(|c| c.contains("uiInput click")));
    });
}
