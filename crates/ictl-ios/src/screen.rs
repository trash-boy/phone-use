//! Looking at the screen: status, screenshots, element lists, waiting for it to settle or for text, system alerts.

use std::time::Duration;

use base64::Engine;
use ictl_protocol::{Data, ElementSelector, Response, StatusData};
use ictl_rt::Instant;
use ictl_ui::Tree;

use crate::codec::Bitmap;
use crate::device::{AX_WAIT, lock_text};
use crate::error::Result;
use crate::imaging::{self, fmt_g};
use crate::observe::{
    self, Cover, LOCAL_MOTION, STILL_TOLERANCE, VISUAL_SETTLE_BELOW, VISUAL_STILL, Waited, alert_note,
};
use crate::{IosExecutor, State};

/// After an action, the screen is first read this long after it started (an app reacts within about 0.1 s, a page
/// slides in within about 0.35 s)
const REACT: Duration = Duration::from_millis(300);
/// A frame the settling looked at stands for a screenshot asked this soon after
const SETTLED_FRAME_FRESH: Duration = Duration::from_millis(800);
/// After the live video failed or didn't fit, screenshots take the PNG this long
const VIDEO_RETRY: Duration = Duration::from_secs(60);
/// How often a wait for text to disappear asks lockdown whether the phone is locked
const LOCK_ASK_EVERY: Duration = Duration::from_secs(1);
/// A swipe's read of the stopped list is a starting point this long
pub(crate) const SWIPED_TREE_FRESH: Duration = Duration::from_secs(1);
/// What the screenshots say they came through
const VIA: &str = "CoreDevice";

impl IosExecutor {
    /// `iphone_status`, natively
    pub(crate) async fn status_text(&mut self) -> (String, StatusData) {
        let mut data = StatusData { native: true, ..Default::default() };
        let mut lines = vec![
            ictl_l10n::tr!(
                "控制方式: 原生(iOS 27 起不用 WDA:读界面经无障碍服务,触摸和按键经 HID;经浏览器直连手机)",
                "Control: native (no WDA from iOS 27: the screen through the accessibility service, touches and keys through HID; driven from the browser)"
            )
            .to_owned(),
        ];
        match self.locked().await {
            Ok(locked) => {
                data.locked = Some(locked);
                lines.push(ictl_l10n::trf!("锁屏: {}", "Locked: {}", lock_text(locked)));
            }
            Err(e) => lines.push(ictl_l10n::trf!("锁屏: 查不到({e})", "Locked: unknown ({e})")),
        }
        match self.foreground().await {
            Ok(app) => {
                lines.push(ictl_l10n::trf!("前台 App: {app}", "Foreground app: {app}"));
                data.foreground = Some(app);
            }
            Err(e) => lines.push(ictl_l10n::trf!("前台 App: 查不到({e})", "Foreground app: unknown ({e})")),
        }
        if let Some(s) = self.screen {
            lines.push(ictl_l10n::trf!("屏幕: {}x{} 点", "Screen: {}x{} points", fmt_g(s.width), fmt_g(s.height)));
            (data.width, data.height) = (Some(s.width), Some(s.height));
        }
        let name = if self.info.name.is_empty() { self.info.udid.clone() } else { self.info.name.clone() };
        let state = match &self.state {
            State::Ready => ictl_l10n::tr!("就绪", "ready").to_owned(),
            State::Preparing => ictl_l10n::tr!("准备中", "preparing").to_owned(),
            State::Error(e) => e.clone(),
        };
        lines.push(ictl_l10n::trf!(
            "设备: {name}(iOS {}),{state}",
            "Device: {name} (iOS {}), {state}",
            self.info.product_version
        ));
        (lines.join("\n"), data)
    }

    /// The phone's PNG, through the tunnel (dropped when it fails)
    async fn png(&mut self) -> Result<Vec<u8>> {
        let t0 = Instant::now();
        let t = self.tunnel().await?;
        let r = Box::pin(t.screenshot_png()).await;
        self.timings.add("png", t0);
        match r {
            Ok(p) => Ok(p),
            Err(e) => {
                self.drop_tunnel().await;
                Err(ictl_l10n::trf!("截图失败:{e}", "Screenshot failed: {e}").into())
            }
        }
    }

