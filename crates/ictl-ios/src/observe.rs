//! Looking at the screen, the pure parts (as the daemon's `tools/observe.rs` and `tools/native/ax.rs`): matching
//! elements and the texts the agent reads. Comparing the screen before and after an action is [`ictl_look::change`]

use std::time::Duration;

use ictl_protocol::{ElementData, ElementSelector, MatchMode};
use ictl_ui::{self as elements, Tree};

/// The protocol's selector as [`elements::Selector`]
pub fn ui_selector<'a>(text: &'a str, sel: &'a ElementSelector) -> elements::Selector<'a> {
    let mode = match sel.mode {
        MatchMode::Auto => elements::MatchMode::Auto,
        MatchMode::Exact => elements::MatchMode::Exact,
        MatchMode::Contains => elements::MatchMode::Contains,
    };
    elements::Selector { text, kind: sel.kind.as_deref(), id: sel.id.as_deref(), mode }
}

/// What is looked for, for people: `text` alone when nothing else is given
pub fn describe_selector(text: &str, sel: &ElementSelector) -> String {
    if sel.is_empty() {
        return text.to_owned();
    }
    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(format!("\"{text}\""));
    }
    if let Some(kind) = sel.kind.as_deref().filter(|s| !s.is_empty()) {
        parts.push(format!("kind={kind}"));
    }
    if let Some(id) = sel.id.as_deref().filter(|s| !s.is_empty()) {
        parts.push(format!("id=\"{id}\""));
    }
    match sel.mode {
        MatchMode::Auto => {}
        MatchMode::Exact => parts.push("match=exact".to_owned()),
        MatchMode::Contains => parts.push("match=contains".to_owned()),
    }
    parts.join(", ")
}

/// An element as data: the text it shows (its label, else its name, else its value) and its box
pub fn element_data(e: &elements::Element) -> ElementData {
    let text = [&e.label, &e.name, &e.value].into_iter().find(|s| !s.is_empty()).cloned().unwrap_or_default();
    let (w, h) = (e.size.0 as f64, e.size.1 as f64);
    ElementData {
        kind: e.kind.clone(),
        label: text.chars().take(200).collect(),
        x: e.center.0 as f64 - w / 2.0,
        y: e.center.1 as f64 - h / 2.0,
        width: w,
        height: h,
    }
}

/// The element list's text and data ([`ictl_protocol::Request::ListElements`])
pub fn list_elements(tree: &Tree, filter: &str, limit: usize) -> (String, ictl_protocol::Data) {
    let els = &tree.elements;
    let shown: Vec<&elements::Element> =
        if filter.is_empty() { els.iter().collect() } else { elements::filter(els, filter) };
    let lines: Vec<_> = shown.iter().take(limit).map(|e| e.describe()).collect();
    let matched_count = shown.len();
    let truncated = matched_count > limit;
    let data = ictl_protocol::Data::Elements {
        elements: shown.iter().take(limit).map(|e| element_data(e)).collect(),
        matched_count: Some(matched_count),
        truncated: Some(truncated),
        incomplete: tree.incomplete.then_some(true),
        incomplete_reason: tree.incomplete_reason.map(|r| r.as_str().to_owned()),
    };
    let more = if truncated {
        ictl_l10n::trf!(
            "\n……另有 {} 个未列出,可用 filter 缩小范围",
            "\n…{} more not listed, narrow it down with filter",
            shown.len() - limit
        )
    } else {
        String::new()
    };
    let text = if lines.is_empty() { no_elements_text(filter, els.len()) } else { lines.join("\n") };
    (text + &more + &snapshot_note(tree), data)
}

/// The note after a read that stopped early (with its newline); empty otherwise
pub fn snapshot_note(tree: &Tree) -> String {
    incomplete_note(tree).map(|n| format!("\n{n}")).unwrap_or_default()
}

/// No element listed: with a filter, say so, or the agent takes the screen for empty
pub fn no_elements_text(filter: &str, total: usize) -> String {
    if filter.is_empty() || total == 0 {
        ictl_l10n::tr!("没有找到带文字的元素", "No elements with text found").into()
    } else {
        ictl_l10n::trf!(
            "没有找到包含 \"{filter}\" 的元素(屏幕上另有 {total} 个带文字的元素,不带 filter 可全部列出)",
            "No element containing \"{filter}\" ({total} other elements with text on screen; leave out filter to list them all)"
        )
    }
}

