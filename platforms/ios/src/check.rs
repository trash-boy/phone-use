//! What the browser executor does with a request before it touches the phone: whether it handles it at all, and the
//! argument checks ([`Request::validate`], as the daemon's `core::dispatch::check_request`).

use phone_use_protocol::{ArgPolicy, Request, TouchPhase};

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
        | Request::WifiPair { .. }
        | Request::WifiIosPair { .. }
        | Request::WifiIosPin { .. }
        | Request::WifiIosList
        | Request::WifiPairQr { .. }
        | Request::WifiConnect { .. }
        | Request::WifiDisconnect { .. }
        | Request::WifiEnable { .. }
        | Request::WifiList
        | Request::AndroidUnlock { .. }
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
        WDA_ONLY => phone_use_l10n::tr!(
            "它要用 WDA,原生控制(iOS 27 起)没有 WDA",
            "it needs WDA, which native control (iOS 27 and later) doesn't use"
        ),
        STREAMING => phone_use_l10n::tr!(
            "画面由页面直接推送,不经这个请求",
            "the page streams the screen itself, not through this request"
        ),
        TASKS => phone_use_l10n::tr!("任务由网关管理", "tasks are kept by the gateway"),
        _ => phone_use_l10n::tr!("它要用主机上的工具或文件", "it needs tools or files on a host"),
    };
    phone_use_l10n::trf!("浏览器执行器不支持 {op}:{reason}", "{op} is not supported in the browser executor: {reason}")
}

/// Argument checks, before the phone is touched. Strict: the executor's requests come through the gateway, from
/// remote models, so links open web pages, calls, messages and mail only (not app schemes: whoever can reach the
/// executor could otherwise drive any app's deep links, payments and settings, by name)
pub fn check_request(req: &Request) -> Result<(), String> {
    req.validate(ArgPolicy::Strict)?;
    if let Request::PressButton { button } = req {
        phone_use_ios_device::hid::Button::check(button)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use phone_use_protocol::{ElementSelector, ScrollCollect};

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
            Request::SelectDevice { device: "auto".into(), exact: false },
        ] {
            let Plan::Unsupported(why) = plan(&r) else { panic!("{r:?}") };
            let t = phone_use_l10n::with_lang(phone_use_l10n::Lang::En, || unsupported_text(&r, why));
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
        assert!(check_request(&Request::Settle { max_ms: 30_001, automatic: false, scope: None }).is_err());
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
            assert!(check_request(&Request::OpenUrl { url: ok.into() }).is_ok(), "{ok}");
        }
        for bad in
            ["prefs:root=WIFI", "weixin://", "https:///x", "http://", "javascript:alert(1)", "no scheme", "a\nb:c"]
        {
            assert!(check_request(&Request::OpenUrl { url: bad.into() }).is_err(), "{bad}");
        }
    }
}
