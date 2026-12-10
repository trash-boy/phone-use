//! Looking at the screen: status, screenshots, element lists, waiting for it to settle or for text, system alerts.

use std::time::Duration;

use ictl_device::ScreenSize;
use ictl_look::settle::{self, REACT, SCROLL_SETTLE, STILL_TOLERANCE, SWIPED_TREE_FRESH};
use ictl_protocol::{Data, ElementSelector, StatusData};
use ictl_rt::Instant;
use ictl_ui::Tree;

use crate::codec::{Bitmap, ImageCodec};
use crate::device::{AX_WAIT, lock_text};
use crate::error::Result;
use crate::imaging::{self, fmt_g};
use crate::look::{Look, Screen};
use crate::timing::Timings;
use crate::{IosExecutor, State};
use ictl_look::observe::{self, Cover, Waited};

/// After the live video failed or didn't fit, screenshots take the PNG this long
const VIDEO_RETRY: Duration = Duration::from_secs(60);
/// How often a wait for text to disappear asks lockdown whether the phone is locked
const LOCK_ASK_EVERY: Duration = Duration::from_secs(1);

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

    /// A video frame of the screen's shape as last read: same orientation and about the same aspect (a stream
    /// that stays portrait in landscape, or is padded, leaves the screenshot to the PNG)
    fn frame_fits(&self, b: &Bitmap) -> bool {
        imaging::fits_screen(b.width, b.height, self.screen)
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
        if self.core.enabled
            && !keep_locked
            && !max_age.is_zero()
            && let Some((at, tree)) = self.core.text_readback.as_ref()
            && at.elapsed() < SWIPED_TREE_FRESH
        {
            return Ok(observe::list_elements(tree, filter, limit, &observe::snapshot_note(None, tree)));
        }
        let tree = self.tree(max_age).await?;
        Ok(observe::list_elements(&tree, filter, limit, &observe::snapshot_note(None, &tree)))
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
        if self.core.enabled {
            return crate::execution::settle(self, max).await;
        }
        let t0 = Instant::now();
        let seed = self.swiped.take().filter(|s| s.at.elapsed() < SWIPED_TREE_FRESH).map(|s| s.read);
        let (msg, tree) = self.settle_tree(max, seed).await?;
        self.settled(t0, max, msg, tree).await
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
        if settle::few_elements(&prev) {
            ictl_rt::time::sleep(settle::SPARSE_AGAIN).await;
            let again = self.ax_snapshot(AX_WAIT, false).await?;
            let cur = self.snapshot_tree(&again).await?;
            let sparse = settle::sparse(&prev, &cur);
            (snap, prev) = (again, cur);
            if sparse {
                return Ok((String::new(), self.with_overlays(snap).await?));
            }
        }
        loop {
            if t0.elapsed() >= max {
                let msg = settle::tree_kept_changing(&prev, max);
                return Ok((msg, self.with_overlays(snap).await?));
            }
            snap = self.ax_snapshot(AX_WAIT, false).await?;
            let cur = self.snapshot_tree(&snap).await?;
            let still = settle::tree_still(&prev, &cur);
            prev = cur;
            if still {
                let tree = self.with_overlays(snap).await?;
                return Ok((settle::tree_settled(t0), tree));
            }
        }
    }

    /// After a swipe, waits for the list to stop (at most [`SCROLL_SETTLE`]): two reads in a row
    /// with the elements in the same place along the swipe. Says when it was still moving; keeps the read that saw
    /// it stop for the next look at the screen
    pub(crate) async fn scrolled(&mut self, vertical: bool) -> String {
        if self.core.enabled {
            return crate::execution::settle_after_scroll(self)
                .await
                .unwrap_or_else(|_| crate::execution::unconfirmed_scroll_note());
        }
        let t0 = Instant::now();
        let Ok((snap, mut prev)) = self.ax_app_read().await else { return String::new() };
        if settle::few_elements(&prev) {
            self.swiped = Some(crate::Swiped { at: Instant::now(), read: snap, still: false });
            return String::new();
        }
        while t0.elapsed() < SCROLL_SETTLE {
            let Ok((snap, cur)) = self.ax_app_read().await else { return String::new() };
            if cur.still_along_common(&prev, vertical, STILL_TOLERANCE) {
                self.swiped = Some(crate::Swiped { at: Instant::now(), read: snap, still: true });
                return String::new();
            }
            prev = cur;
        }
        settle::still_scrolling()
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
        if self.core.enabled {
            return crate::execution::wait(self, text, selector, timeout, disappeared).await;
        }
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

impl Screen for IosExecutor {
    const VIA: &'static str = "CoreDevice";

    fn look(&mut self) -> &mut Look {
        &mut self.look
    }

    fn timings(&mut self) -> &mut Timings {
        &mut self.timings
    }

    fn images(&self) -> &dyn ImageCodec {
        &*self.images
    }

    fn udid(&self) -> &str {
        &self.info.udid
    }

    fn keep_tree(&mut self, tree: Tree) {
        self.cache = Some((Instant::now(), tree));
    }

    async fn unlocked(&mut self) -> Result<()> {
        self.ensure_unlocked().await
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
    async fn frame(&mut self) -> Result<Bitmap> {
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

    async fn screen_for(&mut self, _picture: &Bitmap) -> Result<ScreenSize> {
        self.screen_now().await
    }

    async fn all_elements(&mut self, limit: usize) -> Result<(String, Data)> {
        if self.core.enabled
            && let Some((at, tree)) =
                self.core.text_readback.as_ref().filter(|(at, _)| at.elapsed() < SWIPED_TREE_FRESH)
        {
            self.cache = Some((*at, tree.clone()));
            return self.list_elements("", limit, SWIPED_TREE_FRESH, false).await;
        }
        if self.core.enabled
            && let Some((at, tree, _)) =
                self.core.stopped.as_ref().filter(|(at, _, _)| at.elapsed() < SWIPED_TREE_FRESH)
        {
            self.cache = Some((*at, tree.clone()));
            self.timings.add("reused_tree", Instant::now());
            return self.list_elements("", limit, SWIPED_TREE_FRESH, false).await;
        }
        self.list_elements("", limit, Duration::ZERO, false).await
    }

    async fn elements_timed_out(&mut self) -> &'static str {
        // the read was dropped halfway: its session may be mid-message
        if let Some(t) = self.tunnel.as_mut() {
            t.close_ax().await;
        }
        "Accessibility snapshot timed out"
    }
}