    /// The phone's PNG, decoded
    async fn png_bitmap(&mut self) -> Result<Bitmap> {
        let png = self.png().await?;
        let t0 = Instant::now();
        let b = self.images.decode_png(&png).await;
        self.timings.add("decode", t0);
        Ok(b?)
    }

    /// The screen now as pixels: a keyframe of the HID session's live video when the host decodes it (a fraction
    /// of a second), else the screenshot service's PNG (seconds over WebUSB). A video that fails, or whose picture
    /// is turned otherwise than the screen, is left alone for a while
    pub(crate) async fn frame(&mut self) -> Result<Bitmap> {
        let video_ok = self.video_off_until.is_none_or(|t| Instant::now() >= t);
        if self.images.decodes_video() && video_ok {
            let t0 = Instant::now();
            let r = match self.screen_feed().await {
                Ok(feed) => self.images.video_frame(&feed).await,
                Err(e) => Err(e),
            };
            self.timings.add("frame", t0);
            match r {
                Ok(Some(b)) if self.frame_fits(&b) => {
                    self.hid_used = Some(Instant::now());
                    return Ok(b);
                }
                Ok(Some(b)) => {
                    tracing::debug!("video frame {}x{} doesn't fit the screen {:?}", b.width, b.height, self.screen);
                    self.video_off_until = Some(Instant::now() + VIDEO_RETRY);
                }
                Ok(None) => tracing::debug!("no video keyframe in time"),
                Err(e) => {
                    tracing::debug!("video frame: {e}");
                    self.video_off_until = Some(Instant::now() + VIDEO_RETRY);
                }
            }
        }
        self.png_bitmap().await
    }

    /// A video frame of the screen's shape as last read: same orientation and about the same aspect (a stream
    /// that stays portrait in landscape, or is padded, leaves the screenshot to the PNG)
    fn frame_fits(&self, b: &Bitmap) -> bool {
        imaging::fits_screen(b.width, b.height, self.screen)
    }

    /// The picture's fingerprint now (for screens without a tree); the frame is kept for a screenshot right after
    async fn thumb(&mut self) -> Result<Vec<u8>> {
        let b = self.frame().await?;
        let thumb = imaging::thumbnail(&b);
        self.settled_frame = Some((Instant::now(), b));
        Ok(thumb)
    }

    pub(crate) async fn screenshot(&mut self, region: Option<(f64, f64, f64, f64)>) -> Result<Response> {
        self.ensure_unlocked().await?;
        // the frame the settling just looked at (no action since) is the screen now; a region wants the PNG's
        // full resolution
        let reused = self.settled_frame.take().filter(|(at, _)| at.elapsed() < SETTLED_FRAME_FRESH && region.is_none());
        let bitmap = match reused {
            Some((_, b)) => {
                self.timings.add("reused_frame", Instant::now());
                b
            }
            None if region.is_some() => self.png_bitmap().await?,
            None => self.frame().await?,
        };
        let screen = self.screen_now().await?;
        let t0 = Instant::now();
        let plan = match region {
            None => imaging::plan_full(bitmap.width, bitmap.height, screen, VIA),
            Some(r) => imaging::plan_region(bitmap.width, bitmap.height, screen, r, VIA)?,
        };
        let jpeg = self.images.encode_jpeg(&bitmap, plan.crop, plan.out, plan.quality).await;
        self.timings.add("encode", t0);
        let jpeg = jpeg?;
        // a region is remembered as the whole screen: the next action compares the whole picture
        self.seen.saw_thumb(imaging::thumbnail(&bitmap));
        Ok(Response::Image {
            jpeg_base64: base64::engine::general_purpose::STANDARD.encode(jpeg),
            caption: plan.caption,
            geometry: Some(plan.geometry),
        })
    }

