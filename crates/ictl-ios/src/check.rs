//! What the browser executor does with a request before it touches the phone: whether it handles it at all, and the
//! same argument checks as the daemon (`core::dispatch::check_request`).

use ictl_protocol::{MAX_SCROLL_ROWS, MAX_SEARCH_SCROLLS, MAX_SEQUENCE_POINTS, MAX_TAP_COUNT, Request, TouchPhase};

/// Longest a long press or a swipe (with its hold) may take
pub const MAX_GESTURE_SECONDS: f64 = 10.0;
/// Longest a wait for the screen to settle, or for an element, may take
pub const MAX_WAIT_MS: u64 = 30_000;

/// How the executor treats a request
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// Answered from what the executor knows, without the phone
    Local,
    /// Read from the phone; nothing on it changes
    Read,
    /// Acts on the phone
    Act,
    /// Not done in the browser: the text says why
    Unsupported(&'static str),
}

pub(crate) const WDA_ONLY: &str = "WDA";
const STREAMING: &str = "streaming";
const HOST: &str = "host";
const TASKS: &str = "tasks";

/// Every request is listed (no `_`), so a new one has to be placed here
pub fn plan(req: &Request) -> Plan {
    match req {
        Request::Status | Request::Daemon | Request::ListDevices => Plan::Local,
        Request::Screenshot { .. }
        | Request::Observe { .. }
        | Request::ListElements { .. }
        | Request::ListApps { .. }
        | Request::Settle { .. }
        | Request::AlertCheck
        | Request::WaitFor { .. }
        | Request::WaitForDisappearance { .. }
        | Request::Touch { phase: TouchPhase::Prepare, .. } => Plan::Read,
        Request::Tap { .. }
        | Request::TapSequence { .. }
        | Request::TapElement { .. }
        | Request::LongPress { .. }
        | Request::Swipe { .. }
        | Request::TypeText { .. }
        | Request::ReplaceText { .. }
        | Request::PressButton { .. }
        | Request::Touch { .. }
        | Request::LaunchApp { .. }
        | Request::TerminateApp { .. }
        | Request::OpenUrl { .. }
        | Request::ScrollCollect(_) => Plan::Act,
        Request::MjpegStream | Request::Resign { .. } | Request::WdaForward { .. } => Plan::Unsupported(WDA_ONLY),
        Request::ScreenStream => Plan::Unsupported(STREAMING),
        Request::Doctor
        | Request::UnlockReset
        | Request::UnlockResetDevice { .. }
        | Request::SetupStep { .. }
        | Request::PinCurrent { .. }
        | Request::SelectDevice { .. }
        | Request::AppLogs { .. }
        | Request::CrashReports { .. }
        | Request::InstallApp { .. }
        | Request::UninstallApp { .. }
        | Request::WebTargets
        | Request::WebEval { .. } => Plan::Unsupported(HOST),
        Request::TaskOpen { .. }
        | Request::TaskEvents { .. }
        | Request::TaskList
        | Request::TaskControl { .. }
        | Request::TaskAgent
        | Request::TaskCheck
        | Request::TaskStep { .. }
        | Request::TaskStepDone { .. }
        | Request::TaskConfirm { .. }
        | Request::TaskNote { .. }
        | Request::TaskFinish { .. } => Plan::Unsupported(TASKS),
    }
}

/// The answer to a request [`plan`] doesn't take
pub fn unsupported_text(req: &Request, why: &str) -> String {
    let op = serde_json::to_value(req).ok().and_then(|v| v["op"].as_str().map(str::to_owned)).unwrap_or_default();
    let reason = match why {
        WDA_ONLY => ictl_l10n::tr!(
            "它要用 WDA,原生控制(iOS 27 起)没有 WDA",
            "it needs WDA, which native control (iOS 27 and later) doesn't use"
        ),
        STREAMING => ictl_l10n::tr!(
            "画面由页面直接推送,不经这个请求",
            "the page streams the screen itself, not through this request"
        ),
        TASKS => ictl_l10n::tr!("任务由网关管理", "tasks are kept by the gateway"),
        _ => ictl_l10n::tr!("它要用主机上的工具或文件", "it needs tools or files on a host"),
    };
    ictl_l10n::trf!("浏览器执行器不支持 {op}:{reason}", "{op} is not supported in the browser executor: {reason}")
}

