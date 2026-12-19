//! Read-only evidence from a fresh, complete calculator hierarchy. The
//! platform verifies visibility and hit testing before handing us controls.
use phone_use_protocol::{CalculatorPanel, ElementData};
use std::cell::RefCell;

tokio::task_local! {
    static PANEL: RefCell<Option<CalculatorPanel>>;
}

pub async fn with_panel<T>(read: impl Future<Output = T>) -> (T, Option<CalculatorPanel>) {
    PANEL
        .scope(RefCell::new(None), async {
            let result = read.await;
            (result, PANEL.with(RefCell::take))
        })
        .await
}

pub(crate) fn requested() -> bool {
    PANEL.try_with(|_| ()).is_ok()
}

pub fn inspect(find: impl FnOnce() -> Option<CalculatorPanel>) {
    let _ = PANEL.try_with(|slot| slot.replace(find()));
}

/// Raster for the Gateway's change detector between two full observations.
/// The browser still guards the unscaled source and the native tree uses the
/// original view. Compute each scale separately for odd screenshot sizes.
pub fn preview_size(width: u32, height: u32) -> Option<(u32, u32)> {
    ((960..=1280).contains(&width.max(height)) && width.min(height) >= 384)
        .then(|| (width.div_ceil(4), height.div_ceil(4)))
}

pub fn key(label: &str) -> Option<char> {
    match label.trim() {
        "AC" | "All Clear" | "全部清除" | "清零" | "全清" => Some('A'),
        "×" | "*" | "乘" | "乘以" | "multiply" | "Multiply" => Some('*'),
        "=" | "等于" | "equals" | "Equals" => Some('='),
        digit if digit.len() == 1 && digit.as_bytes()[0].is_ascii_digit() => digit.chars().next(),
        _ => None,
    }
}

/// Ignore unrelated labels, never infer a display from the text of a key.
/// Include only a single non-interactive arithmetic readout above the keys.
pub fn panel(mut keys: Vec<ElementData>, fields: impl Iterator<Item = ElementData>) -> Option<CalculatorPanel> {
    keys.sort_by_key(|k| key(&k.label));
    if !(12..=13).contains(&keys.len()) {
        return None;
    }
    let labels = keys.iter().map(|k| key(&k.label)).collect::<Option<String>>()?;
    if labels != "*0123456789=" && labels != "*0123456789=A" {
        return None;
    }
    let top = keys.iter().map(|k| k.y).reduce(f64::min)?;
    let mut fields = fields.filter(|e| {
        e.y + e.height <= top
            && e.label.len() <= 48
            && e.label.bytes().any(|b| b.is_ascii_digit())
            && e.label.chars().all(|c| c.is_ascii_digit() || matches!(c, ' ' | ',' | '×' | '*' | '='))
    });
    let display = fields.next()?;
    if fields.next().is_some() {
        return None;
    }
    Some(CalculatorPanel { keys, display })
}
