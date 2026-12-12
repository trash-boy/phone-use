//! Looking at an iPhone's screen, the pure parts the daemon (`phone-use-daemon`) and the browser executor (`phone-use-ios`, on
//! wasm32 too) share, so a fix in one reaches the other:
//!
//! - [`imaging`]: screenshot geometry and captions, picture fingerprints and how much they moved
//! - [`settle`]: when the screen has settled after an action (thresholds, timings, decisions, texts)
//! - [`change`]: whether an action changed the screen, and the same action leaving it unchanged again and again
//! - [`observe`]: what the agent reads about the screen: the element list, selectors, alert notes, waiting for an
//!   element to appear or go
//!
//! Nothing here reads the phone or decodes a picture: the callers read, decode, and ask.

pub mod change;
pub mod imaging;
pub mod observe;
pub mod settle;
