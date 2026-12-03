//! Typing through WDA (`/wda/keys`) with the field read back, and replacing a field's text (as the daemon's
//! `tools/input/text.rs` on the WDA route)

use std::time::Duration;

use ictl_protocol::{Delivery, FailureStage};
use ictl_rt::Instant;
use ictl_wda::client::FocusedField;
use ictl_wda::http::Transport;
use ictl_wda::{WdaClient, WdaError};

use super::{WdaExecutor, wda_input};
use crate::error::{Error, Result};
use crate::text::{newly_typed, typed_but_whitespace};

/// No keyboard found: look again for at most this long (a tap on a field right before, the keyboard still sliding in)
const KEYBOARD_WAIT: Duration = Duration::from_millis(1500);
const KEYBOARD_POLL: Duration = Duration::from_millis(300);
/// After a replacement the field is read back this many times, this far apart, until it holds the text
const READBACK_TRIES: u32 = 5;
const READBACK_EVERY: Duration = Duration::from_millis(300);
/// Field types that can be read back (a password field can't)
const REPLACEABLE: [&str; 3] = ["TextField", "SearchField", "TextView"];

impl<T: Transport + Clone + 'static> WdaExecutor<T> {
    /// Types `text` into the focused field with WDA's keys, reads the field back (some apps drop the last characters
    /// while they refresh the field: typed again), and presses Return only once it holds the text
    pub(super) async fn type_text(
        &mut self,
        text: &str,
        submit: bool,
        field_verified: &mut Option<bool>,
    ) -> Result<String> {
        self.ensure_unlocked().await?;
        let n = text.chars().count();
        let w = &mut self.client;
        // `/wda/keys` answers success with no field focused, and nothing was typed: look for a keyboard first
        match keyboard_ready(w).await {
            Ok(true) => {}
            Ok(false) => {
                return Err(Error::preflight(ictl_l10n::tr!(
                    "屏幕上没有键盘(没有输入框获得焦点),什么都没输;先点一下输入框,截图确认键盘出来了再输入",
                    "No keyboard on screen (no text field has focus), nothing typed; tap a text field first and check with a screenshot that the keyboard is up"
                )));
            }
            Err(e @ WdaError::Unavailable(_)) => return Err(wda_input(e)),
            Err(e) => return Err(Error::preflight(e)),
        }
        let mut note = String::new();
        if !text.is_empty() {
            let before = if text.chars().any(|c| !c.is_control()) { readable_focus(w).await } else { None };
            w.keys(text).await.map_err(wda_input)?;
            let field = verify_typed(w, before.as_ref(), text).await;
            *field_verified = Some(matches!(field, Typed::Ok | Typed::Fixed(_)));
            note = match field {
                Typed::Ok => String::new(),
                Typed::Unknown if text.chars().any(|c| !c.is_control()) => ictl_l10n::tr!(
                    "(无法读回输入框，请查看屏幕确认)",
                    " (field contents could not be verified; inspect the screen)"
                )
                .into(),
                Typed::Unknown => String::new(),
                Typed::Fixed(k) => ictl_l10n::trf!(
                    "(第一次有 {k} 个字没输进去,已补上)",
                    " ({k} characters were dropped the first time and typed again)"
                ),
                Typed::FocusChanged => {
                    return Err(Error::readback(ictl_l10n::tr!(
                        "输入后焦点已改变，请查看屏幕确认；未再输入或按回车",
                        "Focus changed after typing. Inspect the screen; no further keys or Return were sent."
                    )));
                }
                Typed::Mismatch(now) => {
                    return Err(Error::readback(ictl_l10n::trf!(
                        "输入了 {n} 个字符,但输入框里现在是「{now}」,和要输入的「{text}」对不上(App 可能吞掉了部分字符){};截图确认后再处理",
                        "Typed {n} characters, but the field now contains “{now}”, which doesn't match “{text}” (the app may have swallowed some characters){}; check with a screenshot before going on",
                        if submit { ictl_l10n::tr!(",没有按回车", ", Return not pressed") } else { "" }
                    )));
                }
            };
        }
        if submit {
            w.keys("\n").await.map_err(|e| {
                if text.is_empty() {
                    return wda_input(e);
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

    /// Replaces the focused field's text: WDA's clear, the new text as keys, the same element read back; Return only
    /// once it holds exactly `text`. Unlike native control (select all, paste over it), the old text is gone once
    /// cleared: a failure after that says so
    pub(super) async fn replace_text(&mut self, text: &str, submit: bool) -> Result<(String, Delivery)> {
        self.ensure_unlocked().await?;
        let w = &mut self.client;
        let untouched = |e: WdaError| match e {
            WdaError::Unavailable(_) => wda_input(e),
            e => Error::preflight(e),
        };
        if !w.keyboard_shown().await.map_err(untouched)? {
            return Err(Error::preflight(ictl_l10n::tr!(
                "屏幕上没有键盘，先点一下要替换的输入框",
                "No keyboard on screen; tap the field you want to replace first"
            )));
        }
        let field = match w.focused_field().await.map_err(untouched)? {
            Some(f) if REPLACEABLE.contains(&f.kind.as_str()) => f,
            Some(f) if f.kind == "SecureTextField" => {
                return Err(Error::preflight(ictl_l10n::tr!(
                    "获得焦点的是密码框，读不出内容、核对不了，没有替换",
                    "The focused field is a password field: it can't be read back, so nothing was replaced"
                )));
            }
            Some(f) => {
                return Err(Error::preflight(ictl_l10n::trf!(
                    "获得焦点的是 {}，不是普通输入框，没有替换",
                    "The focused element is a {}, not a text field; nothing was replaced",
                    f.kind
                )));
            }
            None => {
                return Err(Error::preflight(ictl_l10n::tr!(
                    "无法确认当前聚焦的是可读的普通输入框，没有替换文字",
                    "Couldn't identify a readable focused text field; no text was replaced"
                )));
            }
        };
        let old = w.field_text(&field).await.map_err(untouched)?;
        let mut note = String::new();
        if old != text {
            let gone = ictl_l10n::tr!("原来的文字已经删掉了", "the old text is gone");
            let not_submitted = if submit { ictl_l10n::tr!("，没有按回车", ", Return not pressed") } else { "" };
            if !old.is_empty() {
                w.clear(&field.id).await.map_err(|e| {
                    let message = ictl_l10n::trf!(
                        "清空输入框失败（{e}），原来的文字可能已经删掉了一部分{not_submitted}；截图确认",
                        "Emptying the field failed ({e}); some of the old text may be gone{not_submitted}; check with a screenshot"
                    );
                    match e {
                        WdaError::Unavailable(_) => wda_input(e),
                        e => wda_input(e).with_message(message),
                    }
                })?;
            }
            if !text.is_empty() {
                w.keys(text).await.map_err(|e| {
                    let message = ictl_l10n::trf!(
                        "{gone}，输入新文字失败（{e}）{not_submitted}；截图确认",
                        "{gone}, typing the new text failed ({e}){not_submitted}; check with a screenshot"
                    );
                    if old.is_empty() {
                        wda_input(e).with_message(message)
                    } else {
                        Error::action(Delivery::Unknown, FailureStage::Send, message)
                    }
                })?;
            }
            let unread = |e: WdaError| {
                Error::readback(ictl_l10n::trf!(
                    "{gone}，替换后读不回输入框（{e}）{not_submitted}；截图确认",
                    "{gone}, and the field couldn't be read back after the replacement ({e}){not_submitted}; check with a screenshot"
                ))
            };
            let mut now = String::new();
            for attempt in 0..READBACK_TRIES {
                if attempt > 0 {
                    ictl_rt::time::sleep(READBACK_EVERY).await;
                }
                now = w.field_text(&field).await.map_err(unread)?;
                if now == text {
                    break;
                }
            }
            if now != text
                && let Some(rest) = repairable_suffix(text, &now)
            {
                for c in rest.chars() {
                    w.keys(&c.to_string()).await.map_err(unread)?;
                    ictl_rt::time::sleep(Duration::from_millis(150)).await;
                }
                let k = rest.chars().count();
                note = ictl_l10n::trf!(
                    "（第一次有 {k} 个字没输进去，已补上）",
                    " ({k} characters were dropped the first time and typed again)"
                );
                now = w.field_text(&field).await.map_err(unread)?;
            }
            if now != text {
                return Err(Error::readback(ictl_l10n::trf!(
                    "{gone}，但输入框里现在是「{now}」，和要替换成的「{text}」对不上{not_submitted}；截图确认后再处理",
                    "{gone}, but the field now holds “{now}”, which doesn't match “{text}”{not_submitted}; check with a screenshot before going on"
                )));
            }
        }
        if submit {
            w.keys("\n").await.map_err(|e| {
                let message = ictl_l10n::trf!(
                    "已替换为「{text}」{note}，按回车失败：{e}",
                    "Replaced the field with “{text}”{note}, pressing Return failed: {e}"
                );
                if old == text {
                    wda_input(e).with_message(message)
                } else {
                    Error::action(Delivery::Sent, FailureStage::Send, message)
                }
            })?;
        }
        let delivery = if old != text || submit { Delivery::Sent } else { Delivery::NotSent };
        Ok((replaced(text, submit, &note), delivery))
    }
}

/// What a replacement that went through says
fn replaced(text: &str, submit: bool, note: &str) -> String {
    let n = text.chars().count();
    match (n, submit) {
        (0, true) => ictl_l10n::trf!("已清空输入框{note}，并按了回车", "Emptied the field{note} and pressed Return"),
        (0, false) => ictl_l10n::trf!("已清空输入框{note}", "Emptied the field{note}"),
        (_, true) => ictl_l10n::trf!(
            "已替换为 {n} 个字符{note}，并按了回车",
            "Replaced the field with {n} characters{note} and pressed Return"
        ),
        (_, false) => ictl_l10n::trf!("已替换为 {n} 个字符{note}", "Replaced the field with {n} characters{note}"),
    }
}

/// Can text be typed: a keyboard on screen, or (the keyboard drawn by another process, not found) a text input has
/// focus
async fn keyboard_ready<T: Transport>(w: &mut WdaClient<T>) -> std::result::Result<bool, WdaError> {
    let deadline = Instant::now() + KEYBOARD_WAIT;
    loop {
        if w.keyboard_shown().await? {
            return Ok(true);
        }
        if Instant::now() + KEYBOARD_POLL > deadline {
            break;
        }
        ictl_rt::time::sleep(KEYBOARD_POLL).await;
    }
    w.focused_input().await
}

/// What reading the field back after typing found
#[derive(Debug, PartialEq)]
enum Typed {
    Ok,
    /// Can't be told: no readable field, or the read failed
    Unknown,
    /// The last characters hadn't arrived and were typed again
    Fixed(usize),
    /// Doesn't match: what the field holds now
    Mismatch(String),
    FocusChanged,
}

/// Repair only an observed append of the exact leading characters, stable across two fresh reads
fn missing_suffix<'a>(before: &str, first: &str, second: &str, text: &'a str) -> Option<&'a str> {
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        let strip_spaces = |s: &str| s.split_whitespace().collect::<String>();
        let first = strip_spaces(first);
        let second = strip_spaces(second);
        if first != second {
            return None;
        }
        return repairable_suffix(text, second.strip_prefix(&strip_spaces(before))?);
    }
    if first != second {
        return None;
    }
    repairable_suffix(text, second.strip_prefix(before)?)
}

/// A missing Return or Tab can mean the first one already submitted or moved focus
fn repairable_suffix<'a>(text: &'a str, observed: &str) -> Option<&'a str> {
    if observed.is_empty() || text.chars().any(char::is_control) {
        return None;
    }
    text.strip_prefix(observed).filter(|rest| !rest.is_empty() && !rest.chars().any(char::is_whitespace))
}

