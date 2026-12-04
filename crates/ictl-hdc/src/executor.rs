//! `ictl_protocol::Request` JSON → HDC shell commands → `ictl_protocol::Response` JSON.
//!
//! Coordinates follow the Android browser executor: screenshots are downscaled so the long edge is at most
//! [`MAX_SCREENSHOT_EDGE`] pixels, and every coordinate in a request or response (taps, swipes, element boxes) is in
//! that screenshot's pixels. The executor maps them to native pixels for `uitest`.

use crate::{
    parse::{
        collect_layout_elements, jpeg_dimensions, parse_bounds, parse_foreground_bundle, parse_launch_ability,
        shell_quote,
    },
    session::{Abort, HdcDevice, Host, Rect, Transport},
    wire::{
        Data, ElementData, ElementSelector, ImageGeometry, ImageRegion, MatchMode, Outcome, Request, Response,
        ScrollSearch,
    },
};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use serde_json::{Value, json};

/// Longest screenshot edge sent to the gateway (same as the Android executor).
pub const MAX_SCREENSHOT_EDGE: f64 = 1280.0;
const SHELL_MS: u64 = 15_000;
const CAPTURE_MS: u64 = 20_000;
const LAYOUT_MS: u64 = 10_000;
const SWIPE_SPEED_MIN: f64 = 200.0;
const SWIPE_SPEED_MAX: f64 = 40_000.0;
/// Files per shell (`$$`): a command left running by a cancelled request can't overwrite or delete the next one's
const SCREENSHOT_CMD: &str = "f=/data/local/tmp/ictl_s_$$.jpeg; (snapshot_display -f $f >/dev/null 2>&1 || screenshot $f >/dev/null 2>&1) && cat $f; rm -f $f";
const LAYOUT_CMD: &str =
    "f=/data/local/tmp/ictl_l_$$.json; uitest dumpLayout -p $f >/dev/null 2>&1 && cat $f; rm -f $f";
/// Longest edge of a zoomed region
const MAX_ZOOM_EDGE: f64 = 1600.0;
/// As `ictl_protocol::MAX_TAP_COUNT`
const MAX_TAP_COUNT: u32 = 10;

/// The coordinate space of the latest screenshot.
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
    /// A screenshot point → native pixel for `uitest`.
    pub fn to_native(&self, x: f64, y: f64) -> Result<(i64, i64)> {
        if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 || x >= self.width || y >= self.height {
            bail!("坐标 ({x}, {y}) 超出最近一次鸿蒙截图 {}x{} 的范围，请重新截图", self.width, self.height);
        }
        Ok((
            (x * self.sx()).round().min(self.native_width - 1.0) as i64,
            (y * self.sy()).round().min(self.native_height - 1.0) as i64,
        ))
    }
    /// A native element box → screenshot coordinates.
    pub fn element_to_view(&self, e: &ElementData) -> ElementData {
        ElementData {
            kind: e.kind.clone(),
            label: e.label.clone(),
            x: (e.x / self.sx()).round(),
            y: (e.y / self.sy()).round(),
            width: (e.width / self.sx()).round(),
            height: (e.height / self.sy()).round(),
        }
    }
}

fn element_matches(e: &ElementData, text: &str, selector: &ElementSelector) -> bool {
    if let Some(kind) = &selector.kind
        && !kind.is_empty()
        && !e.kind.eq_ignore_ascii_case(kind)
    {
        return false;
    }
    if text.is_empty() {
        return true;
    }
    match selector.mode {
        MatchMode::Exact => e.label == text,
        MatchMode::Auto | MatchMode::Contains => e.label.to_lowercase().contains(&text.to_lowercase()),
    }
}

