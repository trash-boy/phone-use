//! `ictl_protocol::Request` → Android shell commands → `ictl_protocol::Response`, as the HarmonyOS executor does
//! (`ictl-hdc/src/executor.rs`): the same operations, texts of the same shape, the same coordinate rule.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use ictl_protocol::{
    Data, ElementData, ElementSelector, ImageGeometry, ImageRegion, MatchMode, Outcome, Request, Response, ScrollSearch,
};
use serde_json::{Value, json};

use crate::text::{self, UiNode, quote};
use crate::{Images, Rect, Shell};

/// Longest screenshot edge (as on HarmonyOS and in the browser's Android executor)
pub const MAX_SCREENSHOT_EDGE: f64 = 1280.0;
const SHELL: Duration = Duration::from_secs(15);
const CAPTURE: Duration = Duration::from_secs(20);
const LAYOUT: Duration = Duration::from_secs(10);
const LAUNCH: Duration = Duration::from_secs(20);
/// `iphone_wait_for` waits at most this long
const MAX_WAIT: Duration = Duration::from_secs(30);
const UI_DUMP: &str = "/data/local/tmp/ictl-ui.xml";
/// The ADBKeyBoard input method (github.com/senzhk/ADBKeyBoard): when it is the current keyboard, text that
/// `input text` can't type (Chinese, emoji) goes through it
const ADB_KEYBOARD: &str = "com.android.adbkeyboard/.AdbIME";

/// The coordinate space of the latest screenshot and the display's pixels it maps to
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub width: f64,
    pub height: f64,
    pub native_width: f64,
    pub native_height: f64,
}

impl View {
    pub fn for_native(native_width: f64, native_height: f64) -> Self {
        let scale = (MAX_SCREENSHOT_EDGE / native_width.max(native_height)).min(1.0);
        Self {
            width: (native_width * scale).round().max(1.0),
            height: (native_height * scale).round().max(1.0),
            native_width,
            native_height,
        }
    }
    fn sx(&self) -> f64 {
        self.native_width / self.width
    }
    fn sy(&self) -> f64 {
        self.native_height / self.height
    }
    /// A screenshot point → a display pixel for `input`
    pub fn to_native(&self, x: f64, y: f64) -> Result<(i64, i64)> {
        if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 || x >= self.width || y >= self.height {
            bail!(
                "{}",
                ictl_l10n::trf!(
                    "坐标 ({x}, {y}) 超出最近一次安卓截图 {}x{} 的范围，请重新截图",
                    "({x}, {y}) is outside the latest Android screenshot ({}x{}); take a screenshot again",
                    self.width,
                    self.height
                )
            );
        }
        Ok((
            (x * self.sx()).round().min(self.native_width - 1.0) as i64,
            (y * self.sy()).round().min(self.native_height - 1.0) as i64,
        ))
    }
    /// A node in display pixels → an element in screenshot coordinates
    fn element(&self, n: &UiNode) -> ElementData {
        ElementData {
            kind: n.kind.clone(),
            label: n.label().to_owned(),
            x: (n.x / self.sx()).round(),
            y: (n.y / self.sy()).round(),
            width: ((n.right - n.x) / self.sx()).round(),
            height: ((n.bottom - n.y) / self.sy()).round(),
        }
    }
}

fn center(n: &UiNode) -> (i64, i64) {
    (((n.x + n.right) / 2.0).round() as i64, ((n.y + n.bottom) / 2.0).round() as i64)
}

fn matches(n: &UiNode, wanted: &str, selector: &ElementSelector) -> bool {
    if let Some(kind) = selector.kind.as_deref().filter(|k| !k.is_empty())
        && !n.kind.eq_ignore_ascii_case(kind)
    {
        return false;
    }
    if let Some(id) = selector.id.as_deref().filter(|i| !i.is_empty())
        && n.id != id
        && !n.id.ends_with(&format!(":id/{id}"))
    {
        return false;
    }
    if wanted.is_empty() {
        return true;
    }
    let fields = [n.text.as_str(), n.desc.as_str(), n.id.as_str()];
    match selector.mode {
        MatchMode::Exact => fields.contains(&wanted),
        MatchMode::Auto | MatchMode::Contains => {
            let wanted = wanted.to_lowercase();
            fields.iter().any(|f| f.to_lowercase().contains(&wanted))
        }
    }
}

