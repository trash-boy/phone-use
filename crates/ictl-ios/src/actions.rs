//! Acting on the phone: taps, gestures, the finger of the live view, tapping by text (scrolling to find it), typing
//! through the pasteboard, buttons, apps and links, collecting a list's rows.

use std::time::Duration;

use ictl_device::ax::AxScreen;
use ictl_device::{Button, DeviceError, apps};
use ictl_look::settle::{HOME_SETTLE, SWIPED_TREE_FRESH};
use ictl_protocol::{
    Data, Delivery, ElementSelector, FailureStage, Response, ScrollCollect, ScrollMatch, ScrollRow, ScrollSearch,
    ScrollStop, TouchPhase,
};
use ictl_rt::Instant;
use ictl_ui::{self as elements, TapPoint, Tree};

use crate::device::AX_WAIT;
use crate::error::{Error, Result};
use crate::imaging::fmt_g;
use crate::search::{self, SEARCH_SWIPE_SECONDS};
use crate::text::{self, PasteTarget, Pasted};
use crate::{IosExecutor, SPRINGBOARD, scroll};
use ictl_look::observe::{self, TAP_ALERT, TAP_ALERT_EN, blocking};

/// Between the taps of a multi-tap, and of a tap sequence (WDA's gaps)
const MULTI_TAP_GAP: Duration = Duration::from_millis(100);
const SEQUENCE_GAP: Duration = Duration::from_millis(40);
/// After a search found its target, read again this often until it stays put, at most this long
const TARGET_REST_GAP: Duration = Duration::from_millis(250);
const TARGET_REST_MAX: Duration = Duration::from_millis(2000);
/// Home is answered no sooner than this after it was pressed (what it closes still animates)
const HOME_ANIMATION: Duration = Duration::from_millis(600);
/// How long an app may take to come to the front, and its zoom-in (a tap during it is lost)
const LAUNCH_WAIT: Duration = Duration::from_secs(8);
const LAUNCH_SETTLE: Duration = Duration::from_millis(800);
/// How long a killed app's processes may take to be gone
const TERMINATE_WAIT: Duration = Duration::from_secs(2);
/// After Cmd-V: how long for the text to show in the field, answering the paste prompt meanwhile
const PASTE_WAIT: Duration = Duration::from_secs(5);
/// A field emptied by select all and Delete reads as empty within this
const CLEAR_WAIT: Duration = Duration::from_millis(1500);
/// After Cmd-V, only SpringBoard is looked at for the paste prompt this long (an app pasting into a web page
/// doesn't answer reads until the prompt is answered)
const PROMPT_GRACE: Duration = Duration::from_millis(2500);
/// After the prompt was answered, at least this long for the text to show
const PASTE_AFTER_ANSWER: Duration = Duration::from_millis(2500);
/// The prompt takes taps only about a second after it can be read
const PROMPT_SHOWN: Duration = Duration::from_millis(800);