fn center(e: &ElementData) -> (f64, f64) {
    (e.x + e.width / 2.0, e.y + e.height / 2.0)
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

struct Shot {
    jpeg: Vec<u8>,
    view: View,
    source_bytes: usize,
}

impl<T: Transport, H: Host> HdcDevice<T, H> {
    /// Answer one gateway request (`ictl_protocol::Request` JSON) with `ictl_protocol::Response` JSON. Never fails:
    /// errors become `{"kind":"error"}`.
    pub async fn execute(&self, request: Value, abort: &Abort) -> Value {
        let op = request.get("op").and_then(Value::as_str).unwrap_or("").to_owned();
        let parsed = match serde_json::from_value::<Request>(request) {
            Ok(r) => r,
            Err(e) if e.to_string().contains("unknown variant") => {
                return Response::error(format!("HarmonyOS 不支持操作 {op}")).to_value();
            }
            Err(e) => return Response::error(format!("Invalid HarmonyOS request {op}: {e}")).to_value(),
        };
        match self.handle(parsed, abort).await {
            Ok(r) => r.to_value(),
            Err(e) => Response::error(format!("{e:#}")).to_value(),
        }
    }

    pub fn view(&self) -> Option<View> {
        self.0.state.borrow().view
    }

    async fn handle(&self, req: Request, abort: &Abort) -> Result<Response> {
        abort.check()?;
        if self.is_closed() && req != Request::Daemon {
            bail!("鸿蒙设备连接已断开：{}", self.status_message());
        }
        match req {
            Request::Daemon => {
                let screen = self.view().map(|v| {
                    json!({"width": v.width, "height": v.height,
                    "nativeWidth": v.native_width, "nativeHeight": v.native_height})
                });
                let state = if self.is_ready() { "ready" } else { "connecting" };
                Ok(Response::text(
                    json!({"state": {"state": state, "platform": "harmony"}, "persisted": {"screen": screen}})
                        .to_string(),
                ))
            }
            Request::Status => self.op_status(abort).await,
            Request::ListDevices => {
                Ok(Response::text(format!("HarmonyOS NEXT {} ({})", self.0.device_id, self.device_name())))
            }
            Request::Screenshot { region } => self.op_screenshot(region, abort).await,
            Request::Observe { limit, snapshot_timeout_ms } => self.op_observe(limit, snapshot_timeout_ms, abort).await,
            Request::ListElements { filter, limit } => self.op_list_elements(&filter, limit, abort).await,
            Request::Tap { x, y, count } => self.op_tap(x, y, count, abort).await,
            Request::TapSequence { points } => {
                let view = self.ensure_view(abort).await?;
                let native = points.iter().map(|&(x, y)| view.to_native(x, y)).collect::<Result<Vec<_>>>()?;
                for (x, y) in native {
                    self.ui_input(&format!("click {x} {y}"), abort).await?;
                }
                Ok(Response::text("已完成连续点击"))
            }
            Request::LongPress { x, y, .. } => {
                let (nx, ny) = self.ensure_view(abort).await?.to_native(x, y)?;
                self.ui_input(&format!("longClick {nx} {ny}"), abort).await?;
                Ok(Response::text(format!("已长按 ({x:.0}, {y:.0})")))
            }
            Request::Swipe { from, to, seconds, hold } => self.op_swipe(from, to, seconds, hold > 0.0, abort).await,
            Request::TapElement { text, index, scroll, selector } => {
                self.op_tap_element(&text, index, scroll, &selector, abort).await
            }
            Request::TypeText { text, submit } => self.op_type_text(&text, false, submit, abort).await,
            Request::ReplaceText { text, submit } => self.op_type_text(&text, true, submit, abort).await,
            Request::PressButton { button } => self.op_press_button(&button, abort).await,
            Request::ListApps { .. } => self.op_list_apps(abort).await,
            Request::LaunchApp { app } => self.op_launch_app(&app, abort).await,
            Request::TerminateApp { app } => self.op_terminate_app(&app, abort).await,
            Request::OpenUrl { url } => self.op_open_url(&url, abort).await,
            Request::Settle { max_ms } => {
                self.sleep(max_ms.min(400), abort).await?;
                Ok(Response::text("画面已稳定"))
            }
            Request::AlertCheck => Ok(Response::text("")),
            Request::WaitFor { text, timeout_ms, selector } => {
                self.op_wait(&text, true, timeout_ms, &selector, abort).await
            }
            Request::WaitForDisappearance { text, timeout_ms, selector } => {
                self.op_wait(&text, false, timeout_ms, &selector, abort).await
            }
        }
    }

    async fn sleep(&self, ms: u64, abort: &Abort) -> Result<()> {
        match crate::session::race(&self.0.host, ms, abort, std::future::pending::<()>()).await {
            crate::session::Raced::Aborted => abort.check(),
            _ => Ok(()),
        }
    }

    async fn ui_input(&self, subcmd: &str, abort: &Abort) -> Result<()> {
        let out = self.exec_shell_text(&format!("uitest uiInput {subcmd}"), SHELL_MS, abort).await?;
        let lower = out.to_ascii_lowercase();
        if lower.contains("invalid parameters")
            || lower.contains("missing parameter")
            || lower.contains("too many parameters")
            || lower.contains("please confirm that the coordinate values are correct")
        {
            bail!("HarmonyOS uitest uiInput failed: {}", out.trim());
        }
        Ok(())
    }

    /// The view of a new screenshot: its coordinates are current
    fn set_view(&self, view: View) {
        let mut st = self.0.state.borrow_mut();
        st.view = Some(view);
        st.turned = false;
    }

    /// The device's current JPEG at native resolution; updates the view.
    async fn capture(&self, abort: &Abort) -> Result<(Vec<u8>, View)> {
        let bytes = self.exec_shell(SCREENSHOT_CMD, CAPTURE_MS, abort).await?;
        let Some((w, h)) = jpeg_dimensions(&bytes) else {
            let preview = String::from_utf8_lossy(&bytes[..bytes.len().min(160)]).trim().to_owned();
            bail!(
                "鸿蒙截图失败（当前可能是支付/密码等隐私保护界面，可调用 phone_request_human_takeover 请用户人工接管）: {preview}"
            );
        };
        let view = View::for_native(w as f64, h as f64);
        Ok((bytes, view))
    }

    /// The full screen, downscaled to the view.
    async fn full_shot(&self, abort: &Abort) -> Result<Shot> {
        let (raw, view) = self.capture(abort).await?;
        let source_bytes = raw.len();
        let source = Rect { x: 0.0, y: 0.0, width: view.native_width, height: view.native_height };
        let jpeg = self.0.host.render_jpeg(raw, source, view.width as u32, view.height as u32).await?;
        abort.check()?;
        self.set_view(view);
        Ok(Shot { jpeg, view, source_bytes })
    }

    /// The view taps map through; takes a screenshot first if there is none yet.
    async fn ensure_view(&self, abort: &Abort) -> Result<View> {
        if std::mem::take(&mut self.0.state.borrow_mut().turned) {
            bail!("鸿蒙屏幕方向或尺寸已变化，请先重新截取全屏再操作");
        }
        if let Some(v) = self.view() {
            return Ok(v);
        }
        let (_, view) = self.capture(abort).await?;
        self.set_view(view);
        Ok(view)
    }

    fn caption(view: &View) -> String {
        format!(
            "HarmonyOS NEXT 全屏 {}x{} 像素，坐标使用截图像素（原生 {}x{}）",
            view.width, view.height, view.native_width, view.native_height
        )
    }

    async fn op_status(&self, abort: &Abort) -> Result<Response> {
        let out = match self.exec_shell_text("aa dump -l", SHELL_MS, abort).await {
            Ok(out) => out,
            // a cancel is the caller's; an unreadable foreground app is only missing from the status
            Err(e) => {
                abort.check()?;
                if self.is_closed() {
                    return Err(e);
                }
                String::new()
            }
        };
        let fg = parse_foreground_bundle(&out).unwrap_or_else(|| "System Home".into());
        let screen = self
            .view()
            .map(|v| format!("截图坐标 {}x{}（原生 {}x{} px）", v.width, v.height, v.native_width, v.native_height))
            .unwrap_or_else(|| "未知（截图后获取）".into());
        let name = self.device_name();
        let name = if name.is_empty() { self.0.connect_key.clone() } else { name };
        Ok(Response::text(format!(
            "系统: HarmonyOS NEXT (浏览器 WebUSB HDC)\n设备: {name} ({})\n前台 App: {fg}\n屏幕: {screen}\n守护进程: 就绪",
            self.0.device_id
        )))
    }

    async fn op_screenshot(&self, region: Option<(f64, f64, f64, f64)>, abort: &Abort) -> Result<Response> {
        let Some((x, y, w, h)) = region else {
            let shot = self.full_shot(abort).await?;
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
        let previous = self.view().ok_or_else(|| anyhow!("请先截取全屏，再按区域放大"))?;
        if ![x, y, w, h].iter().all(|v| v.is_finite())
            || x < 0.0
            || y < 0.0
            || w <= 0.0
            || h <= 0.0
            || x + w > previous.width
            || y + h > previous.height
        {
            bail!("截图区域超出鸿蒙屏幕范围 ({}x{})", previous.width, previous.height);
        }
        let (raw, view) = self.capture(abort).await?;
        if view.native_width != previous.native_width || view.native_height != previous.native_height {
            self.set_view(view);
            bail!("鸿蒙屏幕方向或尺寸已变化，请先重新截取全屏");
        }
        // the region at the phone's own density (up to a 1600 px edge): zooming in shows more than the screenshot
        let scale = view.sx().max(1.0).min(MAX_ZOOM_EDGE / w.max(h));
        let (out_w, out_h) = ((w * scale).round().max(1.0), (h * scale).round().max(1.0));
        let source = Rect { x: x * view.sx(), y: y * view.sy(), width: w * view.sx(), height: h * view.sy() };
        let jpeg = self.0.host.render_jpeg(raw, source, out_w as u32, out_h as u32).await?;
        Ok(Response::Image {
            jpeg_base64: b64(&jpeg),
            caption: format!(
                "区域 x={x}, y={y}, 宽 {w}, 高 {h}（全屏截图 {}x{} 内的坐标），区域内像素坐标加上原点即为点击坐标 (HarmonyOS NEXT)",
                view.width, view.height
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

    async fn op_observe(&self, limit: usize, budget_ms: u64, abort: &Abort) -> Result<Response> {
        let t0 = self.0.host.now_ms();
        let shot = self.full_shot(abort).await?;
        let shot_ms = (self.0.host.now_ms() - t0).round();
        let t1 = self.0.host.now_ms();
        let (elements_text, elements_err) = if limit > 0 {
            let budget = if budget_ms > 0 { budget_ms.min(LAYOUT_MS) } else { 4000 };
            match self.fetch_elements("", limit, budget, abort).await {
                Ok((text, _, _)) => (text, Value::Null),
                Err(e) => {
                    abort.check()?;
                    (String::new(), json!(format!("UI hierarchy unavailable; use screenshot coordinates ({e})")))
                }
            }
        } else {
            (String::new(), Value::Null)
        };
        let mut obs = json!({
            "deviceId": self.0.device_id,
            "imageBase64": b64(&shot.jpeg),
            "caption": Self::caption(&shot.view),
            "coordinateMapping": {"offsetX": 0.0, "offsetY": 0.0, "scaleX": 1.0, "scaleY": 1.0},
            "elementsText": elements_text,
            "timings": {
                "screenshotMs": shot_ms,
                "elementsMs": (self.0.host.now_ms() - t1).round(),
                "sourceBytes": shot.source_bytes,
                "sourceFormat": "jpeg",
                "uploadedBytes": shot.jpeg.len(),
            }
        });
        if !elements_err.is_null() {
            obs["elementsError"] = elements_err;
        }
        Ok(Response::text(obs.to_string()))
    }

    /// Visible labelled elements in native pixels, with the view they map through.
    async fn native_elements(&self, timeout_ms: u64, abort: &Abort) -> Result<(Vec<ElementData>, View)> {
        let raw = self.exec_shell_text(LAYOUT_CMD, timeout_ms, abort).await?;
        let start = raw.find('{').ok_or_else(|| anyhow!("HarmonyOS dumpLayout returned no JSON"))?;
        let root: Value = serde_json::from_str(raw[start..].trim_end()).context("parse HarmonyOS layout JSON")?;
        // The root's bounds are the screen in native pixels; keep the view in step with rotation.
        let screen = root
            .get("attributes")
            .and_then(|a| a.get("bounds"))
            .and_then(Value::as_str)
            .and_then(parse_bounds)
            .map(|(x, y, w, h)| (x + w, y + h));
        let view = match (self.view(), screen) {
            (Some(v), Some((w, h))) if v.native_width == w && v.native_height == h => v,
            (Some(_), Some((w, h))) => {
                // the screen turned: these elements map through the new size, but coordinates the caller took
                // from the last screenshot don't (until the next one)
                let view = View::for_native(w, h);
                let mut st = self.0.state.borrow_mut();
                st.view = Some(view);
                st.turned = true;
                view
            }
            (None, Some((w, h))) => {
                let view = View::for_native(w, h);
                self.set_view(view);
                view
            }
            (Some(v), None) => v,
            (None, None) => self.ensure_view(abort).await?,
        };
        let mut items = Vec::new();
        collect_layout_elements(&root, &mut items);
        Ok((items, view))
    }

    /// `(text, elements in screenshot coordinates, matched count)`.
    async fn fetch_elements(
        &self,
        filter: &str,
        limit: usize,
        timeout_ms: u64,
        abort: &Abort,
    ) -> Result<(String, Vec<ElementData>, usize)> {
        let (items, view) = self.native_elements(timeout_ms, abort).await?;
        let needle = filter.trim().to_lowercase();
        let matched: Vec<ElementData> = items
            .iter()
            .filter(|e| {
                needle.is_empty() || e.label.to_lowercase().contains(&needle) || e.kind.to_lowercase().contains(&needle)
            })
            .map(|e| view.element_to_view(e))
            .collect();
        let count = matched.len();
        let capped: Vec<ElementData> = matched.into_iter().take(limit.max(1)).collect();
        let text = capped
            .iter()
            .map(|e| {
                let (cx, cy) = center(e);
                format!("{} \"{}\" @({cx:.0},{cy:.0}) {:.0}x{:.0}", e.kind, e.label, e.width, e.height)
            })
            .collect::<Vec<_>>()
            .join("\n");
        Ok((text, capped, count))
    }

    async fn op_list_elements(&self, filter: &str, limit: usize, abort: &Abort) -> Result<Response> {
        let (text, elements, count) = self.fetch_elements(filter, limit, LAYOUT_MS, abort).await?;
        let truncated = elements.len() < count;
        Ok(Response::Text {
            text: if text.is_empty() { "当前界面没有匹配的元素".into() } else { text },
            outcome: None,
            data: Some(Data::Elements { elements, matched_count: Some(count), truncated: Some(truncated) }),
        })
    }

    async fn op_tap(&self, x: f64, y: f64, count: u32, abort: &Abort) -> Result<Response> {
        let (nx, ny) = self.ensure_view(abort).await?.to_native(x, y)?;
        if count == 2 {
            self.ui_input(&format!("doubleClick {nx} {ny}"), abort).await?;
        } else {
            for _ in 0..count.clamp(1, MAX_TAP_COUNT) {
                self.ui_input(&format!("click {nx} {ny}"), abort).await?;
            }
        }
        Ok(Response::text(format!("已点击 ({x:.0}, {y:.0})")))
    }

    async fn swipe_native(
        &self,
        from: (i64, i64),
        to: (i64, i64),
        seconds: f64,
        drag: bool,
        abort: &Abort,
    ) -> Result<()> {
        let dist = (((from.0 - to.0).pow(2) + (from.1 - to.1).pow(2)) as f64).sqrt();
        let dur = if seconds > 0.0 { seconds.clamp(0.05, 5.0) } else { 0.3 };
        let speed = (dist / dur).clamp(SWIPE_SPEED_MIN, SWIPE_SPEED_MAX).round() as u32;
        let verb = if drag { "drag" } else { "swipe" };
        self.ui_input(&format!("{verb} {} {} {} {} {speed}", from.0, from.1, to.0, to.1), abort).await
    }

    async fn op_swipe(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        seconds: f64,
        drag: bool,
        abort: &Abort,
    ) -> Result<Response> {
        let view = self.ensure_view(abort).await?;
        let a = view.to_native(from.0, from.1)?;
        let b = view.to_native(to.0, to.1)?;
        self.swipe_native(a, b, seconds, drag, abort).await?;
        Ok(Response::text(format!("已滑动 ({:.0},{:.0}) → ({:.0},{:.0})", from.0, from.1, to.0, to.1)))
    }

    async fn op_tap_element(
        &self,
        text: &str,
        index: usize,
        scroll: Option<ScrollSearch>,
        selector: &ElementSelector,
        abort: &Abort,
    ) -> Result<Response> {
        let max_scrolls = scroll.map(|s| s.max.min(15)).unwrap_or(0);
        let down = scroll.is_none_or(|s| s.down);
        for attempt in 0..=max_scrolls {
            let (elements, view) = self.native_elements(LAYOUT_MS, abort).await?;
            let matches: Vec<&ElementData> = elements.iter().filter(|e| element_matches(e, text, selector)).collect();
            if let Some(target) = matches.get(index) {
                let (cx, cy) = center(target);
                self.ui_input(&format!("click {} {}", cx.round() as i64, cy.round() as i64), abort).await?;
                let shown = view.element_to_view(target);
                let (vx, vy) = center(&shown);
                return Ok(Response::text(format!("已点击 {} \"{}\" @({vx:.0},{vy:.0})", target.kind, target.label)));
            }
            if attempt < max_scrolls {
                let (w, h) = (view.native_width, view.native_height);
                let mid = (w * 0.5).round() as i64;
                let (hi, lo) = ((h * 0.72).round() as i64, (h * 0.28).round() as i64);
                let (y1, y2) = if down { (hi, lo) } else { (lo, hi) };
                self.swipe_native((mid, y1), (mid, y2), 0.35, false, abort).await?;
                self.sleep(350, abort).await?;
            }
        }
        Ok(Response::Text {
            text: format!("没找到包含 \"{text}\" 的元素，先用 iphone_list_elements 或截图看看屏幕"),
            outcome: Some(Outcome { tapped_nothing: true }),
            data: None,
        })
    }

    async fn op_type_text(&self, text: &str, replace: bool, submit: bool, abort: &Abort) -> Result<Response> {
        if replace {
            // Ctrl+A then Delete (as Midscene and Open-AutoGLM clear a HarmonyOS text field).
            self.exec_shell_text("uitest uiInput keyEvent 2072 2017; uitest uiInput keyEvent 2055", SHELL_MS, abort)
                .await?;
        }
        let lines: Vec<&str> = text.split('\n').collect();
        for (i, line) in lines.iter().enumerate() {
            if !line.is_empty() {
                self.ui_input(&format!("text {}", shell_quote(line)?), abort).await?;
            }
            if i + 1 < lines.len() {
                self.ui_input("keyEvent 2054", abort).await?;
            }
        }
        if submit {
            self.ui_input("keyEvent 2054", abort).await?;
        }
        let verb = if replace { "已替换输入" } else { "已输入" };
        let enter = if submit { "，并按了回车" } else { "" };
        Ok(Response::text(format!("{verb} {} 个字符{enter}", text.chars().count())))
    }

    async fn op_press_button(&self, button: &str, abort: &Abort) -> Result<Response> {
        let key = match button {
            "home" => "Home",
            "back" => "Back",
            "lock" => "Power",
            "volume_up" => "16",
            "volume_down" => "17",
            other => bail!("Unsupported HarmonyOS button '{other}'"),
        };
        self.ui_input(&format!("keyEvent {key}"), abort).await?;
        Ok(Response::text(format!("已按 {button}")))
    }

    async fn op_list_apps(&self, abort: &Abort) -> Result<Response> {
        let out = self.exec_shell_text("bm dump -a", SHELL_MS, abort).await?;
        let bundles: Vec<&str> =
            out.lines().map(str::trim).filter(|l| !l.is_empty() && !l.ends_with(':') && l.contains('.')).collect();
        Ok(Response::text(if bundles.is_empty() { out.trim().to_owned() } else { bundles.join("\n") }))
    }

    async fn resolve_launch_ability(&self, bundle: &str, abort: &Abort) -> Result<(String, Option<String>)> {
        if let Some(cached) = self.0.state.borrow().abilities.get(bundle).cloned() {
            return Ok(cached);
        }
        let out = self.exec_shell_text(&format!("bm dump -n {}", shell_quote(bundle)?), SHELL_MS, abort).await?;
        let target = parse_launch_ability(&out, bundle)?;
        self.0.state.borrow_mut().abilities.insert(bundle.to_owned(), target.clone());
        Ok(target)
    }

    async fn op_launch_app(&self, app: &str, abort: &Abort) -> Result<Response> {
        let bundle = app.trim();
        if bundle.is_empty() {
            bail!("请提供 HarmonyOS 应用包名（bundle name）");
        }
        let (ability, module) = self.resolve_launch_ability(bundle, abort).await?;
        let mut cmd = format!("aa start -a {} -b {}", shell_quote(&ability)?, shell_quote(bundle)?);
        if let Some(m) = &module {
            cmd.push_str(&format!(" -m {}", shell_quote(m)?));
        }
        let out = self.exec_shell_text(&cmd, SHELL_MS, abort).await?;
        if out.to_ascii_lowercase().contains("error:") {
            bail!("启动 {bundle} 失败: {}", out.trim());
        }
        Ok(Response::text(format!("已启动 {bundle}/{ability}")))
    }

    async fn op_terminate_app(&self, app: &str, abort: &Abort) -> Result<Response> {
        let out = self.exec_shell_text(&format!("aa force-stop {}", shell_quote(app.trim())?), SHELL_MS, abort).await?;
        if out.to_ascii_lowercase().contains("error:") {
            bail!("结束 {app} 失败: {}", out.trim());
        }
        Ok(Response::text(format!("已结束 {}", app.trim())))
    }

    async fn op_open_url(&self, url: &str, abort: &Abort) -> Result<Response> {
        let cmd = format!("aa start -A ohos.want.action.viewData -U {}", shell_quote(url)?);
        let out = self.exec_shell_text(&cmd, SHELL_MS, abort).await?;
        if out.to_ascii_lowercase().contains("error:") {
            bail!("打开链接失败: {}", out.trim());
        }
        Ok(Response::text(format!("已打开 {url}")))
    }

    async fn op_wait(
        &self,
        text: &str,
        want_present: bool,
        timeout_ms: u64,
        selector: &ElementSelector,
        abort: &Abort,
    ) -> Result<Response> {
        let deadline = self.0.host.now_ms() + timeout_ms.min(30_000) as f64;
        loop {
            let (elements, view) = self.native_elements(LAYOUT_MS, abort).await?;
            let found = elements.iter().find(|e| element_matches(e, text, selector));
            if want_present && let Some(el) = found {
                let (cx, cy) = center(&view.element_to_view(el));
                return Ok(Response::text(format!("已出现 {} \"{}\" @({cx:.0},{cy:.0})", el.kind, el.label)));
            }
            if !want_present && found.is_none() {
                return Ok(Response::text(format!("已消失 \"{text}\"")));
            }
            if self.0.host.now_ms() >= deadline {
                let verb = if want_present { "出现" } else { "消失" };
                bail!("等待 \"{text}\" {verb}超时");
            }
            self.sleep(400, abort).await?;
        }
    }
}