/// Argument checks, before the phone is touched
pub fn check_request(req: &Request) -> Result<(), String> {
    req.check_required_text()?;
    match req {
        Request::ScrollCollect(scan)
            if !(1..=MAX_SEARCH_SCROLLS).contains(&scan.max_scrolls)
                || !(1..=MAX_SCROLL_ROWS).contains(&scan.limit) =>
        {
            return Err(ictl_l10n::tr!("超出滚动或行数上限", "scroll or row limit is out of range").into());
        }
        Request::TapElement { scroll: Some(s), .. } if !(1..=MAX_SEARCH_SCROLLS).contains(&s.max) => {
            return Err(ictl_l10n::trf!(
                "scroll 最多滑 1 到 {} 次",
                "scroll can swipe 1 to {} times",
                MAX_SEARCH_SCROLLS
            ));
        }
        Request::ScrollCollect(scan) if scan.x.is_some_and(|x| !x.is_finite() || x < 0.0) => {
            return Err(ictl_l10n::tr!("x 不能是负数", "x can't be negative").into());
        }
        Request::Settle { max_ms } if *max_ms > MAX_WAIT_MS => {
            return Err(ictl_l10n::trf!("max_ms 不能超过 {MAX_WAIT_MS}", "max_ms can't exceed {MAX_WAIT_MS}"));
        }
        Request::WaitFor { timeout_ms, .. } | Request::WaitForDisappearance { timeout_ms, .. }
            if *timeout_ms > MAX_WAIT_MS =>
        {
            return Err(ictl_l10n::trf!(
                "timeout 不能超过 {} 秒",
                "timeout can't exceed {} seconds",
                MAX_WAIT_MS / 1000
            ));
        }
        Request::Touch { x, y, .. } | Request::Tap { x, y, .. } | Request::LongPress { x, y, .. }
            if !x.is_finite() || !y.is_finite() =>
        {
            return Err(ictl_l10n::tr!("x、y 要是有效的数", "x and y must be valid numbers").into());
        }
        Request::Swipe { from, to, .. } if ![from.0, from.1, to.0, to.1].iter().all(|v| v.is_finite()) => {
            return Err(
                ictl_l10n::tr!("起点、终点要是有效的数", "the start and end points must be valid numbers").into()
            );
        }
        Request::Tap { count, .. } if !(1..=MAX_TAP_COUNT).contains(count) => {
            return Err(ictl_l10n::trf!(
                "count 要是 1 到 {} 的整数",
                "count must be a whole number from 1 to {}",
                MAX_TAP_COUNT
            ));
        }
        Request::TapSequence { points }
            if points.is_empty()
                || points.len() > MAX_SEQUENCE_POINTS
                || !points.iter().all(|(x, y)| x.is_finite() && y.is_finite()) =>
        {
            return Err(ictl_l10n::trf!(
                "一个手势要点 1 到 {} 个点，坐标要是有效的数",
                "a gesture takes 1 to {} points, with valid numbers",
                MAX_SEQUENCE_POINTS
            ));
        }
        Request::PressButton { button } if ictl_device::hid::Button::parse(button).is_none() => {
            return Err(ictl_l10n::tr!(
                "button 只能是 home / volume_up / volume_down / lock",
                "button must be home / volume_up / volume_down / lock"
            )
            .into());
        }
        Request::OpenUrl { url } => check_url(url)?,
        _ => {}
    }
    let seconds = match req {
        Request::LongPress { seconds, .. } => *seconds,
        Request::Swipe { seconds, hold, .. } => {
            if !hold.is_finite() || *hold < 0.0 {
                return Err(ictl_l10n::trf!("hold 要是不小于 0 的秒数", "hold must be a number of seconds, 0 or more"));
            }
            if seconds.is_finite() && *seconds >= 0.0 && seconds + hold > MAX_GESTURE_SECONDS {
                return Err(ictl_l10n::trf!(
                    "seconds 加 hold 不能超过 {MAX_GESTURE_SECONDS} 秒",
                    "seconds plus hold must be at most {MAX_GESTURE_SECONDS} s"
                ));
            }
            *seconds
        }
        _ => return Ok(()),
    };
    if !seconds.is_finite() || !(0.0..=MAX_GESTURE_SECONDS).contains(&seconds) {
        return Err(ictl_l10n::trf!(
            "seconds 要在 0 到 {MAX_GESTURE_SECONDS} 之间",
            "seconds must be between 0 and {MAX_GESTURE_SECONDS}"
        ));
    }
    Ok(())
}

/// Links the browser executor opens: web pages, and the phone's own calling, messaging and mail. Not app schemes:
/// whoever can reach the executor could otherwise drive any app's deep links (payments, settings) by name
pub const URL_SCHEMES: [&str; 5] = ["http", "https", "tel", "sms", "mailto"];

