//! Native control of iOS 27 and later, without WebDriverAgent (`PHONE_USE_IOS_BACKEND`, docs/dev/ios27-native.md):
//! the screen through remoteAXService (`phone_use_ios_ax`, made into the element tree WDA's `/source` gives), touches,
//! keys and Home through HID, text through the pasteboard, apps and links through CoreDevice AppService, the lock
//! state through lockdown.
//!
//! The tools keep their WDA code; where WDA isn't there they come here when [`Daemon::native`] says so.

mod app;
mod ax;
mod hid;
mod unlock;

#[cfg(test)]
mod tests;

use phone_use_ios_device::DeviceInfo;

use super::*;
use crate::config::IosBackend;

pub(crate) use ax::AX_WAIT;
pub(super) use unlock::TOUCH_LANDS;

/// See [`IosBackend::drives_natively`]
fn native_for(backend: IosBackend, info: Option<&DeviceInfo>) -> bool {
    backend.drives_natively(info)
}

impl Daemon {
    /// The current phone is driven natively (no WDA): see [`native_for`]
    pub(crate) fn native(&self, g: &Inner) -> bool {
        native_for(self.cfg.ios_backend, g.info.as_ref())
            && !(g.current_transport() == Some(phone_use_protocol::TransportKind::Wifi) && g.ios.wda.is_some())
    }
}
