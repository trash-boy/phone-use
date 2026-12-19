#[cfg(target_arch = "wasm32")]
mod actions;
#[cfg(target_arch = "wasm32")]
pub mod android;
#[cfg(any(target_arch = "wasm32", test))]
mod continuity;
#[cfg(any(target_arch = "wasm32", test))]
mod diagnostics;
#[cfg(any(target_arch = "wasm32", test))]
mod fleet;
pub use phone_use_android::text as android_text;
#[cfg(target_arch = "wasm32")]
mod client;
#[cfg(target_arch = "wasm32")]
mod frame_guard;
#[cfg(any(target_arch = "wasm32", test))]
mod guide_text;
#[cfg(target_arch = "wasm32")]
pub mod harmony;
pub mod identity;
#[cfg(target_arch = "wasm32")]
pub mod image;
pub mod interaction;
pub mod ios;
#[cfg(target_arch = "wasm32")]
mod js;
#[cfg(target_arch = "wasm32")]
mod polling;
#[cfg(any(target_arch = "wasm32", test))]
mod video_noise;
#[cfg(target_arch = "wasm32")]
pub use interaction::{pointer_command_js, to_phone_point_js};
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::prelude::*;
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen(js_name = canonicalUID)]
pub fn canonical_uid_js(value: JsValue) -> Result<String, JsValue> {
    identity::canonical_uid(&value.as_string().ok_or_else(|| js::error("Invalid device UID"))?).map_err(js::error)
}
#[cfg(target_arch = "wasm32")]
pub use android::*;
#[cfg(target_arch = "wasm32")]
pub use client::BrowserClient;

#[cfg(target_arch = "wasm32")]
mod ui;

/// The source revision this page was built from (`PHONE_USE_BUILD_REVISION` at build time; `dev` otherwise). The
/// gateway's `/api/config` says its own: they differ when a tab was left open across a deploy
pub const BUILD: &str = match (option_env!("PHONE_USE_BUILD_REVISION"), option_env!("ICTL_BUILD_REVISION")) {
    (Some(v), _) | (None, Some(v)) => v,
    (None, None) => "dev",
};
#[cfg(target_arch = "wasm32")]
pub use ui::mount;

#[cfg(any(target_arch = "wasm32", test))]
mod mount;

#[cfg(any(target_arch = "wasm32", test))]
mod viewer_panels;

#[cfg(any(target_arch = "wasm32", test))]
mod local_tasks;

#[cfg(test)]
#[path = "ui/translations.rs"]
mod ui_translations;
