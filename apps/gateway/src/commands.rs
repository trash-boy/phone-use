use crate::error::{ApiError, Result};
use phone_use_protocol::ArgPolicy;
use serde_json::Value;

/// 远端模型的工具调用 → 守护进程请求（JSON）。参数检查使用 M1 契约，
/// 按严格口径：只收 JSON 原生类型、不认识的参数报错、网址只许 http/https/tel/sms/mailto
pub fn command_request(tool: &str, args: &Value) -> Result<Value> {
    Ok(parse_command(tool, args)?.1)
}

/// Keep the typed operation for receipt classification alongside its wire representation.
pub(crate) fn parse_command(tool: &str, args: &Value) -> Result<(phone_use_protocol::Request, Value)> {
    let values = args.as_object().ok_or_else(|| ApiError::new(400, "Invalid command args"))?;
    let request = phone_use_mcp::contract::convert_tool_call(
        tool,
        values,
        &phone_use_mcp::contract::ParseContext::new(ArgPolicy::Strict, phone_use_mcp::contract::TrustPolicy::Remote),
    )
    .and_then(phone_use_mcp::contract::ParsedInvocation::into_plain_request)
    .map_err(|e| ApiError::contract(&e))?;
    let wire = serde_json::to_value(&request).map_err(|_| ApiError::new(400, "Invalid command args"))?;
    Ok((request, wire))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn command_aliases_share_success_and_policy_errors() {
        assert_eq!(
            command_request("iphone_tap", &json!({"x":2,"y":3})).unwrap(),
            command_request("phone_tap", &json!({"x":2,"y":3})).unwrap()
        );
        let rows: Vec<Value> =
            serde_json::from_str(include_str!("../../../interfaces/mcp/tests/fixtures/remote-denied.json")).unwrap();
        for row in rows {
            let canonical = row["tool"].as_str().unwrap();
            let legacy = phone_use_mcp::TOOL_ALIASES.iter().find(|&&(_, name)| name == canonical).unwrap().0;
            let actual = command_request(legacy, &row["args"]).unwrap_err();
            let expected = command_request(canonical, &row["args"]).unwrap_err();
            assert_eq!(actual.status, expected.status);
            assert_eq!(actual.message, expected.message);
        }
    }
    #[test]
    fn remote_command_rejects_legacy_boundary_table_without_socket() {
        let rows: Vec<Value> =
            serde_json::from_str(include_str!("../../../interfaces/mcp/tests/fixtures/remote-denied.json")).unwrap();
        for row in rows {
            let error =
                command_request(row["tool"].as_str().unwrap(), &row["args"]).expect_err(row["label"].as_str().unwrap());
            assert_eq!(error.status, 400);
        }
    }
    #[test]
    fn model_swipe_optional_nulls_are_defaults_and_required_nulls_are_invalid() {
        let swipe =
            command_request("phone_swipe", &json!({"from_x":1,"from_y":2,"to_x":3,"to_y":4,"seconds":null})).unwrap();
        assert_eq!(swipe["seconds"], 0.3);
        assert_eq!(
            command_request("phone_swipe", &json!({"from_x":null,"from_y":2,"to_x":3,"to_y":4})).unwrap_err().message,
            "Invalid from_x"
        );
    }
    #[test]
    fn native_protocol_and_limits() {
        assert_eq!(command_request("phone_tap", &json!({"x":2,"y":3})).unwrap()["op"], "tap");
        for v in [json!({"x":-1,"y":3}), json!({"x":2,"y":3,"extra":true}), json!({"x":"2","y":3})] {
            assert!(command_request("phone_tap", &v).is_err());
        }
        assert!(command_request("phone_screenshot", &json!({"x":1})).is_err());
        assert!(command_request("phone_open_url", &json!({"url":"file:///etc/passwd"})).is_err());
        assert!(command_request("phone_select_device", &json!({"device":"x"})).is_err());
        assert_eq!(command_request("phone_press_button", &json!({"button":"back"})).unwrap()["button"], "back");
        let unknown = command_request("phone_unknown", &json!({})).unwrap_err();
        assert!(unknown.message.starts_with("Unknown or unsupported tool"), "{}", unknown.message);
        assert_eq!(command_request("phone_tap", &json!({"y":3})).unwrap_err().message, "Invalid x");
    }
}

#[cfg(test)]
mod upstream_compatibility {
    use super::*;
    use serde_json::json;
    #[test]
    fn text_replace_is_an_explicit_native_operation() {
        assert_eq!(
            command_request("phone_type_text", &json!({"text":"new","replace":true})).unwrap(),
            json!({"op":"replace_text","text":"new","submit":false})
        );
        assert!(command_request("phone_type_text", &json!({"text":"new","unknown":true})).is_err());
    }
    #[test]
    fn cropped_screenshot_geometry_maps_to_device_points() {
        assert_eq!(
            crate::gateway::coordinate_mapping(&json!({"geometry":{"region":{"x":10,"y":20},"coordinate_scale":2.0}})),
            json!({"offsetX":10,"offsetY":20,"scaleX":0.5,"scaleY":0.5})
        );
    }
}
