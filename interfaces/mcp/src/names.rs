//! Permanent input aliases. Catalogs and policy code always use canonical names.
use serde_json::{Map, Value};

// This is a closed compatibility list, not a rule for inventing aliases for
// future tools. Keep the public pairs for clients that migrate old configs.
macro_rules! legacy_pairs {
    ($($suffix:literal),+ $(,)?) => {
        &[$((concat!("iphone_", $suffix), concat!("phone_", $suffix))),+]
    };
}

/// Historical tool spellings accepted by the parser. Catalogs are canonical.
pub const TOOL_ALIASES: &[(&str, &str)] = legacy_pairs![
    "app_logs",
    "crash_reports",
    "install_app",
    "launch_app",
    "list_apps",
    "list_devices",
    "list_elements",
    "long_press",
    "open_url",
    "press_button",
    "screenshot",
    "scroll_collect",
    "select_device",
    "status",
    "swipe",
    "tap",
    "tap_element",
    "terminate_app",
    "type_text",
    "uninstall_app",
    "wait_for",
    "web_eval",
    "web_targets",
    "batch",
    "confirm",
];

pub fn canonical_tool_name(name: &str) -> Option<&'static str> {
    if name == "phone_request_human_takeover" {
        return Some("phone_request_human_takeover");
    }
    TOOL_ALIASES.iter().find_map(|&(legacy, canonical)| (name == legacy || name == canonical).then_some(canonical))
}

/// Normalize before host validation, policy, activity logging, or dispatch. Unknown names remain unknown.
pub fn canonicalize_tool_call(name: &mut std::borrow::Cow<'static, str>, args: &mut Map<String, Value>) {
    if let Some(canonical) = canonical_tool_name(name) {
        *name = canonical.into();
    }
    if name == "phone_batch"
        && let Some(steps) = args.get_mut("steps").and_then(Value::as_array_mut)
    {
        for step in steps {
            if let Some(tool) = step.get("tool").and_then(Value::as_str).and_then(canonical_tool_name) {
                step["tool"] = tool.into();
            }
        }
    }
}

/// Apply only at tools/list boundaries, after canonical policy/schema construction.
pub fn advertised_tool_names(tools: Vec<crate::Tool>) -> Vec<crate::Tool> {
    tool_names_with_legacy(tools, legacy_tool_names_enabled())
}

pub fn legacy_tool_names_enabled() -> bool {
    std::env::var(phone_use_protocol::env::LEGACY_TOOL_NAMES).is_ok_and(|v| v == "1")
}

pub fn tool_names_with_legacy(mut tools: Vec<crate::Tool>, legacy: bool) -> Vec<crate::Tool> {
    for tool in &mut tools {
        if let Some(&(old, current)) =
            TOOL_ALIASES.iter().find(|&&(old, current)| tool.name == current || tool.name == old)
        {
            tool.name = if legacy { old } else { current }.into();
        }
    }
    tools
}
