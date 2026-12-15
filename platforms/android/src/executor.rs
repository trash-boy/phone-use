//! `phone_use_protocol::Request` → Android shell commands → `phone_use_protocol::Response`, as the HarmonyOS executor does
//! (`phone-use-harmony/src/executor.rs`): the same operations, texts of the same shape, the same coordinate rule.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use base64::Engine;
use phone_use_protocol::{
    Data, Delivery, ElementData, ElementSelector, FailureStage, MatchMode, Outcome, Request, Response, ScrollSearch,
    screen::View,
};
use serde_json::{Value, json};

use crate::text::{self, UiNode, quote};
use crate::{Display, Images, Rect, Shell};

#[path = "core.rs"]
mod core;
#[path = "gesture_execution.rs"]
mod gesture_execution;
#[path = "text_execution.rs"]
mod text_execution;

/// Largest JPEG a host should render: base64 of it fits the relay's 1 MiB frames with room to spare
pub const MAX_JPEG_BYTES: usize = 480 * 1024;
const SHELL: Duration = Duration::from_secs(15);
const CAPTURE: Duration = Duration::from_secs(20);
const DISPLAY: Duration = Duration::from_secs(3);
const LAYOUT: Duration = Duration::from_secs(10);
const LAUNCH: Duration = Duration::from_secs(20);
// Only take the fast path for a focused window with a component. Some builds
// expose just mFocusedApp in the display section, which can miss a dialog.
pub(crate) const FOCUS: &str = concat!(
    "dumpsys window displays | grep -E '^[[:space:]]*mCurrentFocus[[:space:]]*=[[:space:]]*Window[{].*/'",
    " || dumpsys window | grep -E 'mCurrentFocus|mFocusedApp'",
);
/// Where `uiautomator dump` writes, one file per shell (`$$`): a dump left running by a cancelled request can't
/// delete or half-write the next one's
const UI_DUMP: &str = "/data/local/tmp/ictl-ui-$$.xml";
/// The ADBKeyBoard input method (github.com/senzhk/ADBKeyBoard): when it is the current keyboard and the host
/// can't paste, text that `input text` can't type (Chinese, emoji) goes through it
const ADB_KEYBOARD: &str = "com.android.adbkeyboard/.AdbIME";
const KEY_ENTER: u32 = 66;
const KEY_DEL: u32 = 67;

/// A screenshot point → a display pixel for `input`
fn to_native(view: &View, x: f64, y: f64) -> Result<(i64, i64)> {
    view.to_native(x, y).ok_or_else(|| {
        anyhow!(
            "{}",
            phone_use_l10n::trf!(
                "坐标 ({x}, {y}) 超出最近一次安卓截图 {}x{} 的范围，请重新截图",
                "({x}, {y}) is outside the latest Android screenshot ({}x{}); take a screenshot again",
                view.width,
                view.height
            )
        )
    })
}

/// A node in display pixels → an element in screenshot coordinates
fn element(view: &View, n: &UiNode) -> ElementData {
    view.element(&n.kind, n.label(), Rect { x: n.x, y: n.y, width: n.right - n.x, height: n.bottom - n.y })
}

fn center(n: &UiNode) -> (i64, i64) {
    (((n.x + n.right) / 2.0).round() as i64, ((n.y + n.bottom) / 2.0).round() as i64)
}

fn contains_note(fallback: bool) -> &'static str {
    if fallback {
        phone_use_l10n::tr!(
            "（没有文字完全相同的，匹配的是包含它的）",
            " (no exact text match; matched an element containing it)"
        )
    } else {
        ""
    }
}

/// Worth listing: it says something, or it can be tapped or typed into (an empty text field)
fn listed(n: &UiNode) -> bool {
    !n.label().trim().is_empty() || n.clickable || n.focusable
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Text `input text` types as is: printable ASCII
fn plain(text: &str) -> bool {
    text.chars().all(|c| c.is_ascii() && !c.is_ascii_control())
}

/// `input text` commands typing `text`: spaces as `%s` (its only escape: there is none for `%` itself), and a new
/// command after a `%` that `s` follows, so that pair stays literal
pub(crate) fn input_text_commands(text: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let part = parts.last_mut().expect("one part");
        match c {
            ' ' => part.push_str("%s"),
            '%' if chars.peek() == Some(&'s') => {
                part.push('%');
                parts.push(String::new());
            }
            c => part.push(c),
        }
    }
    parts.into_iter().filter(|p| !p.is_empty()).map(|p| format!("input text {}", quote(&p))).collect()
}

