//! Acting on the phone: taps, gestures, the finger of the live view, tapping by text (scrolling to find it), typing
//! through the pasteboard, buttons, apps and links, collecting a list's rows.

use std::time::Duration;

use phone_use_ios_device::{Button, DeviceError, apps};
use phone_use_perception::settle::HOME_SETTLE;
use phone_use_protocol::{
    Data, Delivery, ElementSelector, FailureStage, Response, ScrollCollect, ScrollSearch, TouchPhase,
};
use phone_use_runtime::Instant;
use phone_use_ui::{self as elements, TapPoint, Tree};

use crate::device::AX_WAIT;
use crate::error::{Error, Result};
use crate::imaging::fmt_g;
use crate::search;

use crate::{IosExecutor, SPRINGBOARD};
use phone_use_perception::observe::{self, TAP_ALERT, TAP_ALERT_EN, blocking};

/// Between the taps of a multi-tap, and of a tap sequence (WDA's gaps)
const MULTI_TAP_GAP: Duration = Duration::from_millis(100);
const SEQUENCE_GAP: Duration = Duration::from_millis(40);
/// Home is answered no sooner than this after it was pressed (what it closes still animates)
const HOME_ANIMATION: Duration = Duration::from_millis(600);
/// How long an app may take to come to the front, and its zoom-in (a tap during it is lost)
const LAUNCH_WAIT: Duration = Duration::from_secs(8);
const LAUNCH_SETTLE: Duration = Duration::from_millis(800);
/// How long a killed app's processes may take to be gone
const TERMINATE_WAIT: Duration = Duration::from_secs(2);

/// What `phone_tap_element` taps
pub(crate) struct TapTarget<'a> {
    pub text: &'a str,
    pub index: usize,
    pub scroll: Option<ScrollSearch>,
    pub selector: &'a ElementSelector,
}

/// How a launch went
enum Launch {
    Foreground,
    Blocked(String),
    Slow,
}

fn point(x: f64, y: f64) -> String {
    format!("({},{})", fmt_g(x), fmt_g(y))
}

impl IosExecutor {
    // --------------------------------------------------------------------------------------------------- touch

    pub(crate) async fn tap(&mut self, x: f64, y: f64, count: u32) -> Result<String> {
        self.ensure_unlocked().await?;
        let rot = self.touch_rotation().await?;
        for i in 0..count {
            if i > 0 {
                phone_use_runtime::time::sleep(MULTI_TAP_GAP).await;
            }
            self.hid_do(rot, move |h| Box::pin(h.tap(x, y))).await?;
        }
        let times =
            if count > 1 { phone_use_l10n::trf!(",连点 {count} 下", ", {count} times") } else { String::new() };
        let pos = point(x, y);
        Ok(phone_use_l10n::trf!("已点击 {pos}{times}", "Tapped {pos}{times}"))
    }

    pub(crate) async fn tap_sequence(&mut self, points: &[(f64, f64)]) -> Result<String> {
        self.ensure_unlocked().await?;
        let rot = self.touch_rotation().await?;
        for (i, &(x, y)) in points.iter().enumerate() {
            if i > 0 {
                phone_use_runtime::time::sleep(SEQUENCE_GAP).await;
            }
            self.hid_do(rot, move |h| Box::pin(h.tap(x, y))).await?;
        }
        let n = points.len();
        let list = points.iter().map(|(x, y)| point(*x, *y)).collect::<Vec<_>>().join(" ");
        Ok(phone_use_l10n::trf!("依次点了 {n} 个点:{list}", "Tapped {n} points: {list}"))
    }

    pub(crate) async fn long_press(&mut self, x: f64, y: f64, seconds: f64) -> Result<String> {
        self.ensure_unlocked().await?;
        let rot = self.touch_rotation().await?;
        self.hid_do(rot, move |h| Box::pin(h.long_press(x, y, seconds))).await?;
        let (px, py, s) = (fmt_g(x), fmt_g(y), fmt_g(seconds));
        Ok(phone_use_l10n::trf!("已长按 ({px},{py}) {s} 秒", "Long-pressed ({px},{py}) for {s} s"))
    }

