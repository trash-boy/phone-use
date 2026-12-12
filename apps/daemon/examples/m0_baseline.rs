//! Real-device, opt-in measurements. See docs/design/m0-baseline.md; never run by tests.
use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

use anyhow::{Context, Result, bail};
use phone_use_android::{AndroidExecutor, Images, NativeImages, Shell, server::AdbServer};
use phone_use_daemon::platform::Platform;
use phone_use_mcp::{Then, ThenOpts};
use phone_use_protocol::{Data, Request, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::time::Instant;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    platform: String,
    route: String,
    device: String,
    model: String,
    os: String,
    build: String,
    transport: String,
    page: String,
    complexity: String,
    foreground: bool,
    video: bool,
    temperature: String,
    /// The operator resets the device/app before EACH cold sample (one sample per invocation).
    #[serde(default)]
    cold_reset_confirmed: bool,
    socket: Option<PathBuf>,
    /// Full visible screen in device points; a region forces the existing WDA full PNG path.
    png_region: Option<(f64, f64, f64, f64)>,
    #[serde(default = "thirty")]
    samples: usize,
    #[serde(default)]
    allow_test_tap: bool,
    /// iOS's existing screenshot/wait paths can unlock. Never enable implicitly.
    #[serde(default)]
    allow_auto_unlock: bool,
    tap_text: Option<String>,
    #[serde(default)]
    tap_index: usize,
    wait_text: String,
    absent_text: String,
    #[serde(default)]
    scenarios: Vec<String>,
}

fn thirty() -> usize {
    30
}

#[derive(Default)]
struct Meter {
    stages: Vec<Value>,
    cancel: bool,
}
type Shared = Rc<RefCell<Meter>>;

fn stage(meter: &Shared, name: &str, start: Instant, bytes: usize, facts: Value) {
    meter.borrow_mut().stages.push(json!({
        "name": name, "ms": start.elapsed().as_secs_f64() * 1000., "bytes": bytes, "facts": facts,
    }));
}

fn begin_request(meter: &Shared, name: &str) -> usize {
    let mut m = meter.borrow_mut();
    let slot = m.stages.len();
    // Keep attempted I/O visible if its future is cancelled before a response exists.
    m.stages.push(json!({"name": name, "ms": null, "bytes": 0, "facts": {"completed": false}}));
    slot
}

struct CountShell {
    inner: phone_use_android::server::AdbShell,
    meter: Shared,
}

impl Shell for CountShell {
    async fn exec(&self, command: &str, timeout: Duration) -> Result<Vec<u8>> {
        if self.meter.borrow().cancel {
            bail!("benchmark cancellation boundary");
        }
        let start = Instant::now();
        let result = self.inner.exec(command, timeout).await;
        let name = if command.contains("uiautomator") {
            "uiautomator"
        } else if command.contains("screencap") {
            "screencap"
        } else if command.contains("input tap") {
            "tap"
        } else {
            "shell_read"
        };
        let facts = result
            .as_ref()
            .ok()
            .filter(|_| name == "uiautomator")
            .map(|out| {
                let xml = String::from_utf8_lossy(out);
                json!({"nodes": xml.matches("<node ").count(),
                "focused_attributes": xml.matches("focused=\"").count(),
                "focused_true": xml.matches("focused=\"true\"").count(),
                "password_attributes": xml.matches("password=\"").count(),
                "text_attributes": xml.matches("text=\"").count(),
                "windows": command.contains("--windows"),
                "complete_xml": xml.contains("</hierarchy>")})
            })
            .unwrap_or(Value::Null);
        let facts = json!({"read": facts, "completed": result.is_ok(), "deadline_exceeded": result.is_err() && start.elapsed() >= timeout});
        stage(&self.meter, name, start, result.as_ref().map_or(0, Vec::len), facts);
        result
    }
}

struct CountImages(Shared);
impl Images for CountImages {
    type Bitmap = <NativeImages as Images>::Bitmap;
    async fn decode(&self, bytes: Vec<u8>) -> Result<Self::Bitmap> {
        let n = bytes.len();
        let start = Instant::now();
        let result = NativeImages.decode(bytes).await;
        stage(&self.0, "decode", start, n, Value::Null);
        result
    }
    fn size(&self, bitmap: &Self::Bitmap) -> (u32, u32) {
        NativeImages.size(bitmap)
    }
    async fn render_jpeg(
        &self,
        bitmap: &Self::Bitmap,
        crop: phone_use_android::Rect,
        w: u32,
        h: u32,
    ) -> Result<Vec<u8>> {
        let start = Instant::now();
        let result = NativeImages.render_jpeg(bitmap, crop, w, h).await;
        stage(&self.0, "crop_scale_encode", start, result.as_ref().map_or(0, Vec::len), Value::Null);
        result
    }
}

