//! Local, transport-independent execution policy. M2a owns selector and read-only wait only.
//! Backends and their futures may be !Send; the owning actor awaits them without spawning.
pub mod context;
pub mod model;
pub mod selector;
pub mod wait;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

#[cfg(test)]
mod tests;