    /// The gateway's observation: a screenshot and the element list in one answer (the daemon's JSON)
    pub(crate) async fn observe(&mut self, limit: usize, snapshot_timeout_ms: u64) -> Result<String> {
        let start = Instant::now();
        let Response::Image { jpeg_base64: jpeg, caption, geometry: Some(geometry) } = self.screenshot(None).await?
        else {
            return Err("Invalid screenshot response".into());
        };
        let screenshot_ms = start.elapsed().as_millis() as u64;
        let mut value = serde_json::json!({
            "imageBase64": jpeg, "caption": caption, "geometry": geometry,
            "coordinateMapping": {"offsetX": geometry.region.x, "offsetY": geometry.region.y,
                "scaleX": 1.0 / geometry.coordinate_scale, "scaleY": 1.0 / geometry.coordinate_scale},
            "deviceId": self.info.udid, "elementsText": "",
            "timings": {"screenshotMs": screenshot_ms}
        });
        if limit > 0 {
            let budget = Duration::from_millis(snapshot_timeout_ms.max(1));
            match ictl_rt::time::timeout(budget, self.list_elements("", limit, Duration::ZERO, false)).await {
                Ok(Ok((text, _))) => value["elementsText"] = text.into(),
                Ok(Err(e)) => value["elementsError"] = e.message.into(),
                Err(_) => {
                    // the read was dropped halfway: its session may be mid-message
                    if let Some(t) = self.tunnel.as_mut() {
                        t.close_ax().await;
                    }
                    value["elementsError"] = "Accessibility snapshot timed out".into();
                }
            }
        }
        Ok(value.to_string())
    }

    pub(crate) async fn list_elements(
        &mut self,
        filter: &str,
        limit: usize,
        max_age: Duration,
        keep_locked: bool,
    ) -> Result<(String, Data)> {
        if keep_locked {
            if self.locked().await? {
                return Err(ictl_l10n::tr!(
                    "手机锁着：只看不操作时不会替你解锁",
                    "The phone is locked: it isn't unlocked for someone who only watches"
                )
                .into());
            }
        } else {
            self.ensure_unlocked().await?;
        }
        let tree = self.tree(max_age).await?;
        Ok(observe::list_elements(&tree, filter, limit))
    }

    /// A system alert over the screen: the note for the agent, and the alert's text
    pub(crate) async fn alert(&mut self) -> Result<(String, Option<String>)> {
        let tree = self.ax_tree().await?;
        Ok(match tree.alert().map(|a| a.label.clone()).filter(|l| !l.is_empty()) {
            Some(text) => (observe::alert_msg(&text), Some(text)),
            None => (String::new(), None),
        })
    }

    // ------------------------------------------------------------------------------------------------ settling

    /// Waits for the screen to settle after an action: the tree read again until two reads in a row are alike and
    /// nothing is loading, at most `max`; a screen with few elements by its picture. Says whether the screen
    /// changed since before the action, and notes an alert
    pub(crate) async fn settle(&mut self, max: Duration) -> Result<String> {
        let t0 = Instant::now();
        let seed = self.swiped.take().filter(|s| s.at.elapsed() < SWIPED_TREE_FRESH).map(|s| s.read);
        let (msg, tree) = self.settle_tree(max, seed).await?;
        let note = alert_note(&tree);
        if msg.is_empty() {
            let left = max.saturating_sub(t0.elapsed()).max(Duration::from_millis(600));
            let msg = self.settle_visually(Instant::now(), left).await?;
            let change = self.change_note(None).await;
            return Ok(msg + &change + &note);
        }
        let change = self.change_note(Some(&tree)).await;
        self.seen.saw_tree(&tree);
        // a then=elements right after uses this tree
        self.cache = Some((Instant::now(), tree));
        Ok(msg + &change + &note)
    }

