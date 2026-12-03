//! Typing through the pasteboard, the pure parts (as the daemon's `tools/native/hid.rs` and `tools/input/text.rs`):
//! whether the field took the text, the paste prompt's "Allow Paste" button, the focused field.

use std::time::Duration;

use ictl_ui::{self as elements, Tree};

/// After the paste prompt was answered, a field that already showed the text and doesn't change for this long took
/// the paste as it was (the pasted text replaced the same text, selected)
pub const PASTE_SAME_SETTLE: Duration = Duration::from_millis(1500);

/// Where a paste goes: after the focused field's text (the field and its text before, when it can be read), or over
/// the whole text of a field, selected
#[derive(Debug, Clone, Copy)]
pub enum PasteTarget<'a> {
    Append(Option<(ictl_ax::ObjectRef, &'a str)>),
    Replace(ictl_ax::ObjectRef),
}

/// What a paste did, as far as the fields show
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pasted {
    /// A field changed and now holds the text
    Typed,
    /// The field shows the text without its surrounding whitespace
    Trimmed,
    /// A field held the text before and still does
    Unchanged,
    /// A password field, or no field that can be read
    Unreadable,
    /// No field holds the text
    Missing,
}

/// Done with this outcome, or look again (None). `answered`: how long ago the paste prompt was answered; `late`: the
/// time for pasting is up
pub fn paste_outcome(seen: Pasted, answered: Option<Duration>, late: bool) -> Option<Pasted> {
    let settled = answered.is_some_and(|t| t >= PASTE_SAME_SETTLE);
    match seen {
        Pasted::Typed | Pasted::Trimmed => Some(seen),
        Pasted::Unchanged | Pasted::Unreadable if settled => Some(seen),
        Pasted::Unchanged if late => Some(Pasted::Missing),
        _ if late => Some(seen),
        _ => None,
    }
}

/// The focused field's value now against before, raw (whitespace kept)
pub fn paste_seen(now: Option<&str>, old: &str, wanted: &str) -> Pasted {
    let Some(now) = now else { return Pasted::Unreadable };
    let shown = bare(wanted);
    if newly_typed(old, now, wanted) {
        Pasted::Typed
    } else if typed_but_whitespace(old, now, wanted) {
        Pasted::Trimmed
    } else if now == old && !shown.is_empty() && bare(old).contains(&shown) {
        Pasted::Unchanged
    } else if !shown.is_empty() && bare(now).contains(&shown) && !now.starts_with(old) {
        Pasted::Unreadable
    } else {
        Pasted::Missing
    }
}

/// [`paste_seen`] for the field that had the focus before (`object`): another field focused now is a miss
pub fn append_seen(field: Option<&ictl_ax::Element>, object: ictl_ax::ObjectRef, old: &str, wanted: &str) -> Pasted {
    match field {
        Some(f) if f.object == Some(object) => paste_seen(Some(shown_text(f)), old, wanted),
        Some(_) => Pasted::Missing,
        None => Pasted::Unreadable,
    }
}

pub fn replacement_seen(screen: &ictl_device::ax::AxScreen, target: ictl_ax::ObjectRef, text: &str) -> Pasted {
    if focused_text_field(screen).is_some_and(|f| f.object == Some(target) && shown_text(f) == text) {
        Pasted::Typed
    } else {
        Pasted::Missing
    }
}

/// `text` was inserted into `before` somewhere, giving `now` (digits compared without the spaces a phone number field
/// puts in)
pub fn newly_typed(before: &str, now: &str, text: &str) -> bool {
    fn inserted(before: &str, now: &str, text: &str) -> bool {
        if text.is_empty() || now.len().checked_sub(before.len()) != Some(text.len()) {
            return false;
        }
        now.match_indices(text)
            .any(|(i, _)| before.get(..i) == Some(&now[..i]) && before.get(i..) == Some(&now[i + text.len()..]))
    }
    if text.bytes().all(|b| b.is_ascii_digit()) {
        let digits = |s: &str| s.split_whitespace().collect::<String>();
        inserted(&digits(before), &digits(now), text)
    } else {
        inserted(before, now, text)
    }
}

/// The text arrived, not the whitespace it was sent with (a single-line field turns a newline into a space)
pub fn typed_but_whitespace(before: &str, now: &str, text: &str) -> bool {
    let text = bare(text);
    !text.is_empty() && newly_typed(&bare(before), &bare(now), &text)
}

/// `s` without its whitespace
pub fn bare(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// What a replacement that went through says
pub fn replaced(text: &str, submit: bool) -> String {
    let n = text.chars().count();
    match (n, submit) {
        (0, true) => ictl_l10n::tr!("已清空输入框，并按了回车", "Emptied the field and pressed Return").into(),
        (0, false) => ictl_l10n::tr!("已清空输入框", "Emptied the field").into(),
        (_, true) => ictl_l10n::trf!(
            "已替换为 {n} 个字符，并按了回车",
            "Replaced the field with {n} characters and pressed Return"
        ),
        (_, false) => ictl_l10n::trf!("已替换为 {n} 个字符", "Replaced the field with {n} characters"),
    }
}

/// The on-screen keyboard is up: a Keyboard element, or its keys
pub fn keyboard_up(tree: &Tree) -> bool {
    tree.elements.iter().any(|e| e.kind == "Keyboard") || tree.elements.iter().filter(|e| e.kind == "Key").count() >= 8
}

/// The paste prompt's "Allow Paste" button, when it is up: by its text in Chinese and English, else by its place (the
/// first of the prompt's two buttons). The prompt is known by the process named in it
pub fn paste_allow(tree: &Tree) -> Option<(f64, f64)> {
    let at = tree.elements.iter().position(|e| e.kind == "Alert")?;
    let alert = &tree.elements[at];
    if !alert.label.contains("dtpasteboardd") {
        return None;
    }
    let r = alert.visible;
    let inside = |e: &&elements::Element| {
        let (x, y) = (e.center.0 as f64, e.center.1 as f64);
        x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h
    };
    let buttons: Vec<_> = tree.elements[at + 1..].iter().filter(|e| e.kind == "Button").filter(inside).collect();
    let named = buttons.iter().find(|e| matches!(e.label.as_str(), "允许粘贴" | "Allow Paste" | "允許貼上"));
    let first = || (buttons.len() == 2).then(|| *buttons.iter().min_by_key(|e| (e.center.1, e.center.0)).unwrap());
    named.copied().or_else(first).map(|e| (e.center.0 as f64, e.center.1 as f64))
}

/// The one focused, enabled, visible, readable text field of the app, from the raw accessibility read
pub fn focused_text_field(screen: &ictl_device::ax::AxScreen) -> Option<&ictl_ax::Element> {
    let mut fields = screen.app.iter().filter(|e| {
        e.focused && matches!(ictl_ax::node::kind(e), "TextField" | "TextView" | "SearchField" | "SecureTextField")
    });
    let f = fields.next()?;
    (fields.next().is_none() && f.enabled && f.visible && ictl_ax::node::kind(f) != "SecureTextField").then_some(f)
}

/// What a field holds: an empty field reads its placeholder as its value
pub fn shown_text(f: &ictl_ax::Element) -> &str {
    if !f.placeholder.is_empty() && f.value == f.placeholder { "" } else { &f.value }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ictl_device::ScreenSize;

    #[test]
    fn readback_requires_new_text_in_the_same_field() {
        assert!(newly_typed("", "130 1234 5678", "13012345678"));
        assert!(!newly_typed("", "helloworld", "hello world"));
        assert!(newly_typed("ab", "a测b", "测"));
        assert!(!newly_typed("abc", "abc", "abc"));
        assert!(!newly_typed("", "故宫博", "故宫博物院"));
        assert_eq!(paste_seen(Some("北京 "), "", "北京\n"), Pasted::Trimmed);
        assert_eq!(paste_seen(Some("hi"), "", "hi"), Pasted::Typed);
        assert_eq!(paste_seen(Some("hi"), "hi", "hi"), Pasted::Unchanged);
        assert_eq!(paste_seen(None, "", "hi"), Pasted::Unreadable);
        assert_eq!(paste_seen(Some(""), "", "hi"), Pasted::Missing);
    }

    #[test]
    fn a_paste_is_waited_for_until_the_prompt_was_answered_or_time_is_up() {
        let s = Some(Duration::from_secs(2));
        assert_eq!(paste_outcome(Pasted::Typed, None, false), Some(Pasted::Typed));
        assert_eq!(paste_outcome(Pasted::Unchanged, None, false), None);
        assert_eq!(paste_outcome(Pasted::Unchanged, s, false), Some(Pasted::Unchanged));
        assert_eq!(paste_outcome(Pasted::Unchanged, None, true), Some(Pasted::Missing));
        assert_eq!(paste_outcome(Pasted::Missing, s, false), None);
        assert_eq!(paste_outcome(Pasted::Missing, None, true), Some(Pasted::Missing));
    }

    #[test]
    fn the_paste_prompt_is_found_by_name_or_place() {
        let screen = ScreenSize { width: 390.0, height: 844.0 };
        let xml = |a: &str, b: &str| {
            format!(
                r#"<XCUIElementTypeApplication type="XCUIElementTypeApplication" x="0" y="0" width="390" height="844"><XCUIElementTypeAlert type="XCUIElementTypeAlert" label="“Notes” would like to paste from “dtpasteboardd”" x="50" y="300" width="290" height="200"><XCUIElementTypeButton type="XCUIElementTypeButton" label="{a}" x="60" y="440" width="130" height="44"/><XCUIElementTypeButton type="XCUIElementTypeButton" label="{b}" x="200" y="440" width="130" height="44"/></XCUIElementTypeAlert></XCUIElementTypeApplication>"#
            )
        };
        let named = elements::parse_tree(&xml("Don't Allow Paste", "Allow Paste"), screen);
        assert_eq!(paste_allow(&named), Some((265.0, 462.0)));
        let other = elements::parse_tree(&xml("Autoriser", "Refuser"), screen);
        assert_eq!(paste_allow(&other), Some((125.0, 462.0)));
        let plain = elements::parse_tree(&xml("OK", "Cancel").replace("dtpasteboardd", "x"), screen);
        assert_eq!(paste_allow(&plain), None);
    }

    #[test]
    fn replacements_say_what_was_done() {
        let en = |t: &str, s| ictl_l10n::with_lang(ictl_l10n::Lang::En, || replaced(t, s));
        assert_eq!(en("", false), "Emptied the field");
        assert_eq!(en("abc", true), "Replaced the field with 3 characters and pressed Return");
    }
}
