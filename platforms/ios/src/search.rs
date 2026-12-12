//! Tapping by text and scrolling to find it, the pure parts (as the daemon's `tools/input/search.rs`).

use phone_use_ios_device::ScreenSize;
use phone_use_ui::{self as elements, TapPoint, Tree};

/// Found while scrolling: there is a match, and the one to tap isn't wholly covered. An index past the matches
/// counts as found too (scrolling on won't make it mean more)
fn reachable_in(tree: &Tree, matches: &[&elements::Element], index: usize) -> bool {
    match matches.get(index) {
        Some(e) => !matches!(tree.tap_point(e), TapPoint::Covered { .. }),
        None => !matches.is_empty(),
    }
}

/// A search scrolls on past rows that only contain the text, unless `contains` was asked for
pub fn reachable_exact(tree: &Tree, sel: elements::Selector<'_>, index: usize) -> bool {
    let exact = match sel.mode {
        elements::MatchMode::Contains => sel,
        elements::MatchMode::Auto | elements::MatchMode::Exact => {
            elements::Selector { mode: elements::MatchMode::Exact, ..sel }
        }
    };
    reachable_in(tree, &elements::find_matching(&tree.elements, exact), index)
}

/// One search swipe: in the middle of the screen, 35% of its height; `down` looks further down (the finger moves up)
pub fn search_stroke(width: f64, height: f64, down: bool) -> ((f64, f64), (f64, f64)) {
    let x = (width / 2.0).round();
    let (low, high) = ((height * 0.68).round(), (height * 0.33).round());
    if down { ((x, low), (x, high)) } else { ((x, high), (x, low)) }
}

/// Why a tap worked out from an earlier tree was refused right before it was sent
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetDrift {
    OutOfBounds,
    OrientationChanged,
    ForegroundChanged,
}

impl TargetDrift {
    pub fn message(self) -> String {
        match self {
            Self::OutOfBounds => phone_use_l10n::tr!(
                "目标坐标超出了当前屏幕范围,没有点;请重新读界面或截图确认",
                "Target coordinates are outside the screen, not tapped; read the screen or take a screenshot again"
            ),
            Self::OrientationChanged => phone_use_l10n::tr!(
                "点击前屏幕方向刚发生变化,没有点;请重新读界面或截图后再点",
                "The screen orientation changed before tapping, not tapped; read the screen or take a screenshot and try again"
            ),
            Self::ForegroundChanged => phone_use_l10n::tr!(
                "点击前前台 App 刚发生变化,没有点;请先截图或读界面确认当前页面",
                "The foreground app changed before tapping, not tapped; take a screenshot or list elements to inspect the new screen"
            ),
        }
        .to_owned()
    }
}

pub fn target_drift(
    tree_screen: Option<ScreenSize>,
    point: (f64, f64),
    current_landscape: Option<bool>,
    tree_pid: Option<i64>,
    current_pid: Option<i64>,
) -> Option<TargetDrift> {
    if let (Some(expected), Some(actual)) = (tree_pid, current_pid)
        && expected != actual
    {
        return Some(TargetDrift::ForegroundChanged);
    }
    if let Some(screen) = tree_screen {
        if let Some(land) = current_landscape
            && (screen.width - screen.height).abs() > 1.0
            && (screen.width > screen.height) != land
        {
            return Some(TargetDrift::OrientationChanged);
        }
        if !(point.0.is_finite()
            && point.1.is_finite()
            && point.0 >= 0.0
            && point.1 >= 0.0
            && point.0 <= screen.width
            && point.1 <= screen.height)
        {
            return Some(TargetDrift::OutOfBounds);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_scroll_is_a_short_vertical_stroke_in_the_middle() {
        let (from, to) = search_stroke(375.0, 812.0, true);
        assert_eq!((from, to), ((188.0, 552.0), (188.0, 268.0)));
        assert_eq!(search_stroke(375.0, 812.0, false), (to, from));
    }

    #[test]
    fn a_tap_on_a_changed_screen_is_refused() {
        let s = Some(ScreenSize { width: 390.0, height: 844.0 });
        assert_eq!(target_drift(s, (10.0, 10.0), Some(false), Some(1), Some(1)), None);
        assert_eq!(target_drift(s, (10.0, 10.0), None, Some(1), Some(2)), Some(TargetDrift::ForegroundChanged));
        assert_eq!(target_drift(s, (10.0, 10.0), Some(true), None, None), Some(TargetDrift::OrientationChanged));
        assert_eq!(target_drift(s, (400.0, 10.0), None, None, None), Some(TargetDrift::OutOfBounds));
        assert_eq!(target_drift(None, (400.0, 10.0), None, None, None), None);
    }
}
