//! Whether an action changed the screen: what was looked at before it, compared with the settled screen after, and
//! the same action leaving the screen unchanged again and again.

use std::time::Duration;

use phone_use_runtime::Instant;
use phone_use_ui::Tree;

use crate::imaging;
use crate::settle::{LOCAL_MOTION, STILL_TOLERANCE, VISUAL_STILL};

/// What someone looked at since the last action: the element tree, the picture's fingerprint (taken with a
/// screenshot). When the next action starts it is "the screen before"
#[derive(Debug, Clone, Default)]
pub struct Seen {
    at: Option<Instant>,
    pub tree: Option<Tree>,
    pub thumb: Option<Vec<u8>>,
}

/// A look older than this isn't compared with: the screen may have changed by itself (video, carousel, a message)
const SEEN_FRESH: Duration = Duration::from_secs(120);

impl Seen {
    pub fn saw_tree(&mut self, tree: &Tree) {
        self.at = Some(Instant::now());
        self.tree = Some(tree.clone());
    }

    pub fn saw_thumb(&mut self, thumb: Vec<u8>) {
        self.at = Some(Instant::now());
        self.thumb = Some(thumb);
    }

    /// Takes what was looked at; none when it is too old or nothing was
    pub fn take_fresh(&mut self) -> Option<Seen> {
        let s = std::mem::take(self);
        s.at.is_some_and(|t| t.elapsed() < SEEN_FRESH).then_some(s)
    }
}

/// The screen after an action against the one before
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Changed,
    Same,
    /// Nothing to compare: nothing was looked at before, or a tree on one side and a picture on the other
    Unknown,
}

/// The trees if both are there (texts, values and sizes alike, places within [`STILL_TOLERANCE`]), else the
/// pictures (alike on average and in every tile: a switch flipped hardly moves the average)
pub fn compare(before: &Seen, tree: Option<&Tree>, thumb: Option<&[u8]>) -> Change {
    if let (Some(a), Some(b)) = (&before.tree, tree) {
        return if a.close_to(b, STILL_TOLERANCE) { Change::Same } else { Change::Changed };
    }
    if let (Some(a), Some(b)) = (&before.thumb, thumb) {
        let m = imaging::thumb_motion(a, b);
        return if m.mean < VISUAL_STILL && m.max_tile < LOCAL_MOTION { Change::Same } else { Change::Changed };
    }
    Change::Unknown
}

pub fn change_text(c: Change) -> String {
    match c {
        Change::Changed => phone_use_l10n::tr!(";和操作前相比界面有变化", "; the screen changed since before the action").into(),
        Change::Same => phone_use_l10n::tr!(
            ";但界面和操作前一样:操作可能没生效(点在了空白处、被别的东西挡住,或 App 还没反应过来),先截图看清再决定,不要原样再做一遍",
            "; but the screen is the same as before the action: it may not have taken effect (it hit an empty spot, something covered the target, or the app hasn't reacted yet); take a screenshot before deciding, rather than repeating the same action"
        )
        .into(),
        Change::Unknown => String::new(),
    }
}

/// The same action done again and again, the screen unchanged each time: [`Self::start`] when an action starts,
/// [`Self::settled`] once the screen settled and was compared
#[derive(Debug, Default)]
pub struct Repeats {
    /// The action being done
    acting: Option<String>,
    /// The last action that left the screen unchanged, and how many times in a row it did
    same: Option<(String, u32)>,
}

impl Repeats {
    /// An action starts: another one (other arguments too) counts from scratch
    pub fn start(&mut self, req: &phone_use_protocol::Request) {
        let sig = serde_json::to_string(req).unwrap_or_default();
        if self.same.as_ref().is_some_and(|(s, _)| *s != sig) {
            self.same = None;
        }
        self.acting = Some(sig);
    }

    /// The action is done and compared: the how-manieth time in a row (from 1) it left the screen unchanged; 0 when
    /// it changed it or nothing could be compared
    pub fn settled(&mut self, change: Change) -> u32 {
        let Some(sig) = self.acting.take() else { return 0 };
        match change {
            Change::Same => {
                let n = match &self.same {
                    Some((s, n)) if *s == sig => n + 1,
                    _ => 1,
                };
                self.same = Some((sig, n));
                n
            }
            Change::Changed => {
                self.same = None;
                0
            }
            // nothing compared (nothing looked at before): this one isn't counted, nor does it reset the count
            Change::Unknown => 0,
        }
    }
}

