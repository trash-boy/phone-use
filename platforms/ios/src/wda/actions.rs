//! Acting on the phone through WDA: taps and gestures as W3C actions, tapping by text (scrolling to find it), the
//! hardware buttons, apps and links, collecting a list's rows (as the daemon's WDA route: `tools/input`, `keys.rs`,
//! `launch.rs`, `scroll.rs`)

use std::time::Duration;

use phone_use_ios_device::{AppInfo, Button, apps};
use phone_use_ios_wda::client::SPRINGBOARD;
use phone_use_ios_wda::http::Transport;
use phone_use_ios_wda::{Launch, WdaError};
use phone_use_perception::settle::HOME_SETTLE;
use phone_use_protocol::{Data, ScrollCollect};
use phone_use_runtime::Instant;
use phone_use_ui::{self as elements, TapPoint};

use super::{WdaExecutor, wda_input};
use crate::actions::TapTarget;
use crate::error::{Error, Result};
use crate::imaging::fmt_g;

use crate::search;
use phone_use_perception::observe::{self, TAP_ALERT, TAP_ALERT_EN, blocking};

/// After the power key, at most this long for WDA to report the lock
const LOCK_WAIT: Duration = Duration::from_secs(3);

fn point(x: f64, y: f64) -> String {
    format!("({},{})", fmt_g(x), fmt_g(y))
}

fn ms(seconds: f64) -> u64 {
    (seconds * 1000.0) as u64
}