/// The focused field before typing: which element it is, and its exact value
struct Focus {
    field: FocusedField,
    value: String,
}

async fn readable_focus<T: Transport>(w: &mut WdaClient<T>) -> Option<Focus> {
    let field = w.focused_field().await.ok()??;
    if !REPLACEABLE.contains(&field.kind.as_str()) {
        return None;
    }
    let value = w.field_text(&field).await.ok()?;
    Some(Focus { field, value })
}

enum Reread {
    Value(String),
    /// Another readable field has focus now
    Moved,
    Unreadable,
}

/// The field [`readable_focus`] found, once more: which element has focus, and its value
async fn reread<T: Transport>(w: &mut WdaClient<T>, f: &Focus) -> Reread {
    match w.active_element().await {
        Ok(Some(id)) if id == f.field.id => {}
        Ok(Some(_)) => {
            return match w.focused_field().await {
                Ok(Some(o)) if REPLACEABLE.contains(&o.kind.as_str()) => Reread::Moved,
                _ => Reread::Unreadable,
            };
        }
        Ok(None) | Err(_) => return Reread::Unreadable,
    }
    w.field_text(&f.field).await.map_or(Reread::Unreadable, Reread::Value)
}

async fn verify_typed<T: Transport>(w: &mut WdaClient<T>, before: Option<&Focus>, text: &str) -> Typed {
    let Some(f) = before else { return Typed::Unknown };
    let before = f.value.as_str();
    let mut reads = Vec::with_capacity(2);
    for attempt in 0..2 {
        if attempt > 0 {
            ictl_rt::time::sleep(Duration::from_millis(300)).await;
        }
        let now = match reread(w, f).await {
            Reread::Value(now) => now,
            Reread::Moved => return Typed::FocusChanged,
            Reread::Unreadable => return Typed::Unknown,
        };
        if newly_typed(before, &now, text) {
            return Typed::Ok;
        }
        if typed_but_whitespace(before, &now, text) {
            return Typed::Unknown;
        }
        // replacing a selection can't be told apart from the text having been there
        if now.contains(text) && (now == before || !now.starts_with(before)) {
            return Typed::Unknown;
        }
        reads.push(now);
    }
    let Some(rest) = missing_suffix(before, &reads[0], &reads[1], text) else {
        return Typed::Mismatch(reads.pop().unwrap_or_default());
    };
    for (i, c) in rest.chars().enumerate() {
        if i > 0 && w.active_element().await.ok().flatten().is_none_or(|id| id != f.field.id) {
            return Typed::FocusChanged;
        }
        if w.keys(&c.to_string()).await.is_err() {
            return Typed::Mismatch(reads.pop().unwrap_or_default());
        }
        ictl_rt::time::sleep(Duration::from_millis(150)).await;
    }
    match reread(w, f).await {
        Reread::Moved => Typed::FocusChanged,
        Reread::Value(now) if newly_typed(before, &now, text) => Typed::Fixed(rest.chars().count()),
        Reread::Value(now) => Typed::Mismatch(now),
        Reread::Unreadable => Typed::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_stable_dropped_ending_is_typed_again() {
        assert_eq!(missing_suffix("abc", "abc故宫", "abc故宫", "故宫博物院"), Some("博物院"));
        assert_eq!(missing_suffix("", "故", "故宫", "故宫博物院"), None);
        assert_eq!(missing_suffix("", "138 0013 8", "13800138", "13800138000"), Some("000"));
        assert_eq!(missing_suffix("", "hi", "hi", "hi\n"), None);
    }
}
