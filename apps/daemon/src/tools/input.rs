//! Acting at a point or on an element: taps, touches, long presses, swipes, typing

mod gesture;
mod search;

pub(crate) use gesture::Stroke;
pub(crate) use search::{TapResolution, TapTarget};

#[cfg(test)]
mod tests;