/// Why a read of the screen is incomplete, for the agent
pub fn incomplete_note(tree: &Tree) -> Option<String> {
    if !tree.incomplete && tree.incomplete_reason.is_none() {
        return None;
    }
    Some(
        match tree.incomplete_reason {
            Some(elements::IncompleteReason::ElementLimit) => ictl_l10n::tr!(
                "注意：本次读界面触及元素数上限，后面的元素未读全；没找到目标时请截图确认",
                "Note: this screen read hit the element limit, so later elements may be missing; take a screenshot if the target is absent"
            ),
            Some(elements::IncompleteReason::Timeout) => ictl_l10n::tr!(
                "注意：本次读界面超时，只读出了一部分元素；没找到目标时请截图确认",
                "Note: this screen read timed out, so only part of the tree was read; take a screenshot if the target is absent"
            ),
            Some(elements::IncompleteReason::DepthLimit) => ictl_l10n::tr!(
                "注意：界面层级过深，深层元素未读全；没找到目标时请截图确认",
                "Note: the view hierarchy exceeded the depth limit, so nested elements may be missing; take a screenshot if the target is absent"
            ),
            Some(elements::IncompleteReason::Unreadable) => ictl_l10n::tr!(
                "注意：部分界面元素未能读出，元素树可能不完整；没找到目标时请截图确认",
                "Note: some elements could not be read, so the tree may be incomplete; take a screenshot if the target is absent"
            ),
            Some(elements::IncompleteReason::OverlaysIncomplete) => ictl_l10n::tr!(
                "注意：系统浮层（弹窗/横幅）未读全；如界面被弹窗挡住，请截图确认",
                "Note: system overlays (alerts/banners) could not be read in full; take a screenshot if a dialog may be covering the screen"
            ),
            None => ictl_l10n::tr!(
                "注意：本次界面未读全，部分元素可能遗漏；没找到目标时请截图确认",
                "Note: this screen read was incomplete, so some elements may be missing; take a screenshot if the target is absent"
            ),
        }
        .to_owned(),
    )
}

pub const TAP_ALERT: &str = "先用 iphone_tap_element 点弹窗上的按钮";
pub const TAP_ALERT_EN: &str = "first tap a button on the alert with iphone_tap_element";

/// "A system alert is on screen: …" (clients go by [`ictl_protocol::Outcome::alert_reported`])
pub fn blocking(text: &str) -> String {
    ictl_l10n::trf!("屏幕上有系统弹窗「{text}」挡着", "a system alert is on screen: “{text}”")
}

/// What [`ictl_protocol::Request::AlertCheck`] says of an alert
pub fn alert_msg(text: &str) -> String {
    ictl_l10n::trf!(
        "\n注意:{},点击、滑动都会落在弹窗上;{TAP_ALERT}",
        "\nNote: {}, taps and swipes land on the alert; {TAP_ALERT_EN}",
        blocking(text)
    )
}

/// The note when the tree has an alert
pub fn alert_note(tree: &Tree) -> String {
    match tree.alert() {
        Some(a) => {
            let title = [&a.label, &a.name].into_iter().find(|s| !s.is_empty()).cloned().unwrap_or_default();
            ictl_l10n::trf!(
                "\n注意:屏幕上有弹窗「{title}」,先点弹窗上的按钮(见元素列表或截图)",
                "\nNote: an alert “{title}” is on screen; tap a button on it first (see the element list or the screenshot)"
            )
        }
        None => String::new(),
    }
}

// ------------------------------------------------------------------------------------------------ waiting for text

/// The answer once the wait is over, or None to read again
pub fn wait_match(
    tree: &Tree,
    sel: elements::Selector<'_>,
    desc: &str,
    disappeared: bool,
    elapsed: Duration,
) -> Option<String> {
    let matches = elements::find_shown_matching(&tree.elements, sel);
    let elapsed = elapsed.as_secs_f64();
    if disappeared {
        if matches.is_empty() && !tree.incomplete && !tree.elements.is_empty() {
            return Some(ictl_l10n::trf!(
                "已消失「{desc}」({elapsed:.1} 秒)",
                "Disappeared: \"{desc}\" ({elapsed:.1} s)"
            ));
        }
        return None;
    }
    matches
        .first()
        .map(|e| ictl_l10n::trf!("已出现 {}({elapsed:.1} 秒)", "Appeared: {} ({elapsed:.1} s)", e.describe()))
}

