//! Telling from the phone's system log that WDA waits for the “Enable UI Automation” passcode: after a restart, iOS
//! asks for the passcode on the phone the first time XCTest enables automation mode, and WDA's HTTP server doesn't
//! come up until it is entered. Pure, so the browser (which reads the log through the page's usbmux) and the native
//! runner share it.

use std::time::Duration;

use phone_use_runtime::Instant;

/// runner 调试日志里和「Enable UI Automation」相关的信号。
/// 手机重启后 runner 一启动就进入 `enabling automation mode` 等待（手机上弹密码框），60 秒没输密码报
/// `Timed out while enabling automation mode.`。这个报错经 `_XCT_initializationForUITestingDidFailWithError:`
/// 发回，idevice 解码失败（只给出 unexpected response，不调回调），所以从调试日志里认
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum AutomationSignal {
    /// 开始等 automation mode（已授权时会马上结束）
    Waiting,
    /// 等待结束（成功或超时都有这一行）
    Done,
    /// UI 测试初始化失败，消息里带原因
    Failed,
}

/// 手机系统日志里 testmanagerd 关于 automation mode 的信号。后台启动的 runner 没有 XCTest 会话，收不到上面那些
/// runner 调试日志（它们不进系统日志），只能看 testmanagerd 的：已授权时「Enabling…」和「Finished…」在同一秒；
/// 手机重启后要先在手机上输密码，输之前一直没有「Finished」。字符串来自开发者镜像 27A5228h 里的 testmanagerd
pub fn testmanagerd_signal(msg: &str) -> Option<AutomationSignal> {
    if msg.to_ascii_lowercase().starts_with("failed to enable automation mode") {
        Some(AutomationSignal::Failed)
    } else if msg.starts_with("Enabling Automation Mode") {
        Some(AutomationSignal::Waiting)
    } else if msg.starts_with("Finished enabling Automation Mode") {
        Some(AutomationSignal::Done)
    } else {
        None
    }
}

/// testmanagerd started enabling automation mode this long ago without finishing: it waits for the passcode (when
/// automation is already allowed, «Enabling…» and «Finished…» come within the same second)
pub const PROMPT_AFTER: Duration = Duration::from_secs(3);

/// What the log said about automation mode so far ([`AutomationState::observe`] each line of it)
#[derive(Debug, Clone, Default)]
pub struct AutomationState {
    /// testmanagerd began enabling automation mode then, and hasn't finished
    pub waiting_since: Option<Instant>,
    /// testmanagerd's last «failed to enable automation mode» (the passcode wasn't entered in time, or was cancelled)
    pub failure: Option<String>,
}

impl AutomationState {
    /// One line of the phone's unified log: `process` is the path of the process' executable
    pub fn observe(&mut self, process: &str, message: &str) -> Option<AutomationSignal> {
        if !process.ends_with("/testmanagerd") {
            return None;
        }
        let signal = testmanagerd_signal(message)?;
        match signal {
            AutomationSignal::Waiting => {
                self.waiting_since.get_or_insert_with(Instant::now);
                self.failure = None;
            }
            AutomationSignal::Done => self.waiting_since = None,
            AutomationSignal::Failed => {
                self.waiting_since = None;
                self.failure = Some(message.to_owned());
            }
        }
        Some(signal)
    }

    /// The passcode prompt is (or was, and the runner gave up) up on the phone
    pub fn needs_passcode(&self) -> bool {
        self.waiting_since.is_some_and(|t| t.elapsed() >= PROMPT_AFTER)
            || self.failure.as_deref().is_some_and(|f| {
                crate::is_automation_pin_error(f)
                    || f.to_ascii_lowercase().starts_with("failed to enable automation mode")
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn testmanagerd_lines_tell_waiting_done_and_failed() {
        let mut s = AutomationState::default();
        assert_eq!(s.observe("/usr/libexec/other", "Enabling Automation Mode"), None);
        assert_eq!(
            s.observe("/usr/libexec/testmanagerd", "Enabling Automation Mode…"),
            Some(AutomationSignal::Waiting)
        );
        assert!(s.waiting_since.is_some() && !s.needs_passcode(), "not yet: allowed phones finish within a second");
        s.waiting_since = Some(Instant::now() - PROMPT_AFTER);
        assert!(s.needs_passcode());
        s.observe("/usr/libexec/testmanagerd", "Finished enabling Automation Mode");
        assert!(!s.needs_passcode());
        s.observe("/usr/libexec/testmanagerd", "Failed to enable Automation Mode: timed out");
        assert!(s.needs_passcode());
    }
}
