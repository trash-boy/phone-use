//! iOS device stack in the browser (v2, docs/v2-browser-stack.md): WebUSB → usbmux → lockdown pairing →
//! CoreDeviceProxy tunnel (jktcp) → RSD services, all in the page so no protocol round trip crosses the WAN.
//!
//! `usbmux` is target independent (unit tested natively); the WebUSB pump, pairing storage, tunnel and the
//! `IosDevice` JS API are wasm32 only.

pub mod usbmux;
