//! Shared tool bounds and input type policy. Tool conversion lives in `phone-use-mcp::contract`.

/// 坐标、区域的上限（点）。真机屏幕最大一千多点，留足余量；挡住 1e300 之类的值
pub const MAX_COORDINATE: f64 = 100_000.0;
/// 长按、滑动的时长上限（秒），同守护进程的检查
pub const MAX_GESTURE_SECONDS: f64 = 10.0;
/// MCP and shared tool parser default; the Request DTO does not retain omission provenance.
pub const DEFAULT_LONG_PRESS_SECONDS: f64 = 1.0;
/// 列元素最多列多少个
pub const MAX_LIMIT: u64 = 1000;
pub const MAX_INDEX: u64 = 10_000;
/// 文字参数（输入的文字、filter、按名字点的文字）的字符数上限
pub const MAX_TEXT: usize = 10_000;
pub const MAX_APP: usize = 512;
pub const MAX_URL: usize = 4096;
/// `phone_wait_for` 的 timeout 上限（秒）
pub const MAX_WAIT_SECONDS: f64 = (crate::MAX_WAIT_MS / 1000) as f64;
/// `phone_press_button` 能按的键。`back` 只有安卓有，网关自己转过去；守护进程收到会报错
pub const BUTTONS: [&str; 5] = ["home", "back", "volume_up", "volume_down", "lock"];
/// [`ArgPolicy::Strict`] 下能打开的网址
pub const REMOTE_URL_SCHEMES: [&str; 5] = ["http", "https", "tel", "sms", "mailto"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgPolicy {
    /// Accept compatible string numbers/booleans for native MCP.
    Compatible,
    /// Accept JSON native types for remote tools.
    Strict,
}