enum Backend {
    Android(Box<AndroidExecutor<CountShell, CountImages>>),
    Ios { socket: PathBuf, device: String },
}

impl Backend {
    async fn call(&mut self, req: Request, meter: &Shared) -> Response {
        let start = Instant::now();
        let name = serde_json::to_value(&req).unwrap()["op"].as_str().unwrap().to_owned();
        let slot = begin_request(meter, &format!("request_{name}"));
        let (result, transport_timeout) = match self {
            Self::Android(ex) => (ex.handle(req).await, false),
            Self::Ios { socket, device } => {
                match phone_use_protocol::call_expecting(socket, &req, Some(Duration::from_secs(40)), Some(device))
                    .await
                {
                    Ok(result) => (result, false),
                    Err(e) => (Response::error(e.to_string()), e.kind() == std::io::ErrorKind::TimedOut),
                }
            }
        };
        // Do not persist labels, field values, screenshots, UDIDs, or daemon error text.
        let facts = match &result {
            Response::Text {
                data: Some(Data::Elements { elements, matched_count, truncated, incomplete, .. }),
                ..
            } => json!({"returned_nodes": elements.len(), "matched_count": matched_count,
                    "truncated": truncated, "incomplete": incomplete}),
            Response::Image { jpeg_base64, caption, .. } => json!({"base64_bytes": jpeg_base64.len(),
                "mechanism": if caption.contains("WDA") { "wda" } else { "native_or_platform" },
                "capture_transfer_decode_split_ms": null, "frame_age_ms": null}),
            Response::Text { outcome, .. } => json!({"outcome": outcome}),
            _ => Value::Null,
        };
        meter.borrow_mut().stages[slot] = json!({"name": format!("request_{name}"),
            "ms": start.elapsed().as_secs_f64() * 1000., "bytes": 0,
            "facts": {"result": facts, "transport_timeout": transport_timeout, "completed": true}});
        result
    }
}

fn elements() -> Request {
    Request::ListElements {
        filter: String::new(),
        limit: phone_use_protocol::tools::MAX_LIMIT as usize,
        max_age_ms: 0,
        keep_locked: true,
    }
}

fn request(c: &Config, name: &str) -> Result<Request> {
    let selector = Default::default();
    Ok(match name {
        "screenshot" => Request::Screenshot { region: None },
        "screenshot_png" => Request::Screenshot { region: Some(c.png_region.context("png_region required")?) },
        "video_frames" | "wda_source" | "wda_focus" | "wda_png" => Request::Status, // Dedicated read-only transports below.
        "tree" | "focus_tree" => elements(),
        "settle" => Request::Settle { max_ms: 400, automatic: false, scope: None },
        "wait_appeared" => Request::WaitFor { text: c.wait_text.clone(), timeout_ms: 5000, selector },
        "wait_disappeared" => Request::WaitForDisappearance { text: c.absent_text.clone(), timeout_ms: 5000, selector },
        "wait_timeout" | "cancel" => Request::WaitFor { text: c.absent_text.clone(), timeout_ms: 5000, selector },
        "tap_none" | "tap_screenshot" | "tap_elements" | "tap_next_observe" => {
            if !c.allow_test_tap {
                bail!("tap requires allow_test_tap=true and a harmless test target");
            }
            Request::TapElement {
                text: c.tap_text.clone().context("tap_text required")?,
                index: c.tap_index,
                max_age_ms: 0,
                scroll: None,
                selector,
            }
        }
        _ => bail!("unknown scenario {name}"),
    })
}

