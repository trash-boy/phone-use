//! 守护进程控制接口：Unix socket（0600，默认位置见 [`default_socket`]），每行一个 JSON。
//! MCP 进程和 CLI 都通过它访问设备；本机不开 TCP 端口。

// the daemon's Unix socket and the host's paths: not in the browser, where only the request and response types are used
#[cfg(not(target_arch = "wasm32"))]
mod client;
pub mod env;
mod execution;
pub use execution::*;
#[cfg(not(target_arch = "wasm32"))]
mod paths;
pub mod relay;
mod request;
mod response;
pub mod screen;
mod validate;

#[cfg(test)]
mod tests;

#[cfg(not(target_arch = "wasm32"))]
pub use client::*;
#[cfg(not(target_arch = "wasm32"))]
pub use paths::*;
pub use request::*;
pub use response::*;
pub use validate::{MAX_LOG_LINES, MAX_LOG_SECONDS, MAX_WAIT_MS, MAX_WEB_EVAL_MS, ValidationError, url_scheme};

pub mod tools;
#[allow(deprecated)] // exported for one migration window, without a reverse dependency
pub use tools::{ArgPolicy, ToolArgError, tool_to_request};

/// Optional numeric correlation ID for gateway and daemon diagnostics.
pub const DIAGNOSTIC_ID: &str = "diagnostic_id";

/// Internal gateway/native deadline; same-host CLOCK_MONOTONIC nanoseconds.
pub const ACTION_DEADLINE: &str = "action_deadline_monotonic_ns";
pub const ACTION_LIFETIME: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActionDeadline(u64);
impl ActionDeadline {
    pub fn admit() -> std::io::Result<Self> {
        Self::admit_at(monotonic_ns()?)
    }
    pub fn admit_at(now_ns: u64) -> std::io::Result<Self> {
        now_ns
            .checked_add(ACTION_LIFETIME.as_nanos() as u64)
            .map(Self)
            .ok_or_else(|| std::io::Error::other("Action deadline overflow"))
    }
    pub fn parse(value: serde_json::Value) -> std::io::Result<Self> {
        Self::parse_at(value, monotonic_ns()?)
    }
    pub fn parse_at(value: serde_json::Value, now_ns: u64) -> std::io::Result<Self> {
        let ns = value.as_u64().ok_or_else(|| std::io::Error::other("Invalid action deadline metadata"))?;
        let latest = Self::admit_at(now_ns)?;
        if ns > latest.0 {
            return Err(std::io::Error::other("Action deadline exceeds local maximum"));
        }
        Ok(Self(ns))
    }
    pub fn wire_ns(self) -> u64 {
        self.0
    }
    pub fn expired(self) -> std::io::Result<bool> {
        Ok(self.expired_at(monotonic_ns()?))
    }
    pub fn expired_at(self, now_ns: u64) -> bool {
        now_ns >= self.0
    }
}

#[cfg(target_arch = "wasm32")]
pub fn monotonic_ns() -> std::io::Result<u64> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "no CLOCK_MONOTONIC in the browser"))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn monotonic_ns() -> std::io::Result<u64> {
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: clock_gettime writes an initialized timespec on success.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, time.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the successful clock_gettime call initialized time.
    let time = unsafe { time.assume_init() };
    u64::try_from(time.tv_sec)
        .ok()
        .and_then(|s| s.checked_mul(1_000_000_000))
        .and_then(|ns| u64::try_from(time.tv_nsec).ok().filter(|n| *n < 1_000_000_000).and_then(|n| ns.checked_add(n)))
        .ok_or_else(|| std::io::Error::other("Invalid monotonic clock"))
}