fn millis(since: phone_use_runtime::Instant) -> u64 {
    since.elapsed().as_millis() as u64
}

/// The display now, decoded, and the view a screenshot of it has
struct Capture<B> {
    bitmap: B,
    view: View,
    source_bytes: usize,
    source_format: String,
}

struct Shot {
    jpeg: Vec<u8>,
    view: View,
    source_bytes: usize,
    source_format: String,
    ms: u64,
}

/// One Android device: answers requests one at a time (`&mut self`). Core inputs must be signalled and awaited
/// through cleanup (`prepare_cancellation` / `set_wait_cancel`); hosts await cancellation cleanup before dropping the executor.
pub struct AndroidExecutor<S, I> {
    shell: S,
    images: I,
    serial: String,
    /// Read-only build properties belong to this executor, never to another
    /// attachment. Foreground, lock state and display geometry stay live.
    build_info: Option<(String, String)>,
    pub(crate) view: Option<View>,
    /// Try all windows until this device demonstrates that it only supports the plain dump.
    windows_dump: AtomicBool,
    /// Where the current request's time went: (stage, times, ms)
    timings: std::sync::Mutex<Vec<(String, u32, u64)>>,
    core_input_unknown: bool,
    core_stopped: Option<(phone_use_runtime::Instant, String)>,
    core_settle_cache: Option<(phone_use_runtime::Instant, phone_use_protocol::SettleOutcome)>,
    core_text_snapshot: Option<(phone_use_runtime::Instant, String)>,
    core_cancel: phone_use_execution::context::CancelHandle,
    core_trace: Option<Box<phone_use_protocol::TraceContext>>,
    core_revision: u64,
    core_epoch: u64,
    core_geometry_generation: u64,
    core_geometry: Option<core::GeometryEvidence>,
}

impl<S: Shell, I: Images> AndroidExecutor<S, I> {
    /// `serial`: adb's (`android:` in front is dropped)
    pub fn new(serial: impl Into<String>, shell: S, images: I) -> Self {
        let serial: String = serial.into();
        let serial = serial.strip_prefix("android:").map(str::to_owned).unwrap_or(serial);
        Self {
            shell,
            images,
            serial,
            build_info: None,
            view: None,
            windows_dump: AtomicBool::new(true),
            timings: Default::default(),
            core_input_unknown: false,
            core_text_snapshot: None,
            core_stopped: None,
            core_settle_cache: None,
            core_cancel: Default::default(),
            core_trace: None,
            core_revision: 0,
            core_epoch: core::next_device_epoch(),
            core_geometry_generation: 0,
            core_geometry: None,
        }
    }

    /// Call only after human reconciliation or confirmation that the old injection channel was destroyed.
    pub fn reconcile_input(&mut self) {
        self.build_info = None;
        self.core_input_unknown = false;
        self.core_epoch = core::next_device_epoch();
        self.core_geometry = None;
        self.core_cancel = Default::default();
        self.core_text_snapshot = None;
        self.core_stopped = None;
        self.core_settle_cache = None;
    }

    /// Native actor seam: cancel the current core operation, then await its future to release resources.
    pub fn prepare_cancellation(&mut self) -> Option<phone_use_execution::context::CancelHandle> {
        let cancel = phone_use_execution::context::CancelHandle::default();
        self.core_cancel = cancel.clone();
        Some(cancel)
    }

    /// Local control signal for the next/current core operation; no Send requirement or queue round trip.
    pub fn set_wait_cancel(&mut self, cancel: phone_use_execution::context::CancelHandle) {
        self.core_cancel = cancel;
    }

    pub fn serial(&self) -> &str {
        &self.serial
    }

    /// The gateway's name for the device (`android:<serial>`)
    pub fn device_id(&self) -> String {
        format!("android:{}", self.serial)
    }

