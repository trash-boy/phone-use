#![cfg(feature = "native")]

use phone_use_android::{AndroidExecutor, NativeImages, server::AdbServer};
use phone_use_protocol::Response;
use serde_json::json;
use std::time::Instant;

/// Use a disposable emulator displaying a static screen. Do not log its contents.
#[tokio::test]
#[ignore = "requires PHONE_USE_TEST_EMULATOR and an optional PHONE_USE_ANDROID_UI_DEX"]
async fn emulator_window_reads() {
    let serial = std::env::var("PHONE_USE_TEST_EMULATOR").unwrap();
    assert!(serial.strip_prefix("emulator-").is_some_and(|port| port.parse::<u16>().is_ok()));
    let accelerated = phone_use_protocol::env::get_os(phone_use_protocol::env::ANDROID_UI_DEX)
        .is_some_and(|path| std::path::Path::new(&path).is_absolute());
    let shell = AdbServer::default().shell(&serial);
    let mut executor = AndroidExecutor::new(serial, shell, NativeImages);
    for n in 0..6 {
        let start = Instant::now();
        let response = executor.handle_json(json!({"op":"list_elements","filter":"","limit":120})).await;
        let timing = executor.take_timing();
        let Response::Text { text, .. } = response else { panic!("no hierarchy") };
        let rows = text.matches("@(").count();
        println!("read {n}: {} ms, {rows} elements, {timing}", start.elapsed().as_millis());
        assert!(rows > 0);
        assert_eq!(timing.contains("windows="), accelerated);
        assert_eq!(timing.contains("uiautomator="), !accelerated);
    }
    // The gateway's 1-second budget applies to elements, not to JPEG encoding.
    let observation = executor.handle_json(json!({"op":"observe", "limit":80, "snapshot_timeout_ms":1000})).await;
    let Response::Text { text, .. } = observation else { panic!("no observation") };
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    let has_elements = value["elementsText"].as_str().is_some_and(|s| s.contains("@("));
    println!("combined observation: elements={has_elements}, {}", value["timings"]);
    assert!(value["imageBase64"].as_str().is_some_and(|s| !s.is_empty()));
    if accelerated {
        assert!(has_elements && value.get("elementsError").is_none());
        assert!(executor.take_timing().contains("windows="));
    }
}
