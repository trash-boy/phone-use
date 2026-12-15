//! `phone_use_protocol::Request` JSON → HDC shell commands → `phone_use_protocol::Response` JSON.
//!
//! Coordinates follow the Android executor ([`phone_use_protocol::screen`]): screenshots are downscaled so the long edge is
//! at most [`MAX_SCREENSHOT_EDGE`](crate::MAX_SCREENSHOT_EDGE) pixels, and every coordinate in a request or response
//! (taps, swipes, element boxes) is in that screenshot's pixels. The executor maps them to native pixels for `uitest`.

use crate::{
    parse::{Layout, jpeg_dimensions, parse_foreground_bundle, parse_launch_candidates, shell_quote},
    session::{Abort, HdcDevice, Host, Rect, Transport},
};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use phone_use_protocol::{ArgPolicy, Data, Delivery, ElementData, FailureStage, Request, Response, screen::View};
use serde_json::{Value, json};

const SHELL_MS: u64 = 15_000;
const CAPTURE_MS: u64 = 20_000;
const LAYOUT_MS: u64 = 10_000;
/// Files per shell (`$$`): a command left running by a cancelled request can't overwrite or delete the next one's
const SCREENSHOT_CMD: &str = "f=/data/local/tmp/ictl_s_$$.jpeg; (snapshot_display -f $f >/dev/null 2>&1 || screenshot $f >/dev/null 2>&1) && cat $f; rm -f $f";
const LAYOUT_CMD: &str =
    "f=/data/local/tmp/ictl_l_$$.json; uitest dumpLayout -p $f >/dev/null 2>&1 && cat $f; rm -f $f";

/// A native element box → screenshot coordinates.
fn to_view(view: &View, e: &ElementData) -> ElementData {
    view.element(&e.kind, &e.label, Rect { x: e.x, y: e.y, width: e.width, height: e.height })
}

/// Bundle prefixes of the system's own apps and services (`include_system=false` leaves them out)
const SYSTEM_BUNDLES: [&str; 6] =
    ["com.ohos.", "ohos.", "com.huawei.hmos.", "com.huawei.ohos.", "com.huawei.hms.", "com.huawei.system"];

