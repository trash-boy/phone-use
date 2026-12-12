//! The bounds and sanity of a [`Request`]'s fields, in one place: the daemon, the browser executors, the gateway's
//! remote MCP and the strict tool parser all hold requests to [`Request::validate`] instead of keeping copies.
//!
//! What a request may say is the same for every caller; [`ArgPolicy`] only adds what remote input is held to on top
//! ([`ArgPolicy::Strict`]): text no longer than the strict parser takes and without NUL, every fractional number
//! (coordinates, seconds) within [`MAX_COORDINATE`], and links only to web pages, calls, messages and mail. Integer
//! fields (times, ids, counts) are never held to [`MAX_COORDINATE`]: their own bounds are checked by name.
//! Checks that depend on the platform (which buttons a phone has, whether `back` exists) stay with the platform.

use serde_json::Value;

use crate::tools::{
    ArgPolicy, MAX_APP, MAX_COORDINATE, MAX_GESTURE_SECONDS, MAX_INDEX, MAX_LIMIT, MAX_TEXT, MAX_URL,
    REMOTE_URL_SCHEMES,
};
use crate::{MAX_SCROLL_ROWS, MAX_SEARCH_SCROLLS, MAX_SEQUENCE_POINTS, MAX_TAP_COUNT, Request};

/// Longest wait for the screen to settle, or for an element (ms): it is waited out holding the device
pub const MAX_WAIT_MS: u64 = 30_000;
/// Longest a JavaScript evaluation in a page may take (`WebEval`, ms)
pub const MAX_WEB_EVAL_MS: u64 = 60_000;
/// How far back `AppLogs` reads (s)
pub const MAX_LOG_SECONDS: u64 = 3600;
/// Most lines `AppLogs` returns
pub const MAX_LOG_LINES: usize = 1000;

/// Why a request was refused before anything ran: localized text for whoever sent it
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError(pub String);

impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ValidationError {}

impl From<ValidationError> for String {
    fn from(e: ValidationError) -> Self {
        e.0
    }
}

impl From<String> for ValidationError {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl From<&str> for ValidationError {
    fn from(s: &str) -> Self {
        Self(s.to_owned())
    }
}

/// A point the device layer can take: a finite number of points between zero and [`MAX_COORDINATE`]
fn coordinate(v: f64) -> bool {
    v.is_finite() && (0.0..=MAX_COORDINATE).contains(&v)
}

/// A link's scheme, lower case. None for a link with control characters, a malformed scheme, or http(s) without a
/// host
pub fn url_scheme(url: &str) -> Option<String> {
    if url.chars().any(char::is_control) {
        return None;
    }
    let (scheme, rest) = url.split_once(':')?;
    let mut chars = scheme.chars();
    if !chars.next()?.is_ascii_alphabetic() || !chars.all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    if matches!(scheme.as_str(), "http" | "https") {
        let authority = rest.strip_prefix("//")?.split(['/', '?', '#']).next().unwrap_or("");
        // no user before the host, no port after it: `https://user@:80/` has no host
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host =
            host.rsplit_once(':').filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(h, _)| h);
        if host.is_empty() {
            return None;
        }
    }
    Some(scheme)
}

/// [`ArgPolicy::Strict`]'s catch-all over every field, the ones added later too: text no longer than [`MAX_TEXT`]
/// characters and without NUL, fractional numbers within [`MAX_COORDINATE`]. Integers aren't bounded here
fn remote_bounds(value: &Value) -> Result<(), ValidationError> {
    match value {
        Value::String(s) if s.contains('\0') => {
            Err(phone_use_l10n::tr!("文字里不能有 NUL 字符", "text can't contain a NUL character").into())
        }
        Value::String(s) if s.chars().count() > MAX_TEXT => Err(phone_use_l10n::trf!(
            "文字太长(最多 {MAX_TEXT} 个字符)",
            "text is too long (at most {MAX_TEXT} characters)"
        )
        .into()),
        Value::Number(n) if n.is_f64() && !n.as_f64().is_some_and(|v| v.is_finite() && v.abs() <= MAX_COORDINATE) => {
            Err(phone_use_l10n::trf!("数值超出范围:{n}", "number out of range: {n}").into())
        }
        Value::Array(items) => items.iter().try_for_each(remote_bounds),
        Value::Object(fields) => fields.values().try_for_each(remote_bounds),
        _ => Ok(()),
    }
}

