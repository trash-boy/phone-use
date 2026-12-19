//! Android over ADB: the same `phone_use_protocol` requests and answers as the iOS ([`phone_use_ios`]) and HarmonyOS
//! ([`phone_use_harmony`]) executors, so a host drives every phone through one interface.
//!
//! - [`AndroidExecutor`]: `phone_use_protocol::Request` → shell commands (`screencap`, `uiautomator`, `input`, `am`,
//!   `pm`) → `phone_use_protocol::Response`. Coordinates are those of the latest screenshot (its long edge at most
//!   [`MAX_SCREENSHOT_EDGE`] pixels), as on HarmonyOS; the executor maps them to the display's pixels.
//! - [`Shell`] and [`Images`]: what the host brings. No sockets, processes or runtime of its own besides
//!   [`phone_use_runtime`]'s timers, so the same executor runs natively and in the browser.
//! - `native` feature: [`server::AdbServer`], a client of the local adb server (TCP 5037), and
//!   [`NativeImages`] on the `image` crate.
//! - [`text`]: parsers for shell and uiautomator output (shared with the browser's Android code).
//!
//! [`phone_use_ios`]: https://docs.rs/phone-use-ios
//! [`phone_use_harmony`]: https://docs.rs/phone-use-harmony

mod executor;
#[cfg(feature = "native")]
mod native_images;
#[cfg(feature = "native")]
pub mod server;
pub mod text;

/// Only trusted, locally built adapters belong here. Keep the binary off the
/// RPC surface. Native ADB and WebUSB use the same ephemeral shell process.
pub fn window_reader_command(dex: &[u8]) -> Option<String> {
    use base64::Engine;
    if !dex.starts_with(b"dex\n") || dex.len() > 24 * 1024 {
        return None;
    }
    let data = base64::engine::general_purpose::STANDARD.encode(dex);
    Some(format!(
        r#"[ "$(getprop ro.build.version.sdk)" -ge 34 ] || exit 1
umask 077
dir=$(mktemp -d /data/local/tmp/phone-use.XXXXXXXX) || exit 1
trap 'if [ -d "$dir" ]; then rm -f "$dir/ui.dex"; rmdir "$dir"; fi' EXIT HUP INT TERM
printf %s '{data}' | base64 -d > "$dir/ui.dex" && chmod 400 "$dir/ui.dex" &&
CLASSPATH=/system/framework/uiautomator.jar:"$dir/ui.dex" app_process / phoneuse.WindowReader "$dir""#
    ))
}

/// Accept only multi-window replies, including the XML declaration emitted
/// by the previous adapter. Never infer window layers from a single root.
pub fn window_reader_envelope(xml: &str) -> bool {
    let body = xml.trim();
    let body = if body.starts_with("<?xml ") {
        let Some((_, rest)) = body.split_once("?>") else { return false };
        rest.trim_start()
    } else {
        body
    };
    body.starts_with("<displays>") && body.ends_with("</displays>")
}

pub use executor::{AndroidExecutor, MAX_JPEG_BYTES};
#[cfg(feature = "native")]
pub use native_images::NativeImages;
pub use phone_use_execution as execution_core;
pub use phone_use_protocol::screen::{Display, MAX_SCREENSHOT_EDGE, Rect, View};

use std::future::Future;
use std::time::Duration;

/// A device's shell: runs a command and gives its standard output as bytes (binary-safe: `screencap -p`), whatever
/// its exit status. The command is one `sh -c` line; quote arguments with [`text::quote`]. A command that doesn't
/// finish within `timeout` is an error. A host with a faster or richer channel than the shell (scrcpy's control
/// socket in the browser) also types and presses keys through it
pub trait Shell {
    fn exec(&self, command: &str, timeout: Duration) -> impl Future<Output = anyhow::Result<Vec<u8>>>;

    /// Only the native daemon's local USB transport can consume an enrolled pattern.
    #[cfg(all(feature = "native", target_os = "macos"))]
    fn pattern_host(&self) -> Option<&server::AdbShell> {
        None
    }

    /// Optional fresh multi-window observation for list/observe only. None uses the stock CLI.
    fn read_windows(&self, _timeout: Duration) -> impl Future<Output = Option<String>> {
        async { None }
    }

