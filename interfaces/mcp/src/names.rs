//! Permanent input aliases. Catalogs and policy code always use canonical names.
use serde_json::{Map, Value};

/// The sole directory of legacy names and their canonical equivalents.
pub const TOOL_ALIASES: &[(&str, &str)] = &[
    ("iphone_app_logs", "phone_app_logs"),
    ("iphone_crash_reports", "phone_crash_reports"),
    ("iphone_install_app", "phone_install_app"),
    ("iphone_launch_app", "phone_launch_app"),
    ("iphone_list_apps", "phone_list_apps"),
    ("iphone_list_devices", "phone_list_devices"),
    ("iphone_list_elements", "phone_list_elements"),
    ("iphone_long_press", "phone_long_press"),
    ("iphone_open_url", "phone_open_url"),
    ("iphone_press_button", "phone_press_button"),
    ("iphone_screenshot", "phone_screenshot"),
    ("iphone_scroll_collect", "phone_scroll_collect"),
    ("iphone_select_device", "phone_select_device"),
    ("iphone_status", "phone_status"),
    ("iphone_swipe", "phone_swipe"),
    ("iphone_tap", "phone_tap"),
    ("iphone_tap_element", "phone_tap_element"),
    ("iphone_terminate_app", "phone_terminate_app"),
    ("iphone_type_text", "phone_type_text"),
    ("iphone_uninstall_app", "phone_uninstall_app"),
    ("iphone_wait_for", "phone_wait_for"),
    ("iphone_web_eval", "phone_web_eval"),
    ("iphone_web_targets", "phone_web_targets"),
    ("iphone_batch", "phone_batch"),
    ("iphone_confirm", "phone_confirm"),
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
    if legacy {
        for tool in &mut tools {
            if let Some(&(name, _)) = TOOL_ALIASES.iter().find(|&&(_, canonical)| canonical == tool.name) {
                tool.name = name.into();
            }
        }
    }
    tools
}