/// Worth listing: it says something, or it can be tapped
fn listed(n: &UiNode) -> bool {
    !n.label().trim().is_empty() || n.clickable
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Text `input text` types as is: printable ASCII
fn plain(text: &str) -> bool {
    text.chars().all(|c| c.is_ascii() && !c.is_ascii_control())
}

/// `input text`'s argument: spaces as `%s` (its own escape), the rest quoted for `sh`
fn input_text_arg(text: &str) -> String {
    quote(&text.replace('%', "\\%").replace(' ', "%s"))
}

struct Shot {
    jpeg: Vec<u8>,
    view: View,
    source_bytes: usize,
}

/// One Android device: answers requests one at a time (`&mut self`); a request is cancelled by dropping its future
pub struct AndroidExecutor<S, I> {
    shell: S,
    images: I,
    serial: String,
    view: Option<View>,
}

impl<S: Shell, I: Images> AndroidExecutor<S, I> {
    pub fn new(serial: impl Into<String>, shell: S, images: I) -> Self {
        Self { shell, images, serial: serial.into(), view: None }
    }

    pub fn serial(&self) -> &str {
        &self.serial
    }

    pub fn view(&self) -> Option<View> {
        self.view
    }

    #[cfg(test)]
    pub(crate) fn shell_ref(&self) -> &S {
        &self.shell
    }

    #[cfg(test)]
    pub(crate) fn images_ref(&self) -> &I {
        &self.images
    }

    /// Answers a request given as JSON (the gateway's frame): an unknown operation is an error answer
    pub async fn handle_json(&mut self, value: Value) -> Response {
        let op = value.get("op").and_then(Value::as_str).unwrap_or("").to_owned();
        match serde_json::from_value::<Request>(value) {
            Ok(req) => self.handle(req).await,
            Err(e) => Response::error(ictl_l10n::trf!("无效的请求 {op}：{e}", "Invalid request {op}: {e}")),
        }
    }

    pub async fn handle(&mut self, req: Request) -> Response {
        match self.handle_inner(req).await {
            Ok(r) => r,
            Err(e) => Response::error(format!("{e:#}")),
        }
    }

    async fn handle_inner(&mut self, req: Request) -> Result<Response> {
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
            Request::ListDevices => text(format!("Android {} ({})", self.serial, self.prop("ro.product.model").await)),
            Request::Screenshot { region } => self.screenshot(region).await?,
            Request::Observe { limit, snapshot_timeout_ms } => self.observe(limit, snapshot_timeout_ms).await?,
            Request::ListElements { filter, limit, .. } => self.list_elements(&filter, limit).await?,
            Request::Tap { x, y, count } => {
                let (nx, ny) = self.ensure_view().await?.to_native(x, y)?;
                let one = format!("input tap {nx} {ny}");
                self.run(&vec![one; count.clamp(1, ictl_protocol::MAX_TAP_COUNT) as usize].join(" && ")).await?;
                text(ictl_l10n::trf!("已点击 ({x:.0}, {y:.0})", "Tapped ({x:.0}, {y:.0})"))
            }
            Request::TapSequence { points } => {
                let view = self.ensure_view().await?;
                let taps = points
                    .iter()
                    .map(|&(x, y)| view.to_native(x, y).map(|(nx, ny)| format!("input tap {nx} {ny}")))
                    .collect::<Result<Vec<_>>>()?;
                self.run(&taps.join(" && ")).await?;
                text(ictl_l10n::trf!("已依次点击 {} 个点", "Tapped {} points in turn", taps.len()))
            }
            Request::LongPress { x, y, seconds } => {
                let (nx, ny) = self.ensure_view().await?.to_native(x, y)?;
                let ms = (seconds.clamp(0.3, 10.0) * 1000.0).round() as u64;
                self.run(&format!("input swipe {nx} {ny} {nx} {ny} {ms}")).await?;
                text(ictl_l10n::trf!("已长按 ({x:.0}, {y:.0})", "Long-pressed ({x:.0}, {y:.0})"))
            }
            Request::Swipe { from, to, seconds, hold } => {
                let view = self.ensure_view().await?;
                let a = view.to_native(from.0, from.1)?;
                let b = view.to_native(to.0, to.1)?;
                self.swipe(a, b, seconds, hold).await?;
                text(ictl_l10n::trf!(
                    "已滑动 ({:.0},{:.0}) → ({:.0},{:.0})",
                    "Swiped ({:.0},{:.0}) → ({:.0},{:.0})",
                    from.0,
                    from.1,
                    to.0,
                    to.1
                ))
            }
            Request::TapElement { text: wanted, index, scroll, selector, .. } => {
                self.tap_element(&wanted, index, scroll, &selector).await?
            }
            Request::TypeText { text: t, submit } => self.type_text(&t, false, submit).await?,
            Request::ReplaceText { text: t, submit } => self.type_text(&t, true, submit).await?,
            Request::PressButton { button } => {
                let code = match button.as_str() {
                    "home" => 3,
                    "back" => 4,
                    "volume_up" => 24,
                    "volume_down" => 25,
                    // SLEEP turns the screen off whatever its state; POWER toggles it
                    "lock" => 223,
                    "power" => 26,
                    "enter" => 66,
                    "app_switch" => 187,
                    other => bail!("{}", ictl_l10n::trf!("安卓没有按键 {other}", "Android has no button {other}")),
                };
                self.run(&format!("input keyevent {code}")).await?;
                text(ictl_l10n::trf!("已按 {button}", "Pressed {button}"))
            }
            Request::ListApps { include_system } => {
                let out = self.run(&format!("pm list packages{}", if include_system { "" } else { " -3" })).await?;
                let mut apps: Vec<&str> = out.lines().filter_map(|l| l.trim().strip_prefix("package:")).collect();
                apps.sort_unstable();
                text(apps.join("\n"))
            }
            Request::LaunchApp { app } => self.launch(app.trim()).await?,
            Request::TerminateApp { app } => {
                let app = app.trim();
                if !text::loose_package(app) {
                    bail!("{}", ictl_l10n::trf!("无效的安卓包名 {app}", "Invalid Android package name {app}"));
                }
                self.run(&format!("am force-stop {}", quote(app))).await?;
                text(ictl_l10n::trf!("已结束 {app}", "Stopped {app}"))
            }
            Request::OpenUrl { url } => {
                let scheme = url.split_once(':').map(|(s, _)| s.to_ascii_lowercase()).unwrap_or_default();
                if scheme.is_empty() || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)) {
                    bail!("{}", ictl_l10n::trf!("无效的链接 {url}", "Invalid URL {url}"));
                }
                let out = self
                    .exec_text(&format!("am start -W -a android.intent.action.VIEW -d {} 2>&1", quote(&url)), LAUNCH)
                    .await?;
                if text::reports_error(&out) {
                    bail!("{}", ictl_l10n::trf!("打开链接失败：{}", "Opening the URL failed: {}", out.trim()));
                }
                text(ictl_l10n::trf!("已打开 {url}", "Opened {url}"))
            }
            Request::Settle { max_ms } => {
                ictl_rt::time::sleep(Duration::from_millis(max_ms.min(400))).await;
                text(ictl_l10n::tr!("画面已稳定", "Screen settled"))
            }
            Request::AlertCheck => text(String::new()),
            Request::WaitFor { text: wanted, timeout_ms, selector } => {
                self.wait(&wanted, true, timeout_ms, &selector).await?
            }
            Request::WaitForDisappearance { text: wanted, timeout_ms, selector } => {
                self.wait(&wanted, false, timeout_ms, &selector).await?
            }
            other => {
                let op = serde_json::to_value(&other)
                    .ok()
                    .and_then(|v| v.get("op").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_default();
                bail!("{}", ictl_l10n::trf!("安卓不支持操作 {op}", "Android doesn't support {op}"))
            }
        })
    }

    // ---------------------------------------------------------------------------------------------------- shell

    async fn exec_text(&self, command: &str, timeout: Duration) -> Result<String> {
        let out = self.shell.exec(command, timeout).await?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// A command whose output is only checked for an error report (`input`, `am force-stop`, `pm`)
    async fn run(&self, command: &str) -> Result<String> {
        let out = self.exec_text(&format!("{command} 2>&1"), SHELL).await?;
        if text::reports_error(&out) {
            bail!("{}", ictl_l10n::trf!("安卓命令失败：{}", "Android command failed: {}", out.trim()));
        }
        Ok(out)
    }

    async fn prop(&self, name: &str) -> String {
        self.exec_text(&format!("getprop {name}"), SHELL).await.map(|s| s.trim().to_owned()).unwrap_or_default()
    }

    // ---------------------------------------------------------------------------------------------- the screen

    /// The display now as a PNG, and the view taps map through
    async fn capture(&mut self) -> Result<(Vec<u8>, View)> {
        let bytes = self.shell.exec("screencap -p", CAPTURE).await?;
        let Some((w, h)) = text::image_size(&bytes) else {
            let preview = String::from_utf8_lossy(&bytes[..bytes.len().min(160)]).trim().to_owned();
            bail!("{}", ictl_l10n::trf!("安卓截图失败：{preview}", "The Android screenshot failed: {preview}"));
        };
        Ok((bytes, View::for_native(f64::from(w), f64::from(h))))
    }

    async fn full_shot(&mut self) -> Result<Shot> {
        let (raw, view) = self.capture().await?;
        let source_bytes = raw.len();
        let source = Rect { x: 0.0, y: 0.0, width: view.native_width, height: view.native_height };
        let jpeg = self.images.render_jpeg(raw, source, view.width as u32, view.height as u32).await?;
        self.view = Some(view);
        Ok(Shot { jpeg, view, source_bytes })
    }

    /// The view taps map through; a screenshot first if there was none
    async fn ensure_view(&mut self) -> Result<View> {
        if let Some(v) = self.view {
            return Ok(v);
        }
        let (_, view) = self.capture().await?;
        self.view = Some(view);
        Ok(view)
    }

    fn caption(view: &View) -> String {
        ictl_l10n::trf!(
            "安卓全屏 {}x{} 像素，坐标使用截图像素（原生 {}x{}）",
            "Android full screen {}x{} pixels; coordinates are screenshot pixels (native {}x{})",
            view.width,
            view.height,
            view.native_width,
            view.native_height
        )
    }

    async fn status(&mut self) -> Result<Response> {
        let model = self.prop("ro.product.model").await;
        let release = self.prop("ro.build.version.release").await;
        let focus = self.exec_text("dumpsys window | grep -m1 mCurrentFocus", SHELL).await.unwrap_or_default();
        let foreground = focus
            .split_whitespace()
            .find(|w| w.contains('/'))
            .map(|w| w.trim_end_matches('}').split('/').next().unwrap_or_default().to_owned())
            .unwrap_or_default();
        let screen = match self.view {
            Some(v) => format!("{}x{} ({}x{} px)", v.width, v.height, v.native_width, v.native_height),
            None => ictl_l10n::tr!("未知（截图后获取）", "unknown (known after a screenshot)").into(),
        };
        Ok(text(ictl_l10n::trf!(
            "系统: Android {release}（adb）\n设备: {model} ({})\n前台 App: {foreground}\n屏幕: {screen}",
            "System: Android {release} (adb)\nDevice: {model} ({})\nForeground app: {foreground}\nScreen: {screen}",
            self.serial
        )))
    }

    async fn screenshot(&mut self, region: Option<(f64, f64, f64, f64)>) -> Result<Response> {
        let Some((x, y, w, h)) = region else {
            let shot = self.full_shot().await?;
            let v = shot.view;
            return Ok(Response::Image {
                jpeg_base64: b64(&shot.jpeg),
                caption: Self::caption(&v),
                geometry: Some(ImageGeometry {
                    width: v.width as u32,
                    height: v.height as u32,
                    point_width: v.width,
                    point_height: v.height,
                    region: ImageRegion { x: 0.0, y: 0.0, width: v.width, height: v.height },
                    coordinate_scale: 1.0,
                }),
            });
        };
        let previous = self.view.ok_or_else(|| {
            anyhow!("{}", ictl_l10n::tr!("请先截取全屏，再按区域放大", "Take a full screenshot before zooming in"))
        })?;
        if ![x, y, w, h].iter().all(|v| v.is_finite())
            || x < 0.0
            || y < 0.0
            || w <= 0.0
            || h <= 0.0
            || x + w > previous.width
            || y + h > previous.height
        {
            bail!(
                "{}",
                ictl_l10n::trf!(
                    "截图区域超出安卓屏幕范围 ({}x{})",
                    "The region is outside the Android screen ({}x{})",
                    previous.width,
                    previous.height
                )
            );
        }
        let (raw, view) = self.capture().await?;
        if (view.native_width, view.native_height) != (previous.native_width, previous.native_height) {
            self.view = Some(view);
            bail!(
                "{}",
                ictl_l10n::tr!(
                    "安卓屏幕方向或尺寸已变化，请先重新截取全屏",
                    "The Android screen turned or changed size; take a full screenshot again first"
                )
            );
        }
        // at least the screen's own resolution: zooming in shows more detail
        let scale = (view.sx()).max(1.0);
        let (out_w, out_h) = ((w * scale).round().max(1.0), (h * scale).round().max(1.0));
        let source = Rect { x: x * view.sx(), y: y * view.sy(), width: w * view.sx(), height: h * view.sy() };
        let jpeg = self.images.render_jpeg(raw, source, out_w as u32, out_h as u32).await?;
        Ok(Response::Image {
            jpeg_base64: b64(&jpeg),
            caption: ictl_l10n::trf!(
                "区域 x={x}, y={y}, 宽 {w}, 高 {h}（全屏截图 {}x{} 内的坐标），放大 {:.2} 倍：区域内像素 ÷ 倍数 + 原点即为点击坐标 (Android)",
                "Region x={x}, y={y}, {w}x{h} (in the {}x{} full screenshot), zoomed {:.2}x: a pixel here ÷ zoom + origin is the tap coordinate (Android)",
                view.width,
                view.height,
                out_w / w
            ),
            geometry: Some(ImageGeometry {
                width: out_w as u32,
                height: out_h as u32,
                point_width: view.width,
                point_height: view.height,
                region: ImageRegion { x, y, width: w, height: h },
                coordinate_scale: out_w / w,
            }),
        })
    }

    async fn observe(&mut self, limit: usize, budget_ms: u64) -> Result<Response> {
        let t0 = ictl_rt::Instant::now();
        let shot = self.full_shot().await?;
        let shot_ms = t0.elapsed().as_millis() as u64;
        let t1 = ictl_rt::Instant::now();
        let (elements_text, elements_error) = if limit > 0 {
            let budget = if budget_ms > 0 { Duration::from_millis(budget_ms).min(LAYOUT) } else { LAYOUT };
            match self.elements("", limit, budget).await {
                Ok((t, _, _)) => (t, Value::Null),
                Err(e) => (String::new(), json!(format!("UI hierarchy unavailable; use screenshot coordinates ({e})"))),
            }
        } else {
            (String::new(), Value::Null)
        };
        let mut obs = json!({
            "deviceId": self.serial,
            "imageBase64": b64(&shot.jpeg),
            "caption": Self::caption(&shot.view),
            "coordinateMapping": {"offsetX": 0.0, "offsetY": 0.0, "scaleX": 1.0, "scaleY": 1.0},
            "elementsText": elements_text,
            "timings": {
                "screenshotMs": shot_ms,
                "elementsMs": t1.elapsed().as_millis() as u64,
                "sourceBytes": shot.source_bytes,
                "sourceFormat": "png",
                "uploadedBytes": shot.jpeg.len(),
            }
        });
        if !elements_error.is_null() {
            obs["elementsError"] = elements_error;
        }
        Ok(text(obs.to_string()))
    }

    // -------------------------------------------------------------------------------------------- the elements

    /// The visible nodes in display pixels, and the view they map through (kept in step with rotation: the
    /// hierarchy's root is the display as turned now)
    async fn nodes(&mut self, timeout: Duration) -> Result<(Vec<UiNode>, View)> {
        let path = quote(UI_DUMP);
        let xml = self
            .exec_text(
                &format!("uiautomator dump --compressed {path} >/dev/null 2>&1; cat {path}; rm -f {path}"),
                timeout,
            )
            .await?;
        let (nodes, screen) = text::ui_nodes(&xml).ok_or_else(|| {
            anyhow!(
                "{}",
                ictl_l10n::tr!(
                    "读不到安卓界面元素（uiautomator 没有返回界面），请改用截图坐标",
                    "The Android UI hierarchy is unavailable (uiautomator returned none); use screenshot coordinates"
                )
            )
        })?;
        let view = match (self.view, screen) {
            (Some(v), Some((w, h))) if (v.native_width, v.native_height) == (w, h) => v,
            (_, Some((w, h))) if w > 0.0 && h > 0.0 => View::for_native(w, h),
            (Some(v), _) => v,
            (None, _) => self.ensure_view().await?,
        };
        self.view = Some(view);
        Ok((nodes, view))
    }

    /// (text, elements in screenshot coordinates up to `limit`, how many matched)
    async fn elements(
        &mut self,
        filter: &str,
        limit: usize,
        timeout: Duration,
    ) -> Result<(String, Vec<ElementData>, usize)> {
        let (nodes, view) = self.nodes(timeout).await?;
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
            .map(|n| view.element(n))
            .collect();
        let count = matched.len();
        let shown: Vec<ElementData> = matched.into_iter().take(limit.max(1)).collect();
        let lines = shown
            .iter()
            .map(|e| {
                let (cx, cy) = (e.x + e.width / 2.0, e.y + e.height / 2.0);
                format!("{} \"{}\" @({cx:.0},{cy:.0}) {:.0}x{:.0}", e.kind, e.label, e.width, e.height)
            })
            .collect::<Vec<_>>()
            .join("\n");
        Ok((lines, shown, count))
    }

    async fn list_elements(&mut self, filter: &str, limit: usize) -> Result<Response> {
        let (lines, elements, count) = self.elements(filter, limit, LAYOUT).await?;
        let truncated = elements.len() < count;
        Ok(Response::Text {
            text: if lines.is_empty() {
                ictl_l10n::tr!("当前界面没有匹配的元素", "No matching elements on this screen").into()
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

    async fn swipe(&self, from: (i64, i64), to: (i64, i64), seconds: f64, hold: f64) -> Result<()> {
        let ms = ((if seconds > 0.0 { seconds.clamp(0.05, 5.0) } else { 0.3 }) * 1000.0).round() as u64;
        if hold > 0.0 {
            // a finger that rests first, then moves (dragging an icon): `draganddrop` holds at the start
            let total = ms + (hold.clamp(0.0, 5.0) * 1000.0).round() as u64;
            let out = self
                .exec_text(&format!("input draganddrop {} {} {} {} {total} 2>&1", from.0, from.1, to.0, to.1), SHELL)
                .await?;
            if !text::reports_error(&out) && !out.contains("Unknown") {
                return Ok(());
            }
            self.run(&format!("input swipe {} {} {} {} {total}", from.0, from.1, to.0, to.1)).await?;
            return Ok(());
        }
        self.run(&format!("input swipe {} {} {} {} {ms}", from.0, from.1, to.0, to.1)).await?;
        Ok(())
    }

    async fn tap_element(
        &mut self,
        wanted: &str,
        index: usize,
        scroll: Option<ScrollSearch>,
        selector: &ElementSelector,
    ) -> Result<Response> {
        let scrolls = scroll.map_or(0, |s| s.max.min(15));
        let down = scroll.is_none_or(|s| s.down);
        for attempt in 0..=scrolls {
            let (nodes, view) = self.nodes(LAYOUT).await?;
            let found: Vec<&UiNode> = nodes.iter().filter(|n| n.enabled && matches(n, wanted, selector)).collect();
            if let Some(target) = found.get(index) {
                let (cx, cy) = center(target);
                self.run(&format!("input tap {cx} {cy}")).await?;
                let e = view.element(target);
                let (vx, vy) = (e.x + e.width / 2.0, e.y + e.height / 2.0);
                return Ok(text(ictl_l10n::trf!(
                    "已点击 {} \"{}\" @({vx:.0},{vy:.0})",
                    "Tapped {} \"{}\" @({vx:.0},{vy:.0})",
                    e.kind,
                    e.label
                )));
            }
            if attempt < scrolls {
                let (w, h) = (view.native_width, view.native_height);
                let mid = (w * 0.5).round() as i64;
                let (hi, lo) = ((h * 0.72).round() as i64, (h * 0.28).round() as i64);
                let (y1, y2) = if down { (hi, lo) } else { (lo, hi) };
                self.swipe((mid, y1), (mid, y2), 0.35, 0.0).await?;
                ictl_rt::time::sleep(Duration::from_millis(350)).await;
            }
        }
        Ok(Response::Text {
            text: ictl_l10n::trf!(
                "没找到包含 \"{wanted}\" 的元素，先列一下元素或截图看看屏幕",
                "No element with \"{wanted}\"; list the elements or take a screenshot first"
            ),
            outcome: Some(Outcome { tapped_nothing: true, ..Outcome::default() }),
            data: None,
        })
    }

    async fn type_text(&mut self, t: &str, replace: bool, submit: bool) -> Result<Response> {
        if replace {
            // select all (Ctrl+A, Android 12 and later) and delete; older systems: to the end, then backspaces
            let out = self.exec_text("input keycombination 113 29 2>&1", SHELL).await?;
            if text::reports_error(&out) || out.contains("Unknown") {
                let backspaces = vec!["67"; 200].join(" ");
                self.run(&format!("input keyevent 123 && input keyevent {backspaces}")).await?;
            } else {
                self.run("input keyevent 67").await?;
            }
        }
        if !t.is_empty() {
            if plain(&t.replace('\n', "")) {
                let lines: Vec<&str> = t.split('\n').collect();
                let mut commands = Vec::new();
                for (i, line) in lines.iter().enumerate() {
                    if !line.is_empty() {
                        commands.push(format!("input text {}", input_text_arg(line)));
                    }
                    if i + 1 < lines.len() {
                        commands.push("input keyevent 66".into());
                    }
                }
                self.run(&commands.join(" && ")).await?;
            } else {
                self.type_unicode(t).await?;
            }
        }
        if submit {
            self.run("input keyevent 66").await?;
        }
        let verb = if replace {
            ictl_l10n::tr!("已替换输入", "Replaced the text with")
        } else {
            ictl_l10n::tr!("已输入", "Typed")
        };
        let enter = if submit { ictl_l10n::tr!("，并按了回车", ", then pressed Enter") } else { "" };
        Ok(text(ictl_l10n::trf!("{verb} {} 个字符{enter}", "{verb} {} characters{enter}", t.chars().count())))
    }

    /// Text beyond ASCII through ADBKeyBoard when it is the current keyboard (`input text` types ASCII only)
    async fn type_unicode(&self, t: &str) -> Result<()> {
        let ime = self.exec_text("settings get secure default_input_method", SHELL).await?;
        if ime.trim() != ADB_KEYBOARD {
            bail!(
                "{}",
                ictl_l10n::tr!(
                    "安卓上输入中文等非 ASCII 文字需要 ADBKeyBoard 输入法（github.com/senzhk/ADBKeyBoard）：安装后在手机上把它设为当前键盘",
                    "Typing text beyond ASCII (Chinese, emoji) on Android needs the ADBKeyBoard input method (github.com/senzhk/ADBKeyBoard): install it and make it the current keyboard"
                )
            );
        }
        let encoded = b64(t.as_bytes());
        self.run(&format!("am broadcast -a ADB_INPUT_B64 --es msg {}", quote(&encoded))).await?;
        Ok(())
    }

    async fn launch(&mut self, app: &str) -> Result<Response> {
        if !text::package_id(app) {
            bail!(
                "{}",
                ictl_l10n::trf!(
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
        if text::reports_error(&out) || out.contains("No activities found") {
            bail!("{}", ictl_l10n::trf!("启动 {app} 失败：{}", "Launching {app} failed: {}", out.trim()));
        }
        Ok(text(ictl_l10n::trf!("已启动 {app}", "Launched {app}")))
    }

    async fn wait(
        &mut self,
        wanted: &str,
        present: bool,
        timeout_ms: u64,
        selector: &ElementSelector,
    ) -> Result<Response> {
        let t0 = ictl_rt::Instant::now();
        let timeout = Duration::from_millis(timeout_ms).min(MAX_WAIT);
        loop {
            let (nodes, view) = self.nodes(LAYOUT).await.context("waiting")?;
            let found = nodes.iter().find(|n| matches(n, wanted, selector));
            match found {
                Some(n) if present => {
                    let e = view.element(n);
                    let (cx, cy) = (e.x + e.width / 2.0, e.y + e.height / 2.0);
                    return Ok(text(ictl_l10n::trf!(
                        "已出现 {} \"{}\" @({cx:.0},{cy:.0})",
                        "Appeared: {} \"{}\" @({cx:.0},{cy:.0})",
                        e.kind,
                        e.label
                    )));
                }
                None if !present => return Ok(text(ictl_l10n::trf!("已消失 \"{wanted}\"", "Gone: \"{wanted}\""))),
                _ => {}
            }
            if t0.elapsed() >= timeout {
                bail!(
                    "{}",
                    if present {
                        ictl_l10n::trf!("等待 \"{wanted}\" 出现超时", "Timed out waiting for \"{wanted}\" to appear")
                    } else {
                        ictl_l10n::trf!("等待 \"{wanted}\" 消失超时", "Timed out waiting for \"{wanted}\" to disappear")
                    }
                );
            }
            ictl_rt::time::sleep(Duration::from_millis(400)).await;
        }
    }
}

fn text(t: impl Into<String>) -> Response {
    Response::Text { text: t.into(), outcome: None, data: None }
}