/// A link's scheme, lower case: none with control characters, a malformed scheme, or http(s) without a host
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
        let host = rest.strip_prefix("//")?;
        if host.is_empty() || host.starts_with(['/', '?', '#']) {
            return None;
        }
    }
    Some(scheme)
}

pub fn check_url(url: &str) -> Result<(), String> {
    match url_scheme(url.trim()) {
        Some(s) if URL_SCHEMES.contains(&s.as_str()) => Ok(()),
        Some(s) => Err(ictl_l10n::trf!(
            "浏览器执行器只打开 http、https、tel、sms、mailto 链接,不打开 {s}:",
            "The browser executor only opens http, https, tel, sms and mailto links, not {s}:"
        )),
        None => Err(ictl_l10n::trf!("不是有效的链接:{url}", "Not a valid link: {url}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ictl_protocol::{ElementSelector, ScrollCollect};

    #[test]
    fn requests_map_to_plans() {
        assert_eq!(plan(&Request::Status), Plan::Local);
        assert_eq!(plan(&Request::Daemon), Plan::Local);
        assert_eq!(plan(&Request::Screenshot { region: None }), Plan::Read);
        assert_eq!(plan(&Request::Touch { phase: TouchPhase::Prepare, x: 0.0, y: 0.0 }), Plan::Read);
        assert_eq!(plan(&Request::Touch { phase: TouchPhase::Down, x: 0.0, y: 0.0 }), Plan::Act);
        assert_eq!(plan(&Request::Tap { x: 1.0, y: 2.0, count: 1 }), Plan::Act);
        assert_eq!(plan(&Request::OpenUrl { url: "https://a.b".into() }), Plan::Act);
        for r in [
            Request::Resign { force: false },
            Request::MjpegStream,
            Request::ScreenStream,
            Request::Doctor,
            Request::UnlockReset,
            Request::InstallApp { path: "/x".into() },
            Request::WebTargets,
            Request::TaskList,
            Request::SelectDevice { device: "auto".into() },
        ] {
            let Plan::Unsupported(why) = plan(&r) else { panic!("{r:?}") };
            let t = ictl_l10n::with_lang(ictl_l10n::Lang::En, || unsupported_text(&r, why));
            assert!(t.contains("not supported in the browser executor"), "{t}");
        }
        // every action the daemon counts as one is an action here too (or unsupported), never a read
        for r in [
            Request::TapSequence { points: vec![(1.0, 1.0)] },
            Request::ScrollCollect(ScrollCollect {
                down: true,
                max_scrolls: 1,
                filter: String::new(),
                until: String::new(),
                limit: 1,
                x: None,
            }),
        ] {
            assert!(r.is_device_action());
            assert_eq!(plan(&r), Plan::Act);
        }
    }

    #[test]
    fn arguments_are_checked_like_the_daemon() {
        assert!(check_request(&Request::Tap { x: f64::NAN, y: 0.0, count: 1 }).is_err());
        assert!(check_request(&Request::Tap { x: 1.0, y: 0.0, count: 11 }).is_err());
        assert!(check_request(&Request::Settle { max_ms: 30_001 }).is_err());
        assert!(check_request(&Request::Swipe { from: (0.0, 0.0), to: (1.0, 1.0), seconds: 6.0, hold: 5.0 }).is_err());
        assert!(check_request(&Request::Swipe { from: (0.0, 0.0), to: (1.0, 1.0), seconds: 0.3, hold: 2.0 }).is_ok());
        assert!(check_request(&Request::LongPress { x: 1.0, y: 1.0, seconds: -1.0 }).is_err());
        assert!(check_request(&Request::PressButton { button: "power".into() }).is_err());
        assert!(check_request(&Request::PressButton { button: "volume_up".into() }).is_ok());
        let empty = Request::TapElement {
            text: String::new(),
            index: 0,
            max_age_ms: 0,
            scroll: None,
            selector: ElementSelector::default(),
        };
        assert!(check_request(&empty).is_err());
        assert!(check_request(&Request::TapSequence { points: vec![] }).is_err());
    }

    #[test]
    fn only_web_phone_and_mail_links_open() {
        for ok in ["https://example.com/a?b", "HTTP://x.y", "tel:10086", "sms:10086", "mailto:a@b.c"] {
            assert!(check_url(ok).is_ok(), "{ok}");
        }
        for bad in
            ["prefs:root=WIFI", "weixin://", "https:///x", "http://", "javascript:alert(1)", "no scheme", "a\nb:c"]
        {
            assert!(check_url(bad).is_err(), "{bad}");
            assert!(check_request(&Request::OpenUrl { url: bad.into() }).is_err(), "{bad}");
        }
    }
}