    pub fn view(&self) -> Option<View> {
        self.view
    }

    pub fn shell(&self) -> &S {
        &self.shell
    }

    pub fn images(&self) -> &I {
        &self.images
    }

    /// Foreground package for status and app-scope checks; empty when Android reports none.
    pub async fn foreground_package(&self) -> Result<String> {
        let window = self.exec_text(FOCUS, SHELL).await;
        if let Ok(output) = &window
            && let Some(package) = text::foreground_package(output)
        {
            return Ok(package.to_owned());
        }
        let activity = self.exec_text("dumpsys activity activities | grep -m1 topResumedActivity", SHELL).await?;
        Ok(text::foreground_package(&activity).unwrap_or_default().to_owned())
    }

    /// Where the last requests' time went, stage by stage (`screencap=1x1800 jpeg=1x60`), and starts over: the host
    /// attaches it to the answer for the gateway's log. Stage names and milliseconds only
    pub fn take_timing(&self) -> String {
        let stages = std::mem::take(&mut *self.timings.lock().unwrap());
        stages.iter().map(|(s, n, ms)| format!("{s}={n}x{ms}")).collect::<Vec<_>>().join(" ")
    }

    fn time(&self, stage: &str, since: phone_use_runtime::Instant) {
        let ms = millis(since);
        let mut stages = self.timings.lock().unwrap();
        match stages.iter_mut().find(|s| s.0 == stage) {
            Some(s) => {
                s.1 += 1;
                s.2 += ms;
            }
            None => stages.push((stage.to_owned(), 1, ms)),
        }
    }

    /// A shell command, timed under its program's name (`screencap`, `uiautomator`, `input`…)
    async fn sh(&self, command: &str, timeout: Duration) -> Result<Vec<u8>> {
        let t0 = phone_use_runtime::Instant::now();
        if phone_use_execution::control::shell_changes_device(command) {
            phone_use_execution::control::shell_input_boundary(command)?;
        }
        let out = self.shell.exec(command, timeout).await;
        let program = command.split_whitespace().next().unwrap_or("sh");
        let stage: String = program.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(24).collect();
        self.time(&stage, t0);
        out
    }

    /// Answers a request given as JSON (the gateway's frame): an unknown operation is an error answer
    pub async fn handle_json(&mut self, value: Value) -> Response {
        self.core_trace = value
            .get("trace")
            .cloned()
            .and_then(|t| serde_json::from_value::<phone_use_protocol::TraceContext>(t).ok())
            .filter(phone_use_protocol::TraceContext::is_valid)
            .map(Box::new);
        let op = value.get("op").and_then(Value::as_str).unwrap_or("").to_owned();
        match serde_json::from_value::<Request>(value) {
            Ok(req) => self.handle(req).await,
            Err(e) => Response::error(phone_use_l10n::trf!("无效的请求 {op}：{e}", "Invalid request {op}: {e}")),
        }
    }