    /// A swipe; `hold` seconds at the start first (dragging an icon, reordering a list). Unless someone watches,
    /// waits for the list to stop: a tap while it still scrolls only stops it
    pub(crate) async fn swipe(
        &mut self,
        from: (f64, f64),
        to: (f64, f64),
        seconds: f64,
        hold: f64,
        watched: bool,
    ) -> Result<String> {
        self.ensure_unlocked().await?;
        let rot = self.touch_rotation().await?;
        self.hid_do(rot, move |h| {
            Box::pin(async move {
                if hold > 0.0 { h.held_drag(from, to, hold, seconds).await } else { h.drag(from, to, seconds).await }
            })
        })
        .await?;
        let mut desc = format!("{} → {}", point(from.0, from.1), point(to.0, to.1));
        if hold > 0.0 {
            desc = phone_use_l10n::trf!("{desc},先按住 {} 秒", "{desc}, held {} s first", fmt_g(hold));
        }
        let note = if watched { String::new() } else { Box::pin(self.scrolled()).await };
        Ok(phone_use_l10n::trf!("已滑动 {desc}{note}", "Swiped {desc}{note}"))
    }

    /// The live view's finger, one HID report per call: `prepare` opens the session, `down` touches (its rotation
    /// kept until `up`), `move` drags, `up` lifts
    pub(crate) async fn touch(&mut self, phase: TouchPhase, x: f64, y: f64) -> std::result::Result<(), Response> {
        if phase == TouchPhase::Prepare {
            self.hid().await.map_err(Error::response)?;
            return Ok(());
        }
        if phase == TouchPhase::Down {
            self.ensure_unlocked().await.map_err(Error::response)?;
            let r = self.touch_rotation().await.map_err(Error::response)?;
            self.touch_rotation = Some(r);
        }
        let contact = phase != TouchPhase::Up;
        let Some(rot) = self.touch_rotation else {
            return Err(Response::error(phone_use_l10n::tr!(
                "没有按下的手指,先发 down",
                "No finger is down; send down first"
            )));
        };
        let input = self.input.clone();
        let h = match self.tunnel.as_mut().and_then(|t| t.open_hid()) {
            Some(h) => h,
            None => match self.hid().await {
                Ok(h) => h,
                Err(e) => {
                    self.touch_rotation = None;
                    return Err(Response::Error {
                        message: e.message,
                        retry_as_gesture: phase == TouchPhase::Down,
                        failure: None,
                        error: None,
                    });
                }
            },
        };
        h.rotation = rot;
        if contact {
            input.before_send().map_err(Error::response)?;
        } else {
            input.before_cleanup();
        }
        let result = if contact { Box::pin(h.touch(true, x, y)).await } else { h.release_current_contact().await };
        if result.is_ok() {
            input.sent();
        }
        self.hid_used = Some(Instant::now());
        match result {
            Ok(()) if !contact => self.touch_rotation = None,
            Ok(()) => {}
            Err(e @ DeviceError::InvalidInput(_)) => {
                if phase == TouchPhase::Down {
                    self.touch_rotation = None;
                }
                return Err(Response::error(e.to_string()).with_failure(Delivery::NotSent, FailureStage::Preflight));
            }
            Err(e) => {
                self.touch_rotation = None;
                self.drop_tunnel().await;
                return Err(Response::error(phone_use_l10n::trf!("HID 命令失败: {e}", "HID command failed: {e}")));
            }
        }
        Ok(())
    }

    // --------------------------------------------------------------------------------------- tapping by text

