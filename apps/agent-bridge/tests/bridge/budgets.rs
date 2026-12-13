use super::*;
use base64::Engine;
use phone_use_gateway::{
    attachments::ReferenceImage,
    model::{FollowUp, Model, Observation, PlanRequest},
};
use phone_use_protocol::planner::{MAX_REFERENCE_BYTES, MAX_SCREEN_BYTES, base64_bytes};
use std::collections::HashMap;
use tokio_util::sync::CancellationToken;

#[test]
fn invalid_bridge_model_names_fail_before_server_startup() {
    for (provider, prefix) in [("cc", "CC"), ("codex", "CODEX")] {
        for name in ["invalid name", "-flag", "model[broken]", &"m".repeat(201)] {
            let env = HashMap::from([
                ("LLM_BACKEND".into(), provider.into()),
                (format!("{prefix}_MODELS"), format!("default,{name}")),
                (format!("{prefix}_MODEL"), "default".into()),
            ]);
            assert!(Model::new(&env).is_err(), "{prefix} accepted {name}");
        }
    }
}

#[tokio::test]
async fn full_reference_budget_and_repeated_screen_reach_the_planner() {
    let bridge = Bridge::new(Backend::Claude, &[]);
    let model = Model::new(&HashMap::from([
        ("LLM_BACKEND".into(), "cc".into()),
        ("CC_SOCKET".into(), bridge.root.path("bridge.sock").to_str().unwrap().into()),
        ("CC_MODELS".into(), "contract[1m]".into()),
        ("CC_MODEL".into(), "contract[1m]".into()),
    ]))
    .unwrap();
    // Synthetic bytes start at the planning boundary after upload validation.
    // A fresh session receives full content even when the envelope includes a
    // follow-up for reuse. The image must not be counted twice at the CLI.
    let encoded = |len| base64::engine::general_purpose::STANDARD.encode(vec![42u8; len]);
    let obs = Observation::from_value(json!({"imageBase64":encoded(MAX_SCREEN_BYTES)}));
    let sizes = [MAX_REFERENCE_BYTES - 1, MAX_REFERENCE_BYTES - 1, MAX_REFERENCE_BYTES, MAX_REFERENCE_BYTES, 1, 1];
    let references: Vec<_> = sizes
        .iter()
        .enumerate()
        .map(|(i, &len)| ReferenceImage {
            name: format!("ref-{i}.png"),
            url: format!("https://example.invalid/{i}"),
            content: json!({"type":"image_url", "image_url":{"url":format!("data:image/png;base64,{}",encoded(len))}}),
        })
        .collect();
    let reply = model
        .plan(
            PlanRequest {
                instruction: "Inspect the synthetic input",
                observation: &obs,
                history: vec![],
                follow_up: Some(FollowUp::default()),
                images: &references,
                session: Some("budget"),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let expected = sizes.into_iter().map(base64_bytes).sum::<usize>() + base64_bytes(MAX_SCREEN_BYTES);
    assert_eq!(reply["message"], expected.to_string());
}