    /// A guarded coordinate input may not use a cached viewport or resumed-app fallback.
    fn requires_live_geometry(&self) -> bool {
        false
    }
    /// Independent of video capture, so a browser can start both probes together.
    fn focused_window(&self) -> impl Future<Output = Option<String>> {
        async { executor::guarded_window(self, Duration::from_secs(3)).await.ok().flatten() }
    }
    /// The host can bind an observation to the live focused window and video.
    /// Called synchronously after geometry and focus probes, before any contact.
    fn gesture_current(&self, _window: Option<&str>) -> bool {
        true
    }
    /// The final native contact path, after viewport mapping and rounding.
    /// Hosts without a video source retain their existing context check.
    fn gesture_current_at(
        &self,
        window: Option<&str>,
        _intent: execution_core::gesture::AtomicGesture,
        _display: Option<Display>,
    ) -> bool {
        self.gesture_current(window)
    }
    /// Finite gesture transport: wait for the atomic OS command independently of business abort.
    fn gesture(&self, command: &str, timeout: Duration) -> impl Future<Output = anyhow::Result<Vec<u8>>> {
        self.exec(command, timeout)
    }
    /// A host with an ordered video control stream can send the same already
    /// checked contact without reparsing a shell string. Choose one transport
    /// before dispatch, never retry a possibly delivered contact on another.
    fn gesture_at(
        &self,
        _intent: execution_core::gesture::AtomicGesture,
        _display: Option<Display>,
        command: &str,
        timeout: Duration,
    ) -> impl Future<Output = anyhow::Result<Vec<u8>>> {
        self.gesture(command, timeout)
    }
    /// Narrow cleanup entry. Never issue Down/Move here and never inherit business cancellation.
    fn release_contact(
        &self,
        permit: execution_core::gesture::CleanupPermit,
        point: (f64, f64),
        timeout: Duration,
    ) -> impl Future<Output = anyhow::Result<Vec<u8>>> {
        async move {
            if permit.point() != point {
                return Err(execution_core::context::ExecutionError::ContextChanged.into());
            }
            execution_core::control::cleanup_scope(
                permit,
                self.exec(&format!("input motionevent UP {:.0} {:.0} 2>&1", point.0, point.1), timeout),
            )
            .await?
        }
    }

    /// Types any text into the focused field (scrcpy's clipboard paste: Chinese, emoji). `Ok(false)`: this host
    /// can't, and the shell's `input text` (ASCII) or the ADBKeyBoard input method is used instead
    fn paste(&self, _text: &str) -> impl Future<Output = anyhow::Result<bool>> {
        async { Ok(false) }
    }

    /// Known paste capability, without sending input. None preserves legacy hosts that only implement paste.
    fn text_paste_available(&self) -> Option<bool> {
        None
    }

    /// Bounded atomic text paste. Errors mean unknown delivery, never permission to retry.
    fn paste_for_text(&self, text: &str, _timeout: Duration) -> impl Future<Output = anyhow::Result<bool>> {
        self.paste(text)
    }

    /// Core text key path. Hosts must await release independently of business cancellation;
    /// a release timeout/error is Unknown and quarantines further writes.
    fn key_for_text(&self, code: u32, _timeout: Duration) -> impl Future<Output = anyhow::Result<bool>> {
        self.key(code)
    }

    /// Presses and releases an Android key code. `Ok(false)`: `input keyevent` is used instead
    fn key(&self, _code: u32) -> impl Future<Output = anyhow::Result<bool>> {
        async { Ok(false) }
    }
}

/// A picture of the display from a live source (a video stream), possibly smaller than the display
pub struct Frame<B> {
    pub bitmap: B,
    /// The display it shows, when known: the bitmap may be scaled down from it
    pub display: Option<Display>,
    /// The bytes the source spent on it, and what the source is: for the timings
    pub source_bytes: usize,
    pub source_format: String,
}

/// Already acquired pixels with source provenance; repeated copies of an old video frame keep its sequence/age.
pub struct PixelEvidence {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub sequence: u64,
    pub source_epoch: u64,
    pub age: Duration,
    pub geometry: Option<Display>,
    pub source: execution_core::settle::EvidenceSource,
}

/// Pixels, the host's: the browser uses `createImageBitmap` and `OffscreenCanvas`, a native host the `image` crate
pub trait Images {
    /// Only for intermediate calculator reads with a separate full-size live guard.
    fn calculator_preview(&self) -> bool {
        false
    }

    /// Only advertise already-arrived frames or a host-measured cheap, cancellable screenshot source.
    fn stability_sources(&self) -> Vec<execution_core::settle::EvidenceSource> {
        vec![]
    }
    fn stability_pixels(&self) -> impl Future<Output = anyhow::Result<Option<PixelEvidence>>> {
        async { Ok(None) }
    }

    /// A decoded picture
    type Bitmap;

    /// A PNG or JPEG decoded
    fn decode(&self, image: Vec<u8>) -> impl Future<Output = anyhow::Result<Self::Bitmap>>;

    /// Decoded RGBA for explicitly requested pixel observation. Automatic probes never acquire screenshots.
    fn rgba(&self, _bitmap: &Self::Bitmap) -> Option<Vec<u8>> {
        None
    }

    /// Its width and height in pixels
    fn size(&self, bitmap: &Self::Bitmap) -> (u32, u32);

    /// `crop` of it (in its own pixels) scaled to `width` x `height`, as a JPEG small enough for the relay
    fn render_jpeg(
        &self,
        bitmap: &Self::Bitmap,
        crop: Rect,
        width: u32,
        height: u32,
    ) -> impl Future<Output = anyhow::Result<Vec<u8>>>;

    /// The display now from a live source faster than `screencap` (scrcpy's video). `None`: `screencap -p` is used
    fn frame(&self) -> impl Future<Output = anyhow::Result<Option<Frame<Self::Bitmap>>>> {
        async { Ok(None) }
    }
}

#[cfg(test)]
mod tests;