    /// The tree part of [`Self::settle`]: an empty text when the screen has few elements that stay the same (the
    /// picture decides then)
    async fn settle_tree(&mut self, max: Duration, seed: Option<ictl_device::ax::AxScreen>) -> Result<(String, Tree)> {
        let t0 = Instant::now();
        if let Some(left) = self.acted_at.and_then(|t| REACT.checked_sub(t.elapsed())) {
            ictl_rt::time::sleep(left).await;
        }
        let mut snap = match seed {
            Some(s) => s,
            None => self.ax_snapshot(AX_WAIT, false).await?,
        };
        let mut prev = self.snapshot_tree(&snap).await?;
        if prev.elements.len() < VISUAL_SETTLE_BELOW {
            ictl_rt::time::sleep(Duration::from_millis(300)).await;
            let again = self.ax_snapshot(AX_WAIT, false).await?;
            let cur = self.snapshot_tree(&again).await?;
            let sparse = cur.elements.len() < VISUAL_SETTLE_BELOW && cur.close_to(&prev, STILL_TOLERANCE);
            (snap, prev) = (again, cur);
            if sparse {
                return Ok((String::new(), self.with_overlays(snap).await?));
            }
        }
        loop {
            if t0.elapsed() >= max {
                let msg = if prev.loading {
                    ictl_l10n::trf!(
                        "{:.1} 秒内页面一直在加载(有加载圈),按最后的状态返回;要等结果出来用 iphone_wait_for",
                        "The page kept loading for {:.1} s (spinner shown), returning the last state; to wait for the result use iphone_wait_for",
                        max.as_secs_f64()
                    )
                } else {
                    ictl_l10n::trf!(
                        "{:.1} 秒内界面一直在变(可能有动画),按最后的状态返回",
                        "The screen kept changing for {:.1} s (perhaps an animation), returning the last state",
                        max.as_secs_f64()
                    )
                };
                return Ok((msg, self.with_overlays(snap).await?));
            }
            snap = self.ax_snapshot(AX_WAIT, false).await?;
            let cur = self.snapshot_tree(&snap).await?;
            let same = cur.close_to(&prev, STILL_TOLERANCE);
            prev = cur;
            if same && !prev.loading {
                let tree = self.with_overlays(snap).await?;
                let msg =
                    ictl_l10n::trf!("界面已稳定({:.1} 秒)", "Screen settled ({:.1} s)", t0.elapsed().as_secs_f64());
                return Ok((msg, tree));
            }
        }
    }

    /// Settled by the picture: two fingerprints in a row nearly alike
    async fn settle_visually(&mut self, t0: Instant, max: Duration) -> Result<String> {
        let deadline = t0 + max;
        let mut prev: Option<Vec<u8>> = None;
        loop {
            let cur = self.thumb().await?;
            self.seen.saw_thumb(cur.clone());
            if let Some(p) = &prev {
                let m = imaging::thumb_motion(p, &cur);
                if m.mean < VISUAL_STILL {
                    let local = if m.max_tile >= LOCAL_MOTION && imaging::mostly_blank(&cur) {
                        ictl_l10n::tr!(
                            ";但有一小块还在动(可能是加载圈或小动画),内容可能还没加载完,要等结果用 iphone_wait_for 或稍后再截图",
                            "; but a small area is still moving (perhaps a spinner or a small animation), content may still be loading; to wait for a result use iphone_wait_for or take a screenshot later"
                        )
                    } else {
                        ""
                    };
                    return Ok(ictl_l10n::trf!(
                        "画面已静止({:.1} 秒){local}",
                        "Picture still ({:.1} s){local}",
                        t0.elapsed().as_secs_f64()
                    ));
                }
            }
            if deadline.saturating_duration_since(Instant::now()) < Duration::from_millis(300) {
                return Ok(ictl_l10n::trf!(
                    "{:.1} 秒内画面一直在动,按最后的状态返回",
                    "The picture kept moving for {:.1} s, returning the last state",
                    max.as_secs_f64()
                ));
            }
            prev = Some(cur);
            ictl_rt::time::sleep(Duration::from_millis(150)).await;
        }
    }

