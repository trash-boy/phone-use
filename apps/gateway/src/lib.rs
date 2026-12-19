#[cfg(feature = "ios-signing")]
pub mod apple;
#[cfg(not(feature = "ios-signing"))]
#[path = "apple_stub.rs"]
pub mod apple;
pub mod attachments;
pub mod browser;
mod client_log;
pub mod commands;
mod control;
pub mod error;
pub mod event_log;
pub mod gateway;
pub mod identity;
pub mod mcp;
pub mod mcp_activity;
pub mod model;
mod ocr;
pub use phone_use_protocol::relay;
pub mod server;
mod services;
pub mod static_files;
mod target;
pub mod tasks;

mod heartbeat;

mod transport_diagnostics;

pub mod embedded;
pub use embedded::{Embedded, EmbeddedConfig};
