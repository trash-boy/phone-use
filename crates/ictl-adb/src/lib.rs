//! Android over ADB: the same `ictl_protocol` requests and answers as the iOS ([`ictl_ios`]) and HarmonyOS
//! ([`ictl_hdc`]) executors, so a host drives every phone through one interface.
//!
//! - [`AndroidExecutor`]: `ictl_protocol::Request` → shell commands (`screencap`, `uiautomator`, `input`, `am`,
//!   `pm`) → `ictl_protocol::Response`. Coordinates are those of the latest screenshot (its long edge at most
//!   [`MAX_SCREENSHOT_EDGE`] pixels), as on HarmonyOS; the executor maps them to the display's pixels.
//! - [`Shell`] and [`Images`]: what the host brings. No sockets, processes or runtime of its own besides
//!   [`ictl_rt`]'s timers, so the same executor runs natively and in the browser.
//! - `native` feature: [`server::AdbServer`], a client of the local adb server (TCP 5037), and
//!   [`NativeImages`] on the `image` crate.
//! - [`text`]: parsers for shell and uiautomator output (shared with the browser's Android code).
//!
//! [`ictl_ios`]: https://docs.rs/ictl-ios
//! [`ictl_hdc`]: https://docs.rs/ictl-hdc

mod executor;
#[cfg(feature = "native")]
mod native_images;
#[cfg(feature = "native")]
pub mod server;
pub mod text;

pub use executor::{AndroidExecutor, MAX_SCREENSHOT_EDGE, View};
#[cfg(feature = "native")]
pub use native_images::NativeImages;

use std::future::Future;
use std::time::Duration;

/// A device's shell: runs a command and gives its standard output as bytes (binary-safe: `screencap -p`). The
/// command is one `sh -c` line; quote arguments with [`text::quote`]. A command that doesn't finish within
/// `timeout` is an error
pub trait Shell {
    fn exec(&self, command: &str, timeout: Duration) -> impl Future<Output = anyhow::Result<Vec<u8>>>;
}

/// A region of an image in its own pixels
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Pixels, the host's: the browser uses `createImageBitmap` and `OffscreenCanvas`, a native host the `image` crate
pub trait Images {
    /// `image` (PNG or JPEG) cropped to `crop` and scaled to `width` x `height`, as a JPEG
    fn render_jpeg(
        &self,
        image: Vec<u8>,
        crop: Rect,
        width: u32,
        height: u32,
    ) -> impl Future<Output = anyhow::Result<Vec<u8>>>;
}

#[cfg(test)]
mod tests;