    /// Taps the `index`th element matching; scrolls to find it when asked. The bool: nothing was tapped
    pub(crate) async fn tap_element(&mut self, target: TapTarget<'_>) -> Result<(String, bool)> {
        let TapTarget { text, index, scroll, selector } = target;

        let sel = observe::ui_selector(text, selector);
        let target_desc = observe::describe_selector(text, selector);
        let tree;
        let (mut scrolled, mut back, mut at_end) = (0, 0, false);

        if let Some(s) = scroll {
            let report = crate::execution::find(self, text, selector, index, s).await?;
            tree = report.page.tree;
            scrolled = report.scrolls;
            back = report.back;
            at_end = report.at_end;
        } else {
            tree = crate::execution::target_tree(self).await?;
        }

        let searched = match (scrolled, at_end, back) {
            (0, ..) => String::new(),
            (n, _, b @ 1..) => phone_use_l10n::trf!(
                "(滑了 {n} 次没有文字完全相同的,又往回滑了 {b} 次)",
                " (scrolled {n} times without an exact match, then {b} back)"
            ),
            (n, true, 0) => phone_use_l10n::trf!("(滑了 {n} 次,已到尽头)", " (scrolled {n} times, reached the end)"),
            (n, false, 0) => phone_use_l10n::trf!("(滑了 {n} 次)", " (scrolled {n} times)"),
        };
        let partial_only = scroll.is_some()
            && sel.mode == elements::MatchMode::Auto
            && !text.is_empty()
            && !search::reachable_exact(&tree, sel, index);
        // the tree just read is the screen before the tap
        let matches = crate::execution::ranked_elements(&tree, text, selector).map_err(Error::preflight)?;
        if matches.is_empty() {
            let limited = observe::snapshot_note(None, &tree);
            let hint = if scroll.is_some() {
                ""
            } else {
                phone_use_l10n::tr!(
                    ";可能在屏幕外,可带 scroll 边滑边找",
                    "; it may be off screen: pass scroll to look further"
                )
            };
            let text = if selector.is_empty() {
                phone_use_l10n::trf!(
                    "没找到包含 \"{text}\" 的元素{searched},先用 phone_list_elements 或截图看看屏幕{limited}{hint}",
                    "Not found: no element contains \"{text}\"{searched}; look at the screen with phone_list_elements or a screenshot first{limited}{hint}",
                )
            } else {
                phone_use_l10n::trf!(
                    "没找到匹配 {target_desc} 的元素{searched},先用 phone_list_elements 或截图看看屏幕{limited}{hint}",
                    "Not found: no element matches {target_desc}{searched}; look at the screen with phone_list_elements or a screenshot first{limited}{hint}",
                )
            };
            return Ok((text, true));
        }
        if index >= matches.len() {
            let list: Vec<_> = matches.iter().map(|e| e.describe()).collect();
            return Ok((
                phone_use_l10n::trf!(
                    "只匹配到 {} 个:\n{}",
                    "Only matched {} (index out of range):\n{}",
                    matches.len(),
                    list.join("\n")
                ),
                true,
            ));
        }
        let e = matches[index];
        let ((x, y), moved) = match tree.tap_point(e) {
            TapPoint::Center(p) => (p, String::new()),
            TapPoint::Moved { at, by } => (
                at,
                phone_use_l10n::trf!(
                    ";它的中心被「{by}」盖住,改点没被盖住的 ({},{})",
                    "; its center is covered by “{by}”, tapped an uncovered part at ({},{}) instead",
                    fmt_g(at.0),
                    fmt_g(at.1)
                ),
            ),
            TapPoint::Covered { by } => {
                return Ok((
                    phone_use_l10n::trf!(
                        "被挡住:{} 整个被「{by}」盖住,没有点;先滑动让它露出来,或截图后按坐标点",
                        "Covered: {} is completely covered by “{by}”, not tapped; scroll to reveal it first, or tap by coordinates from a screenshot",
                        e.describe()
                    ),
                    true,
                ));
            }
        };
        let described = e.describe();
        let n = matches.len();
        if let Some(drift) = self.target_drift(&tree, x, y).await {
            self.cache = None;
            return Ok((drift, true));
        }
        let rot = self.touch_rotation().await.map_err(Error::preflight)?;
        self.hid_do(rot, move |h| Box::pin(h.tap(x, y))).await?;
        let note = if n > 1 {
            phone_use_l10n::trf!("(共匹配 {n} 个,点的是第 {index} 个)", " ({n} matches, tapped number {index})")
        } else {
            String::new()
        };
        let found = match (scrolled, partial_only) {
            (0, false) => String::new(),
            (0, true) => phone_use_l10n::tr!(
                "(没有文字完全相同的,点的是包含它的)",
                " (no exact match, tapped one that contains it)"
            )
            .to_owned(),
            (_, true) => phone_use_l10n::trf!(
                "{searched}(没有文字完全相同的,点的是包含它的)",
                "{searched} (no exact match, tapped one that contains it)"
            ),
            (n, false) => phone_use_l10n::trf!("(滑了 {n} 次后找到)", " (found after {n} scrolls)"),
        };
        Ok((
            phone_use_l10n::trf!("已点击 {described}{found}{note}{moved}", "Tapped {described}{found}{note}{moved}"),
            false,
        ))
    }

    /// Right before a tap worked out from `tree`: the point still on the screen, the screen not turned, the app in
    /// front the same. Probes that fail don't stop the tap
    async fn target_drift(&mut self, tree: &Tree, x: f64, y: f64) -> Option<String> {
        let mut pid = None;
        if tree.app_pid.is_some()
            && let Some(t) = self.tunnel.as_mut()
            && let Ok(p) = t.ax_frontmost_pid(Duration::from_millis(500)).await
        {
            pid = Some(p);
        }
        let landscape = if tree.screen.is_some() {
            self.rotation = None;
            self.touch_rotation().await.ok().map(phone_use_ios_device::Rotation::is_landscape)
        } else {
            None
        };
        search::target_drift(tree.screen, (x, y), landscape, tree.app_pid, pid).map(search::TargetDrift::message)
    }

    // ------------------------------------------------------------------------------------------------ typing

    // ------------------------------------------------------------------------------------------------ buttons

