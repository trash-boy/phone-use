//! Element tapping by name and scroll-to-find helpers.

use super::super::*;

/// 边滑边找时算找到了：有匹配，而且要点的那个没有被整个盖住（停在底部工具栏、悬浮栏下面的还要再滑一下）。
/// index 超出匹配个数也算找到：滑下去不会让序号变得更有意义，交给后面照常报
fn reachable_in(tree: &Tree, matches: &[&elements::Element], index: usize) -> bool {
    match matches.get(index) {
        Some(e) => !matches!(tree.tap_point(e), TapPoint::Covered { .. }),
        None => !matches.is_empty(),
    }
}

/// Preferred scroll-stop match for `sel`: when `mode == Contains` or `text` is empty, any matching element stops
/// scrolling immediately; otherwise require an exact text match first.
pub(in crate::tools) fn reachable_exact_matching(tree: &Tree, sel: elements::Selector<'_>, index: usize) -> bool {
    let exact_sel = match sel.mode {
        elements::MatchMode::Contains => sel,
        elements::MatchMode::Auto | elements::MatchMode::Exact => {
            elements::Selector { mode: elements::MatchMode::Exact, ..sel }
        }
    };
    reachable_in(tree, &elements::find_matching(&tree.elements, exact_sel), index)
}

/// Target specification for [`Daemon::tap_resolved`]
pub(crate) struct TapTarget<'a> {
    pub text: &'a str,
    pub index: usize,
    pub scroll: Option<crate::protocol::ScrollSearch>,
    pub selector: &'a crate::protocol::ElementSelector,
}

pub(crate) struct TapResolution {
    pub tree: Tree,
    pub scrolls: u32,
    pub back: u32,
    pub at_end: bool,
}

impl Daemon {
    pub(crate) async fn tap_resolved(
        &self,
        g: &mut Inner,
        target: TapTarget<'_>,
        resolution: TapResolution,
        may_continue: &mut dyn FnMut() -> bool,
        scope: crate::core::ios::Scope<'_>,
    ) -> crate::error::Result<(String, bool)> {
        let TapTarget { text, index, scroll, selector, .. } = target;
        let sel = ui_selector(text, selector);
        let target_desc = describe_selector(text, selector);
        let TapResolution { tree, scrolls: scrolled, back, at_end } = resolution;
        let searched = match (scrolled, at_end, back) {
            (0, ..) => String::new(),
            (n, _, b @ 1..) => phone_use_l10n::trf!(
                "(滑了 {n} 次没有文字完全相同的,又往回滑了 {b} 次)",
                " (scrolled {n} times without an exact match, then {b} back)"
            ),
            (n, true, 0) => phone_use_l10n::trf!("(滑了 {n} 次,已到尽头)", " (scrolled {n} times, reached the end)"),
            (n, false, 0) => phone_use_l10n::trf!("(滑了 {n} 次)", " (scrolled {n} times)"),
        };
        // 边滑边找了、最后点的却不是文字完全相同的：明说，Agent 看得出这和它要找的不一样
        let partial_only = scroll.is_some()
            && sel.mode == elements::MatchMode::Auto
            && !text.is_empty()
            && !reachable_exact_matching(&tree, sel, index);
        // 点之前刚读的树就是操作前的界面（比操作开始前记下的更新）
        let matches = phone_use_ios::execution::ranked_elements(&tree, text, selector).map_err(Error::preflight)?;
        if matches.is_empty() {
            let limited = self.snapshot_note(g, &tree);
            let hint = if scroll.is_some() {
                String::new()
            } else {
                phone_use_l10n::tr!(
                    ";可能在屏幕外,可带 scroll 边滑边找",
                    "; it may be off screen: pass scroll to look further"
                )
                .to_owned()
            };
            return Ok((
                if selector.is_empty() {
                    phone_use_l10n::trf!(
                        "没找到包含 \"{text}\" 的元素{searched},先用 phone_list_elements 或截图看看屏幕{limited}{hint}",
                        "Not found: no element contains \"{text}\"{searched}; look at the screen with phone_list_elements or a screenshot first{limited}{hint}",
                    )
                } else {
                    phone_use_l10n::trf!(
                        "没找到匹配 {target_desc} 的元素{searched},先用 phone_list_elements 或截图看看屏幕{limited}{hint}",
                        "Not found: no element matches {target_desc}{searched}; look at the screen with phone_list_elements or a screenshot first{limited}{hint}",
                    )
                },
                true,
            ));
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
        // 中心被悬浮栏、键盘、浮层之类盖住时，点上去会落在盖着的东西上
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
        // paused, taken over or left while the tree was read or the list moved: nothing is tapped
        if !may_continue() {
            return Err(Error::preflight(stopped_searching(scrolled + back)));
        }
        if let Some(drift) = self.check_tap_target_context(g, &tree, x, y).await {
            g.elements_cache = None;
            return Ok((drift, true));
        }

        self.ios_core_tap(g, (x, y), scope).await?;

        let note = if matches.len() > 1 {
            phone_use_l10n::trf!(
                "(共匹配 {} 个,点的是第 {index} 个)",
                " ({} matches, tapped number {index})",
                matches.len()
            )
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
            phone_use_l10n::trf!("已点击 {}{found}{note}{moved}", "Tapped {}{found}{note}{moved}", e.describe()),
            false,
        ))
    }

    /// Lightweight TOCTOU check right before tapping an element: verify the tap point stays inside the tree's screen,
    /// the orientation didn't flip, and (under native control) the foreground app PID didn't switch since the tree was
    /// read. Returns a user-facing refusal message if context drifted; silently skips unreadable probes so transient
    /// errors don't break normal taps.
    async fn check_tap_target_context(&self, g: &mut Inner, tree: &Tree, x: f64, y: f64) -> Option<String> {
        let mut current_pid = None;
        let mut current_landscape = None;
        if let Route::Native = self.route(g) {
            if tree.app_pid.is_some()
                && let Some(t) = g.ios.tunnel.as_mut()
                && let Ok(pid) = t.ax_frontmost_pid(Duration::from_millis(500)).await
            {
                current_pid = Some(pid);
            }
            if tree.screen.is_some()
                && let Some(rot) = self.native_rotation(g).await
            {
                current_landscape = Some(rot.is_landscape());
            }
        }
        target_context_drift(tree.screen, (x, y), current_landscape, tree.app_pid, current_pid)
            .map(TargetDrift::message)
    }
}

/// Why a tap derived from an earlier tree was refused right before sending input
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TargetDrift {
    OutOfBounds,
    OrientationChanged,
    ForegroundChanged,
}

impl TargetDrift {
    fn message(self) -> String {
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

pub(super) fn target_context_drift(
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

/// [`Daemon::tap_resolved`] stopped before tapping: the task was paused or taken over, or the caller went away
fn stopped_searching(completed: u32) -> String {
    phone_use_l10n::trf!(
        "点击前被打断（任务暂停、被接管或调用方已离开），此前已完成 {completed} 次滑动，没有点击；请先查看屏幕",
        "Interrupted before tapping (the task was paused or taken over, or the caller went away) after {completed} swipes; nothing was tapped. Look at the screen first"
    )
}
