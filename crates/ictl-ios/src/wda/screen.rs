//! Looking at the screen through WDA: status, screenshots, element lists, waiting for the screen to settle or for
//! text, system alerts, the lock state (as the daemon's `tools/observe.rs` and `tools/mod.rs` on the WDA route)

use std::time::Duration;

use base64::Engine;
use ictl_device::ScreenSize;
use ictl_protocol::{Data, ElementSelector, Response, StatusData};
use ictl_rt::Instant;
use ictl_ui::Tree;
use ictl_wda::WdaError;
use ictl_wda::client::SPRINGBOARD;
use ictl_wda::http::Transport;

use super::{State, Swiped, WdaExecutor};
use crate::codec::Bitmap;
use crate::error::{Error, Result};
use crate::imaging::{self, fmt_g};
use crate::observe::{self, LOCAL_MOTION, STILL_TOLERANCE, VISUAL_SETTLE_BELOW, VISUAL_STILL, Waited, alert_note};

/// After an action, the screen is first read this long after it started
const REACT: Duration = Duration::from_millis(300);
/// A swipe's read of the stopped list is a starting point this long
pub(super) const SWIPED_TREE_FRESH: Duration = Duration::from_secs(1);
/// After a swipe, at most this long for the list to stop (a fling scrolls about 2 s)
pub(super) const SCROLL_SETTLE: Duration = Duration::from_millis(2500);
/// The lock state is asked at most this often before actions (iOS auto-locks after 30 s without a touch at the
/// earliest; every ask is an HTTP round trip to WDA)
const FRESH: Duration = Duration::from_secs(10);
/// A frame the settling looked at stands for a screenshot asked this soon after
const SETTLED_FRAME_FRESH: Duration = Duration::from_millis(800);
/// After WDA's MJPEG stream failed or didn't fit, screenshots take the PNG this long
const MJPEG_RETRY: Duration = Duration::from_secs(60);
/// What the screenshots say they came through
const VIA: &str = "WDA";

/// An error as one word for a timing stage: letters and digits, the rest `_`, the part after the last `: ` (the
/// cause) kept, at most 60 characters
fn stage_word(e: &str) -> String {
    let cause = e.rsplit(": ").next().unwrap_or(e);
    let mut w: String = cause.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).take(60).collect();
    while w.contains("__") {
        w = w.replace("__", "_");
    }
    w.trim_matches('_').to_owned()
}

/// The status's lock line (no auto-unlock in the browser)
fn lock_text(locked: bool, uncertain: bool) -> String {
    if uncertain {
        ictl_l10n::tr!(
            "可能已锁屏(屏幕上是锁屏样式的界面,WDA 说没锁)",
            "possibly locked (the screen looks like the lock screen though WDA says unlocked)"
        )
        .into()
    } else {
        crate::device::lock_text(locked)
    }
}