fn to_value(response: &Response) -> Value {
    serde_json::to_value(response).unwrap_or_else(|e| json!({"kind": "error", "message": e.to_string()}))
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
    /// Answer one gateway request (`phone_use_protocol::Request` JSON) with `phone_use_protocol::Response` JSON. Never fails:
    /// errors become `{"kind":"error"}`.
    pub async fn execute(&self, request: Value, abort: &Abort) -> Value {
        let op = request.get("op").and_then(Value::as_str).unwrap_or("").to_owned();
        let parsed = match serde_json::from_value::<Request>(request) {
            Ok(r) => r,
            Err(e) if e.to_string().contains("unknown variant") => {
                return to_value(&Response::error(format!("HarmonyOS 不支持操作 {op}")));
            }
            Err(e) => return to_value(&Response::error(format!("Invalid HarmonyOS request {op}: {e}"))),
        };
        // the bounds every executor holds requests to; strict, as they come from the gateway (as on Android)
        if let Err(e) = parsed.validate(ArgPolicy::Strict) {
            return to_value(&Response::error(e.0).with_failure(Delivery::NotSent, FailureStage::Preflight));
        }
        let _guard = self.0.execution_lock.lock().await;
        if self.0.state.borrow().input_unknown && crate::execution::writes(&parsed) {
            return to_value(&crate::execution::failure(
                phone_use_protocol::ErrorCode::OperationNeedsReconciliation,
                Delivery::Unknown,
                FailureStage::Preflight,
            ));
        }
        if crate::execution::handles(&parsed) {
            return to_value(&crate::execution::execute(self, parsed, abort).await);
        }
        match self.handle(parsed, abort).await {
            Ok(r) => to_value(&r),
            Err(e) => to_value(&Response::error(format!("{e:#}"))),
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
                let mut status =
                    json!({"state": {"state": state, "platform": "harmony"}, "persisted": {"screen": screen}});
                status["capabilities"] = serde_json::to_value(self.execution_core_capabilities())?;
                Ok(Response::text(status.to_string()))
            }
            Request::Status => self.op_status(abort).await,
            Request::ListDevices => {
                Ok(Response::text(format!("HarmonyOS NEXT {} ({})", self.0.device_id, self.device_name())))
            }
            Request::Screenshot { region } => self.op_screenshot(region, abort).await,
            Request::Observe { limit, snapshot_timeout_ms } => self.op_observe(limit, snapshot_timeout_ms, abort).await,
            Request::ListElements { filter, limit, .. } => self.op_list_elements(&filter, limit, abort).await,
            Request::PressButton { button } => self.op_press_button(&button, abort).await,
            Request::ListApps { include_system } => self.op_list_apps(include_system, abort).await,
            Request::LaunchApp { app } => self.op_launch_app(&app, abort).await,
            Request::TerminateApp { app } => self.op_terminate_app(&app, abort).await,
            Request::OpenUrl { url } => self.op_open_url(&url, abort).await,
            Request::AlertCheck => Ok(Response::text("")),
            other => {
                let op = serde_json::to_value(&other)
                    .ok()
                    .and_then(|v| v.get("op").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_default();
                bail!("HarmonyOS 不支持操作 {op}")
            }
        }
    }

    pub(crate) async fn ui_input(&self, subcmd: &str, abort: &Abort) -> Result<()> {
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
        if st.view.is_some_and(|old| !old.shows(&view.display())) {
            st.geometry_generation += 1;
        }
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

    /// The view the live screen is drawn in: the latest screenshot's, else a capture's (which sets it).
    pub async fn live_view(&self, abort: &Abort) -> Result<View> {
        if let Some(v) = self.view() {
            return Ok(v);
        }
        let (_, view) = self.capture(abort).await?;
        self.set_view(view);
        Ok(view)
    }

    /// One frame of the live screen: a JPEG, scaled on the phone to `view` when `snapshot_display` can (else at
    /// native size). Leaves the coordinate view alone: requests keep acting in their screenshot's coordinates.
    pub async fn live_frame(&self, view: &View, abort: &Abort) -> Result<Vec<u8>> {
        let scaled = self.0.state.borrow().live_scaled;
        if scaled != Some(false) {
            let cmd = format!(
                "f=/data/local/tmp/ictl_v_$$.jpeg; snapshot_display -f $f -w {} -h {} >/dev/null 2>&1 && cat $f; rm -f $f",
                view.width as u32, view.height as u32
            );
            let bytes = self.exec_shell(&cmd, CAPTURE_MS, abort).await?;
            if jpeg_dimensions(&bytes).is_some() {
                self.0.state.borrow_mut().live_scaled = Some(true);
                return Ok(bytes);
            }
            abort.check()?;
            if scaled.is_some() {
                bail!("鸿蒙截屏失败（可能是支付/密码等隐私界面）");
            }
            // this snapshot_display doesn't scale: native frames from now on
            self.0.state.borrow_mut().live_scaled = Some(false);
        }
        let bytes = self.exec_shell(SCREENSHOT_CMD, CAPTURE_MS, abort).await?;
        if jpeg_dimensions(&bytes).is_none() {
            bail!("鸿蒙截屏失败（可能是支付/密码等隐私界面）");
        }
        Ok(bytes)
    }

    /// The view taps map through; takes a screenshot first if there is none yet.
    pub(crate) async fn ensure_view(&self, abort: &Abort) -> Result<View> {
        if self.0.state.borrow().turned {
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

    /// A missing foreground must not be treated as the home screen for input.
    pub async fn frame_guard_context(&self, abort: &Abort) -> Option<String> {
        let out = self.exec_shell_text("aa dump -l", 3000, abort).await.ok()?;
        let app = parse_foreground_bundle(&out)?;
        let state = self.0.state.borrow();
        (!app.is_empty()).then(|| format!("{}:{}:{app}", self.session_id(), state.geometry_generation))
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
        let lock = match self.lock_state(abort).await? {
            Some(true) => {
                "锁屏: 已锁定（鸿蒙不能远程解锁：启动应用、输入前请用户在手机上解锁，可调用 phone_request_human_takeover）\n"
            }
            Some(false) => "锁屏: 未锁定\n",
            None => "",
        };
        Ok(Response::text(format!(
            "系统: HarmonyOS NEXT (HDC)\n设备: {name} ({})\n前台 App: {fg}\n{lock}屏幕: {screen}\n守护进程: 就绪",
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
                geometry: Some(v.geometry()),
            });
        };
        let previous = self.view().ok_or_else(|| anyhow!("请先截取全屏，再按区域放大"))?;
        if !previous.holds_region((x, y, w, h)) {
            bail!("截图区域超出鸿蒙屏幕范围 ({}x{})", previous.width, previous.height);
        }
        let (raw, view) = self.capture(abort).await?;
        if !previous.shows(&view.display()) {
            self.set_view(view);
            bail!("鸿蒙屏幕方向或尺寸已变化，请先重新截取全屏");
        }
        // the region at the phone's own density (up to a 1600 px edge): zooming in shows more than the screenshot
        let zoom = view.zoom((x, y, w, h), view.native_width, view.native_height);
        let jpeg = self.0.host.render_jpeg(raw, zoom.source, zoom.width as u32, zoom.height as u32).await?;
        Ok(Response::Image {
            jpeg_base64: b64(&jpeg),
            caption: format!(
                "区域 x={x}, y={y}, 宽 {w}, 高 {h}（全屏截图 {}x{} 内的坐标），放大 {scale} 倍为 {}x{} 像素：图中像素 (u, v) 的点击坐标是 (x + u / {scale}, y + v / {scale}) (HarmonyOS NEXT)",
                view.width,
                view.height,
                zoom.width,
                zoom.height,
                scale = (zoom.geometry.coordinate_scale * 1000.0).round() / 1000.0,
            ),
            geometry: Some(zoom.geometry),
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

    /// The current layout in native pixels, with the view it maps through.
    pub(crate) async fn layout(&self, timeout_ms: u64, abort: &Abort) -> Result<(Layout, View)> {
        let raw = self.exec_shell_text(LAYOUT_CMD, timeout_ms, abort).await?;
        let start = raw.find('{').ok_or_else(|| anyhow!("HarmonyOS dumpLayout returned no JSON"))?;
        let root: Value = serde_json::from_str(raw[start..].trim_end()).context("parse HarmonyOS layout JSON")?;
        let layout = Layout::parse(&root);
        // The root's bounds are the screen in native pixels; keep the view in step with rotation.
        let view = match (self.view(), layout.screen) {
            (Some(v), Some((w, h))) if v.native_width == w && v.native_height == h => v,
            (Some(_), Some((w, h))) => {
                // the screen turned: these elements map through the new size, but coordinates the caller took
                // from the last screenshot don't (until the next one)
                let view = View::for_native(w, h);
                let mut st = self.0.state.borrow_mut();
                st.view = Some(view);
                st.turned = true;
                st.geometry_generation += 1;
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
        Ok((layout, view))
    }

    /// `(text, elements in screenshot coordinates, matched count)`.
    async fn fetch_elements(
        &self,
        filter: &str,
        limit: usize,
        timeout_ms: u64,
        abort: &Abort,
    ) -> Result<(String, Vec<ElementData>, usize)> {
        let (layout, view) = self.layout(timeout_ms, abort).await?;
        let needle = filter.trim().to_lowercase();
        let matched: Vec<ElementData> = layout
            .labelled()
            .filter(|e| {
                needle.is_empty() || e.label.to_lowercase().contains(&needle) || e.kind.to_lowercase().contains(&needle)
            })
            .map(|e| to_view(&view, &e.element()))
            .collect();
        let count = matched.len();
        let capped: Vec<ElementData> = matched.into_iter().take(limit.max(1)).collect();
        let text = capped
            .iter()
            .map(|e| {
                let (cx, cy) = e.center();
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
            data: Some(Data::Elements {
                elements,
                matched_count: Some(count),
                truncated: Some(truncated),
                incomplete: None,
                incomplete_reason: None,
            }),
        })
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

    async fn op_list_apps(&self, include_system: bool, abort: &Abort) -> Result<Response> {
        let out = self.exec_shell_text("bm dump -a", SHELL_MS, abort).await?;
        let bundles: Vec<&str> =
            out.lines().map(str::trim).filter(|l| !l.is_empty() && !l.ends_with(':') && l.contains('.')).collect();
        if bundles.is_empty() {
            return Ok(Response::text(out.trim().to_owned()));
        }
        let system = |b: &&str| SYSTEM_BUNDLES.iter().any(|p| b.starts_with(p));
        let shown: Vec<&str> = bundles.iter().copied().filter(|b| include_system || !system(b)).collect();
        let hidden = bundles.len() - shown.len();
        let mut text = format!("{} 个应用包（鸿蒙只给出包名，没有显示名）", shown.len());
        if hidden > 0 {
            text += &format!("，另有 {hidden} 个系统包未列出（include_system=true 查看全部，如系统设置、计算器）");
        }
        Ok(Response::text(format!("{text}\n{}", shown.join("\n"))))
    }

    async fn launch_candidates(&self, bundle: &str, abort: &Abort) -> Result<Vec<(String, Option<String>)>> {
        if let Some(cached) = self.0.state.borrow().abilities.get(bundle).cloned() {
            return Ok(vec![cached]);
        }
        let out = self.exec_shell_text(&format!("bm dump -n {}", shell_quote(bundle)?), SHELL_MS, abort).await?;
        parse_launch_candidates(&out, bundle)
    }

    async fn op_launch_app(&self, app: &str, abort: &Abort) -> Result<Response> {
        let bundle = app.trim();
        if bundle.is_empty() {
            bail!("请提供 HarmonyOS 应用包名（bundle name）");
        }
        let mut last = String::new();
        for (ability, module) in self.launch_candidates(bundle, abort).await? {
            let mut cmd = format!("aa start -a {} -b {}", shell_quote(&ability)?, shell_quote(bundle)?);
            if let Some(m) = &module {
                cmd.push_str(&format!(" -m {}", shell_quote(m)?));
            }
            let out = self.exec_shell_text(&cmd, SHELL_MS, abort).await?;
            if !out.to_ascii_lowercase().contains("error") {
                self.0.state.borrow_mut().abilities.insert(bundle.to_owned(), (ability.clone(), module));
                return Ok(Response::text(format!("已启动 {bundle}/{ability}")));
            }
            // locked: no other ability would start either
            if out.contains("10106102") {
                bail!(
                    "手机处于锁屏状态，鸿蒙不允许锁屏时启动应用，也不能远程解锁：请用户在手机上解锁（可调用 phone_request_human_takeover）后重试。{}",
                    out.trim()
                );
            }
            last = out.trim().to_owned();
            self.0.state.borrow_mut().abilities.remove(bundle);
        }
        bail!("启动 {bundle} 失败: {last}")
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

    /// Whether the screen is locked, from the screen-lock service's dump; `None` when it doesn't say.
    async fn lock_state(&self, abort: &Abort) -> Result<Option<bool>> {
        let out = match self.exec_shell_text("hidumper -s 3704 -a -all 2>&1 | head -80", 5_000, abort).await {
            Ok(out) => out,
            Err(_) => {
                abort.check()?;
                return Ok(None);
            }
        };
        for line in out.lines() {
            let l = line.to_ascii_lowercase().replace([' ', '_', '-'], "");
            if l.contains("screenlocked") || l.contains("islocked") || l.contains("screenlockstatus") {
                if l.contains("true") {
                    return Ok(Some(true));
                }
                if l.contains("false") {
                    return Ok(Some(false));
                }
            }
        }
        Ok(None)
    }

    /// The phone's marketing name (else its model), when the handshake only gave a host name ("localhost").
    pub async fn load_product_name(&self, abort: &Abort) {
        let current = self.device_name();
        if !current.is_empty() && current != "localhost" {
            return;
        }
        let Ok(out) = self
            .exec_shell_text("param get const.product.marketname; param get const.product.model", 5_000, abort)
            .await
        else {
            return;
        };
        let name = out
            .lines()
            .map(str::trim)
            .find(|l| {
                let lower = l.to_ascii_lowercase();
                !l.is_empty() && !lower.contains("fail") && !lower.contains("error") && !lower.contains("not found")
            })
            .map(|l| l.chars().take(64).collect::<String>());
        if let Some(name) = name {
            self.0.state.borrow_mut().dev_name = name;
        }
    }
}
