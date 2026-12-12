//! When the screen has settled after an action: the thresholds, the timings and the decisions, and what is said.
//! The reading (WDA's `/source`, the accessibility service, a screenshot, a video frame) is the caller's: it reads,
//! asks here, and reads again or stops.

use std::time::Duration;

use phone_use_runtime::Instant;
use phone_use_ui::Tree;

use crate::imaging;

/// Fewer elements than this: the screen is judged by its picture (a game shows a few status bar elements; an app's
/// page usually dozens)
pub const VISUAL_SETTLE_BELOW: usize = 12;
/// Two fingerprints closer than this on average are still (0–255). A game's background sways by about 1–2, a match
/// animation by tens
pub const VISUAL_STILL: f64 = 3.0;
/// A tile that moved this much while the rest is still: a spinner, a small animation (two unchanged frames: 0). Only
/// said when the picture is mostly blank ([`imaging::mostly_blank`]): a game's or a map's idle animation isn't
pub const LOCAL_MOTION: f64 = 4.0;
/// Elements that moved no more than this many points between two reads haven't moved (the tail of a fling)
pub const STILL_TOLERANCE: i64 = 3;
/// After an action, the screen is first read this long after it started: an app reacts to a tap within about 0.1 s,
/// a page slides in within about 0.35 s (the second read, which confirms, comes about 0.2 s later)
pub const REACT: Duration = Duration::from_millis(300);
/// After a swipe, at most this long for the list to stop (a fling scrolls about 2 s)
pub const SCROLL_SETTLE: Duration = Duration::from_millis(2500);
/// A swipe's read of the stopped list is a starting point for settling this long
pub const SWIPED_TREE_FRESH: Duration = Duration::from_secs(1);
/// After Home, at most this long for the home screen to come to the front (IOHID's Home takes about 1.3–1.5 s on an
/// iPhone 12 mini)
pub const HOME_SETTLE: Duration = Duration::from_secs(2);
/// A frame the settling looked at stands for a screenshot asked this soon after
pub const SETTLED_FRAME_FRESH: Duration = Duration::from_millis(800);
/// Between two reads of the tree through WDA (a read itself takes about 0.2 s)
pub const POLL_GAP: Duration = Duration::from_millis(30);
/// A first read with few elements is read again this long after, to tell a screen whose changes the tree doesn't
/// show from the moment between two pages ([`sparse`])
pub const SPARSE_AGAIN: Duration = Duration::from_millis(300);
/// Between two pictures while settling by the picture (a capture takes about 0.2 s; the gap keeps two frames from
/// falling into the same still moment of a transition)
pub const PICTURE_GAP: Duration = Duration::from_millis(150);
/// Settling by the picture stops when less than this is left: no time for another picture and a gap
const PICTURE_LAST: Duration = Duration::from_millis(300);
/// Settling by the picture after the tree had nothing to say gets at least this long
const PICTURE_AT_LEAST: Duration = Duration::from_millis(600);

/// Too few elements for the tree to tell whether the screen changes (a game, a map): the picture decides
pub fn few_elements(tree: &Tree) -> bool {
    tree.elements.len() < VISUAL_SETTLE_BELOW
}

/// The read after `prev` shows a settled screen: the same elements in about the same places, nothing loading
pub fn tree_still(prev: &Tree, cur: &Tree) -> bool {
    cur.close_to(prev, STILL_TOLERANCE) && !cur.loading
}

/// A second read with few elements, alike the first: a screen whose changes the tree doesn't show (between two pages
/// the tree can be nearly empty for a moment, so one read isn't enough to say)
pub fn sparse(prev: &Tree, cur: &Tree) -> bool {
    few_elements(cur) && cur.close_to(prev, STILL_TOLERANCE)
}

/// The tree settled `t0` ago
pub fn tree_settled(t0: Instant) -> String {
    phone_use_l10n::trf!("界面已稳定({:.1} 秒)", "Screen settled ({:.1} s)", t0.elapsed().as_secs_f64())
}

/// The tree didn't settle within `max`; `last` is the last read
pub fn tree_kept_changing(last: &Tree, max: Duration) -> String {
    if last.loading {
        phone_use_l10n::trf!(
            "{:.1} 秒内页面一直在加载(有加载圈),按最后的状态返回;要等结果出来用 phone_wait_for",
            "The page kept loading for {:.1} s (spinner shown), returning the last state; to wait for the result use phone_wait_for",
            max.as_secs_f64()
        )
    } else {
        phone_use_l10n::trf!(
            "{:.1} 秒内界面一直在变(可能有动画),按最后的状态返回",
            "The screen kept changing for {:.1} s (perhaps an animation), returning the last state",
            max.as_secs_f64()
        )
    }
}

/// How long the picture gets after the tree, started at `t0`, had nothing to say within `max`
pub fn picture_time_left(t0: Instant, max: Duration) -> Duration {
    max.saturating_sub(t0.elapsed()).max(PICTURE_AT_LEAST)
}

/// The list was still moving when the wait after a swipe ([`SCROLL_SETTLE`]) ran out
pub fn still_scrolling() -> String {
    phone_use_l10n::trf!(
        "({:.1} 秒后列表还在动,可能还在滚动)",
        " (the list was still moving after {:.1} s, it may still be scrolling)",
        SCROLL_SETTLE.as_secs_f64()
    )
}