fn percentile(mut values: Vec<f64>, p: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    Some(values[((values.len() as f64 * p).ceil() as usize).saturating_sub(1)])
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Read-only WDA HTTP through the daemon's existing authenticated device lease. No new XCTest session.
async fn wda_get(c: &Config, path: &str, meter: &Shared) -> Result<Value> {
    if c.route != "wda" {
        bail!("raw WDA measurements require route=wda");
    }
    let start = Instant::now();
    let slot = begin_request(meter, "wda_read");
    let mut stream = phone_use_protocol::open_wda_forward(c.socket.as_ref().context("socket required")?, &c.device)
        .await?
        .map_err(anyhow::Error::msg)?;
    stream
        .get_mut()
        .write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost:8100\r\nConnection: close\r\n\r\n").as_bytes())
        .await?;
    let mut status = String::new();
    (&mut stream).take(32 * 1024).read_line(&mut status).await?;
    if status.split_whitespace().nth(1) != Some("200") {
        bail!("WDA read did not return 200");
    }
    let mut remaining = 32 * 1024;
    let mut length = None;
    let mut chunked = false;
    loop {
        let mut line = String::new();
        let n = (&mut stream).take(remaining + 1).read_line(&mut line).await?;
        if n == 0 || n as u64 > remaining {
            bail!("invalid WDA headers");
        }
        remaining -= n as u64;
        if line.trim().is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            if key.eq_ignore_ascii_case("content-length") {
                length = Some(value.trim().parse::<usize>()?);
            }
            if key.eq_ignore_ascii_case("transfer-encoding") {
                chunked = value.trim().eq_ignore_ascii_case("chunked");
            }
        }
    }
    let mut bytes = Vec::new();
    const MAX: usize = 32 * 1024 * 1024;
    if chunked {
        loop {
            let mut line = String::new();
            (&mut stream).take(1024).read_line(&mut line).await?;
            let n = usize::from_str_radix(line.trim().split(';').next().unwrap_or(""), 16)?;
            if n == 0 {
                break;
            }
            if n > MAX - bytes.len() {
                bail!("oversized WDA body");
            }
            let old = bytes.len();
            bytes.resize(old + n, 0);
            stream.read_exact(&mut bytes[old..]).await?;
            let mut end = [0; 2];
            stream.read_exact(&mut end).await?;
            if end != *b"\r\n" {
                bail!("invalid WDA chunk");
            }
        }
    } else if let Some(n) = length {
        if n > MAX {
            bail!("oversized WDA body");
        }
        bytes.resize(n, 0);
        stream.read_exact(&mut bytes).await?;
    } else {
        stream.take(MAX as u64 + 1).read_to_end(&mut bytes).await?;
        if bytes.len() > MAX {
            bail!("oversized WDA body");
        }
    }
    meter.borrow_mut().stages[slot] = json!({"name":"wda_read", "ms":start.elapsed().as_secs_f64()*1000.,
        "bytes":bytes.len(), "facts":{"completed":true}});
    let value: Value = serde_json::from_slice(&bytes)?;
    if value["value"]["error"].is_string() {
        bail!("WDA returned an error value");
    }
    Ok(value["value"].clone())
}

async fn raw_wda(c: &Config, name: &str, meter: &Shared) -> Result<Value> {
    match name {
        "wda_source" => {
            let value = wda_get(c, "/source?format=xml", meter).await?;
            let xml = value.as_str().context("WDA source is not XML")?;
            Ok(json!({"nodes": xml.matches("<XCUIElementType").count(),
                "focused_attributes": xml.matches("focused=\"").count(),
                "completeness": "unverified"}))
        }
        "wda_png" => {
            use base64::Engine;
            let value = wda_get(c, "/screenshot", meter).await?;
            let png =
                base64::engine::general_purpose::STANDARD.decode(value.as_str().context("WDA PNG is not base64")?)?;
            let decoded = CountImages(meter.clone()).decode(png).await?;
            let start = Instant::now();
            let thumbnail = decoded.thumbnail(32, 32).to_luma8();
            let _fingerprint = digest(thumbnail.as_raw());
            stage(meter, "candidate_thumbnail_fingerprint", start, thumbnail.len(), Value::Null);
            Ok(json!({"size": NativeImages.size(&decoded), "source": "wda_full_png",
                "fingerprint_candidate_only": true, "frame_age_ms": null}))
        }
        "wda_focus" => {
            let sessions = wda_get(c, "/sessions", meter).await?;
            let id =
                sessions[0]["id"].as_str().context("WDA has no existing session; benchmark will not create one")?;
            if !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                bail!("invalid WDA session id");
            }
            let active = wda_get(c, &format!("/session/{id}/element/active"), meter).await?;
            let element = active["ELEMENT"].as_str().or_else(|| active["element-6066-11e4-a52e-4f735466cecf"].as_str());
            let Some(element) = element else {
                return Ok(json!({"has_focus": false}));
            };
            if !element.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                bail!("invalid WDA element id");
            }
            let kind = wda_get(c, &format!("/session/{id}/element/{element}/attribute/type"), meter).await?;
            let placeholder =
                wda_get(c, &format!("/session/{id}/element/{element}/attribute/placeholderValue"), meter).await?;
            Ok(json!({"has_focus": true, "password": kind.as_str().is_some_and(|s| s.ends_with("SecureTextField")),
                "placeholder_present": placeholder.as_str().is_some_and(|s| !s.is_empty()),
                "session_discovery_requests": 1, "focused_field_requests": 3}))
        }
        _ => bail!("unknown raw WDA scenario"),
    }
}