impl<T: Transport + Clone + 'static> WdaExecutor<T> {
    // --------------------------------------------------------------------------------------------------- touch

    /// `count` taps at one point: one W3C actions gesture ([`phone_use_ios_wda::WdaClient::multi_tap`] when more than one)
    pub(super) async fn tap(&mut self, x: f64, y: f64, count: u32) -> Result<String> {
        self.ensure_unlocked().await?;
        let r = if count > 1 { self.client.multi_tap(x, y, count).await } else { self.client.tap(x, y).await };
        r.map_err(wda_input)?;
        let times =
            if count > 1 { phone_use_l10n::trf!(",连点 {count} 下", ", {count} times") } else { String::new() };
        let pos = point(x, y);
        Ok(phone_use_l10n::trf!("已点击 {pos}{times}", "Tapped {pos}{times}"))
    }

    pub(super) async fn tap_sequence(&mut self, points: &[(f64, f64)]) -> Result<String> {
        self.ensure_unlocked().await?;
        self.client.tap_sequence(points).await.map_err(wda_input)?;
        let n = points.len();
        let list = points.iter().map(|(x, y)| point(*x, *y)).collect::<Vec<_>>().join(" ");
        Ok(phone_use_l10n::trf!("在一个手势里依次点了 {n} 个点:{list}", "Tapped {n} points in one gesture: {list}"))
    }

    pub(super) async fn long_press(&mut self, x: f64, y: f64, seconds: f64) -> Result<String> {
        self.ensure_unlocked().await?;
        self.client.touch_and_hold(x, y, seconds).await.map_err(wda_input)?;
        let (px, py, s) = (fmt_g(x), fmt_g(y), fmt_g(seconds));
        Ok(phone_use_l10n::trf!("已长按 ({px},{py}) {s} 秒", "Long-pressed ({px},{py}) for {s} s"))
    }

    /// A swipe; `hold` seconds at the start first. Unless someone watches, waits for the list to stop: a tap while it
    /// still scrolls only stops it
    pub(super) async fn swipe(
        &mut self,
        from: (f64, f64),
        to: (f64, f64),
        seconds: f64,
        hold: f64,
        watched: bool,
    ) -> Result<String> {
        self.ensure_unlocked().await?;
        let mut desc = format!("{} → {}", point(from.0, from.1), point(to.0, to.1));
        if hold > 0.0 {
            desc = phone_use_l10n::trf!("{desc},先按住 {} 秒", "{desc}, held {} s first", fmt_g(hold));
        }
        self.client.swipe_into_polling(from, to, ms(hold), ms(seconds)).await.map_err(wda_input)?;
        let note = if watched {
            self.client.end_polling().await;
            String::new()
        } else {
            self.scrolled().await
        };
        Ok(phone_use_l10n::trf!("已滑动 {desc}{note}", "Swiped {desc}{note}"))
    }

    // --------------------------------------------------------------------------------------- tapping by text

    /// Taps the `index`th element matching; scrolls to find it when asked. The bool: nothing was tapped
    pub(super) async fn tap_element(&mut self, target: TapTarget<'_>) -> Result<(String, bool)> {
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
        let matches = crate::execution::ranked_elements(&tree, text, selector).map_err(Error::preflight)?;
        if matches.is_empty() {
            let limited = self.snapshot_note(&tree);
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
        // right before the tap: the point still on the screen, the screen not turned (a failed probe doesn't stop it)
        let landscape = match tree.screen {
            Some(_) => self.client.orientation().await.ok().map(phone_use_ios_device::Rotation::is_landscape),
            None => None,
        };
        if let Some(drift) = search::target_drift(tree.screen, (x, y), landscape, None, None) {
            self.cache = None;
            return Ok((drift.message(), true));
        }
        self.client.tap(x, y).await.map_err(wda_input)?;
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

    // ------------------------------------------------------------------------------------------------ buttons

    /// The bool: the text reports a system alert
    pub(super) async fn press_button(&mut self, button: &str, watched: bool) -> Result<(String, bool)> {
        let b = Button::parse(button).ok_or(phone_use_l10n::tr!(
            "button 只能是 home / volume_up / volume_down / lock",
            "button must be home / volume_up / volume_down / lock"
        ))?;
        let name = match b {
            Button::Lock => return self.lock_screen().await.map(|t| (t, false)),
            Button::Home => return Box::pin(self.home(watched)).await,
            Button::VolumeUp => "volumeUp",
            Button::VolumeDown => "volumeDown",
        };
        self.ensure_unlocked().await?;
        self.client.press_button(name).await.map_err(wda_input)?;
        Ok((phone_use_l10n::trf!("已按 {button}", "Pressed {button}"), false))
    }

    /// Home: not pressed under a system alert (it would do nothing, WDA says done all the same), confirmed by the
    /// home screen coming to the front. XCTest's Home does nothing on some phones (iPhone 12 mini, iOS 26.4.1) and
    /// IOHID's on others: one, then the other, then the first again (iPadOS ignores both during a transition)
    async fn home(&mut self, watched: bool) -> Result<(String, bool)> {
        self.ensure_unlocked().await?;
        if !watched && let Ok(Some(text)) = self.client.alert_text().await {
            return Ok((
                phone_use_l10n::trf!(
                    "{},按 Home 不会生效,没有按;{TAP_ALERT}",
                    "{}, pressing Home would have no effect, not pressed; {TAP_ALERT_EN}",
                    blocking(&text)
                ),
                true,
            ));
        }
        let order = if self.home_via_xctest { [false, true, false] } else { [true, false, true] };
        let mut app = String::new();
        for (i, via_hid) in order.into_iter().enumerate() {
            let last = i == order.len() - 1;
            let sent =
                if via_hid { self.client.press_home_hid().await } else { self.client.press_button("home").await };
            match sent {
                Ok(()) => {}
                Err(e @ WdaError::Unavailable(_)) => return Err(wda_input(e)),
                Err(e @ WdaError::BeforeInput(_)) if !last => {
                    tracing::info!("pressing Home via {} failed: {e}", if via_hid { "IOHID" } else { "XCTest" });
                    continue;
                }
                Err(e) => return Err(wda_input(e)),
            }
            let deadline = Instant::now() + HOME_SETTLE;
            loop {
                app = self.client.active_app().await.unwrap_or_default();
                if app == SPRINGBOARD {
                    self.home_via_xctest = !via_hid;
                    return Ok((phone_use_l10n::tr!("已按 home", "Pressed home").into(), false));
                }
                if Instant::now() >= deadline {
                    break;
                }
                phone_use_runtime::time::sleep(Duration::from_millis(150)).await;
            }
        }
        // not looked for before: an alert is the likely reason Home didn't get to the home screen
        if watched && let Ok(Some(text)) = self.client.alert_text().await {
            return Ok((
                phone_use_l10n::trf!(
                    "{},按 Home 没有生效,先点弹窗上的按钮",
                    "{}, pressing Home had no effect; first tap a button on the alert",
                    blocking(&text)
                ),
                true,
            ));
        }
        Ok((
            phone_use_l10n::trf!(
                "已按 home,但前台还是 {app},先截图看看",
                "Pressed home, but the foreground is still {app}; take a screenshot"
            ),
            false,
        ))
    }

    /// Locks the screen: the power key through IOHID (confirmed by WDA's lock state), or WDA's own lock, whichever
    /// worked here before first. Not pressed when already locked (it would light the screen)
    async fn lock_screen(&mut self) -> Result<String> {
        if matches!(self.client.locked().await, Ok(true)) {
            return Ok(phone_use_l10n::tr!("已锁屏", "Locked").into());
        }
        let order = if self.lock_via_wda { [true, false] } else { [false, true] };
        let mut failed = Vec::new();
        for via_wda in order {
            let r = if via_wda { self.lock_by_wda().await } else { self.lock_by_power_key().await };
            match r {
                Ok(()) => {
                    self.lock_via_wda = via_wda;
                    self.unlocked_at = None;
                    return Ok(phone_use_l10n::tr!("已锁屏", "Locked").into());
                }
                Err(why) => {
                    if !matches!(why.failure, Some((phone_use_protocol::Delivery::NotSent, _))) {
                        return Err(why);
                    }
                    failed.push(why.message);
                }
            }
        }
        Err(phone_use_l10n::trf!(
            "没锁上屏：{}。这台手机 iOS 低于 27，没有别的锁屏办法；先截图看看屏幕现在的样子",
            "Couldn't lock the screen: {}. This phone runs iOS below 27, so there is no other way to lock it; take a screenshot to see the screen as it is now",
            failed.join(phone_use_l10n::tr!("；", "; "))
        )
        .into())
    }

    async fn lock_by_wda(&mut self) -> Result<()> {
        match self.client.lock().await {
            Ok(()) => Ok(()),
            Err(e) => {
                if !matches!(e, WdaError::BeforeInput(_) | WdaError::Unavailable(_))
                    && self.client.wda_reports_locked().await.unwrap_or(false)
                {
                    Ok(())
                } else {
                    Err(wda_input(e))
                }
            }
        }
    }

    async fn lock_by_power_key(&mut self) -> Result<()> {
        if let Err(e) = self.client.press_power_hid().await {
            return Err(wda_input(e));
        }
        let deadline = Instant::now() + LOCK_WAIT;
        loop {
            if self.client.wda_reports_locked().await.unwrap_or(false) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                let secs = LOCK_WAIT.as_secs();
                return Err(Error::readback(phone_use_l10n::trf!(
                    "经 IOHID 按电源键后 {secs} 秒还没锁屏",
                    "still not locked {secs} s after pressing the power key via IOHID"
                )));
            }
            phone_use_runtime::time::sleep(Duration::from_millis(200)).await;
        }
    }

    // --------------------------------------------------------------------------------------------- apps, links

    /// The installed apps through installation_proxy (WDA can't list them)
    pub(super) async fn list_apps(&mut self, include_system: bool) -> Result<Vec<AppInfo>> {
        if let Some(a) = self.apps.get(&include_system) {
            return Ok(a.clone());
        }
        let device = self
            .device
            .as_ref()
            .ok_or(phone_use_l10n::tr!("没有设备连接,列不出 App", "No device connection to list the apps through"))?;
        let a = device.list_apps(include_system).await?;
        self.apps.insert(include_system, a.clone());
        Ok(a)
    }

    /// A name or bundle ID → the bundle ID
    async fn resolve_app(&mut self, app: &str) -> Result<String> {
        if apps::looks_like_bundle_id(app) {
            return Ok(app.to_owned());
        }
        if let Some(b) = self.resolve_cached(app).await? {
            return Ok(b);
        }
        self.apps.clear();
        self.resolve_cached(app).await?.ok_or_else(|| {
            phone_use_l10n::trf!(
                "找不到名为 \"{app}\" 的 App,用 phone_list_apps 查看",
                "No app named \"{app}\"; see phone_list_apps"
            )
            .into()
        })
    }

    async fn resolve_cached(&mut self, app: &str) -> Result<Option<String>> {
        let user = self.list_apps(false).await?;
        if let Some(b) = user.iter().find(|a| a.name == app) {
            return Ok(Some(b.bundle_id.clone()));
        }
        let system = self.list_apps(true).await?;
        Ok(apps::resolve(app, [&user[..], &system[..]]))
    }

    pub(super) async fn launch_app(&mut self, app: &str) -> Result<(String, bool)> {
        let bid = self.resolve_app(app).await?;
        self.ensure_unlocked().await?;
        let r = self.client.launch_app(&bid).await.map_err(wda_input)?;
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

    pub(super) async fn terminate_app(&mut self, app: &str) -> Result<String> {
        let bid = self.resolve_app(app).await?;
        self.ensure_unlocked().await?;
        self.client.terminate_app(&bid).await.map_err(wda_input)?;
        Ok(phone_use_l10n::trf!("已结束 {bid}", "Terminated {bid}"))
    }

    /// Opens a link (http, https, tel, sms, mailto: checked before) through WDA, waiting for the app it opens in
    pub(super) async fn open_url(&mut self, url: &str) -> Result<(String, bool)> {
        self.ensure_unlocked().await?;
        let (r, app) = self.client.open_url(url).await.map_err(wda_input)?;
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

    pub(super) async fn scroll_collect(&mut self, scan: &ScrollCollect) -> Result<(String, Data)> {
        crate::execution::collect(self, scan).await
    }
}