impl Request {
    /// Whether the request's fields make sense, before anything is sent to the phone (module docs). `policy` is
    /// [`ArgPolicy::Strict`] for input that came from a remote model or the gateway
    pub fn validate(&self, policy: ArgPolicy) -> Result<(), ValidationError> {
        self.check_required_text()?;
        self.check_fields()?;
        if policy == ArgPolicy::Strict {
            self.check_remote()?;
        }
        Ok(())
    }

    fn check_fields(&self) -> Result<(), ValidationError> {
        use phone_use_l10n::{tr, trf};
        match self {
            Self::ScrollCollect(scan)
                if !(1..=MAX_SEARCH_SCROLLS).contains(&scan.max_scrolls)
                    || !(1..=MAX_SCROLL_ROWS).contains(&scan.limit) =>
            {
                return Err(tr!("超出滚动或行数上限", "scroll or row limit is out of range").into());
            }
            Self::ScrollCollect(scan) if scan.x.is_some_and(|x| !coordinate(x) || x < 0.0) => {
                return Err(tr!("x 不能是负数", "x can't be negative").into());
            }
            Self::TapElement { scroll: Some(s), .. } if !(1..=MAX_SEARCH_SCROLLS).contains(&s.max) => {
                return Err(
                    trf!("scroll 最多滑 1 到 {} 次", "scroll can swipe 1 to {} times", MAX_SEARCH_SCROLLS).into()
                );
            }
            Self::WebEval { expression, timeout_ms, .. }
                if expression.trim().is_empty() || *timeout_ms > MAX_WEB_EVAL_MS =>
            {
                return Err(trf!(
                    "expression 不能为空,timeout 最多 {} 秒",
                    "expression can't be empty, and timeout can be at most {} seconds",
                    MAX_WEB_EVAL_MS / 1000
                )
                .into());
            }
            Self::Settle { max_ms, .. } if *max_ms > MAX_WAIT_MS => {
                return Err(trf!("max_ms 不能超过 {MAX_WAIT_MS}", "max_ms can't exceed {MAX_WAIT_MS}").into());
            }
            Self::WaitFor { timeout_ms, .. } | Self::WaitForDisappearance { timeout_ms, .. }
                if *timeout_ms > MAX_WAIT_MS =>
            {
                return Err(
                    trf!("timeout 不能超过 {} 秒", "timeout can't exceed {} seconds", MAX_WAIT_MS / 1000).into()
                );
            }
            Self::Screenshot { region: Some((x, y, w, h)) }
                if ![*x, *y, *w, *h].into_iter().all(coordinate) || *w <= 0.0 || *h <= 0.0 =>
            {
                return Err(tr!("放大区域要是有效的数", "the zoom region must be valid numbers").into());
            }
            Self::Touch { x, y, .. } | Self::Tap { x, y, .. } | Self::LongPress { x, y, .. }
                if !coordinate(*x) || !coordinate(*y) =>
            {
                return Err(tr!("x、y 要是有效的数", "x and y must be valid numbers").into());
            }
            Self::Swipe { from, to, .. } if ![from.0, from.1, to.0, to.1].into_iter().all(coordinate) => {
                return Err(tr!("起点、终点要是有效的数", "the start and end points must be valid numbers").into());
            }
            Self::Tap { count, .. } if !(1..=MAX_TAP_COUNT).contains(count) => {
                return Err(trf!(
                    "count 要是 1 到 {} 的整数",
                    "count must be a whole number from 1 to {}",
                    MAX_TAP_COUNT
                )
                .into());
            }
            Self::TapSequence { points }
                if points.is_empty()
                    || points.len() > MAX_SEQUENCE_POINTS
                    || !points.iter().all(|&(x, y)| coordinate(x) && coordinate(y)) =>
            {
                return Err(trf!(
                    "一个手势要点 1 到 {} 个点，坐标要是有效的数",
                    "a gesture takes 1 to {} points, with valid numbers",
                    MAX_SEQUENCE_POINTS
                )
                .into());
            }
            Self::AppLogs { since_secs, limit, .. }
                if *since_secs > MAX_LOG_SECONDS || !(1..=MAX_LOG_LINES).contains(limit) =>
            {
                return Err(trf!(
                    "since 最多 {MAX_LOG_SECONDS} 秒,limit 要在 1 到 {MAX_LOG_LINES} 之间",
                    "since can be at most {MAX_LOG_SECONDS} seconds, and limit must be between 1 and {MAX_LOG_LINES}"
                )
                .into());
            }
            _ => {}
        }
        let seconds = match self {
            Self::LongPress { seconds, .. } => *seconds,
            Self::Swipe { seconds, hold, .. } => {
                if !hold.is_finite() || *hold < 0.0 {
                    return Err(trf!("hold 要是不小于 0 的秒数", "hold must be a number of seconds, 0 or more").into());
                }
                // 按住加移动一共多久：HID 两段都要逐个发采样。seconds 自己的范围下面照常查，负数不能靠 hold 凑过去
                if seconds.is_finite() && *seconds >= 0.0 && seconds + hold > MAX_GESTURE_SECONDS {
                    return Err(trf!(
                        "seconds 加 hold 不能超过 {MAX_GESTURE_SECONDS} 秒",
                        "seconds plus hold must be at most {MAX_GESTURE_SECONDS} s"
                    )
                    .into());
                }
                *seconds
            }
            _ => return Ok(()),
        };
        if !seconds.is_finite() || !(0.0..=MAX_GESTURE_SECONDS).contains(&seconds) {
            return Err(trf!(
                "seconds 要在 0 到 {MAX_GESTURE_SECONDS} 之间",
                "seconds must be between 0 and {MAX_GESTURE_SECONDS}"
            )
            .into());
        }
        Ok(())
    }