fn summary(samples: &[Value]) -> Value {
    let times = samples.iter().filter_map(|s| s["ms"].as_f64()).collect::<Vec<_>>();
    let n = samples.len();
    json!({"n": n, "p50_ms": percentile(times.clone(), 0.5), "p95_ms": percentile(times, 0.95),
        "timeout_rate": samples.iter().filter(|s| s["timed_out"] == true).count() as f64 / n.max(1) as f64,
        "error_rate": samples.iter().filter(|s| s["error"] == true).count() as f64 / n.max(1) as f64,
        "host_request_count": samples.iter().map(|s| s["io"]["host_requests"].as_u64().unwrap_or(0)).sum::<u64>(),
        "device_io_count": if samples.iter().all(|s| s["io"]["device_calls"].is_number()) {
            json!(samples.iter().map(|s| s["io"]["device_calls"].as_u64().unwrap()).sum::<u64>())
        } else { Value::Null }})
}

async fn video_samples(c: &Config) -> Result<Value> {
    let socket = c.socket.as_ref().context("iOS socket required")?;
    let mut samples = Vec::new();
    let began = Instant::now();
    if c.route == "native" {
        let (mut read, _write) = phone_use_protocol::open_screen_stream(socket, Some(&c.device), false)
            .await?
            .map_err(anyhow::Error::msg)?;
        let mut last = Instant::now();
        while samples.len() < c.samples {
            let mut head = [0; 5];
            read.read_exact(&mut head).await?;
            let len = u32::from_be_bytes(head[1..].try_into().unwrap()) as usize;
            if len > 16 * 1024 * 1024 {
                bail!("oversized video packet");
            }
            let mut bytes = vec![0; len];
            read.read_exact(&mut bytes).await?;
            if matches!(head[0], 1 | 2) {
                samples.push(json!({"ms": last.elapsed().as_secs_f64() * 1000., "bytes": len,
                    "encoded_packet": true, "frame_age_ms": null, "decode_ms": null,
                    "io": {"host_requests": 0, "device_calls": null}}));
                last = Instant::now();
            }
        }
    } else if c.route == "wda" {
        let mut read =
            phone_use_protocol::open_mjpeg_stream(socket, Some(&c.device)).await?.map_err(anyhow::Error::msg)?;
        let mut last = Instant::now();
        // The daemon already sent the GET. Consume HTTP/multipart headers with bounded buffers.
        while samples.len() < c.samples {
            let mut remaining = 32 * 1024;
            let mut length = None;
            loop {
                let mut line = String::new();
                let n = (&mut read).take(remaining + 1).read_line(&mut line).await?;
                if n == 0 || n as u64 > remaining {
                    bail!("invalid MJPEG header");
                }
                remaining -= n as u64;
                if let Some((k, v)) = line.split_once(':')
                    && k.eq_ignore_ascii_case("content-length")
                {
                    length = Some(v.trim().parse::<usize>()?);
                }
                if line.trim().is_empty() && length.is_some() {
                    break;
                }
            }
            let len = length.unwrap();
            if len > 16 * 1024 * 1024 {
                bail!("oversized MJPEG frame");
            }
            let mut bytes = vec![0; len];
            read.read_exact(&mut bytes).await?;
            let received = Instant::now();
            let decoded = NativeImages.decode(bytes).await?;
            samples.push(json!({"ms": received.duration_since(last).as_secs_f64() * 1000., "bytes": len,
                "decode_ms": received.elapsed().as_secs_f64() * 1000., "frame_age_ms": null,
                "size": NativeImages.size(&decoded), "io": {"host_requests": 0, "device_calls": null}}));
            last = received;
        }
    } else {
        bail!("video_frames requires iOS native or WDA; ADB adapter has no scrcpy source");
    }
    Ok(json!({"summary": summary(&samples), "samples": samples,
        "stream_total_ms": began.elapsed().as_secs_f64() * 1000., "host_stream_opens": 1,
        "metric": "first packet includes startup; subsequent samples are host arrival intervals, not T_glass or fresh capture FPS"}))
}