    /// The bool: the text reports a system alert
    pub(crate) async fn press_button(&mut self, button: &str, watched: bool) -> Result<(String, bool)> {
        let b = Button::parse(button).ok_or(phone_use_l10n::tr!(
            "button 只能是 home / volume_up / volume_down / lock",
            "button must be home / volume_up / volume_down / lock"
        ))?;
        match b {
            Button::Lock => {
                // already locked: pressing again would light the screen
                if !self.locked().await.unwrap_or(false) {
                    self.hid_do(phone_use_ios_device::Rotation::Portrait, |h| Box::pin(h.press(Button::Lock))).await?;
                    self.unlocked_at = None;
                }
                Ok((phone_use_l10n::tr!("已锁屏", "Locked").into(), false))
            }
            Button::Home => {
                self.ensure_unlocked().await?;
                Box::pin(self.home(watched)).await
            }
            Button::VolumeUp | Button::VolumeDown => {
                self.ensure_unlocked().await?;
                self.hid_do(phone_use_ios_device::Rotation::Portrait, move |h| Box::pin(h.press(b))).await?;
                Ok((phone_use_l10n::trf!("已按 {button}", "Pressed {button}"), false))
            }
        }
    }

    /// Home: not pressed under a system alert (it would do nothing), confirmed by the home screen coming to the
    /// front; when the key does nothing, a swipe up from the bottom edge
    async fn home(&mut self, watched: bool) -> Result<(String, bool)> {
        if !watched && let (_, Some(text)) = self.alert().await? {
            return Ok((
                phone_use_l10n::trf!(
                    "{},按 Home 不会生效,没有按;{TAP_ALERT}",
                    "{}, pressing Home would have no effect, not pressed; {TAP_ALERT_EN}",
                    blocking(&text)
                ),
                true,
            ));
        }
        // opened first: the wait below counts from the press
        self.hid().await?;
        let pressed = Instant::now();
        self.hid_do(phone_use_ios_device::Rotation::Portrait, |h| Box::pin(h.press(Button::Home))).await?;
        if self.reached_home().await {
            if let Some(left) = HOME_ANIMATION.checked_sub(pressed.elapsed()) {
                phone_use_runtime::time::sleep(left).await;
            }
            return Ok((phone_use_l10n::tr!("已按 home", "Pressed home").into(), false));
        }
        let s = self.screen_now().await?;
        let rot = self.touch_rotation().await?;
        let (from, to) = ((s.width / 2.0, s.height - 2.0), (s.width / 2.0, s.height * 0.55));
        self.hid_do(rot, move |h| Box::pin(h.drag(from, to, 0.25))).await?;
        if self.reached_home().await {
            let text = phone_use_l10n::tr!(
                "已按 home(Home 键没反应,改为从屏幕底部上滑)",
                "Pressed home (the key did nothing, swiped up from the bottom edge instead)"
            );
            return Ok((text.into(), false));
        }
        if let (_, Some(text)) = self.alert().await? {
            return Ok((
                phone_use_l10n::trf!(
                    "{},按 Home 没有生效,先点弹窗上的按钮",
                    "{}, pressing Home had no effect; first tap a button on the alert",
                    blocking(&text)
                ),
                true,
            ));
        }
        let app = self.foreground().await.unwrap_or_default();
        Ok((
            phone_use_l10n::trf!(
                "已按 home,但前台还是 {app},先截图看看",
                "Pressed home, but the foreground is still {app}; take a screenshot"
            ),
            false,
        ))
    }

    async fn reached_home(&mut self) -> bool {
        let deadline = Instant::now() + HOME_SETTLE;
        loop {
            if self.foreground().await.is_ok_and(|b| b == SPRINGBOARD) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            phone_use_runtime::time::sleep(Duration::from_millis(150)).await;
        }
    }

    // --------------------------------------------------------------------------------------------- apps, links

    /// Launches `bundle_id` in front (with `url`, the link for it to open) and waits for it to be there
    async fn launch(&mut self, bundle_id: &str, url: Option<&str>) -> Result<Launch> {
        let t0 = Instant::now();
        self.input.check()?;
        let input = self.input.clone();
        let tunnel = self.tunnel().await?;
        input.before_send()?;
        tunnel.launch_foreground(bundle_id, url).await?;
        input.sent();
        loop {
            phone_use_runtime::time::sleep(Duration::from_millis(300)).await;
            let s = self.ax_snapshot(AX_WAIT, true).await?;
            let tree = self.snapshot_tree(&s).await?;
            if let Some(a) = tree.alert().filter(|a| !a.label.is_empty()) {
                return Ok(Launch::Blocked(a.label.clone()));
            }
            if self.bundle_of_pid(s.app_pid).await.is_ok_and(|b| b == bundle_id) {
                if let Some(left) = LAUNCH_SETTLE.checked_sub(t0.elapsed()) {
                    phone_use_runtime::time::sleep(left).await;
                }
                return Ok(Launch::Foreground);
            }
            if t0.elapsed() >= LAUNCH_WAIT {
                return Ok(Launch::Slow);
            }
        }
    }