    /// [`ArgPolicy::Strict`]'s bounds (the strict tool parser's, which remote MCP input is held to as well)
    fn check_remote(&self) -> Result<(), ValidationError> {
        use phone_use_l10n::{tr, trf};
        let too_long = |key: &str, max: usize| {
            ValidationError(trf!(
                "参数 {key} 太长(最多 {max} 个字符)",
                "parameter {key} is too long (at most {max} characters)"
            ))
        };
        match self {
            Self::LaunchApp { app } | Self::TerminateApp { app } | Self::UninstallApp { app }
                if app.chars().count() > MAX_APP =>
            {
                return Err(too_long("app", MAX_APP));
            }
            Self::SelectDevice { device, .. } if device.chars().count() > MAX_APP => {
                return Err(too_long("device", MAX_APP));
            }
            Self::ListElements { limit, .. } | Self::Observe { limit, .. } if *limit as u64 > MAX_LIMIT => {
                return Err(trf!("limit 最多 {MAX_LIMIT}", "limit can be at most {MAX_LIMIT}").into());
            }
            Self::TapElement { index, .. } if *index as u64 > MAX_INDEX => {
                return Err(trf!("index 最多 {MAX_INDEX}", "index can be at most {MAX_INDEX}").into());
            }
            Self::OpenUrl { url } => {
                if url.chars().count() > MAX_URL {
                    return Err(too_long("url", MAX_URL));
                }
                match url_scheme(url) {
                    Some(s) if REMOTE_URL_SCHEMES.contains(&s.as_str()) => {}
                    // the English words stay in both languages: callers (and tests) know the refusal by them
                    Some(s) => {
                        return Err(trf!(
                            "Unsupported URL scheme:不能打开 {s}: 链接,只能打开 {} 链接",
                            "Unsupported URL scheme: can't open {s}: links, only {} links",
                            REMOTE_URL_SCHEMES.join(" / ")
                        )
                        .into());
                    }
                    None => {
                        return Err(tr!(
                            "Invalid URL:url 不是有效的网址或 URL Scheme",
                            "Invalid URL: url is not a valid address or URL scheme"
                        )
                        .into());
                    }
                }
            }
            _ => {}
        }
        remote_bounds(&serde_json::to_value(self).map_err(|e| ValidationError(e.to_string()))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ElementSelector, ScrollCollect, ScrollSearch, TouchPhase};

    const BOTH: [ArgPolicy; 2] = [ArgPolicy::Compatible, ArgPolicy::Strict];

    fn ok(r: &Request) -> bool {
        BOTH.iter().all(|p| r.validate(*p).is_ok())
    }

    fn refused(r: &Request) -> bool {
        BOTH.iter().all(|p| r.validate(*p).is_err())
    }

    fn tap_element(text: &str, scroll: Option<u32>) -> Request {
        Request::TapElement {
            text: text.into(),
            index: 0,
            max_age_ms: 0,
            scroll: scroll.map(|max| ScrollSearch { down: true, max }),
            selector: ElementSelector::default(),
        }
    }

    #[test]
    fn p2_generic_fractional_bounds_are_distinct_from_coordinate_bounds() {
        assert!(remote_bounds(&serde_json::json!(-1.5)).is_ok());
    }

    #[test]
    fn points_are_finite_and_bounded() {
        for (x, good) in
            [(1.0, true), (0.0, true), (-1.0, false), (MAX_COORDINATE, true), (1e300, false), (f64::NAN, false)]
        {
            for r in [
                Request::Tap { x, y: 1.0, count: 1 },
                Request::LongPress { x: 1.0, y: x, seconds: 1.0 },
                Request::Touch { phase: TouchPhase::Move, x, y: 1.0 },
                Request::Swipe { from: (1.0, 1.0), to: (x, 1.0), seconds: 0.3, hold: 0.0 },
                Request::TapSequence { points: vec![(1.0, 1.0), (1.0, x)] },
                Request::Screenshot { region: Some((x, 1.0, 10.0, 10.0)) },
            ] {
                assert_eq!(ok(&r), good, "{r:?}");
                assert_eq!(refused(&r), !good, "{r:?}");
            }
        }
        let tap = Request::Tap { x: f64::INFINITY, y: 1.0, count: 1 };
        let e =
            phone_use_l10n::with_lang(phone_use_l10n::Lang::En, || tap.validate(ArgPolicy::Compatible).unwrap_err());
        assert_eq!(e.to_string(), "x and y must be valid numbers");
        assert!(ok(&Request::Screenshot { region: None }));
    }

    #[test]
    fn counts_and_durations_are_bounded() {
        for (count, good) in [(0, false), (1, true), (MAX_TAP_COUNT, true), (MAX_TAP_COUNT + 1, false)] {
            assert_eq!(ok(&Request::Tap { x: 1.0, y: 1.0, count }), good, "{count}");
        }
        assert!(refused(&Request::TapSequence { points: vec![] }));
        assert!(ok(&Request::TapSequence { points: vec![(1.0, 1.0); MAX_SEQUENCE_POINTS] }));
        assert!(refused(&Request::TapSequence { points: vec![(1.0, 1.0); MAX_SEQUENCE_POINTS + 1] }));
        for (max, good) in [(0, false), (1, true), (MAX_SEARCH_SCROLLS, true), (MAX_SEARCH_SCROLLS + 1, false)] {
            assert_eq!(ok(&tap_element("x", Some(max))), good, "{max}");
        }
        assert!(ok(&tap_element("x", None)));
        let scan = |max_scrolls, limit, x| {
            Request::ScrollCollect(ScrollCollect {
                down: true,
                max_scrolls,
                filter: String::new(),
                until: String::new(),
                limit,
                x,
            })
        };
        assert!(ok(&scan(1, 1, None)));
        assert!(ok(&scan(1, 1, Some(0.0))));
        for bad in [scan(0, 1, None), scan(16, 1, None), scan(1, 0, None), scan(1, 151, None), scan(1, 1, Some(-1.0))] {
            assert!(refused(&bad), "{bad:?}");
        }
        assert!(refused(&scan(1, 1, Some(f64::NAN))));
        assert!(ok(&Request::Settle { max_ms: MAX_WAIT_MS, automatic: false, scope: None }));
        assert!(refused(&Request::Settle { max_ms: MAX_WAIT_MS + 1, automatic: false, scope: None }));
        let wait = |text: &str, timeout_ms| Request::WaitForDisappearance {
            text: text.into(),
            timeout_ms,
            selector: ElementSelector::default(),
        };
        assert!(ok(&wait("x", MAX_WAIT_MS)));
        assert!(refused(&wait("x", MAX_WAIT_MS + 1)));
        assert!(refused(&wait("", 1000)));
        assert!(refused(&tap_element("", None)));
        let eval = |expression: &str, timeout_ms| Request::WebEval {
            target: String::new(),
            expression: expression.into(),
            timeout_ms,
        };
        assert!(ok(&eval("1", MAX_WEB_EVAL_MS)));
        assert!(refused(&eval(" ", 1000)));
        assert!(refused(&eval("1", MAX_WEB_EVAL_MS + 1)));
        let logs = |since_secs, limit| Request::AppLogs {
            process: String::new(),
            grep: String::new(),
            since_secs,
            limit,
            errors_only: false,
        };
        assert!(ok(&logs(MAX_LOG_SECONDS, MAX_LOG_LINES)));
        for bad in [logs(MAX_LOG_SECONDS + 1, 1), logs(1, 0), logs(1, MAX_LOG_LINES + 1)] {
            assert!(refused(&bad), "{bad:?}");
        }
    }

    #[test]
    fn gestures_last_at_most_the_limit_with_their_hold() {
        let swipe = |seconds, hold| Request::Swipe { from: (0.0, 0.0), to: (1.0, 1.0), seconds, hold };
        assert!(ok(&swipe(0.3, 0.0)));
        assert!(ok(&swipe(5.0, 5.0)));
        let too_long = swipe(5.0, 5.5).validate(ArgPolicy::Compatible).unwrap_err();
        assert!(too_long.0.contains("hold"), "{too_long}");
        for bad in [swipe(-0.5, 1.0), swipe(0.3, 20.0), swipe(0.7, -0.1), swipe(0.7, f64::NAN), swipe(1e6, 0.0)] {
            assert!(refused(&bad), "{bad:?}");
        }
        assert!(ok(&Request::LongPress { x: 0.0, y: 0.0, seconds: MAX_GESTURE_SECONDS }));
        assert!(refused(&Request::LongPress { x: 0.0, y: 0.0, seconds: -1.0 }));
    }

    #[test]
    fn remote_input_is_held_to_the_strict_bounds() {
        let strict = |r: &Request| r.validate(ArgPolicy::Strict);
        let local = |r: &Request| r.validate(ArgPolicy::Compatible);
        let typed = |text: String| Request::TypeText { text, submit: false };
        for bad in [typed("a\0b".into()), typed("x".repeat(MAX_TEXT + 1))] {
            assert!(strict(&bad).is_err());
            assert!(local(&bad).is_ok());
        }
        // characters, not bytes, as the strict parser counts them
        assert!(strict(&typed("字".repeat(MAX_TEXT))).is_ok());
        let launch = Request::LaunchApp { app: "a".repeat(MAX_APP + 1) };
        assert!(strict(&launch).is_err() && local(&launch).is_ok());
        let list = |limit| Request::ListElements { filter: String::new(), limit, max_age_ms: 0, keep_locked: false };
        assert!(strict(&list(MAX_LIMIT as usize)).is_ok());
        assert!(strict(&list(MAX_LIMIT as usize + 1)).is_err());
        // integers (times, ids) aren't coordinates
        let step = Request::TaskStepDone { step: u64::MAX, ok: true, ms: u64::MAX, text: String::new() };
        assert!(strict(&step).is_ok());
    }

    #[test]
    fn remote_links_open_web_phone_and_mail_only() {
        let url = |u: &str| Request::OpenUrl { url: u.into() };
        for good in
            ["https://example.com/a?b", "HTTP://x.y", "https://user@host:8080/", "tel:10086", "sms:1", "mailto:a@b.c"]
        {
            assert!(url(good).validate(ArgPolicy::Strict).is_ok(), "{good}");
        }
        for bad in [
            "prefs:root=WIFI",
            "weixin://",
            "https:///x",
            "https://",
            "https:",
            "https://:80/",
            "http://user@/",
            "javascript:alert(1)",
            "no scheme",
            " https://x.y",
            "a\nb:c",
            "",
        ] {
            assert!(url(bad).validate(ArgPolicy::Strict).is_err(), "{bad}");
        }
        let e = phone_use_l10n::with_lang(phone_use_l10n::Lang::En, || {
            url("weixin://").validate(ArgPolicy::Strict).unwrap_err()
        });
        assert!(e.0.starts_with("Unsupported URL scheme"), "{e}");
        // a local caller opens other apps by their schemes
        assert!(url("weixin://").validate(ArgPolicy::Compatible).is_ok());
        assert!(url(&format!("https://x.y/{}", "a".repeat(MAX_URL))).validate(ArgPolicy::Strict).is_err());
    }
}