    /// Whether the screen changed since before the action, after it settled (`tree`: the settled tree; none when the
    /// picture decided)
    async fn change_note(&mut self, tree: Option<&Tree>) -> String {
        let Some(before) = self.before_action.take() else { return String::new() };
        let mut thumb = self.seen.thumb.clone();
        if before.tree.as_ref().zip(tree).is_none()
            && before.thumb.is_some()
            && thumb.is_none()
            && let Ok(t) = self.thumb().await
        {
            self.seen.saw_thumb(t.clone());
            thumb = Some(t);
        }
        let change = observe::compare(&before, tree, thumb.as_deref());
        let n = self.repeats.settled(change);
        observe::change_text(change) + &observe::repeat_text(n)
    }

    /// After a swipe, waits for the list to stop (at most [`crate::actions::SCROLL_SETTLE`]): two reads in a row
    /// with the elements in the same place along the swipe. Says when it was still moving; keeps the read that saw
    /// it stop for the next look at the screen
    pub(crate) async fn scrolled(&mut self, vertical: bool) -> String {
        let t0 = Instant::now();
        let Ok((snap, mut prev)) = self.ax_app_read().await else { return String::new() };
        if prev.elements.len() < VISUAL_SETTLE_BELOW {
            self.swiped = Some(crate::Swiped { at: Instant::now(), read: snap, still: false });
            return String::new();
        }
        while t0.elapsed() < crate::actions::SCROLL_SETTLE {
            let Ok((snap, cur)) = self.ax_app_read().await else { return String::new() };
            if cur.still_along_common(&prev, vertical, STILL_TOLERANCE) {
                self.swiped = Some(crate::Swiped { at: Instant::now(), read: snap, still: true });
                return String::new();
            }
            prev = cur;
        }
        ictl_l10n::trf!(
            "({:.1} 秒后列表还在动,可能还在滚动)",
            " (the list was still moving after {:.1} s, it may still be scrolling)",
            crate::actions::SCROLL_SETTLE.as_secs_f64()
        )
    }

    // ------------------------------------------------------------------------------------------------- waiting

    /// Text (or a selector's match) appearing on screen, or gone from it: the tree read again every 0.3 s
    pub(crate) async fn wait_for(
        &mut self,
        text: &str,
        selector: &ElementSelector,
        timeout: Duration,
        disappeared: bool,
    ) -> Result<String> {
        self.ensure_unlocked().await?;
        let t0 = Instant::now();
        let sel = observe::ui_selector(text, selector);
        let desc = observe::describe_selector(text, selector);
        let mut lock: Option<(Instant, Option<bool>)> = None;
        loop {
            let screen = self.ax_snapshot(AX_WAIT, true).await?;
            let (src, size, _) = self.ax_render(&screen).await?;
            let mut tree = Tree::of(&src, size);
            crate::device::apply_completeness(&mut tree, &screen);
            let why = match observe::wait_match(&tree, sel, &desc, disappeared, t0.elapsed()) {
                Some(result) if !disappeared => return Ok(result),
                Some(result) => {
                    let cover = observe::cover(&src, screen.springboard_front, &tree);
                    if cover == Cover::Locked {
                        return Err(observe::wait_locked().into());
                    }
                    let locked = match lock {
                        Some((at, answer)) if at.elapsed() < LOCK_ASK_EVERY => answer,
                        _ => {
                            let answer = self.locked().await.ok();
                            lock = Some((Instant::now(), answer));
                            answer
                        }
                    };
                    match (cover, locked) {
                        (_, Some(true)) => return Err(observe::wait_locked().into()),
                        (Cover::None, Some(false)) => return Ok(result),
                        _ => Waited::Covered,
                    }
                }
                None => Waited::after(&tree, sel, disappeared),
            };
            if t0.elapsed() >= timeout {
                return Err(observe::wait_timeout(&desc, !selector.is_empty(), timeout, why).into());
            }
            ictl_rt::time::sleep(Duration::from_millis(300).min(timeout.saturating_sub(t0.elapsed()))).await;
        }
    }
}