impl<T: Transport + Clone + 'static> WdaExecutor<T> {
    /// `iphone_status` through WDA
    pub(super) async fn status_text(&mut self) -> (String, StatusData) {
        let name = if self.info.name.is_empty() { self.info.udid.clone() } else { self.info.name.clone() };
        let state = match &self.state {
            State::Ready => ictl_l10n::tr!("就绪", "ready").to_owned(),
            State::Preparing => ictl_l10n::tr!("准备中", "preparing").to_owned(),
            State::Error(_, e) => e.clone(),
        };
        let device = ictl_l10n::trf!(
            "设备: {name}(iOS {},经 WDA 控制,浏览器直连手机),{state}",
            "Device: {name} (iOS {}, driven through WDA from the browser), {state}",
            self.info.product_version
        );
        let r: std::result::Result<(String, StatusData), WdaError> = async {
            let ready = self.client.ready().await?;
            let app = self.client.active_app().await?;
            let s = self.client.screen_size().await?;
            self.screen = Some(s);
            let check = self.client.check_lock(None, false).await?;
            let data = StatusData {
                wda_ready: ready,
                locked: Some(check.locked || check.uncertain),
                possibly_locked: check.uncertain,
                foreground: Some(app.clone()).filter(|a| !a.is_empty()),
                width: Some(s.width),
                height: Some(s.height),
                native: false,
            };
            let lock = lock_text(check.locked, check.uncertain);
            let ready = if ready { "True" } else { "False" };
            let text = ictl_l10n::trf!(
                "WDA 就绪: {ready}\n锁屏: {lock}\n前台 App: {app}\n屏幕: {}x{} 点",
                "WDA ready: {ready}\nLocked: {lock}\nForeground app: {app}\nScreen: {}x{} points",
                fmt_g(s.width),
                fmt_g(s.height)
            );
            Ok((text, data))
        }
        .await;
        match r {
            Ok((text, data)) => (format!("{text}\n{device}"), data),
            Err(e) => (format!("{e}\n{device}"), StatusData::default()),
        }
    }

    /// Before an action: the browser executor doesn't type the passcode, so a locked phone is an error the agent
    /// can tell the user about. WDA unreachable stops the action (nothing would be sent); another failed check doesn't
    pub(super) async fn ensure_unlocked(&mut self) -> Result<()> {
        if self.unlocked_at.is_some_and(|t| t.elapsed() < FRESH) {
            return Ok(());
        }
        match self.client.check_lock(None, false).await {
            Ok(c) if c.locked => Err(Error::preflight(ictl_l10n::tr!(
                "手机已锁屏,需要人工解锁(浏览器执行器不会输入锁屏密码);解锁后再试",
                "The phone is locked and has to be unlocked by hand (the browser executor doesn't enter the passcode); try again once it is unlocked"
            ))),
            Ok(_) => {
                self.unlocked_at = Some(Instant::now());
                Ok(())
            }
            Err(e @ WdaError::Unavailable(_)) => Err(super::wda_input(e)),
            Err(e) => {
                tracing::debug!("lock state before an action: {e}");
                Ok(())
            }
        }
    }

    /// The screen in points as turned now (one `/orientation` request once the size is known, at most every
    /// [`super::ORIENTATION_FRESH`])
    pub(super) async fn screen_now(&mut self) -> Result<ScreenSize> {
        let s = self.client.screen_size().await?;
        self.screen = Some(s);
        Ok(s)
    }

    /// The screen's tree; the last one if it is no older than `max_age` (0: always read)
    pub(super) async fn tree(&mut self, max_age: Duration) -> Result<Tree> {
        if !max_age.is_zero()
            && let Some((t, tree)) = &self.cache
            && t.elapsed() <= max_age
        {
            let tree = tree.clone();
            self.seen.saw_tree(&tree);
            return Ok(tree);
        }
        let tree = self.read_tree().await?;
        self.cache = Some((Instant::now(), tree.clone()));
        self.seen.saw_tree(&tree);
        Ok(tree)
    }

    /// One read of the element tree through WDA (`/source`), the screen size remembered
    pub(super) async fn read_tree(&mut self) -> Result<Tree> {
        let tree = self
            .client
            .tree()
            .await
            .map_err(|e| Error::from(ictl_l10n::trf!("读界面失败:{e}", "Reading the screen failed: {e}")))?;
        if let Some(s) = tree.screen {
            self.screen = Some(s);
        }
        Ok(tree)
    }

    /// The note after a read that WDA's snapshot limits cut short (with its newline); empty otherwise
    pub(super) fn snapshot_note(&self, tree: &Tree) -> String {
        self.client
            .snapshot_note()
            .or_else(|| observe::incomplete_note(tree))
            .map(|n| format!("\n{n}"))
            .unwrap_or_default()
    }

    /// WDA's PNG of the screen (about 11 MB of base64: seconds over WebUSB)
    async fn png(&mut self) -> Result<Vec<u8>> {
        self.client
            .screenshot_full_resolution()
            .await
            .map_err(|e| ictl_l10n::trf!("截图失败:{e}", "Screenshot failed: {e}").into())
    }

    /// WDA's PNG, decoded
    async fn png_bitmap(&mut self) -> Result<Bitmap> {
        let png = self.png().await?;
        let t0 = Instant::now();
        let b = self.images.decode_png(&png).await;
        self.timings.add("decode_png", t0);
        Ok(b?)
    }

    /// The screen now as pixels: one frame of WDA's MJPEG stream (a JPEG of ~100 KB, a fraction of a second), else
    /// the PNG. A stream that fails, or whose frame is turned otherwise than the screen (it isn't turned upright
    /// in landscape), is left alone for a while
    async fn frame(&mut self) -> Result<Bitmap> {
        if self.mjpeg_off_until.is_none_or(|t| Instant::now() >= t) {
            // why the frame wasn't taken goes into the request's timing (the host's log): `mjpeg_unfit_…`,
            // `mjpeg_undecodable`, `mjpeg_failed_…`
            let t0 = Instant::now();
            match self.client.mjpeg_frame().await {
                Ok(Some(jpeg)) => {
                    let t0 = Instant::now();
                    let b = self.images.decode_png(&jpeg).await;
                    self.timings.add("decode_jpeg", t0);
                    match b {
                        Ok(b) if self.frame_fits(&b) => return Ok(b),
                        Ok(b) => {
                            let s = self.screen.unwrap_or(ScreenSize { width: 0.0, height: 0.0 });
                            let why = format!(
                                "mjpeg_unfit_{}x{}_screen_{}x{}",
                                b.width, b.height, s.width as u32, s.height as u32
                            );
                            tracing::debug!("{why}");
                            self.timings.add(&why, t0);
                            self.mjpeg_off_until = Some(Instant::now() + MJPEG_RETRY);
                        }
                        Err(e) => {
                            tracing::debug!("MJPEG frame: {e}");
                            self.timings.add("mjpeg_undecodable", t0);
                            self.mjpeg_off_until = Some(Instant::now() + MJPEG_RETRY);
                        }
                    }
                }
                Ok(None) => {
                    self.timings.add("mjpeg_none", t0);
                    self.mjpeg_off_until = Some(Instant::now() + MJPEG_RETRY * 60);
                }
                Err(e) => {
                    tracing::debug!("{e}");
                    self.timings.add(&format!("mjpeg_failed_{}", stage_word(&e.to_string())), t0);
                    self.mjpeg_off_until = Some(Instant::now() + MJPEG_RETRY);
                }
            }
        }
        self.png_bitmap().await
    }

    /// A frame turned as the screen last read: same orientation and about the same shape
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

    pub(super) async fn screenshot(&mut self, region: Option<(f64, f64, f64, f64)>) -> Result<Response> {
        self.ensure_unlocked().await?;
        // the frame the settling just looked at (no action since) is the screen now; a region wants the PNG's
        // full quality
        let reused = self.settled_frame.take().filter(|(at, _)| at.elapsed() < SETTLED_FRAME_FRESH && region.is_none());
        let bitmap = match reused {
            Some((_, b)) => {
                self.timings.add("reused_frame", Instant::now());
                b
            }
            None if region.is_some() => self.png_bitmap().await?,
            None => self.frame().await?,
        };
        let mut screen = self.screen_now().await?;
        if !imaging::fits_screen(bitmap.width, bitmap.height, Some(screen)) {
            // the orientation is remembered a while (`fast_client`): a picture turned otherwise says it changed
            self.client.forget_orientation();
            screen = self.screen_now().await?;
        }
        let t0 = Instant::now();
        let plan = match region {
            None => imaging::plan_full(bitmap.width, bitmap.height, screen, VIA),
            Some(r) => imaging::plan_region(bitmap.width, bitmap.height, screen, r, VIA)?,
        };
        let jpeg = self.images.encode_jpeg(&bitmap, plan.crop, plan.out, plan.quality).await;
        self.timings.add("encode", t0);
        let jpeg = jpeg?;
        self.seen.saw_thumb(imaging::thumbnail(&bitmap));
        Ok(Response::Image {
            jpeg_base64: base64::engine::general_purpose::STANDARD.encode(jpeg),
            caption: plan.caption,
            geometry: Some(plan.geometry),
        })
    }

    /// The gateway's observation: a screenshot and the element list in one answer (the daemon's JSON)
    pub(super) async fn observe(&mut self, limit: usize, snapshot_timeout_ms: u64) -> Result<String> {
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
                Err(_) => value["elementsError"] = "WDA element snapshot timed out".into(),
            }
        }
        Ok(value.to_string())
    }

    pub(super) async fn list_elements(
        &mut self,
        filter: &str,
        limit: usize,
        max_age: Duration,
        keep_locked: bool,
    ) -> Result<(String, Data)> {
        if keep_locked {
            if self.client.locked().await? {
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
        Ok(match self.client.snapshot_note() {
            // WDA's own note on its snapshot limits, as the daemon said it
            Some(note) => {
                let mut plain = tree.clone();
                (plain.incomplete, plain.incomplete_reason) = (false, None);
                let (text, mut data) = observe::list_elements(&plain, filter, limit);
                if let Data::Elements { incomplete, .. } = &mut data {
                    *incomplete = tree.incomplete.then_some(true);
                }
                (format!("{text}\n{note}"), data)
            }
            None => observe::list_elements(&tree, filter, limit),
        })
    }

    /// A system alert over the screen: the note for the agent, and the alert's text. Looked for when SpringBoard is
    /// in front (alerts are its), as the daemon did
    pub(super) async fn alert(&mut self) -> Result<(String, Option<String>)> {
        if self.client.active_app().await? != SPRINGBOARD {
            return Ok((String::new(), None));
        }
        Ok(match self.client.alert_text().await {
            Ok(Some(text)) => (observe::alert_msg(&text), Some(text)),
            _ => (String::new(), None),
        })
    }

    // ------------------------------------------------------------------------------------------------ settling

    /// Waits for the screen to settle after an action: the tree read again (WDA not waiting for idle meanwhile)
    /// until two reads in a row are alike and nothing is loading, at most `max`; a screen with few elements by its
    /// picture. Says whether the screen changed since before the action, and notes an alert
    pub(super) async fn settle(&mut self, max: Duration) -> Result<String> {
        let t0 = Instant::now();
        let seed = self.swiped.take().filter(|s| s.at.elapsed() < SWIPED_TREE_FRESH).map(|s| s.tree);
        if let Some(left) = self.acted_at.and_then(|t| REACT.checked_sub(t.elapsed()))
            && seed.is_none()
        {
            ictl_rt::time::sleep(left).await;
        }
        self.client.begin_polling().await?;
        let r = self.poll_stable(t0, max, seed).await;
        self.client.end_polling().await;
        let (msg, tree) = r?;
        let note = alert_note(&tree);
        if msg.is_empty() {
            let left = max.saturating_sub(t0.elapsed()).max(Duration::from_millis(600));
            let msg = self.settle_visually(Instant::now(), left).await?;
            let change = self.change_note(None).await;
            return Ok(msg + &change + &note);
        }
        let change = self.change_note(Some(&tree)).await;
        self.seen.saw_tree(&tree);
        self.cache = Some((Instant::now(), tree));
        Ok(msg + &change + &note)
    }

    /// The tree part of [`Self::settle`]: an empty text when the screen has few elements (the picture decides then)
    async fn poll_stable(&mut self, t0: Instant, max: Duration, seed: Option<Tree>) -> Result<(String, Tree)> {
        let first = match seed {
            Some(t) => t,
            None => self.read_tree().await?,
        };
        if first.elements.len() < VISUAL_SETTLE_BELOW {
            return Ok((String::new(), first));
        }
        let mut prev = first;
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
                return Ok((msg, prev));
            }
            ictl_rt::time::sleep(Duration::from_millis(30)).await;
            let cur = self.read_tree().await?;
            let same = cur.close_to(&prev, STILL_TOLERANCE);
            prev = cur;
            if same && !prev.loading {
                let msg =
                    ictl_l10n::trf!("界面已稳定({:.1} 秒)", "Screen settled ({:.1} s)", t0.elapsed().as_secs_f64());
                return Ok((msg, prev));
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

    /// Whether the screen changed since before the action, after it settled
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

    /// After a swipe (WDA in polling mode, [`ictl_wda::WdaClient::swipe_into_polling`]), waits for the list to stop
    /// (at most [`SCROLL_SETTLE`]): two reads in a row with the elements in the same place along the swipe. Says
    /// when it was still moving; keeps the read that saw it stop for the next look at the screen. Ends polling mode
    pub(super) async fn scrolled(&mut self, vertical: bool) -> String {
        let t0 = Instant::now();
        let r: Result<(bool, bool, Tree)> = async {
            let mut prev = self.read_tree().await?;
            if prev.elements.len() < VISUAL_SETTLE_BELOW {
                return Ok((true, false, prev));
            }
            while t0.elapsed() < SCROLL_SETTLE {
                ictl_rt::time::sleep(Duration::from_millis(30)).await;
                let cur = self.read_tree().await?;
                if cur.still_along(&prev, vertical, STILL_TOLERANCE) {
                    return Ok((true, true, cur));
                }
                prev = cur;
            }
            Ok((false, false, prev))
        }
        .await;
        self.client.end_polling().await;
        match r {
            Ok((true, still, tree)) => {
                self.swiped = Some(Swiped { at: Instant::now(), tree, still });
                String::new()
            }
            Ok((false, ..)) => ictl_l10n::trf!(
                "({:.1} 秒后列表还在动,可能还在滚动)",
                " (the list was still moving after {:.1} s, it may still be scrolling)",
                SCROLL_SETTLE.as_secs_f64()
            ),
            Err(_) => String::new(),
        }
    }

    // ------------------------------------------------------------------------------------------------- waiting

    /// Text (or a selector's match) appearing on screen, or gone from it: the tree read again every 0.3 s, WDA not
    /// waiting for idle meanwhile
    pub(super) async fn wait_for(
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
        self.client.begin_polling().await?;
        let r = async {
            loop {
                let tree = self.read_tree().await?;
                let why = match observe::wait_match(&tree, sel, &desc, disappeared, t0.elapsed()) {
                    Some(result) if !disappeared => return Ok(result),
                    // the lock screen lacks the text too: asked only when it would count as gone
                    Some(result) => match self.client.check_lock(None, true).await {
                        Ok(c) if c.locked => return Err(Error::from(observe::wait_locked())),
                        Ok(c) if !c.uncertain => return Ok(result),
                        Ok(_) => Waited::Covered,
                        Err(e) => {
                            tracing::debug!("lock state while waiting for {desc:?} to disappear: {e}");
                            Waited::Covered
                        }
                    },
                    None => Waited::after(&tree, sel, disappeared),
                };
                if t0.elapsed() >= timeout {
                    return Err(observe::wait_timeout(&desc, !selector.is_empty(), timeout, why).into());
                }
                ictl_rt::time::sleep(Duration::from_millis(300).min(timeout.saturating_sub(t0.elapsed()))).await;
            }
        }
        .await;
        self.client.end_polling().await;
        r
    }
}
