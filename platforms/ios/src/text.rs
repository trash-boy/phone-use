//! Paste prompt geometry and raw field values used by shared text execution.
use phone_use_execution::{
    context::{ExecutionContext, ExecutionError},
    model::SensitiveValue,
    text::{self, TextField, Unavailable, Verification},
};
use phone_use_ui::{self as elements, Tree};
use std::time::Duration;

/// Evidence for our own paste transaction, measured from the actual input/prompt receipt.
#[derive(Clone, Copy)]
pub(crate) struct PasteReadback {
    pub started: Duration,
    pub answered: Option<Duration>,
}
impl PasteReadback {
    pub fn remaining(&self, now: Duration) -> Duration {
        let end =
            self.answered.map(|at| at + Duration::from_millis(1500)).unwrap_or(self.started + Duration::from_secs(5));
        end.saturating_sub(now)
    }
    pub async fn wait_if_uncertain(
        &self,
        before: Option<&TextField>,
        after: Option<&TextField>,
        cx: &ExecutionContext<'_>,
    ) -> Result<(), ExecutionError> {
        if before.zip(after).is_some_and(|(a, b)| a.identity != b.identity || a.context != b.context) {
            return Ok(());
        }
        let unchanged = before
            .and_then(|f| f.value.as_ref())
            .zip(after.and_then(|f| f.value.as_ref()))
            .is_some_and(|(a, b)| a.expose() == b.expose());
        if after.is_none_or(|f| f.value.is_none()) || unchanged {
            let left = self.remaining(cx.now());
            if !left.is_zero() {
                cx.sleep(left).await?;
            }
        }
        Ok(())
    }
}

pub(crate) fn paste_verification(
    paste: Option<PasteReadback>,
    before: &TextField,
    after: Option<&TextField>,
    input: &str,
    replace: bool,
) -> Verification {
    let result = text::verify_input(before, after, input, replace);
    if replace {
        return result;
    }
    let Some(after) = after else {
        return result;
    };
    if before.identity != after.identity
        || before.context != after.context
        || matches!(result, Verification::Unavailable(Unavailable::Secure))
    {
        return result;
    }
    if let Some((old, now)) = before.value.as_ref().zip(after.value.as_ref()) {
        // An unchanged field without an acknowledged prompt cannot prove our paste happened.
        if !input.trim().is_empty() && old.expose() == now.expose() && now.expose().contains(input.trim()) {
            return if paste.is_some_and(|p| p.answered.is_some()) {
                Verification::Unavailable(Unavailable::Ambiguous)
            } else {
                Verification::Mismatch
            };
        }
        let digits = !input.is_empty() && input.bytes().all(|c| c.is_ascii_digit());
        let normalized = |field: &TextField| TextField {
            value: field
                .value
                .as_ref()
                .map(|v| SensitiveValue::new(v.expose().chars().filter(|c| !c.is_whitespace()).collect())),
            ..field.clone()
        };
        let wanted: String = input.chars().filter(|c| !c.is_whitespace()).collect();
        let formatted = text::verify_input(&normalized(before), Some(&normalized(after)), &wanted, false);
        if digits && formatted == Verification::Verified {
            return formatted;
        }
        if result == Verification::Mismatch && !wanted.is_empty() && formatted == Verification::Verified {
            return Verification::Unavailable(Unavailable::Unreadable);
        }
        if result == Verification::Mismatch
            && !wanted.is_empty()
            && formatted == Verification::Unavailable(Unavailable::Ambiguous)
        {
            return formatted;
        }
    }
    result
}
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
pub fn shown_text(f: &phone_use_ios_ax::Element) -> &str {
    if !f.placeholder.is_empty() && f.value == f.placeholder { "" } else { &f.value }
}
#[cfg(test)]
mod tests {
    use super::*;
    use phone_use_ios_device::ScreenSize;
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
    fn core_the_paste_prompt_is_answered_in_any_language() {
        let button = |label: &str, (x, y, w, h): (i32, i32, i32, i32)| {
            format!(
                r#"<XCUIElementTypeButton type="XCUIElementTypeButton" label="{label}" x="{x}" y="{y}" width="{w}" height="{h}"/>"#
            )
        };
        let xml = |app: &str, buttons: &str| {
            format!(
                r#"<XCUIElementTypeApplication type="XCUIElementTypeApplication" label="Notizen" x="0" y="0" width="430" height="932">{app}<XCUIElementTypeAlert type="XCUIElementTypeAlert" label="„Notizen“ möchte aus „dtpasteboardd“ einsetzen" x="55" y="390" width="320" height="175">{buttons}</XCUIElementTypeAlert></XCUIElementTypeApplication>"#
            )
        };
        let screen = ScreenSize { width: 430.0, height: 932.0 };
        let app = button("Fertig", (340, 60, 80, 40));
        let side = button("Einsetzen erlauben", (71, 501, 140, 49)) + &button("Nicht erlauben", (219, 501, 140, 49));
        assert_eq!(paste_allow(&elements::parse_tree(&xml(&app, &side), screen)), Some((141.0, 526.0)));
        let stacked = button("Einsetzen erlauben", (71, 470, 288, 44)) + &button("Nicht erlauben", (71, 514, 288, 44));
        assert_eq!(paste_allow(&elements::parse_tree(&xml(&app, &stacked), screen)), Some((215.0, 492.0)));
        let three = side.clone() + &button("Mehr", (71, 450, 288, 40));
        assert_eq!(paste_allow(&elements::parse_tree(&xml(&app, &three), screen)), None);
    }

    #[test]
    fn core_the_paste_prompt_is_answered_only_for_our_paste() {
        let xml = |alert: &str| {
            format!(
                r#"<XCUIElementTypeApplication type="XCUIElementTypeApplication" label="备忘录" x="0" y="0" width="430" height="932"><XCUIElementTypeAlert type="XCUIElementTypeAlert" label="{alert}" x="55" y="390" width="320" height="175"><XCUIElementTypeButton type="XCUIElementTypeButton" label="允许粘贴" x="71" y="501" width="140" height="49"/><XCUIElementTypeButton type="XCUIElementTypeButton" label="不允许粘贴" x="219" y="501" width="140" height="49"/></XCUIElementTypeAlert></XCUIElementTypeApplication>"#
            )
        };
        let screen = ScreenSize { width: 430.0, height: 932.0 };
        let ours = elements::parse_tree(&xml("“备忘录”想从“dtpasteboardd”粘贴"), screen);
        assert_eq!(paste_allow(&ours), Some((141.0, 526.0)));
        let other = elements::parse_tree(&xml("“备忘录”想从“微信”粘贴"), screen);
        assert_eq!(paste_allow(&other), None);
    }
}
