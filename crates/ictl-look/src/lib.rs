//! Looking at an iPhone's screen, the pure parts the daemon (`ictl-daemon`) and the browser executor (`ictl-ios`, on
//! wasm32 too) share, so a fix in one reaches the other:
//!
//! - [`imaging`]: screenshot geometry and captions, picture fingerprints and how much they moved
//! - [`settle`]: when the screen has settled after an action (thresholds, timings, decisions, texts)
//! - [`change`]: whether an action changed the screen, and the same action leaving it unchanged again and again
//!
//! Nothing here reads the phone or decodes a picture: the callers read, decode, and ask.

pub mod change;
pub mod imaging;
pub mod settle;
