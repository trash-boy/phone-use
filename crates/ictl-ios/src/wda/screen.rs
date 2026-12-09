//! Looking at the screen through WDA: status, screenshots, element lists, waiting for the screen to settle or for
//! text, system alerts, the lock state (as the daemon's `tools/observe.rs` and `tools/mod.rs` on the WDA route)

use std::time::Duration;

use ictl_device::ScreenSize;
use ictl_look::settle::{self, REACT, SCROLL_SETTLE, STILL_TOLERANCE, SWIPED_TREE_FRESH};
use ictl_protocol::{Data, ElementSelector, StatusData};
use ictl_rt::Instant;
use ictl_ui::Tree;
use ictl_wda::WdaError;
use ictl_wda::client::SPRINGBOARD;
use ictl_wda::http::Transport;

use super::{State, Swiped, WdaExecutor};
use crate::codec::{Bitmap, ImageCodec};
use crate::error::{Error, Result};
use crate::imaging::{self, fmt_g};
use crate::look::{Look, Screen};
use crate::timing::Timings;
use ictl_look::observe::{self, Waited};

/// The lock state is asked at most this often before actions (iOS auto-locks after 30 s without a touch at the
/// earliest; every ask is an HTTP round trip to WDA)
const FRESH: Duration = Duration::from_secs(10);
/// A touch keeps the phone from locking by itself (30 s at the earliest), so gestures in a row stand in for the ask
/// this long after the last one...
const TOUCH_KEEPS_AWAKE: Duration = Duration::from_secs(25);
/// ...and at most this long after WDA last said unlocked: a phone locked by hand meanwhile is found at the next ask
const LOCK_RECHECK: Duration = Duration::from_secs(60);
/// After WDA's MJPEG stream failed or didn't fit, screenshots take the PNG this long
const MJPEG_RETRY: Duration = Duration::from_secs(60);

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
        if self.restart.is_some() && self.supervisor.phase() != ictl_execution_core::wda_supervisor::Phase::Ready {
            return (
                format!(
                    "{device}\nWDA {}: {}",
                    self.supervisor.phase().as_str(),
                    self.supervisor.reason().unwrap_or("waiting for host supervisor")
                ),
                StatusData::default(),
            );
        }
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
        let checked = |within: Duration| self.lock_checked_at.is_some_and(|t| t.elapsed() < within);
        if checked(FRESH)
            || (self.unlocked_at.is_some_and(|t| t.elapsed() < TOUCH_KEEPS_AWAKE) && checked(LOCK_RECHECK))
        {
            return Ok(());
        }
        match self.client.check_lock(None, false).await {
            Ok(c) if c.locked => Err(Error::preflight(ictl_l10n::tr!(
                "手机已锁屏,需要人工解锁(浏览器执行器不会输入锁屏密码);解锁后再试",
                "The phone is locked and has to be unlocked by hand (the browser executor doesn't enter the passcode); try again once it is unlocked"
            ))),
            Ok(_) => {
                self.unlocked_at = Some(Instant::now());
                self.lock_checked_at = self.unlocked_at;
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
            self.look.seen.saw_tree(&tree);
            return Ok(tree);
        }
        let tree = self.read_tree().await?;
        self.cache = Some((Instant::now(), tree.clone()));
        self.look.seen.saw_tree(&tree);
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
        observe::snapshot_note(self.client.snapshot_note(), tree)
    }

    /// WDA's PNG of the screen (about 11 MB of base64: seconds over WebUSB)
    async fn png(&mut self) -> Result<Vec<u8>> {
        self.client
            .screenshot_full_resolution()
            .await
            .map_err(|e| ictl_l10n::trf!("截图失败:{e}", "Screenshot failed: {e}").into())
    }

    /// A frame turned as the screen last read: same orientation and about the same shape
    fn frame_fits(&self, b: &Bitmap) -> bool {
        imaging::fits_screen(b.width, b.height, self.screen)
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
        // WDA's own note on its snapshot limits first, as the daemon says it
        Ok(observe::list_elements(&tree, filter, limit, &self.snapshot_note(&tree)))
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
        if self.core.enabled {
            return crate::execution::settle(self, max).await;
        }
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
        self.settled(t0, max, msg, tree).await
    }

    /// The tree part of [`Self::settle`]: an empty text when the screen has few elements (the picture decides then)
    async fn poll_stable(&mut self, t0: Instant, max: Duration, seed: Option<Tree>) -> Result<(String, Tree)> {
        let first = match seed {
            Some(t) => t,
            None => self.read_tree().await?,
        };
        if settle::few_elements(&first) {
            return Ok((String::new(), first));
        }
        let mut prev = first;
        loop {
            if t0.elapsed() >= max {
                return Ok((settle::tree_kept_changing(&prev, max), prev));
            }
            ictl_rt::time::sleep(settle::POLL_GAP).await;
            let cur = self.read_tree().await?;
            let still = settle::tree_still(&prev, &cur);
            prev = cur;
            if still {
                return Ok((settle::tree_settled(t0), prev));
            }
        }
    }

    /// After a swipe (WDA in polling mode, [`ictl_wda::WdaClient::swipe_into_polling`]), waits for the list to stop
    /// (at most [`SCROLL_SETTLE`]): two reads in a row with the elements in the same place along the swipe. Says
    /// when it was still moving; keeps the read that saw it stop for the next look at the screen. Ends polling mode
    pub(super) async fn scrolled(&mut self, vertical: bool) -> String {
        if self.core.enabled {
            return crate::execution::settle_after_scroll(self)
                .await
                .unwrap_or_else(|_| crate::execution::unconfirmed_scroll_note());
        }
        let t0 = Instant::now();
        let r: Result<(bool, bool, Tree)> = async {
            let mut prev = self.read_tree().await?;
            if settle::few_elements(&prev) {
                return Ok((true, false, prev));
            }
            while t0.elapsed() < SCROLL_SETTLE {
                ictl_rt::time::sleep(settle::POLL_GAP).await;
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
            Ok((false, ..)) => settle::still_scrolling(),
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
        if self.core.enabled {
            return crate::execution::wait(self, text, selector, timeout, disappeared).await;
        }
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
                        Err(_e) => {
                            tracing::debug!(event = "wait_lock_read_failed");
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

impl<T: Transport + Clone + 'static> Screen for WdaExecutor<T> {
    const VIA: &'static str = "WDA";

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

    async fn screen_for(&mut self, picture: &Bitmap) -> Result<ScreenSize> {
        let screen = self.screen_now().await?;
        if imaging::fits_screen(picture.width, picture.height, Some(screen)) {
            return Ok(screen);
        }
        // the orientation is remembered a while (`fast_client`): a picture turned otherwise says it changed
        self.client.forget_orientation();
        self.screen_now().await
    }

    async fn all_elements(&mut self, limit: usize) -> Result<(String, Data)> {
        // a swipe just read the list at rest: that read is the screen now (an agent observes right after its swipe;
        // reading again cost one more WDA round trip of about 0.2 s)
        if let Some(s) = self.swiped.as_ref().filter(|s| s.still && s.at.elapsed() < SWIPED_TREE_FRESH) {
            self.cache = Some((s.at, s.tree.clone()));
            self.timings.add("reused_tree", Instant::now());
            return self.list_elements("", limit, SWIPED_TREE_FRESH, false).await;
        }
        self.list_elements("", limit, Duration::ZERO, false).await
    }

    async fn elements_timed_out(&mut self) -> &'static str {
        "WDA element snapshot timed out"
    }
}