    pub async fn handle(&mut self, req: Request) -> Response {
        self.timings.lock().unwrap().clear();
        // the bounds every executor holds requests to; strict, as they come from the gateway: links only to web
        // pages, calls, messages and mail (an app's own scheme or an `intent:` could start anything)
        if let Err(e) = req.validate(phone_use_protocol::ArgPolicy::Strict) {
            return Response::error(e.0).with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        if self.core_input_unknown && req.is_device_action() {
            return Response::error(phone_use_l10n::tr!(
                "安卓输入投递状态待核对，暂时禁止继续输入",
                "Android input delivery requires reconciliation"
            ))
            .with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        if !matches!(req, Request::ListElements { .. } | Request::Observe { .. } | Request::Settle { .. }) {
            self.core_text_snapshot = None;
            self.core_stopped = None;
            self.core_settle_cache = None;
        }
        let r = match self.handle_inner(req).await {
            Ok(r) => r,
            Err(e) => Response::error(format!("{e:#}")),
        };
        if self.core_input_unknown { phone_use_execution::control::release_unknown_response(r) } else { r }
    }

    async fn handle_inner(&mut self, req: Request) -> Result<Response> {
        if gesture_execution::handles(&req) {
            return Ok(self.gesture_core(req).await);
        }
        Ok(match req {
            Request::Daemon => {
                let screen = self.view.map(|v| {
                    json!({"width": v.width, "height": v.height,
                        "nativeWidth": v.native_width, "nativeHeight": v.native_height})
                });
                text(
                    json!({"state": {"state": "ready", "platform": "android"}, "persisted": {"screen": screen}})
                        .to_string(),
                )
            }
            Request::Status => self.status().await?,
            Request::ListDevices => {
                text(format!("Android {} ({})", self.device_id(), self.prop("ro.product.model").await))
            }
            Request::Screenshot { region } => self.screenshot(region).await?,
            Request::Observe { limit, snapshot_timeout_ms } => self.observe(limit, snapshot_timeout_ms).await?,
            Request::ListElements { filter, limit, .. } => self.list_elements(&filter, limit).await?,
            Request::TypeText { text, submit } => self.text_core(&text, false, submit).await,
            Request::ReplaceText { text, submit } => self.text_core(&text, true, submit).await,
            Request::PressButton { button } => {
                let code = match button.as_str() {
                    "home" => 3,
                    "back" => 4,
                    "volume_up" => 24,
                    "volume_down" => 25,
                    // SLEEP turns the screen off whatever its state; POWER toggles it
                    "lock" => 223,
                    "power" => 26,
                    "enter" => KEY_ENTER,
                    "app_switch" => 187,
                    other => bail!("{}", phone_use_l10n::trf!("安卓没有按键 {other}", "Android has no button {other}")),
                };
                self.press(code).await?;
                text(phone_use_l10n::trf!("已按 {button}", "Pressed {button}"))
            }
            Request::ListApps { include_system } => {
                // package names can say "exception": only `package:` lines count, no error sniffing
                let out = self
                    .exec_text(&format!("pm list packages{} 2>&1", if include_system { "" } else { " -3" }), SHELL)
                    .await?;
                if !out.lines().any(|l| l.trim().starts_with("package:")) && !out.trim().is_empty() {
                    bail!("{}", phone_use_l10n::trf!("安卓命令失败：{}", "Android command failed: {}", out.trim()));
                }
                let mut apps: Vec<&str> = out.lines().filter_map(|l| l.trim().strip_prefix("package:")).collect();
                apps.sort_unstable();
                text(apps.join("\n"))
            }
            Request::LaunchApp { app } => self.launch(app.trim()).await?,
            Request::TerminateApp { app } => {
                let app = app.trim();
                if !text::loose_package(app) {
                    bail!("{}", phone_use_l10n::trf!("无效的安卓包名 {app}", "Invalid Android package name {app}"));
                }
                self.run(&format!("am force-stop {}", quote(app))).await?;
                text(phone_use_l10n::trf!("已结束 {app}", "Stopped {app}"))
            }
            Request::OpenUrl { url } => {
                // the scheme was checked in `handle`
                let out = self
                    .exec_text(&format!("am start -W -a android.intent.action.VIEW -d {} 2>&1", quote(&url)), LAUNCH)
                    .await?;
                if text::reports_error(&out) {
                    bail!("{}", phone_use_l10n::trf!("打开链接失败：{}", "Opening the URL failed: {}", out.trim()));
                }
                text(phone_use_l10n::trf!("已打开 {url}", "Opened {url}"))
            }
            Request::AlertCheck => text(String::new()),
            Request::WaitFor { text: wanted, timeout_ms, selector } => {
                self.wait_core(&wanted, true, timeout_ms, &selector).await.unwrap_or_else(|e| {
                    Response::error(e.to_string()).with_failure(Delivery::NotSent, FailureStage::Readback)
                })
            }
            Request::WaitForDisappearance { text: wanted, timeout_ms, selector } => {
                self.wait_core(&wanted, false, timeout_ms, &selector).await.unwrap_or_else(|e| {
                    Response::error(e.to_string()).with_failure(Delivery::NotSent, FailureStage::Readback)
                })
            }
            other => {
                let op = serde_json::to_value(&other)
                    .ok()
                    .and_then(|v| v.get("op").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_default();
                bail!("{}", phone_use_l10n::trf!("安卓不支持操作 {op}", "Android doesn't support {op}"))
            }
        })
    }

    // ---------------------------------------------------------------------------------------------------- shell

    async fn exec_text(&self, command: &str, timeout: Duration) -> Result<String> {
        let out = self.sh(command, timeout).await?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// A command whose output is only checked for an error report (`input`, `am force-stop`, `pm`)
    async fn run(&self, command: &str) -> Result<String> {
        let out = self.exec_text(&format!("{command} 2>&1"), SHELL).await?;
        if text::reports_error(&out) {
            bail!("{}", phone_use_l10n::trf!("安卓命令失败：{}", "Android command failed: {}", out.trim()));
        }
        Ok(out)
    }

    async fn press(&self, code: u32) -> Result<()> {
        let t0 = phone_use_runtime::Instant::now();
        phone_use_execution::control::input_boundary()?;
        let injected = self.shell.key(code).await?;
        if injected {
            self.time("key", t0);
        }
        if !injected {
            self.run(&format!("input keyevent {code}")).await?;
        }
        Ok(())
    }

    async fn prop(&self, name: &str) -> String {
        self.exec_text(&format!("getprop {name}"), SHELL).await.map(|s| s.trim().to_owned()).unwrap_or_default()
    }

    /// The display as the input system sees it now (`None` when its report can't be read)
    async fn display(&self) -> Option<Display> {
        let out = self.exec_text("dumpsys input | grep Viewport", DISPLAY).await.ok()?;
        let (w, h, orientation) = text::input_viewport(&out)?;
        Some(Display { width: f64::from(w), height: f64::from(h), orientation: Some(orientation) })
    }

    // ---------------------------------------------------------------------------------------------- the screen

    /// The display now: a live frame when the host has one, else `screencap` (with the rotation read beside it)
    async fn capture(&self) -> Result<Capture<I::Bitmap>> {
        let t0 = phone_use_runtime::Instant::now();
        let frame = self.images.frame().await?;
        self.time(if frame.is_some() { "video" } else { "video_none" }, t0);
        if let Some(frame) = frame {
            let (w, h) = self.images.size(&frame.bitmap);
            let display =
                frame.display.unwrap_or(Display { width: f64::from(w), height: f64::from(h), orientation: None });
            return Ok(Capture {
                bitmap: frame.bitmap,
                view: View::for_display(display),
                source_bytes: frame.source_bytes,
                source_format: frame.source_format,
            });
        }
        let (png, display) = futures_util::future::join(self.sh("screencap -p", CAPTURE), self.display()).await;
        let png = png?;
        if text::image_size(&png).is_none() {
            let preview = String::from_utf8_lossy(&png[..png.len().min(160)]).trim().to_owned();
            bail!("{}", phone_use_l10n::trf!("安卓截图失败：{preview}", "The Android screenshot failed: {preview}"));
        }
        let source_bytes = png.len();
        let t0 = phone_use_runtime::Instant::now();
        let bitmap = self.images.decode(png).await?;
        self.time("decode", t0);
        let (w, h) = self.images.size(&bitmap);
        let (w, h) = (f64::from(w), f64::from(h));
        let orientation = display.filter(|d| (d.width, d.height) == (w, h)).and_then(|d| d.orientation);
        Ok(Capture {
            bitmap,
            view: View::for_display(Display { width: w, height: h, orientation }),
            source_bytes,
            source_format: "png".into(),
        })
    }

    /// A full screenshot, rendered; the view is the caller's to keep
    async fn render_full(&self) -> Result<Shot> {
        let t0 = phone_use_runtime::Instant::now();
        let c = self.capture().await?;
        let (bw, bh) = self.images.size(&c.bitmap);
        let source = Rect { x: 0.0, y: 0.0, width: f64::from(bw), height: f64::from(bh) };
        let t1 = phone_use_runtime::Instant::now();
        let jpeg = self.images.render_jpeg(&c.bitmap, source, c.view.width as u32, c.view.height as u32).await?;
        self.time("jpeg", t1);
        Ok(Shot { jpeg, view: c.view, source_bytes: c.source_bytes, source_format: c.source_format, ms: millis(t0) })
    }

    /// The view taps map through, checked against the display first: a phone turned since the screenshot would
    /// put the tap somewhere else
    fn caption(view: &View) -> String {
        phone_use_l10n::trf!(
            "Android 全屏 {}x{} 像素，坐标使用截图像素（原生 {}x{}）",
            "Android full screen {}x{} pixels; coordinates are screenshot pixels (native {}x{})",
            view.width,
            view.height,
            view.native_width,
            view.native_height
        )
    }

    async fn status(&mut self) -> Result<Response> {
        let (model, release, foreground) = match &self.build_info {
            Some((model, release)) => (model.clone(), release.clone(), self.foreground_package().await),
            None => {
                let info = futures_util::future::join3(
                    self.prop("ro.product.model"),
                    self.prop("ro.build.version.release"),
                    self.foreground_package(),
                )
                .await;
                if !info.0.is_empty() && !info.1.is_empty() {
                    self.build_info = Some((info.0.clone(), info.1.clone()));
                }
                info
            }
        };
        let foreground = foreground.unwrap_or_default();
        let screen = match self.view {
            Some(v) => format!("{}x{} ({}x{} px)", v.width, v.height, v.native_width, v.native_height),
            None => phone_use_l10n::tr!("未知（截图后获取）", "unknown (known after a screenshot)").into(),
        };
        Ok(text(phone_use_l10n::trf!(
            "系统: Android {release}（adb）\n设备: {model} ({})\n前台 App: {foreground}\n屏幕: {screen}",
            "System: Android {release} (adb)\nDevice: {model} ({})\nForeground app: {foreground}\nScreen: {screen}",
            self.device_id()
        )))
    }

    async fn screenshot(&mut self, region: Option<(f64, f64, f64, f64)>) -> Result<Response> {
        let Some((x, y, w, h)) = region else {
            let shot = self.render_full().await?;
            let v = shot.view;
            self.view = Some(v);
            return Ok(Response::Image {
                jpeg_base64: b64(&shot.jpeg),
                caption: Self::caption(&v),
                geometry: Some(v.geometry()),
            });
        };
        let previous = self.view.ok_or_else(|| {
            anyhow!("{}", phone_use_l10n::tr!("请先截取全屏，再按区域放大", "Take a full screenshot before zooming in"))
        })?;
        if !previous.holds_region((x, y, w, h)) {
            bail!(
                "{}",
                phone_use_l10n::trf!(
                    "截图区域超出安卓屏幕范围 ({}x{})",
                    "The region is outside the Android screen ({}x{})",
                    previous.width,
                    previous.height
                )
            );
        }
        let c = self.capture().await?;
        if !previous.shows(&c.view.display()) {
            self.view = Some(c.view);
            bail!(
                "{}",
                phone_use_l10n::tr!(
                    "安卓屏幕方向或尺寸已变化，请先重新截取全屏",
                    "The Android screen turned or changed size; take a full screenshot again first"
                )
            );
        }
        // the bitmap's own density: a full-resolution capture shows more detail when zoomed, a video frame doesn't
        let (bw, bh) = self.images.size(&c.bitmap);
        let zoom = previous.zoom((x, y, w, h), f64::from(bw), f64::from(bh));
        let t1 = phone_use_runtime::Instant::now();
        let jpeg = self.images.render_jpeg(&c.bitmap, zoom.source, zoom.width as u32, zoom.height as u32).await?;
        self.time("jpeg", t1);
        Ok(Response::Image {
            jpeg_base64: b64(&jpeg),
            caption: phone_use_l10n::trf!(
                "区域 x={x}, y={y}, 宽 {w}, 高 {h}（全屏截图 {}x{} 内的坐标），放大 {:.2} 倍：区域内像素 ÷ 倍数 + 原点即为点击坐标 (Android)",
                "Region x={x}, y={y}, {w}x{h} (in the {}x{} full screenshot), zoomed {:.2}x: a pixel here ÷ zoom + origin is the tap coordinate (Android)",
                previous.width,
                previous.height,
                zoom.width / w
            ),
            geometry: Some(zoom.geometry),
        })
    }

    /// The screenshot and the hierarchy at once (each takes a while over USB)
    async fn observe(&mut self, limit: usize, budget_ms: u64) -> Result<Response> {
        let budget = if budget_ms > 0 { Duration::from_millis(budget_ms).min(LAYOUT) } else { LAYOUT };
        let cached = self.take_text_snapshot();
        let read_tree = async {
            let t0 = phone_use_runtime::Instant::now();
            let xml = if limit > 0 {
                Some(match cached {
                    Some(xml) => Ok(xml),
                    None => self.dump(budget).await,
                })
            } else {
                None
            };
            (xml, millis(t0))
        };
        let (shot, (xml, elements_ms)) = futures_util::future::join(self.render_full(), read_tree).await;
        let shot = shot?;
        self.view = Some(shot.view);
        let (elements_text, elements_error) = match xml {
            None => (String::new(), Value::Null),
            Some(xml) => match async { self.elements_from(&xml?, "", limit).await }.await {
                Ok((t, _, _)) => (t, Value::Null),
                Err(e) => {
                    (String::new(), json!(format!("UI hierarchy unavailable; use screenshot coordinates ({e:#})")))
                }
            },
        };
        let mut obs = json!({
            "deviceId": self.device_id(),
            "imageBase64": b64(&shot.jpeg),
            "caption": Self::caption(&shot.view),
            "coordinateMapping": {"offsetX": 0.0, "offsetY": 0.0, "scaleX": 1.0, "scaleY": 1.0},
            "elementsText": elements_text,
            "timings": {
                "screenshotMs": shot.ms,
                "elementsMs": elements_ms,
                "sourceBytes": shot.source_bytes,
                "sourceFormat": shot.source_format,
                "uploadedBytes": shot.jpeg.len(),
            }
        });
        if !elements_error.is_null() {
            obs["elementsError"] = elements_error;
        }
        Ok(text(obs.to_string()))
    }

    // -------------------------------------------------------------------------------------------- the elements

    /// Observation only. Gesture, wait and text evidence keep their own fenced reads.
    async fn dump(&self, budget: Duration) -> Result<String> {
        use phone_use_runtime::time::{Instant, timeout_at};
        let deadline = Instant::now() + budget;
        let remaining = || {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                bail!("Android observation timed out");
            }
            Ok(left)
        };
        let path = UI_DUMP;
        let started = phone_use_runtime::Instant::now();
        if let Some(xml) = timeout_at(deadline, self.shell.read_windows(remaining()?)).await? {
            self.time("windows", started);
            let (nodes, quality) = core::raw_evidence(&xml);
            if nodes > 0
                && quality == phone_use_execution::model::SnapshotQuality::Complete
                && xml.contains("<displays>")
                && xml.trim_end().ends_with("</displays>")
                && text::ui_nodes(&xml).is_some_and(|(visible, _)| !visible.is_empty())
            {
                return Ok(xml);
            }
        }
        if self.windows_dump.load(Ordering::Relaxed) {
            let cmd = format!("uiautomator dump --windows --compressed {path} 2>&1 && cat {path}; rm -f {path}");
            let result = timeout_at(deadline, self.exec_text(&cmd, remaining()?)).await?;
            if let Ok(xml) = result {
                if let Some((diagnostics, _)) = xml.split_once("<displays>")
                    && !text::reports_error(diagnostics)
                    && !diagnostics.to_ascii_lowercase().contains("usage")
                {
                    return Ok(xml);
                }
                if text::windows_dump_unsupported(&xml) {
                    self.windows_dump.store(false, Ordering::Relaxed);
                }
            }
        }
        let cmd = format!("uiautomator dump --compressed {path} >/dev/null 2>&1 && cat {path}; rm -f {path}");
        timeout_at(deadline, self.exec_text(&cmd, remaining()?)).await?
    }

    /// The visible nodes in display pixels and the view they map through: the latest screenshot's, otherwise
    /// the plain hierarchy's root bounds or the actual display geometry for a multi-window dump.
    async fn nodes_from(&mut self, xml: &str) -> Result<(Vec<UiNode>, View)> {
        let (nodes, screen) = text::ui_nodes(xml).ok_or_else(|| {
            anyhow!(
                "{}",
                phone_use_l10n::tr!(
                    "读不到安卓界面元素（uiautomator 没有返回界面），请改用截图坐标",
                    "The Android UI hierarchy is unavailable (uiautomator returned none); use screenshot coordinates"
                )
            )
        })?;
        let view = match (self.view, screen) {
            (Some(v), _) => v,
            (None, Some((w, h))) if w > 0.0 && h > 0.0 => View::for_native(w, h),
            (None, _) => match self.display().await {
                Some(display) => View::for_display(display),
                None => self.capture().await?.view,
            },
        };
        self.view = Some(view);
        Ok((nodes, view))
    }

    /// (text, elements in screenshot coordinates up to `limit`, how many matched)
    async fn elements_from(
        &mut self,
        xml: &str,
        filter: &str,
        limit: usize,
    ) -> Result<(String, Vec<ElementData>, usize)> {
        let (nodes, view) = self.nodes_from(xml).await?;
        let needle = filter.trim().to_lowercase();
        let matched: Vec<ElementData> = nodes
            .iter()
            .filter(|n| listed(n))
            .filter(|n| {
                needle.is_empty()
                    || [n.text.as_str(), n.desc.as_str(), n.id.as_str(), n.kind.as_str()]
                        .iter()
                        .any(|f| f.to_lowercase().contains(&needle))
            })
            .map(|n| element(&view, n))
            .collect();
        let count = matched.len();
        let shown: Vec<ElementData> = matched.into_iter().take(limit.max(1)).collect();
        let lines = shown
            .iter()
            .map(|e| {
                let (cx, cy) = e.center();
                format!("{} \"{}\" @({cx:.0},{cy:.0}) {:.0}x{:.0}", e.kind, e.label, e.width, e.height)
            })
            .collect::<Vec<_>>()
            .join("\n");
        Ok((lines, shown, count))
    }

    async fn list_elements(&mut self, filter: &str, limit: usize) -> Result<Response> {
        let xml = match self.take_text_snapshot() {
            Some(xml) => xml,
            None => self.dump(LAYOUT).await?,
        };
        let (lines, elements, count) = self.elements_from(&xml, filter, limit).await?;
        let truncated = elements.len() < count;
        Ok(Response::Text {
            text: if lines.is_empty() {
                phone_use_l10n::tr!("当前界面没有匹配的元素", "No matching elements on this screen").into()
            } else {
                lines
            },
            outcome: None,
            data: Some(Data::Elements {
                elements,
                matched_count: Some(count),
                truncated: Some(truncated),
                incomplete: None,
                incomplete_reason: None,
            }),
        })
    }

    // ----------------------------------------------------------------------------------------------- the input

    async fn launch(&mut self, app: &str) -> Result<Response> {
        if !text::package_id(app) {
            bail!(
                "{}",
                phone_use_l10n::trf!(
                    "请用已安装 App 的包名（如 com.android.settings），不是 {app}",
                    "Use an installed app's package name (such as com.android.settings), not {app}"
                )
            );
        }
        let resolved = self
            .exec_text(
                &format!(
                    "cmd package resolve-activity --brief -a android.intent.action.MAIN -c android.intent.category.LAUNCHER {} 2>&1",
                    quote(app)
                ),
                SHELL,
            )
            .await?;
        let component = resolved.trim().lines().last().unwrap_or("").trim();
        let out = if text::component(component) {
            self.exec_text(&format!("am start -W -n {} 2>&1", quote(component)), LAUNCH).await?
        } else {
            // no launcher activity resolved (older `cmd package`): the monkey starts the launcher intent
            self.exec_text(&format!("monkey -p {} -c android.intent.category.LAUNCHER 1 2>&1", quote(app)), LAUNCH)
                .await?
        };
        let status_failed = out.lines().filter_map(|l| l.trim().strip_prefix("Status:")).any(|s| s.trim() != "ok");
        if text::reports_error(&out) || status_failed || out.contains("No activities found") {
            bail!("{}", phone_use_l10n::trf!("启动 {app} 失败：{}", "Launching {app} failed: {}", out.trim()));
        }
        Ok(text(phone_use_l10n::trf!("已启动 {app}", "Launched {app}")))
    }
}

fn text(t: impl Into<String>) -> Response {
    Response::Text { text: t.into(), outcome: None, data: None }
}
