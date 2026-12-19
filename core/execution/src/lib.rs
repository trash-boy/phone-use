//! Local, transport-independent selector, wait, evidence settle and scroll traversal policy.
//! Backends and their futures may be !Send; the owning actor awaits them without spawning.
pub mod calculator;
pub mod collection;
pub mod context;
pub mod gesture;
pub mod identity;
pub mod model;
pub mod scroll;
pub mod selector;
pub mod settle;
pub mod text;
pub mod wait;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

#[cfg(test)]
mod m3_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod text_tests;
#[cfg(test)]
mod x1_tests;

pub mod control;

#[cfg(test)]
mod wda_supervisor_tests;

pub mod wda_supervisor;