/// Why a wait isn't over after the last read, for its timeout to say
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waited {
    NotAppeared,
    Present,
    Unread,
    Covered,
}

impl Waited {
    pub fn after(tree: &Tree, sel: elements::Selector<'_>, disappeared: bool) -> Self {
        if !disappeared {
            Self::NotAppeared
        } else if elements::find_shown_matching(&tree.elements, sel).is_empty() {
            Self::Unread
        } else {
            Self::Present
        }
    }
}

pub fn wait_timeout(text: &str, composite: bool, timeout: Duration, why: Waited) -> String {
    let seconds = timeout.as_secs_f64();
    let target_en = if composite { text.to_owned() } else { format!("\"{text}\"") };
    match why {
        Waited::NotAppeared if composite => ictl_l10n::trf!(
            "{seconds:.0} 秒内没出现匹配 {text} 的元素,截图看看屏幕",
            "No element matching {text} appeared within {seconds:.0} s; take a screenshot to look at the screen"
        ),
        Waited::NotAppeared => ictl_l10n::trf!(
            "{seconds:.0} 秒内没出现包含 \"{text}\" 的元素,截图看看屏幕",
            "No element containing \"{text}\" appeared within {seconds:.0} s; take a screenshot to look at the screen"
        ),
        Waited::Present => ictl_l10n::trf!(
            "{seconds:.1} 秒内「{text}」没消失,截图看看屏幕",
            "{target_en} did not disappear within {seconds:.1} s; take a screenshot"
        ),
        Waited::Unread => ictl_l10n::trf!(
            "{seconds:.1} 秒内无法确认「{text}」已消失:界面没读到或没读全(元素太多、读得太慢),截图看看屏幕",
            "Couldn't confirm within {seconds:.1} s that {target_en} disappeared: the screen wasn't read, or not in full (too many elements, a slow read); take a screenshot"
        ),
        Waited::Covered => ictl_l10n::trf!(
            "{seconds:.1} 秒内无法确认「{text}」已消失:屏幕被通知中心、控制中心或锁屏挡着,或查不到是否锁屏,截图看看屏幕",
            "Couldn't confirm within {seconds:.1} s that {target_en} disappeared: notification center, control center or the lock screen is over the screen, or the lock state couldn't be found out; take a screenshot"
        ),
    }
}

pub fn wait_locked() -> String {
    ictl_l10n::tr!(
        "等待时手机锁屏了,无法确认文字已消失;解锁后再等",
        "The phone locked while waiting, so disappearance can't be confirmed; wait again once it is unlocked"
    )
    .into()
}

/// What is over the screen in a read, for a wait for text to disappear
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cover {
    None,
    Locked,
    Other,
}

pub fn cover(src: &elements::Source, springboard_front: bool, tree: &Tree) -> Cover {
    match elements::cover_sheet(src) {
        elements::CoverSheet::Locked => Cover::Locked,
        elements::CoverSheet::NotificationCenter => Cover::Other,
        elements::CoverSheet::None if springboard_front && !unlocked_springboard(tree) => Cover::Other,
        elements::CoverSheet::None if tree.elements.iter().any(cover_mark) => Cover::Other,
        elements::CoverSheet::None => Cover::None,
    }
}

/// Only the lock screen and notification center show these, whichever process is in front
fn cover_mark(e: &elements::Element) -> bool {
    e.name == "flashlight-orb-button"
        || e.name.starts_with("system-orb-button-")
        || e.name.starts_with("UIA.SleepLockScreen")
}

