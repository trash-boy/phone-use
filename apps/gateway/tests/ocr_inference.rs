//! The release worker and pinned model files are provisioned explicitly in CI.
//! This test never contacts a provider or takes a screenshot from a device.
use base64::Engine;
use phone_use_gateway::model::{Model, Observation};
use serde_json::json;
use std::collections::HashMap;
use tokio_util::sync::CancellationToken;

#[tokio::test]
#[ignore = "requires OCR_WORKER and OCR_MODEL_DIR with the pinned PP-OCRv5 assets"]
async fn bilingual_text_and_crop_mapping_through_the_rust_worker() {
    let image = include_bytes!("fixtures/ocr-bilingual.png");
    let observation = Observation::from_value(json!({
        "imageBase64": base64::engine::general_purpose::STANDARD.encode(image),
        "coordinateMapping": {"offsetX":10.0, "offsetY":20.0, "scaleX":0.5, "scaleY":0.5}
    }));
    for mode in ["ocr", "hybrid", "image"] {
        let config = HashMap::from([
            ("AI_OBSERVATION".into(), mode.into()),
            ("OCR_WORKER".into(), std::env::var("OCR_WORKER").unwrap()),
            ("OCR_MODEL_DIR".into(), std::env::var("OCR_MODEL_DIR").unwrap()),
        ]);
        let model = Model::new(&config).unwrap();
        let output = model.recognize(&observation, CancellationToken::new()).await;
        if mode == "image" {
            assert!(output.is_none());
            continue;
        }
        let result = output.unwrap().unwrap();
        assert_eq!(result["width"], 384);
        assert_eq!(result["height"], 160);
        let lines = result["lines"].as_array().unwrap();
        let text: String = lines.iter().map(|line| line["text"].as_str().unwrap()).collect();
        println!("{mode}: {text}");
        assert!(text.contains("设置中心") && text.replace(' ', "").contains("Phone123"));
        for line in lines {
            assert!(line["confidence"].as_f64().unwrap() > 0.5);
            for i in 0..4 {
                for (axis, offset) in [10.0, 20.0].iter().enumerate() {
                    let pixel = line["imagePolygon"][i][axis].as_f64().unwrap();
                    let point = line["phonePolygon"][i][axis].as_f64().unwrap();
                    assert!((point - (offset + pixel * 0.5)).abs() < 0.001);
                }
            }
        }
    }
}