/// What `iphone_tap_element` taps
pub(crate) struct TapTarget<'a> {
    pub text: &'a str,
    pub index: usize,
    pub max_age: Duration,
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
                ictl_rt::time::sleep(MULTI_TAP_GAP).await;
            }
            self.hid_do(rot, move |h| Box::pin(h.tap(x, y))).await?;
        }
        let times = if count > 1 { ictl_l10n::trf!(",连点 {count} 下", ", {count} times") } else { String::new() };
        let pos = point(x, y);
        Ok(ictl_l10n::trf!("已点击 {pos}{times}", "Tapped {pos}{times}"))
    }

    pub(crate) async fn tap_sequence(&mut self, points: &[(f64, f64)]) -> Result<String> {
        self.ensure_unlocked().await?;
        let rot = self.touch_rotation().await?;
        for (i, &(x, y)) in points.iter().enumerate() {
            if i > 0 {
                ictl_rt::time::sleep(SEQUENCE_GAP).await;
            }
            self.hid_do(rot, move |h| Box::pin(h.tap(x, y))).await?;
        }
        let n = points.len();
        let list = points.iter().map(|(x, y)| point(*x, *y)).collect::<Vec<_>>().join(" ");
        Ok(ictl_l10n::trf!("依次点了 {n} 个点:{list}", "Tapped {n} points: {list}"))
    }

    pub(crate) async fn long_press(&mut self, x: f64, y: f64, seconds: f64) -> Result<String> {
        self.ensure_unlocked().await?;
        let rot = self.touch_rotation().await?;
        self.hid_do(rot, move |h| Box::pin(h.long_press(x, y, seconds))).await?;
        let (px, py, s) = (fmt_g(x), fmt_g(y), fmt_g(seconds));
        Ok(ictl_l10n::trf!("已长按 ({px},{py}) {s} 秒", "Long-pressed ({px},{py}) for {s} s"))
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
            desc = ictl_l10n::trf!("{desc},先按住 {} 秒", "{desc}, held {} s first", fmt_g(hold));
        }
        self.swiped = None;
        let note = if watched {
            String::new()
        } else {
            let vertical = (to.1 - from.1).abs() >= (to.0 - from.0).abs();
            Box::pin(self.scrolled(vertical)).await
        };
        Ok(ictl_l10n::trf!("已滑动 {desc}{note}", "Swiped {desc}{note}"))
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
            return Err(Response::error(ictl_l10n::tr!(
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
                return Err(Response::error(ictl_l10n::trf!("HID 命令失败: {e}", "HID command failed: {e}")));
            }
        }
        Ok(())
    }

    // --------------------------------------------------------------------------------------- tapping by text

    /// One slow search swipe, then a fresh tree (the read that saw the list stop, if any). `x`: where to swipe
    /// across (an iPad's sidebar), the middle if not given
    async fn search_scroll(&mut self, down: bool, x: Option<f64>) -> Result<Tree> {
        let screen = self.screen_now().await.map_err(Error::preflight)?;
        let (mut from, mut to) = search::search_stroke(screen.width, screen.height, down);
        if let Some(x) = x {
            (from.0, to.0) = (x, x);
        }
        Box::pin(self.swipe(from, to, SEARCH_SWIPE_SECONDS, 0.0, false)).await?;
        if let Some(s) = self.swiped.take().filter(|s| s.still && s.at.elapsed() < SWIPED_TREE_FRESH)
            && let Ok(tree) = self.with_overlays(s.read).await
        {
            self.cache = Some((Instant::now(), tree.clone()));
            self.look.seen.saw_tree(&tree);
            return Ok(tree);
        }
        self.tree(Duration::ZERO).await
    }

    /// Read again until the match to tap stays put (a list still easing out moves it), at most [`TARGET_REST_MAX`]
    async fn target_at_rest(&mut self, mut tree: Tree, sel: elements::Selector<'_>, index: usize) -> Tree {
        let t0 = Instant::now();
        while t0.elapsed() < TARGET_REST_MAX {
            let Some(was) = search::target_place(&tree, sel, index) else { break };
            ictl_rt::time::sleep(TARGET_REST_GAP).await;
            let Ok(next) = self.tree(Duration::ZERO).await else { break };
            let still = search::target_place(&next, sel, index) == Some(was);
            tree = next;
            if still {
                break;
            }
        }
        tree
    }

    /// Taps the `index`th element matching; scrolls to find it when asked. The bool: nothing was tapped
    pub(crate) async fn tap_element(&mut self, target: TapTarget<'_>) -> Result<(String, bool)> {
        let TapTarget { text, index, max_age, scroll, selector } = target;
        if !self.core.enabled {
            self.ensure_unlocked().await?;
        }
        let sel = observe::ui_selector(text, selector);
        let target_desc = observe::describe_selector(text, selector);
        let mut tree;
        let (mut scrolled, mut back, mut at_end) = (0, 0, false);
        if self.core.enabled {
            if let Some(s) = scroll {
                let report = crate::execution::find(self, text, selector, index, s).await?;
                tree = report.page.tree;
                scrolled = report.scrolls;
                back = report.back;
                at_end = report.at_end;
            } else {
                tree = crate::execution::target_tree(self).await?;
            }
        } else {
            tree = self.tree(max_age).await.map_err(Error::preflight)?;
            if let Some(s) = scroll {
                let failed_scroll = |e: Error, completed: u32| {
                    let message = ictl_l10n::trf!(
                        "查找目标时滚动失败（此前已完成 {completed} 次滑动），尚未点击目标；请查看屏幕：{e}",
                        "Scroll search failed after {completed} completed swipes; the target was not tapped. Inspect the screen: {e}"
                    );
                    e.with_message(message)
                };
                let mut partial_at = None;
                loop {
                    self.input.check()?;
                    if search::reachable_exact(&tree, sel, index) {
                        break;
                    }
                    if partial_at.is_none() && search::reachable(&tree, sel, index) {
                        partial_at = Some(scrolled);
                    }
                    if at_end || scrolled >= s.max {
                        break;
                    }
                    let next =
                        Box::pin(self.search_scroll(s.down, None)).await.map_err(|e| failed_scroll(e, scrolled))?;
                    scrolled += 1;
                    at_end = scroll::unchanged_viewport(&tree, &next);
                    tree = next;
                }
                // only one that contains it, scrolled past: back to where it was seen
                if !search::reachable_exact(&tree, sel, index)
                    && !search::reachable(&tree, sel, index)
                    && let Some(k) = partial_at
                {
                    while back <= scrolled - k && !search::reachable(&tree, sel, index) {
                        tree = Box::pin(self.search_scroll(!s.down, None))
                            .await
                            .map_err(|e| failed_scroll(e, scrolled + back))?;
                        back += 1;
                    }
                }
            }
        }
        if !self.core.enabled && scrolled + back > 0 {
            tree = self.target_at_rest(tree, sel, index).await;
        }
        let searched = match (scrolled, at_end, back) {
            (0, ..) => String::new(),
            (n, _, b @ 1..) => ictl_l10n::trf!(
                "(滑了 {n} 次没有文字完全相同的,又往回滑了 {b} 次)",
                " (scrolled {n} times without an exact match, then {b} back)"
            ),
            (n, true, 0) => ictl_l10n::trf!("(滑了 {n} 次,已到尽头)", " (scrolled {n} times, reached the end)"),
            (n, false, 0) => ictl_l10n::trf!("(滑了 {n} 次)", " (scrolled {n} times)"),
        };
        let partial_only = scroll.is_some()
            && sel.mode == elements::MatchMode::Auto
            && !text.is_empty()
            && !search::reachable_exact(&tree, sel, index);
        // the tree just read is the screen before the tap
        self.look.before_action = Some(std::mem::take(&mut self.look.seen));
        let matches = if self.core.enabled {
            crate::execution::ranked_elements(&tree, text, selector).map_err(Error::preflight)?
        } else {
            elements::find_matching(&tree.elements, sel)
        };
        if matches.is_empty() {
            let limited = observe::snapshot_note(None, &tree);
            let hint = if scroll.is_some() {
                ""
            } else {
                ictl_l10n::tr!(
                    ";可能在屏幕外,可带 scroll 边滑边找",
                    "; it may be off screen: pass scroll to look further"
                )
            };
            let text = if selector.is_empty() {
                ictl_l10n::trf!(
                    "没找到包含 \"{text}\" 的元素{searched},先用 iphone_list_elements 或截图看看屏幕{limited}{hint}",
                    "Not found: no element contains \"{text}\"{searched}; look at the screen with iphone_list_elements or a screenshot first{limited}{hint}",
                )
            } else {
                ictl_l10n::trf!(
                    "没找到匹配 {target_desc} 的元素{searched},先用 iphone_list_elements 或截图看看屏幕{limited}{hint}",
                    "Not found: no element matches {target_desc}{searched}; look at the screen with iphone_list_elements or a screenshot first{limited}{hint}",
                )
            };
            return Ok((text, true));
        }
        if index >= matches.len() {
            let list: Vec<_> = matches.iter().map(|e| e.describe()).collect();
            return Ok((
                ictl_l10n::trf!(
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
                ictl_l10n::trf!(
                    ";它的中心被「{by}」盖住,改点没被盖住的 ({},{})",
                    "; its center is covered by “{by}”, tapped an uncovered part at ({},{}) instead",
                    fmt_g(at.0),
                    fmt_g(at.1)
                ),
            ),
            TapPoint::Covered { by } => {
                return Ok((
                    ictl_l10n::trf!(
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
            ictl_l10n::trf!("(共匹配 {n} 个,点的是第 {index} 个)", " ({n} matches, tapped number {index})")
        } else {
            String::new()
        };
        let found = match (scrolled, partial_only) {
            (0, false) => String::new(),
            (0, true) => {
                ictl_l10n::tr!("(没有文字完全相同的,点的是包含它的)", " (no exact match, tapped one that contains it)")
                    .to_owned()
            }
            (_, true) => ictl_l10n::trf!(
                "{searched}(没有文字完全相同的,点的是包含它的)",
                "{searched} (no exact match, tapped one that contains it)"
            ),
            (n, false) => ictl_l10n::trf!("(滑了 {n} 次后找到)", " (found after {n} scrolls)"),
        };
        Ok((ictl_l10n::trf!("已点击 {described}{found}{note}{moved}", "Tapped {described}{found}{note}{moved}"), false))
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
            self.touch_rotation().await.ok().map(ictl_device::Rotation::is_landscape)
        } else {
            None
        };
        search::target_drift(tree.screen, (x, y), landscape, tree.app_pid, pid).map(search::TargetDrift::message)
    }

    // ------------------------------------------------------------------------------------------------ typing

    /// Typing: all text is pasted (HID keys go through the hardware keyboard's input source, which composed «wifi»
    /// as pinyin), the paste prompt answered, the field read back before the pasteboard is put back and Return
    /// pressed
    pub(crate) async fn type_text(
        &mut self,
        text: &str,
        submit: bool,
        field_verified: &mut Option<bool>,
    ) -> Result<String> {
        self.ensure_unlocked().await?;
        let n = text.chars().count();
        let before = self.ax_snapshot(AX_WAIT, false).await.map_err(Error::preflight)?;
        if !text::keyboard_up(&self.snapshot_tree(&before).await.map_err(Error::preflight)?) {
            return Err(Error::preflight(ictl_l10n::tr!(
                "屏幕上没有键盘(没有输入框获得焦点),什么都没输;先点一下输入框,截图确认键盘出来了再输入",
                "No keyboard on screen (no text field has focus), nothing typed; tap a text field first and check with a screenshot that the keyboard is up"
            )));
        }
        let old = text::focused_text_field(&before).and_then(|f| Some((f.object?, text::shown_text(f).to_owned())));
        let mut note = String::new();
        if !text.is_empty() {
            let target = PasteTarget::Append(old.as_ref().map(|(o, s)| (*o, s.as_str())));
            let (typed, prompt) = self.paste(text, &before, target).await?;
            if prompt {
                note += ictl_l10n::tr!("(已替你点了「允许粘贴」)", " (“Allow Paste” was tapped for you)");
            }
            match typed {
                Pasted::Typed => *field_verified = Some(true),
                Pasted::Trimmed | Pasted::Unreadable => {
                    note += ictl_l10n::tr!(
                        "(无法核对输入框内容，请查看屏幕确认)",
                        " (field contents could not be verified; inspect the screen)"
                    )
                }
                Pasted::Unchanged => {
                    note += ictl_l10n::tr!(
                        "(输入框里原来就是这段文字,粘贴后看不出变化,截图确认)",
                        " (the field already held this text, so the paste shows no change; check with a screenshot)"
                    )
                }
                Pasted::Missing => {
                    return Err(Error::readback(ictl_l10n::trf!(
                        "粘贴了 {n} 个字符,但 {} 秒内输入框里没有这段文字{};截图看看:输入框可能没有焦点,或 App 不接受粘贴",
                        "Pasted {n} characters, but the field didn't show the text within {} s{}; take a screenshot: the field may not have focus, or the app doesn't take pastes",
                        PASTE_WAIT.as_secs(),
                        if submit { ictl_l10n::tr!(",没有按回车", ", Return not pressed") } else { "" }
                    )));
                }
            }
        }
        if submit {
            let rot = self.touch_rotation().await.unwrap_or_default();
            self.hid_do(rot, |h| Box::pin(h.type_ascii("\n"))).await.map_err(|e| {
                if text.is_empty() {
                    return e;
                }
                Error::action(
                    Delivery::Sent,
                    FailureStage::Send,
                    ictl_l10n::trf!("文字已输入{note},按回车失败:{e}", "Text typed{note}, pressing Return failed: {e}"),
                )
            })?;
        }
        Ok(ictl_l10n::trf!(
            "已输入 {n} 个字符{note}{}",
            "Typed {n} characters{note}{}",
            if submit { ictl_l10n::tr!(",并按了回车", " and pressed Return") } else { "" }
        ))
    }

    /// Replaces the focused field's text, verified in full before Return
    pub(crate) async fn replace_text(&mut self, text: &str, submit: bool) -> Result<(String, Delivery)> {
        self.ensure_unlocked().await?;
        let before = self.ax_snapshot(AX_WAIT, false).await.map_err(Error::preflight)?;
        if !text::keyboard_up(&self.snapshot_tree(&before).await.map_err(Error::preflight)?) {
            return Err(Error::preflight(ictl_l10n::tr!(
                "屏幕上没有键盘，先点一下要替换的输入框",
                "No keyboard on screen; tap the field you want to replace first"
            )));
        }
        let (target, old) = text::focused_text_field(&before)
            .and_then(|f| Some((f.object?, text::shown_text(f).to_owned())))
            .ok_or_else(|| {
                Error::preflight(ictl_l10n::tr!(
                    "无法确认当前聚焦的是可读的普通输入框，没有替换文字",
                    "Couldn't identify a readable focused text field; no text was replaced"
                ))
            })?;
        let rot = self.touch_rotation().await.unwrap_or_default();
        if old != text {
            let result = async {
                self.hid_do(rot, |h| Box::pin(h.select_all())).await?;
                let seen = if text.is_empty() {
                    self.hid_do(rot, |h| Box::pin(h.delete_backward())).await?;
                    self.field_emptied(target).await.map_err(Error::readback)?
                } else {
                    self.paste(text, &before, PasteTarget::Replace(target)).await?.0
                };
                if seen != Pasted::Typed {
                    return Err(Error::readback(ictl_l10n::tr!(
                        "替换后无法核对输入框全文，未按回车；请查看手机界面",
                        "Couldn't verify the full field value after the replacement; Return was not pressed"
                    )));
                }
                Ok(())
            }
            .await;
            if let Err(err) = result {
                if let Err(cause) = self.collapse_selection(target).await {
                    let message = ictl_l10n::trf!(
                        "{err}（无法收起原输入框的选区，请在重试前查看屏幕：{cause}）",
                        "{err} (couldn't collapse the original selection; inspect the screen before retrying: {cause})"
                    );
                    return Err(err.with_message(message));
                }
                return Err(err);
            }
        }
        if submit {
            self.hid_do(rot, |h| Box::pin(h.type_ascii("\n")))
                .await
                .map_err(|e| if old == text { e } else { Error::action(Delivery::Sent, FailureStage::Send, e) })?;
        }
        let delivery = if old != text || submit { Delivery::Sent } else { Delivery::NotSent };
        Ok((text::replaced(text, submit), delivery))
    }

    async fn field_emptied(&mut self, target: ictl_ax::ObjectRef) -> Result<Pasted> {
        let deadline = Instant::now() + CLEAR_WAIT;
        loop {
            let screen = self.ax_snapshot(AX_WAIT, false).await?;
            let seen = text::replacement_seen(&screen, target, "");
            if seen == Pasted::Typed || Instant::now() >= deadline {
                return Ok(seen);
            }
            ictl_rt::time::sleep(Duration::from_millis(150)).await;
        }
    }

    async fn collapse_selection(&mut self, target: ictl_ax::ObjectRef) -> Result<()> {
        let screen = self.ax_snapshot(AX_WAIT, true).await?;
        if text::focused_text_field(&screen).and_then(|f| f.object) != Some(target)
            || self.snapshot_tree(&screen).await?.alert().is_some()
        {
            return Err(ictl_l10n::tr!("输入焦点已改变或被弹窗遮挡", "Focus changed or an alert is in front").into());
        }
        let rot = self.touch_rotation().await.unwrap_or_default();
        self.hid_do(rot, |h| Box::pin(h.collapse_selection())).await
    }

    /// Puts `text` on the pasteboard, presses Cmd-V, answers the paste prompt, and reads the field until it shows the
    /// edit; then puts the pasteboard back. What the field shows, and whether the prompt was answered
    async fn paste(&mut self, text: &str, before: &AxScreen, target: PasteTarget<'_>) -> Result<(Pasted, bool)> {
        self.hid().await.map_err(|e| Error::action(Delivery::NotSent, FailureStage::Connect, e))?;
        let input = self.input.clone();
        input.check()?;
        let r = Box::pin(self.tunnel.as_mut().expect("hid() opened it").paste_text_with_check(text, || {
            input.before_send().map_err(|e| DeviceError::PasteNotSent(e.message.into()))
        }))
        .await;
        self.hid_used = Some(Instant::now());
        let pending = match r {
            Ok(p) => {
                self.input.sent();
                p
            }
            Err(e @ (DeviceError::InvalidInput(_) | DeviceError::PasteNotSent(_))) => return Err(Error::preflight(e)),
            Err(e) => {
                self.drop_tunnel().await;
                return Err(Error::action(
                    Delivery::Unknown,
                    FailureStage::Send,
                    ictl_l10n::trf!("粘贴失败:{e}", "Paste failed: {e}"),
                ));
            }
        };
        let result = self.answer_paste(text, before, target).await;
        if let Some(p) = pending
            && let Some(t) = self.tunnel.as_mut()
        {
            let r = Box::pin(t.restore_pasteboard(p)).await;
            tracing::debug!(
                event = "pasteboard_restore",
                restored = matches!(r, ictl_device::ClipboardRestore::Restored)
            );
        }
        result
    }

    async fn answer_paste(&mut self, text: &str, before: &AxScreen, target: PasteTarget<'_>) -> Result<(Pasted, bool)> {
        let pasted = Instant::now();
        let mut deadline = pasted + PASTE_WAIT;
        let mut answered: Option<Instant> = None;
        let mut seen_at: Option<Instant> = None;
        let mut renewed = false;
        let typed = loop {
            self.input.check()?;
            let late = Instant::now() >= deadline;
            let mut prompt = match self.paste_prompt(before).await {
                Ok(p) => p,
                Err(e) => {
                    if !self.unstick_while_pasting(&mut renewed, &e).await && late {
                        return Err(Error::readback(e));
                    }
                    continue;
                }
            };
            if prompt.is_none() && answered.is_none() && pasted.elapsed() < PROMPT_GRACE && !late {
                ictl_rt::time::sleep(Duration::from_millis(150)).await;
                continue;
            }
            let mut screen = None;
            if prompt.is_none() {
                match self.ax_snapshot_with(AX_WAIT, true, false).await {
                    Ok(s) => {
                        let tree = self.snapshot_tree(&s).await.map_err(Error::readback)?;
                        prompt = text::paste_allow(&tree);
                        screen = Some(s);
                    }
                    Err(e) => {
                        if !self.unstick_while_pasting(&mut renewed, &e.message).await && late {
                            return Err(Error::readback(e));
                        }
                        continue;
                    }
                }
            }
            if prompt.is_some() && seen_at.get_or_insert_with(Instant::now).elapsed() < PROMPT_SHOWN && !late {
                ictl_rt::time::sleep(Duration::from_millis(150)).await;
                continue;
            }
            if let Some((x, y)) = prompt {
                let rot = self.touch_rotation().await.unwrap_or_default();
                self.hid_do(rot, move |h| Box::pin(h.tap(x, y)))
                    .await
                    .map_err(|e| Error::action(Delivery::Sent, FailureStage::Send, e))?;
                answered = Some(Instant::now());
                let latest = pasted + PASTE_WAIT + PASTE_AFTER_ANSWER;
                deadline = deadline.max((Instant::now() + PASTE_AFTER_ANSWER).min(latest));
                ictl_rt::time::sleep(Duration::from_millis(300)).await;
                if Instant::now() >= deadline {
                    break Pasted::Missing;
                }
                continue;
            }
            let Some(screen) = screen else { continue };
            let focused = text::focused_text_field(&screen);
            let seen = match target {
                PasteTarget::Append(Some((_, old))) if renewed => {
                    text::paste_seen(focused.map(text::shown_text), old, text)
                }
                PasteTarget::Append(Some((object, old))) => text::append_seen(focused, object, old, text),
                PasteTarget::Append(None) => Pasted::Unreadable,
                PasteTarget::Replace(_) if renewed => {
                    if focused.is_some_and(|f| text::shown_text(f) == text) {
                        Pasted::Typed
                    } else {
                        Pasted::Missing
                    }
                }
                PasteTarget::Replace(object) => text::replacement_seen(&screen, object, text),
            };
            if let Some(done) = text::paste_outcome(seen, answered.map(|t| t.elapsed()), Instant::now() >= deadline) {
                break done;
            }
            ictl_rt::time::sleep(Duration::from_millis(250)).await;
        };
        Ok((typed, answered.is_some()))
    }

    /// The paste prompt's "Allow Paste" without reading the app pasted into (it may wait for the answer). `Err`:
    /// remoteAXService didn't answer
    async fn paste_prompt(&mut self, before: &AxScreen) -> std::result::Result<Option<(f64, f64)>, String> {
        let Some(t) = self.tunnel.as_mut() else { return Ok(None) };
        let s = match t.ax_frontmost_pid(Duration::from_secs(1)).await {
            Ok(pid) if pid != before.app_pid => {
                self.ax_snapshot_with(AX_WAIT, false, false).await.map_err(|e| e.message)?
            }
            Ok(_) => {
                let mut s = before.clone();
                let (overlays, cutoff) = t.ax_overlays_report(before.app_pid).await;
                s.overlays = overlays;
                s.overlays_complete = cutoff.is_none();
                s.overlays_cutoff = cutoff;
                s
            }
            Err(e @ (DeviceError::AxUnanswered(_) | DeviceError::Timeout(_))) => {
                t.close_ax().await;
                return Err(e.to_string());
            }
            Err(e) => {
                tracing::debug!("paste prompt: the app in front: {e}");
                return Ok(None);
            }
        };
        Ok(self.snapshot_tree(&s).await.ok().as_ref().and_then(text::paste_allow))
    }

    /// remoteAXService stopped answering after a paste: axauditd restarted once (its elements then get new
    /// references, so the field is known as the focused one: `renewed`)
    async fn unstick_while_pasting(&mut self, renewed: &mut bool, why: &str) -> bool {
        tracing::debug!("reading the screen after pasting: {why}");
        if *renewed {
            return false;
        }
        *renewed = self.restart_stuck_ax(why).await;
        *renewed
    }

    // ------------------------------------------------------------------------------------------------ buttons

    /// The bool: the text reports a system alert
    pub(crate) async fn press_button(&mut self, button: &str, watched: bool) -> Result<(String, bool)> {
        let b = Button::parse(button).ok_or(ictl_l10n::tr!(
            "button 只能是 home / volume_up / volume_down / lock",
            "button must be home / volume_up / volume_down / lock"
        ))?;
        match b {
            Button::Lock => {
                // already locked: pressing again would light the screen
                if !self.locked().await.unwrap_or(false) {
                    self.hid_do(ictl_device::Rotation::Portrait, |h| Box::pin(h.press(Button::Lock))).await?;
                    self.unlocked_at = None;
                }
                Ok((ictl_l10n::tr!("已锁屏", "Locked").into(), false))
            }
            Button::Home => {
                self.ensure_unlocked().await?;
                Box::pin(self.home(watched)).await
            }
            Button::VolumeUp | Button::VolumeDown => {
                self.ensure_unlocked().await?;
                self.hid_do(ictl_device::Rotation::Portrait, move |h| Box::pin(h.press(b))).await?;
                Ok((ictl_l10n::trf!("已按 {button}", "Pressed {button}"), false))
            }
        }
    }

    /// Home: not pressed under a system alert (it would do nothing), confirmed by the home screen coming to the
    /// front; when the key does nothing, a swipe up from the bottom edge
    async fn home(&mut self, watched: bool) -> Result<(String, bool)> {
        if !watched && let (_, Some(text)) = self.alert().await? {
            return Ok((
                ictl_l10n::trf!(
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
        self.hid_do(ictl_device::Rotation::Portrait, |h| Box::pin(h.press(Button::Home))).await?;
        if self.reached_home().await {
            if let Some(left) = HOME_ANIMATION.checked_sub(pressed.elapsed()) {
                ictl_rt::time::sleep(left).await;
            }
            return Ok((ictl_l10n::tr!("已按 home", "Pressed home").into(), false));
        }
        let s = self.screen_now().await?;
        let rot = self.touch_rotation().await?;
        let (from, to) = ((s.width / 2.0, s.height - 2.0), (s.width / 2.0, s.height * 0.55));
        self.hid_do(rot, move |h| Box::pin(h.drag(from, to, 0.25))).await?;
        if self.reached_home().await {
            let text = ictl_l10n::tr!(
                "已按 home(Home 键没反应,改为从屏幕底部上滑)",
                "Pressed home (the key did nothing, swiped up from the bottom edge instead)"
            );
            return Ok((text.into(), false));
        }
        if let (_, Some(text)) = self.alert().await? {
            return Ok((
                ictl_l10n::trf!(
                    "{},按 Home 没有生效,先点弹窗上的按钮",
                    "{}, pressing Home had no effect; first tap a button on the alert",
                    blocking(&text)
                ),
                true,
            ));
        }
        let app = self.foreground().await.unwrap_or_default();
        Ok((
            ictl_l10n::trf!(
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
            ictl_rt::time::sleep(Duration::from_millis(150)).await;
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
            ictl_rt::time::sleep(Duration::from_millis(300)).await;
            let s = self.ax_snapshot(AX_WAIT, true).await?;
            let tree = self.snapshot_tree(&s).await?;
            if let Some(a) = tree.alert().filter(|a| !a.label.is_empty()) {
                return Ok(Launch::Blocked(a.label.clone()));
            }
            if self.bundle_of_pid(s.app_pid).await.is_ok_and(|b| b == bundle_id) {
                if let Some(left) = LAUNCH_SETTLE.checked_sub(t0.elapsed()) {
                    ictl_rt::time::sleep(left).await;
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
            Launch::Foreground => ictl_l10n::trf!("已启动 {bid}", "Launched {bid}"),
            Launch::Blocked(text) => ictl_l10n::trf!(
                "已启动 {bid},但{};{TAP_ALERT}",
                "Launched {bid}, but {}; {TAP_ALERT_EN}",
                blocking(&text)
            ),
            Launch::Slow => ictl_l10n::trf!(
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
            return Ok(ictl_l10n::trf!("{bid} 没在运行", "{bid} wasn't running"));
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
            ictl_rt::time::sleep(Duration::from_millis(100)).await;
        }
        Ok(ictl_l10n::trf!("已结束 {bid}", "Terminated {bid}"))
    }

    /// Opens a link (http, https, tel, sms, mailto: checked before) in the app for it
    pub(crate) async fn open_url(&mut self, url: &str) -> Result<(String, bool)> {
        self.ensure_unlocked().await?;
        let mut all = self.list_apps(false).await?;
        all.extend(self.list_apps(true).await?);
        let bid = apps::app_for_url(url, &all).ok_or_else(|| {
            Error::from(ictl_l10n::trf!("手机上没有 App 能打开 {url}", "No app on the phone opens {url}"))
        })?;
        let r = Box::pin(self.launch(&bid, Some(url))).await?;
        let app = match r {
            Launch::Slow => self.foreground().await.unwrap_or_default(),
            _ => bid,
        };
        let blocked = matches!(r, Launch::Blocked(_));
        let text = match r {
            Launch::Foreground => ictl_l10n::trf!("已打开 {url}(前台 {app})", "Opened {url} (foreground {app})"),
            Launch::Blocked(text) => ictl_l10n::trf!(
                "已打开 {url},但{};{TAP_ALERT}",
                "Opened {url}, but {}; {TAP_ALERT_EN}",
                blocking(&text)
            ),
            Launch::Slow => ictl_l10n::trf!(
                "已打开 {url},但 8 秒内没有 App 到前台(前台还是 {app}),先截图确认",
                "Opened {url}, but no app came to the foreground within 8 s (still {app}); check with a screenshot"
            ),
        };
        Ok((text, blocked))
    }

    // --------------------------------------------------------------------------------------- collecting rows

    pub(crate) async fn scroll_collect(&mut self, scan: &ScrollCollect) -> Result<(String, Data)> {
        if self.core.enabled {
            return crate::execution::collect(self, scan).await;
        }
        self.ensure_unlocked().await?;
        if let Some(x) = scan.x {
            let width = self.screen_now().await.map_err(Error::preflight)?.width;
            if x > width {
                return Err(Error::preflight(ictl_l10n::trf!(
                    "x 超出了屏幕宽度（{} 点），什么都没做",
                    "x is past the screen's width ({} points); nothing was done",
                    width
                )));
            }
        }
        let filter = scan.filter.to_lowercase();
        let until = scan.until.to_lowercase();
        let limit = scan.limit;
        let mut tree = self.tree(Duration::ZERO).await?;
        let mut previous: Option<Tree> = None;
        let mut rows = Vec::new();
        let mut lines = Vec::new();
        let mut scrolls = 0;
        loop {
            let page = scroll::visible_page(&tree, scan.down);
            let matched = scroll::visible_match(&page, &until);
            let before = previous.as_ref().map(|t| scroll::visible_page(t, scan.down)).unwrap_or_default();
            for e in scroll::new_rows(&before, &page)
                .into_iter()
                .filter(|e| e.matches_filter(&filter))
                .take(limit - rows.len())
            {
                lines.push(e.describe_text());
                rows.push(ScrollRow {
                    kind: e.kind.clone(),
                    label: e.label.clone(),
                    name: e.name.clone(),
                    value: e.value.clone(),
                });
            }
            let end = previous.as_ref().is_some_and(|p| scroll::unchanged_viewport(p, &tree));
            if let Some(reason) =
                scroll::stop_reason(matched.is_some(), rows.len() == limit, end, scrolls == scan.max_scrolls)
            {
                let why = match reason {
                    ScrollStop::Interrupted => ictl_l10n::tr!("滚动已中断", "collection interrupted"),
                    ScrollStop::Found => ictl_l10n::tr!("找到目标", "found the target"),
                    ScrollStop::End => {
                        ictl_l10n::tr!("滚动后可见内容没有变化", "visible content stayed the same after scrolling")
                    }
                    ScrollStop::Limit => ictl_l10n::tr!("已达到行数上限", "row limit reached"),
                    ScrollStop::MaxScrolls => ictl_l10n::tr!("已达到滚动次数上限", "scroll limit reached"),
                };
                let n = rows.len();
                let mut text = ictl_l10n::trf!(
                    "滑动 {scrolls} 次，收集 {n} 行，{why}",
                    "Scrolled {scrolls} times, collected {n} rows, {why}"
                );
                let matched = matched.and_then(|e| {
                    let point = match tree.tap_point(e) {
                        TapPoint::Center(p) | TapPoint::Moved { at: p, .. } => p,
                        TapPoint::Covered { .. } => return None,
                    };
                    text += &format!("\n{} @({},{})", e.describe_text(), point.0, point.1);
                    let r = e.visible;
                    let element = ictl_protocol::ElementData {
                        x: r.x,
                        y: r.y,
                        width: r.w,
                        height: r.h,
                        ..observe::element_data(e)
                    };
                    Some(Box::new(ScrollMatch { element, point }))
                });
                for line in lines {
                    text.push('\n');
                    text.push_str(&line);
                }
                text += &observe::snapshot_note(None, &tree);
                return Ok((text, Data::ScrollCollection { stop_reason: reason, scrolls, rows, matched }));
            }
            previous = Some(tree);
            tree = Box::pin(self.search_scroll(scan.down, scan.x)).await?;
            scrolls += 1;
        }
    }
}
