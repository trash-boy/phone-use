//! HarmonyOS NEXT over HDC, without a host `hdc` binary.
//!
//! - [`proto`]: OpenHarmony HDC-over-USB wire format (USB/payload framing, handshake protobuf, TLV, RSA auth).
//! - [`HdcDevice`]: one authenticated HDC session over a caller-provided USB pipe ([`Transport`] + [`HdcDevice::feed`]).
//! - [`HdcDevice::execute`]: answers `ictl_protocol::Request` JSON with `ictl_protocol::Response` JSON using `uitest`,
//!   `snapshot_display`, `aa` and `bm` over HDC shell.
//!
//! No sockets, processes, files or async runtime: the browser (`ictl-web`, WebUSB) and native tests plug in their own
//! I/O through [`Transport`] and [`Host`].

mod executor;
pub mod live;
pub mod parse;
pub mod proto;
mod session;

pub use ictl_protocol::screen::{MAX_SCREENSHOT_EDGE, View};
pub use proto::HdcKeypair;
pub use session::{Abort, AbortWait, HdcDevice, Host, Rect, Transport, UNAUTHORIZED_STATUS};

/// USB interface class/subclass/protocol of the HDC function on HarmonyOS devices.
pub const HDC_USB_CLASS: u8 = 0xff;
pub const HDC_USB_SUBCLASS: u8 = 0x50;
pub const HDC_USB_PROTOCOL: u8 = 0x01;

#[cfg(test)]
mod tests;
