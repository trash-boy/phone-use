//! iOS device stack in the browser (v2, docs/v2-browser-stack.md): WebUSB → usbmux → lockdown pairing →
//! CoreDeviceProxy tunnel (jktcp) → RSD services, all in the page so no protocol round trip crosses the WAN.
//!
//! `usbmux` is target independent (unit tested natively); the WebUSB pump, pairing storage, tunnel and the
//! `IosDevice` JS API are wasm32 only.

#[cfg(target_arch = "wasm32")]
mod device;
pub mod live;
#[cfg(target_arch = "wasm32")]
pub mod pairing;
#[cfg(target_arch = "wasm32")]
pub mod session;
#[cfg(target_arch = "wasm32")]
pub mod tunnel;
#[cfg(target_arch = "wasm32")]
pub mod usb;
pub mod usbmux;
#[cfg(target_arch = "wasm32")]
pub mod wda_setup;

#[cfg(target_arch = "wasm32")]
pub use device::{IosDevice, ios_forget_pair_record, ios_pair_record, ios_store_pair_record};
#[cfg(target_arch = "wasm32")]
pub use session::IosSession;
#[cfg(target_arch = "wasm32")]
pub use wda_setup::IosSetup;