async fn run(c: Config, output: &str) -> Result<()> {
    let run_started = Instant::now();
    if c.samples == 0 || c.samples > 10000 {
        bail!("samples must be 1..10000");
    }
    if c.temperature != "warm" && c.temperature != "cold" {
        bail!("temperature must be warm or cold");
    }
    if c.temperature == "cold" && (c.samples != 1 || c.scenarios.len() != 1 || !c.cold_reset_confirmed) {
        bail!("cold runs require samples=1 and cold_reset_confirmed=true; externally reset before every invocation");
    }
    let meter = Shared::default();
    let platform = match c.platform.as_str() {
        "ios" => Platform::Ios,
        "android" => Platform::Android,
        _ => bail!("supported routes: android/adb, ios/native, ios/wda"),
    };
    let mut backend = match (platform, c.route.as_str()) {
        (Platform::Android, "adb") => {
            let server = AdbServer::default();
            if !server.devices().await?.iter().any(|d| d.ready() && d.serial == c.device) {
                bail!("requested Android device is not connected");
            }
            Backend::Android(Box::new(AndroidExecutor::new(
                &c.device,
                CountShell { inner: server.shell(&c.device), meter: meter.clone() },
                CountImages(meter.clone()),
            )))
        }
        (Platform::Ios, "native" | "wda") => {
            Backend::Ios { socket: c.socket.clone().context("socket required for iOS")?, device: c.device.clone() }
        }
        _ => bail!("supported routes: android/adb, ios/native, ios/wda"),
    };
    let status = backend.call(Request::Status, &meter).await;
    if let Backend::Ios { .. } = backend {
        let Response::Text { data: Some(Data::Status(ref status)), .. } = status else {
            bail!("no structured iOS status");
        };
        if status.native != (c.route == "native") {
            bail!("daemon route does not match requested route");
        }
        if status.locked != Some(false) || status.possibly_locked {
            bail!("unlock the test phone manually before measuring");
        }
    }
    // Only coordinate inputs need this setup read. Cold screenshot/tree runs must not pre-warm their source.
    if matches!(backend, Backend::Android(_)) && c.scenarios.iter().any(|n| n.starts_with("tap_")) {
        let r = backend.call(Request::Screenshot { region: None }, &meter).await;
        if matches!(r, Response::Error { .. }) {
            bail!("initial screenshot failed");
        }
    }
    let setup_ms = run_started.elapsed().as_secs_f64() * 1000.;
    let names = if c.scenarios.is_empty() {
        vec![
            "screenshot",
            "tree",
            "focus_tree",
            "settle",
            "wait_appeared",
            "wait_disappeared",
            "wait_timeout",
            "cancel",
        ]
        .into_iter()
        .map(String::from)
        .collect()
    } else {
        c.scenarios.clone()
    };
    // Validate ALL scenarios before dispatching any measurements or tap.
    for name in &names {
        request(&c, name)?;
    }
    let mut results = serde_json::Map::new();
    for name in names {
        if name == "video_frames" {
            let result = tokio::time::timeout(Duration::from_secs(60), video_samples(&c)).await;
            results.insert(
                name,
                match result {
                    Ok(Ok(value)) => value,
                    _ => json!({"status": "unverified", "reason": "video stream failed or exceeded 60s budget"}),
                },
            );
            continue;
        }
        // Existing daemon wait/screenshot can auto-unlock, including a phone that relocks mid-run.
        if platform == Platform::Ios
            && !c.allow_auto_unlock
            && !matches!(name.as_str(), "tree" | "focus_tree")
            && !name.starts_with("wda_")
        {
            results.insert(name, json!({"status": "unverified", "reason": "requires explicit allow_auto_unlock"}));
            continue;
        }
        let req = request(&c, &name)?;
        let mut samples = Vec::new();
        for _ in 0..c.samples {
            if c.temperature != "cold" {
                *meter.borrow_mut() = Meter::default();
            }
            let start = Instant::now();
            let mut cancel_to_idle = None;
            let mut device_quiescence = Value::Null;
            let (error, timed_out, facts) = if name.starts_with("wda_") {
                match tokio::time::timeout(Duration::from_secs(40), raw_wda(&c, &name, &meter)).await {
                    Ok(Ok(value)) => (false, false, value),
                    Ok(Err(_)) => (true, false, json!({"status":"unverified","reason":"read-only WDA request failed"})),
                    Err(_) => (true, true, json!({"status":"unverified","reason":"read-only WDA timeout"})),
                }
            } else if name == "cancel" {
                // Stop at a read boundary, never inject input. Android lets the already sent shell read
                // finish, then refuses another read. iOS closes cancel_on_close and waits for the lock barrier.
                let pending = backend.call(req.clone(), &meter);
                tokio::pin!(pending);
                tokio::select! {
                    result = &mut pending => (matches!(result, Response::Error { .. }), false, json!({"cancelled": false})),
                    () = tokio::time::sleep(Duration::from_millis(100)) => {
                        let cancelled = Instant::now();
                        meter.borrow_mut().cancel = true;
                        if platform == Platform::Android {
                            let _ = pending.await;
                            cancel_to_idle = Some(cancelled.elapsed().as_secs_f64() * 1000.);
                            device_quiescence = if meter.borrow().stages.iter()
                                .filter(|s| s["name"] == "uiautomator" || s["name"] == "shell_read")
                                .all(|s| s["facts"]["completed"] == true) {
                                    json!("shell_read_completed")
                                } else { json!("unknown_after_shell_error") };
                        }
                        // Dropping the iOS call closes the cancellation socket below.
                        (false, false, json!({"cancelled": true}))
                    }
                }
            } else {
                let r = backend.call(req.clone(), &meter).await;
                let error = matches!(r, Response::Error { .. })
                    || matches!(&r, Response::Text { outcome: Some(o), .. } if o.tapped_nothing);
                // Legacy wait has no structured timeout code. Report observed deadline failures, not a guessed message match.
                let timed_out = error && name.starts_with("wait_") && start.elapsed() >= Duration::from_secs(5);
                if name.starts_with("tap_") {
                    let then = match name.as_str() {
                        "tap_screenshot" => Then::Screenshot(None),
                        "tap_elements" => Then::Elements(String::new()),
                        _ => Then::None,
                    };
                    let shared = Rc::new(tokio::sync::Mutex::new(&mut backend));
                    let result = phone_use_mcp::finish_response(
                        &req,
                        r,
                        ThenOpts { then, settle_ms: phone_use_mcp::THEN_SETTLE_MS, settle_auto: true },
                        true,
                        Some(&c.device),
                        |req| {
                            let shared = shared.clone();
                            let meter = meter.clone();
                            async move { shared.lock().await.call(req, &meter).await }
                        },
                    )
                    .await;
                    let failed = result.is_error == Some(true)
                        || result
                            .structured_content
                            .as_ref()
                            .and_then(|v| v["readback"].as_object())
                            .is_some_and(|o| o.values().any(|v| v == "failed"));
                    let facts = result.structured_content.map(|v| {
                        json!({"delivery": v["delivery"],
                        "readback": v["readback"], "stage": v["stage"]})
                    });
                    drop(shared);
                    let next_failed = if name == "tap_next_observe" {
                        matches!(
                            backend.call(Request::Observe { limit: 100, snapshot_timeout_ms: 2000 }, &meter).await,
                            Response::Error { .. }
                        )
                    } else {
                        false
                    };
                    (error || failed || next_failed, timed_out, json!({"result": facts}))
                } else {
                    (error, timed_out, Value::Null)
                }
            };
            if name == "cancel" && platform == Platform::Ios && facts["cancelled"] == true {
                let barrier = Instant::now();
                let r = backend.call(elements(), &meter).await;
                cancel_to_idle = Some(barrier.elapsed().as_secs_f64() * 1000.);
                device_quiescence = json!({"daemon_lock_barrier_ok": !matches!(r, Response::Error { .. }),
                    "physical_read_or_contact_stop": "unverified"});
            }
            let operation_ms = start.elapsed().as_secs_f64() * 1000.;
            let ms = operation_ms + if c.temperature == "cold" { setup_ms } else { 0. };
            let stages = meter.borrow().stages.clone();
            let timed_out = timed_out
                || stages
                    .iter()
                    .any(|s| s["facts"]["transport_timeout"] == true || s["facts"]["deadline_exceeded"] == true);
            let device_calls = stages
                .iter()
                .filter(|s| matches!(s["name"].as_str(), Some("uiautomator" | "screencap" | "tap" | "shell_read")))
                .count();
            samples.push(json!({"ms": ms, "operation_ms": operation_ms, "setup_ms": if c.temperature == "cold" { setup_ms } else { 0. },
                "error": error, "timed_out": timed_out, "facts": facts,
                "settle_quality": if name == "settle" { json!("unverified_legacy_text") } else { Value::Null },
                "cancel_to_host_idle_ms": cancel_to_idle, "device_quiescence": device_quiescence,
                "io": {"host_requests": stages.iter().filter(|s| s["name"].as_str().is_some_and(|n| n.starts_with("request_") || n == "wda_read")).count(),
                    "device_calls": if platform == Platform::Android { json!(device_calls) }
                        else if name.starts_with("wda_") && !error { json!(stages.iter().filter(|s| s["name"] == "wda_read").count()) }
                        else { Value::Null }}, "stages": stages}));
        }
        results.insert(name, json!({"summary": summary(&samples), "samples": samples}));
        eprintln!("measured {} scenarios", results.len());
    }
    let result = json!({"schema": 1, "metadata": {
        "platform": c.platform, "route": c.route, "model": c.model, "os": c.os, "build": c.build,
        "transport": c.transport, "page": c.page, "complexity": c.complexity, "foreground": c.foreground,
        "video": c.video, "temperature": c.temperature, "cold_reset_confirmed": c.cold_reset_confirmed,
        "host": std::env::consts::OS, "arch": std::env::consts::ARCH,
        "device_fingerprint": digest(c.device.as_bytes()),
        "test_target_digest": digest(json!([c.tap_text, c.tap_index, c.wait_text,
            c.absent_text, c.png_region, c.allow_test_tap, c.allow_auto_unlock]).to_string().as_bytes()),
        "wait_budget_ms": 5000, "settle_budget_ms": 400, "cancel_after_ms": 100,
        "focus_semantics": "same tree read; attributes counted on Android; no separate native focus endpoint",
        "tree_size": "per-sample request_list_elements facts; raw XML count on Android",
        "limits": ["daemon device I/O and capture sub-stages are uninstrumented (null, never zero)",
            "focus/password/text attributes do not prove readable-field correctness",
            "no T_glass, physical release, frame age or video FPS claim", "cold samples require external reset"]},
        "results": results});
    std::fs::write(output, serde_json::to_vec_pretty(&result)?)?;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 3 {
        bail!("usage: m0_baseline CONFIG.json OUTPUT.json (see docs/design/m0-baseline.md)");
    }
    let c: Config = serde_json::from_slice(&std::fs::read(&args[1])?)?;
    run(c, &args[2]).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn percentiles_use_nearest_rank_and_keep_timeouts_in_the_distribution() {
        assert_eq!(percentile(vec![], 0.95), None);
        let samples = vec![json!({"ms": 1., "timed_out": false}), json!({"ms": 5000., "timed_out": true})];
        let s = summary(&samples);
        assert_eq!(s["p50_ms"], 1.);
        assert_eq!(s["p95_ms"], 5000.);
        assert_eq!(s["timeout_rate"], 0.5);
        assert!(s["device_io_count"].is_null());
    }

    #[test]
    fn benchmark_configuration_cannot_enable_input_implicitly() {
        let mut c: Config = serde_json::from_str(include_str!("../../../deploy/m0/android.json")).unwrap();
        for name in ["tap_none", "tap_screenshot", "tap_elements", "tap_next_observe"] {
            assert!(request(&c, name).is_err());
        }
        assert!(request(&c, "type_text").is_err());
        assert!(request(&c, "submit").is_err());
        assert!(!c.allow_auto_unlock);
        c.allow_test_tap = true;
        assert!(request(&c, "tap_none").is_err(), "even opt-in requires a named target");
        c.tap_text = Some("Harmless test target".into());
        assert!(matches!(request(&c, "tap_none").unwrap(), Request::TapElement { scroll: None, .. }));
    }
}