/// The same action left the screen unchanged `n` times (from the second): say it goes round in circles
pub fn repeat_text(n: u32) -> String {
    if n < 2 {
        return String::new();
    }
    phone_use_l10n::trf!(
        ";这已经是连续第 {n} 次原样做这个操作、界面都没变:别再重复了,换个做法(截图看清目标在哪、换个位置或改用按名字点、先关掉挡住的东西),还不行就告诉用户卡在了哪一步",
        "; this exact action has now left the screen unchanged {n} times in a row: stop repeating it and try something else (look at a screenshot to find the target, tap elsewhere or by text, close whatever is in the way), or tell the user where it is stuck"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use phone_use_protocol::Request;
    use phone_use_ui::ScreenSize;

    fn tree(label: &str, y: i64) -> Tree {
        let xml = format!(
            r#"<XCUIElementTypeApplication type="XCUIElementTypeApplication" label="A" x="0" y="0" width="430" height="932"><XCUIElementTypeButton type="XCUIElementTypeButton" label="{label}" x="20" y="{y}" width="100" height="44"/></XCUIElementTypeApplication>"#
        );
        phone_use_ui::parse_tree(&xml, ScreenSize { width: 430.0, height: 932.0 })
    }

    #[test]
    fn screens_are_compared_by_tree_then_picture() {
        let mut before = Seen::default();
        before.saw_tree(&tree("确定", 100));
        assert_eq!(compare(&before, Some(&tree("确定", 102)), None), Change::Same, "moved within the tolerance");
        assert_eq!(compare(&before, Some(&tree("确定", 300)), None), Change::Changed);
        assert_eq!(compare(&before, Some(&tree("取消", 100)), None), Change::Changed);
        // no tree after (a game, a map): the picture, if one was taken before
        assert_eq!(compare(&before, None, Some(&[0u8; 10])), Change::Unknown);
        let n = (imaging::THUMB_W * imaging::THUMB_H) as usize;
        let mut pic = Seen::default();
        pic.saw_thumb(vec![200; n]);
        assert_eq!(compare(&pic, None, Some(&vec![200; n])), Change::Same);
        // one small area changed (a switch flipped): the mean hardly moves, the tile does
        let mut flipped = vec![200u8; n];
        for y in 0..8 {
            for x in 0..8 {
                flipped[y * imaging::THUMB_W as usize + x] = 40;
            }
        }
        assert_eq!(compare(&pic, None, Some(&flipped)), Change::Changed);
        assert_eq!(compare(&Seen::default(), Some(&tree("确定", 100)), None), Change::Unknown);
        assert!(change_text(Change::Unknown).is_empty());
        assert!(pic.take_fresh().is_some() && pic.take_fresh().is_none());
    }

    #[test]
    fn the_same_action_leaving_the_screen_unchanged_is_counted() {
        let tap = |x| Request::Tap { x, y: 640.0, count: 1 };
        let mut r = Repeats::default();
        let mut run = |req: &Request, c| {
            r.start(req);
            r.settled(c)
        };
        assert_eq!(run(&tap(232.0), Change::Same), 1);
        assert_eq!(run(&tap(232.0), Change::Same), 2);
        assert_eq!(run(&tap(232.0), Change::Unknown), 0);
        assert_eq!(run(&tap(232.0), Change::Same), 3);
        // another point is another action
        assert_eq!(run(&tap(100.0), Change::Same), 1);
        assert_eq!(run(&tap(100.0), Change::Changed), 0);
        assert_eq!(run(&tap(100.0), Change::Same), 1);
        // something else in between starts the count again
        assert_eq!(run(&Request::PressButton { button: "home".into() }, Change::Unknown), 0);
        assert_eq!(run(&tap(100.0), Change::Same), 1);
        // a settle without an action counts nothing
        assert_eq!(r.settled(Change::Same), 0);
        assert!(repeat_text(0).is_empty() && repeat_text(1).is_empty());
        assert!(repeat_text(3).contains('3'));
    }
}
