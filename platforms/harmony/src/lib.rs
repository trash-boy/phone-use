//! HarmonyOS NEXT over HDC, without a host `hdc` binary.
//!
//! - [`proto`]: OpenHarmony HDC-over-USB wire format (USB/payload framing, handshake protobuf, TLV, RSA auth).
//! - [`HdcDevice`]: one authenticated HDC session over a caller-provided USB pipe ([`Transport`] + [`HdcDevice::feed`]).
//! - [`HdcDevice::execute`]: answers `phone_use_protocol::Request` JSON with `phone_use_protocol::Response` JSON using `uitest`,
//!   `snapshot_display`, `aa` and `bm` over HDC shell.
//!
//! The protocol core assumes no async runtime: the browser (`phone-use-console`, WebUSB) and tests plug in their own
//! I/O through [`Transport`] and [`Host`]. The opt-in `native` feature supplies nusb USB I/O, a tokio host and
//! a persisted RSA identity for the local daemon.

mod execution;
mod executor;
pub mod live;
#[cfg(all(feature = "native", not(target_arch = "wasm32")))]
pub mod native;
pub mod parse;
pub mod proto;
mod session;

pub use phone_use_protocol::screen::{MAX_SCREENSHOT_EDGE, View};
pub use proto::HdcKeypair;
pub use session::{Abort, AbortWait, HdcDevice, Host, Rect, Transport, UNAUTHORIZED_STATUS};

/// USB interface class/subclass/protocol of the HDC function on HarmonyOS devices.
pub const HDC_USB_CLASS: u8 = 0xff;
pub const HDC_USB_SUBCLASS: u8 = 0x50;
pub const HDC_USB_PROTOCOL: u8 = 0x01;

#[cfg(test)]
mod tests;