    pub(crate) async fn launch_app(&mut self, app: &str) -> Result<(String, bool)> {
        let bid = self.resolve_app(app).await?;
        self.ensure_unlocked().await?;
        let r = Box::pin(self.launch(&bid, None)).await?;
        let blocked = matches!(r, Launch::Blocked(_));
        let text = match r {
            Launch::Foreground => phone_use_l10n::trf!("已启动 {bid}", "Launched {bid}"),
            Launch::Blocked(text) => phone_use_l10n::trf!(
                "已启动 {bid},但{};{TAP_ALERT}",
                "Launched {bid}, but {}; {TAP_ALERT_EN}",
                blocking(&text)
            ),
            Launch::Slow => phone_use_l10n::trf!(
                "已启动 {bid},但 8 秒内没到前台(可能启动慢),先截图确认",
                "Launched {bid}, but it didn't come to the foreground within 8 s (maybe slow to start); check with a screenshot"
            ),
        };
        Ok((text, blocked))
    }

    pub(crate) async fn terminate_app(&mut self, app: &str) -> Result<String> {
        let bid = self.resolve_app(app).await?;
        self.ensure_unlocked().await?;
        let procs = self.tunnel().await?.processes().await?;
        let mut all = self.list_apps(false).await?;
        all.extend(self.list_apps(true).await?);
        let pids: Vec<u64> = procs
            .iter()
            .filter(|(_, exe)| apps::bundle_of_process(exe, &all).as_deref() == Some(bid.as_str()))
            .map(|(p, _)| *p)
            .collect();
        if pids.is_empty() {
            return Ok(phone_use_l10n::trf!("{bid} 没在运行", "{bid} wasn't running"));
        }
        for pid in &pids {
            let input = self.input.clone();
            let t = self.tunnel().await?;
            input.before_send()?;
            t.signal(*pid, 9).await?;
            input.sent();
            self.bundles.remove(&(*pid as i64));
        }
        // gone before this says so: a launch right after can't find a process that is still ending
        let deadline = Instant::now() + TERMINATE_WAIT;
        while Instant::now() < deadline {
            let procs = self.tunnel().await?.processes().await?;
            if !procs.iter().any(|(p, _)| pids.contains(p)) {
                break;
            }
            phone_use_runtime::time::sleep(Duration::from_millis(100)).await;
        }
        Ok(phone_use_l10n::trf!("已结束 {bid}", "Terminated {bid}"))
    }

    /// Opens a link (http, https, tel, sms, mailto: checked before) in the app for it
    pub(crate) async fn open_url(&mut self, url: &str) -> Result<(String, bool)> {
        self.ensure_unlocked().await?;
        let mut all = self.list_apps(false).await?;
        all.extend(self.list_apps(true).await?);
        let bid = apps::app_for_url(url, &all).ok_or_else(|| {
            Error::from(phone_use_l10n::trf!("手机上没有 App 能打开 {url}", "No app on the phone opens {url}"))
        })?;
        let r = Box::pin(self.launch(&bid, Some(url))).await?;
        let app = match r {
            Launch::Slow => self.foreground().await.unwrap_or_default(),
            _ => bid,
        };
        let blocked = matches!(r, Launch::Blocked(_));
        let text = match r {
            Launch::Foreground => phone_use_l10n::trf!("已打开 {url}(前台 {app})", "Opened {url} (foreground {app})"),
            Launch::Blocked(text) => phone_use_l10n::trf!(
                "已打开 {url},但{};{TAP_ALERT}",
                "Opened {url}, but {}; {TAP_ALERT_EN}",
                blocking(&text)
            ),
            Launch::Slow => phone_use_l10n::trf!(
                "已打开 {url},但 8 秒内没有 App 到前台(前台还是 {app}),先截图确认",
                "Opened {url}, but no app came to the foreground within 8 s (still {app}); check with a screenshot"
            ),
        };
        Ok((text, blocked))
    }

    // --------------------------------------------------------------------------------------- collecting rows

    pub(crate) async fn scroll_collect(&mut self, scan: &ScrollCollect) -> Result<(String, Data)> {
        crate::execution::collect(self, scan).await
    }
}
