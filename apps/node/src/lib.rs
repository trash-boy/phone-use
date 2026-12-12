//! Android-direct backend for the Phone Use relay. The daemon bridge lives in the CLI.
use phone_use_protocol::Response;
pub use phone_use_relay::{Device, Node, RelayBackend, serve_in_process};
use serde_json::{Value, json};

/// adb doesn't say which USB device a serial is, and the gateway only checks these aren't zero: Google's vendor id
/// and the product id of its ADB interface
const ADB_VENDOR: u16 = 0x18d1;
const ADB_PRODUCT: u16 = 0x4ee7;

/// An Android phone: [`phone_use_android::AndroidExecutor`] over a shell (the local adb server's, natively)
pub struct AndroidDevice<S = phone_use_android::server::AdbShell, I = phone_use_android::NativeImages> {
    executor: phone_use_android::AndroidExecutor<S, I>,
    model: String,
}

impl AndroidDevice {
    pub fn adb(server: &phone_use_android::server::AdbServer, entry: &phone_use_android::server::DeviceEntry) -> Self {
        Self::new(&entry.serial, &entry.model, server.shell(entry.serial.clone()), phone_use_android::NativeImages)
    }
}

impl<S: phone_use_android::Shell, I: phone_use_android::Images> AndroidDevice<S, I> {
    pub fn new(serial: &str, model: &str, shell: S, images: I) -> Self {
        Self { executor: phone_use_android::AndroidExecutor::new(serial, shell, images), model: model.to_owned() }
    }
}

impl<S: phone_use_android::Shell, I: phone_use_android::Images> RelayBackend for AndroidDevice<S, I> {
    fn identity(&self) -> Value {
        let mut identity = json!({
            "platform": "android",
            "serialNumber": format!("android:{}", self.executor.serial()),
            "vendorId": ADB_VENDOR,
            "productId": ADB_PRODUCT,
        });
        if !self.model.is_empty() {
            identity["productName"] = json!(self.model);
        }
        identity
    }

    async fn handle(&mut self, request: Value) -> Response {
        self.executor.handle_json(request).await
    }

    fn prepare_cancellation(&mut self) -> Option<phone_use_android::execution_core::context::CancelHandle> {
        self.executor.prepare_cancellation()
    }

    fn take_timing(&mut self) -> String {
        self.executor.take_timing()
    }
}

#[cfg(test)]
mod gesture_tests;
