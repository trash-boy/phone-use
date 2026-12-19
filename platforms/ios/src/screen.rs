//! Looking at the screen: status, screenshots, element lists, waiting for it to settle or for text, system alerts.

use std::time::Duration;

use phone_use_ios_device::ScreenSize;

use phone_use_perception::settle::SWIPED_TREE_FRESH;
use phone_use_protocol::{Data, ElementSelector, StatusData};
use phone_use_runtime::Instant;

use crate::codec::{CaptureFrame, ImageCodec};
use crate::device::lock_text;
use crate::error::Result;
use crate::imaging::{self, fmt_g};
use crate::look::{Look, Screen};
use crate::timing::Timings;
use crate::{IosExecutor, State};
use phone_use_perception::observe;

/// After the live video failed or didn't fit, screenshots take the PNG this long
const VIDEO_RETRY: Duration = Duration::from_secs(60);

impl IosExecutor {
    /// `phone_status`, natively
    pub(crate) async fn status_text(&mut self) -> (String, StatusData) {
        let mut data = StatusData { native: true, ..Default::default() };
        let mut lines = vec![
            phone_use_l10n::tr!(
                "控制方式: 原生(iOS 27 起不用 WDA:读界面经无障碍服务,触摸和按键经 HID;经浏览器直连手机)",
                "Control: native (no WDA from iOS 27: the screen through the accessibility service, touches and keys through HID; driven from the browser)"
            )
            .to_owned(),
        ];
        match self.locked().await {
            Ok(locked) => {
                data.locked = Some(locked);
                lines.push(phone_use_l10n::trf!("锁屏: {}", "Locked: {}", lock_text(locked)));
            }
            Err(e) => lines.push(phone_use_l10n::trf!("锁屏: 查不到({e})", "Locked: unknown ({e})")),
        }
        match self.foreground().await {
            Ok(app) => {
                lines.push(phone_use_l10n::trf!("前台 App: {app}", "Foreground app: {app}"));
                data.foreground = Some(app);
            }
            Err(e) => lines.push(phone_use_l10n::trf!("前台 App: 查不到({e})", "Foreground app: unknown ({e})")),
        }
        if let Some(s) = self.screen {
            lines.push(phone_use_l10n::trf!("屏幕: {}x{} 点", "Screen: {}x{} points", fmt_g(s.width), fmt_g(s.height)));
            (data.width, data.height) = (Some(s.width), Some(s.height));
        }
        let name = if self.info.name.is_empty() { self.info.udid.clone() } else { self.info.name.clone() };
        let state = match &self.state {
            State::Ready => phone_use_l10n::tr!("就绪", "ready").to_owned(),
            State::Preparing => phone_use_l10n::tr!("准备中", "preparing").to_owned(),
            State::Error(e) => e.clone(),
        };
        lines.push(phone_use_l10n::trf!(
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
                Err(phone_use_l10n::trf!("截图失败:{e}", "Screenshot failed: {e}").into())
            }
        }
    }

    /// A video frame of the screen's shape as last read: same orientation and about the same aspect (a stream
    /// that stays portrait in landscape, or is padded, leaves the screenshot to the PNG)
    fn frame_fits(&self, b: &CaptureFrame) -> bool {
        let (width, height) = b.size();
        imaging::fits_screen(width, height, self.screen)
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
                return Err(phone_use_l10n::tr!(
                    "手机锁着：只看不操作时不会替你解锁",
                    "The phone is locked: it isn't unlocked for someone who only watches"
                )
                .into());
            }
        } else {
            self.ensure_unlocked().await?;
        }
        if !keep_locked
            && !max_age.is_zero()
            && let Some((at, tree)) = self.core.text_readback.as_ref()
            && at.elapsed() < SWIPED_TREE_FRESH
        {
            return Ok(observe::list_elements(tree, filter, limit, &observe::snapshot_note(None, tree)));
        }
        let tree = self.tree(max_age).await?;
        if filter.is_empty() && max_age.is_zero() {
            crate::look::navigation_target(&tree, limit);
        }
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
        crate::execution::settle(self, max).await
    }

    /// Shared bounded settle after a swipe, retaining confirmed evidence for the next observation.
    pub(crate) async fn scrolled(&mut self) -> String {
        crate::execution::settle_after_scroll(self)
            .await
            .unwrap_or_else(|_| crate::execution::unconfirmed_scroll_note())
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
        crate::execution::wait(self, text, selector, timeout, disappeared).await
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

    fn images(&self) -> std::rc::Rc<dyn ImageCodec> {
        self.images.clone()
    }

    fn udid(&self) -> &str {
        &self.info.udid
    }

    async fn unlocked(&mut self) -> Result<()> {
        self.ensure_unlocked().await
    }

    /// The phone's PNG, decoded
    async fn png_frame(&mut self) -> Result<CaptureFrame> {
        let png = self.png().await?;
        let t0 = Instant::now();
        let b = self.images.decode_capture(&png).await;
        self.timings.add("decode", t0);
        Ok(b?)
    }

    /// The screen now as pixels: a keyframe of the HID session's live video when the host decodes it (a fraction
    /// of a second), else the screenshot service's PNG (seconds over WebUSB). A video that fails, or whose picture
    /// is turned otherwise than the screen, is left alone for a while
    async fn capture_frame(&mut self) -> Result<CaptureFrame> {
        let video_ok = self.video_off_until.is_none_or(|t| Instant::now() >= t);
        if self.images.decodes_video() && video_ok {
            let t0 = Instant::now();
            let r = match self.screen_feed().await {
                Ok(feed) => self.images.capture_video(&feed).await,
                Err(e) => Err(e),
            };
            self.timings.add("frame", t0);
            match r {
                Ok(Some(b)) if self.frame_fits(&b) => {
                    self.hid_used = Some(Instant::now());
                    return Ok(b);
                }
                Ok(Some(b)) => {
                    tracing::debug!(
                        "video frame {}x{} doesn't fit the screen {:?}",
                        b.size().0,
                        b.size().1,
                        self.screen
                    );
                    self.video_off_until = Some(Instant::now() + VIDEO_RETRY);
                }
                Ok(None) => tracing::debug!("no video keyframe in time"),
                Err(e) => {
                    tracing::debug!("video frame: {e}");
                    self.video_off_until = Some(Instant::now() + VIDEO_RETRY);
                }
            }
        }
        self.png_frame().await
    }

    async fn screen_for(&mut self, _picture: &CaptureFrame) -> Result<ScreenSize> {
        self.screen_now().await
    }

    async fn all_elements(&mut self, limit: usize) -> Result<(String, Data)> {
        if phone_use_execution::context::needs_navigation_target() {
            return self.list_elements("", limit, Duration::ZERO, false).await;
        }
        if let Some((at, tree)) = self.core.text_readback.as_ref().filter(|(at, _)| at.elapsed() < SWIPED_TREE_FRESH) {
            self.cache = Some((*at, tree.clone()));
            return self.list_elements("", limit, SWIPED_TREE_FRESH, false).await;
        }
        if let Some((at, tree, _)) = self.core.stopped.as_ref().filter(|(at, _, _)| at.elapsed() < SWIPED_TREE_FRESH) {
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