/// SpringBoard in front, recognisably unlocked: the home screen (app icons) or Spotlight
fn unlocked_springboard(tree: &Tree) -> bool {
    tree.elements.iter().any(|e| e.kind == "Icon" || e.name == "SpotlightSearchField")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ictl_device::ScreenSize;

    const SCREEN: ScreenSize = ScreenSize { width: 390.0, height: 844.0 };

    fn tree(xml: &str) -> Tree {
        elements::parse_tree(xml, SCREEN)
    }

    fn button(label: &str, name: &str, y: i64) -> String {
        format!(
            r#"<XCUIElementTypeButton type="XCUIElementTypeButton" label="{label}" name="{name}" x="20" y="{y}" width="100" height="44"/>"#
        )
    }

    fn app(children: &str) -> String {
        format!(
            r#"<XCUIElementTypeApplication type="XCUIElementTypeApplication" label="A" x="0" y="0" width="390" height="844">{children}</XCUIElementTypeApplication>"#
        )
    }

    #[test]
    fn selectors_match_text_kind_id_and_mode() {
        let t = tree(&app(&(button("Wi-Fi", "wifi", 100) + &button("Wi-Fi Calling", "calling", 200))));
        let sel = |kind: Option<&str>, id: Option<&str>, mode| ElementSelector {
            kind: kind.map(str::to_owned),
            id: id.map(str::to_owned),
            mode,
        };
        let found = |text: &str, s: &ElementSelector| {
            elements::find_matching(&t.elements, ui_selector(text, s))
                .iter()
                .map(|e| e.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(found("Wi-Fi", &ElementSelector::default()), ["wifi"], "auto prefers the exact label");
        assert_eq!(found("wi-fi", &sel(None, None, MatchMode::Contains)), ["wifi", "calling"]);
        assert!(found("Wi", &sel(None, None, MatchMode::Exact)).is_empty());
        assert_eq!(found("", &sel(None, Some("calling"), MatchMode::Auto)), ["calling"]);
        assert_eq!(found("", &sel(Some("button"), None, MatchMode::Auto)).len(), 2);
        assert!(found("Wi-Fi", &sel(Some("TextField"), None, MatchMode::Auto)).is_empty());
        let d = describe_selector("Wi-Fi", &sel(Some("Button"), Some("wifi"), MatchMode::Exact));
        assert_eq!(d, "\"Wi-Fi\", kind=Button, id=\"wifi\", match=exact");
        assert_eq!(describe_selector("Wi-Fi", &ElementSelector::default()), "Wi-Fi");
    }

    #[test]
    fn element_lists_are_limited_and_say_so() {
        let t = tree(&app(&(1..=5).map(|i| button(&format!("Row {i}"), "", i * 60)).collect::<String>()));
        let (text, data) = ictl_l10n::with_lang(ictl_l10n::Lang::En, || list_elements(&t, "", 3));
        assert_eq!(text.lines().count(), 4, "{text}");
        assert!(text.contains("2 more not listed"), "{text}");
        let ictl_protocol::Data::Elements { elements, matched_count, truncated, incomplete, .. } = data else {
            panic!()
        };
        assert_eq!((elements.len(), matched_count, truncated, incomplete), (3, Some(5), Some(true), None));
        assert_eq!(elements[0].label, "Row 1");
        assert_eq!((elements[0].x, elements[0].y, elements[0].width), (20.0, 60.0, 100.0));
        let (none, _) = ictl_l10n::with_lang(ictl_l10n::Lang::En, || list_elements(&t, "nothing", 3));
        assert!(none.contains("5 other elements"), "{none}");
        let mut cut = t.clone();
        cut.incomplete = true;
        cut.incomplete_reason = Some(elements::IncompleteReason::Timeout);
        let (text, data) = ictl_l10n::with_lang(ictl_l10n::Lang::En, || list_elements(&cut, "", 10));
        assert!(text.contains("timed out"), "{text}");
        let ictl_protocol::Data::Elements { incomplete, incomplete_reason, .. } = data else { panic!() };
        assert_eq!((incomplete, incomplete_reason.as_deref()), (Some(true), Some("timeout")));
    }

    #[test]
    fn waits_tell_appeared_gone_and_why_not() {
        let t = tree(&app(&button("Clock", "", 100)));
        let s = |text| ui_selector(text, &DEFAULT_SEL);
        assert!(wait_match(&t, s("Clock"), "Clock", false, Duration::ZERO).is_some());
        assert!(wait_match(&t, s("Clock"), "Clock", true, Duration::ZERO).is_none());
        assert!(wait_match(&t, s("Timer"), "Timer", true, Duration::ZERO).is_some());
        let mut cut = t.clone();
        cut.incomplete = true;
        assert!(wait_match(&cut, s("Timer"), "Timer", true, Duration::ZERO).is_none());
        assert_eq!(Waited::after(&t, s("Clock"), true), Waited::Present);
        assert_eq!(Waited::after(&cut, s("Timer"), true), Waited::Unread);
        let all = [Waited::NotAppeared, Waited::Present, Waited::Unread, Waited::Covered]
            .map(|w| wait_timeout("Clock", false, Duration::from_secs(2), w));
        assert_eq!(all.iter().collect::<std::collections::HashSet<_>>().len(), 4);
    }

    const DEFAULT_SEL: ElementSelector = ElementSelector { kind: None, id: None, mode: MatchMode::Auto };
}