/// Settling by the picture: two fingerprints in a row nearly alike, at most `max` from `t0`. Feed it fingerprints,
/// [`PICTURE_GAP`] apart, until it answers
#[derive(Debug)]
pub struct PictureSettle {
    t0: Instant,
    max: Duration,
    prev: Option<Vec<u8>>,
}

impl PictureSettle {
    pub fn new(t0: Instant, max: Duration) -> Self {
        Self { t0, max, prev: None }
    }

    /// The next fingerprint: what to say when it is done (still, or out of time), none to look again
    pub fn next(&mut self, cur: Vec<u8>) -> Option<String> {
        if let Some(p) = &self.prev {
            let m = imaging::thumb_motion(p, &cur);
            if m.mean < VISUAL_STILL {
                let local = if m.max_tile >= LOCAL_MOTION && imaging::mostly_blank(&cur) {
                    phone_use_l10n::tr!(
                        ";但有一小块还在动(可能是加载圈或小动画),内容可能还没加载完,要等结果用 phone_wait_for 或稍后再截图",
                        "; but a small area is still moving (perhaps a spinner or a small animation), content may still be loading; to wait for a result use phone_wait_for or take a screenshot later"
                    )
                } else {
                    ""
                };
                return Some(phone_use_l10n::trf!(
                    "画面已静止({:.1} 秒){local}",
                    "Picture still ({:.1} s){local}",
                    self.t0.elapsed().as_secs_f64()
                ));
            }
        }
        if (self.t0 + self.max).saturating_duration_since(Instant::now()) < PICTURE_LAST {
            return Some(phone_use_l10n::trf!(
                "{:.1} 秒内画面一直在动,按最后的状态返回",
                "The picture kept moving for {:.1} s, returning the last state",
                self.max.as_secs_f64()
            ));
        }
        self.prev = Some(cur);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::imaging::{THUMB_H, THUMB_W};

    const N: usize = (THUMB_W * THUMB_H) as usize;

    fn en<T>(f: impl FnOnce() -> T) -> T {
        phone_use_l10n::with_lang(phone_use_l10n::Lang::En, f)
    }

    #[test]
    fn a_picture_settles_on_two_alike_fingerprints() {
        let mut s = PictureSettle::new(Instant::now(), Duration::from_secs(5));
        assert_eq!(s.next(vec![0; N]), None, "one picture says nothing");
        assert_eq!(s.next(vec![200; N]), None, "moved");
        let msg = en(|| s.next(vec![201; N])).unwrap();
        assert!(msg.starts_with("Picture still") && !msg.contains("small area"), "{msg}");
    }

    #[test]
    fn a_spinner_on_a_blank_page_is_mentioned() {
        let mut s = PictureSettle::new(Instant::now(), Duration::from_secs(5));
        let page = vec![245u8; N];
        let mut spun = page.clone();
        for y in 0..8 {
            for x in 0..8 {
                spun[y * THUMB_W as usize + x] = 30;
            }
        }
        assert_eq!(s.next(page), None);
        assert!(en(|| s.next(spun)).unwrap().contains("small area is still moving"));
    }

    #[test]
    fn a_picture_that_keeps_moving_runs_out_of_time() {
        let mut s = PictureSettle::new(Instant::now(), Duration::from_millis(200));
        let msg = en(|| s.next(vec![0; N])).unwrap();
        assert_eq!(msg, "The picture kept moving for 0.2 s, returning the last state");
    }

    #[test]
    fn the_picture_gets_at_least_a_moment_after_the_tree() {
        let t0 = Instant::now();
        assert!(picture_time_left(t0, Duration::from_secs(5)) > Duration::from_secs(4));
        assert_eq!(picture_time_left(t0, Duration::ZERO), PICTURE_AT_LEAST);
    }

    #[test]
    fn trees_settle_when_alike_and_not_loading() {
        let screen = phone_use_ui::ScreenSize { width: 390.0, height: 844.0 };
        let at = |y: i64| {
            let rows: String = (0..12)
                .map(|i| format!(r#"<Button label="Row {i}" x="0" y="{}" width="80" height="40"/>"#, y + i * 50))
                .collect();
            phone_use_ui::parse_tree(&rows, screen)
        };
        assert!(!few_elements(&at(0)));
        assert!(tree_still(&at(0), &at(2)), "within the tolerance");
        assert!(!tree_still(&at(0), &at(40)));
        let mut loading = at(0);
        loading.loading = true;
        assert!(!tree_still(&at(0), &loading));
        assert!(en(|| tree_kept_changing(&loading, Duration::from_secs(3))).contains("kept loading for 3.0 s"));
        assert!(en(|| tree_kept_changing(&at(0), Duration::from_secs(3))).contains("kept changing for 3.0 s"));
        let few = phone_use_ui::parse_tree(r#"<Button label="Play" x="0" y="0" width="80" height="40"/>"#, screen);
        assert!(few_elements(&few) && sparse(&few, &few) && !sparse(&at(0), &at(0)));
        assert!(en(still_scrolling).contains("2.5 s"));
    }
}
