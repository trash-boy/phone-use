//! The shared, side-effect-free tool contract. Types and URL trust are independent.
use crate::{Step, ThenOpts, confirm_tool, contract_batch_steps, parse_then, tools_with};
pub use phone_use_protocol::ArgPolicy;
use phone_use_protocol::{Delivery, ErrorCode, ExecutionError, FailureStage, Request};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustPolicy {
    Local,
    Remote,
}
/// Selected by the authenticated host, never from tool arguments. Device-scoped endpoints cannot switch devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteScope {
    Device,
    Pool,
}
/// Legacy remote tool restrictions apply equally to Strict and Compatible input.
pub const REMOTE_BLOCKED_TOOLS: [&str; 7] = [
    "phone_app_logs",
    "phone_crash_reports",
    "phone_install_app",
    "phone_uninstall_app",
    "phone_web_targets",
    "phone_web_eval",
    "phone_confirm",
];
pub const REMOTE_BUTTONS: [&str; 5] = phone_use_protocol::tools::BUTTONS;
#[derive(Debug, Clone, Copy)]
pub struct ParseContext<'a> {
    pub args: ArgPolicy,
    pub trust: TrustPolicy,
    pub remote_scope: RemoteScope,
    pub capabilities: Option<&'a phone_use_protocol::CapabilitySnapshot>,
    pub capability_age_ms: u64,
}
impl<'a> ParseContext<'a> {
    pub fn new(args: ArgPolicy, trust: TrustPolicy) -> Self {
        Self { args, trust, remote_scope: RemoteScope::Device, capabilities: None, capability_age_ms: 0 }
    }
    pub fn with_remote_scope(mut self, scope: RemoteScope) -> Self {
        self.remote_scope = scope;
        self
    }
    pub fn with_capabilities(mut self, snapshot: &'a phone_use_protocol::CapabilitySnapshot, age_ms: u64) -> Self {
        self.capabilities = Some(snapshot);
        self.capability_age_ms = age_ms;
        self
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum SettlePolicy {
    Auto,
    Explicit(u64),
}
#[derive(Debug, Clone, PartialEq)]
pub enum HostCommand {
    ListDevices,
    SelectDevice(String),
    Confirm { action: String, detail: String },
    HumanTakeover { reason: String, timeout_seconds: f64, then: crate::Then },
}
#[derive(Clone, PartialEq)]
pub enum ParsedInvocation {
    Device { request: Request, then: ThenOpts, settle: SettlePolicy },
    Batch { steps: Vec<Step>, then: ThenOpts, settle: SettlePolicy },
    Host(HostCommand),
}
// Invocation diagnostics are structural only; nested Requests/Steps/HostCommands contain caller secrets.
impl std::fmt::Debug for ParsedInvocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Device { request, .. } => {
                f.debug_struct("Device").field("owner", &request_owner(request)).finish_non_exhaustive()
            }
            Self::Batch { steps, .. } => f.debug_struct("Batch").field("steps", &steps.len()).finish_non_exhaustive(),
            Self::Host(_) => f.write_str("Host { .. }"),
        }
    }
}
impl ParsedInvocation {
    /// Native command endpoints cannot execute MCP readback composition. Reject it instead of discarding it.
    pub fn into_plain_request(self) -> Result<Request, ToolContractError> {
        if matches!(&self, Self::Device { then, .. } if then.then != crate::Then::None) {
            return Err(unsupported());
        }
        self.into_request()
    }
    pub fn into_request(self) -> Result<Request, ToolContractError> {
        match self {
            Self::Device { request, .. } => Ok(request),
            Self::Host(HostCommand::ListDevices) => Ok(Request::ListDevices),
            Self::Host(HostCommand::SelectDevice(device)) => Ok(Request::SelectDevice { device, exact: false }),
            _ => Err(invalid()),
        }
    }
}
/// Diagnostics may name catalog fields and step numbers, never argument values or arbitrary unknown keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolContractError {
    pub code: ErrorCode,
    pub message: String,
    pub step: Option<usize>,
}
impl std::fmt::Display for ToolContractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(step) = self.step {
            write!(f, "{}: ", phone_use_l10n::trf!("第 {step} 步", "step {step}"))?;
        }
        f.write_str(&self.message)
    }
}
impl std::error::Error for ToolContractError {}
impl ToolContractError {
    pub fn envelope(&self, trace: phone_use_protocol::TraceContext) -> ExecutionError {
        let mut error = ExecutionError::new(self.code, Delivery::NotSent, FailureStage::Preflight, trace);
        error.message = self.to_string();
        error
    }
}
fn invalid() -> ToolContractError {
    ToolContractError { code: ErrorCode::InvalidArgument, message: "Invalid tool arguments".into(), step: None }
}
// Call only with a schema-confirmed name or a constant, never an arbitrary caller key.
fn invalid_field(key: &str) -> ToolContractError {
    ToolContractError { message: format!("Invalid {key}"), ..invalid() }
}
fn unsupported() -> ToolContractError {
    ToolContractError {
        code: ErrorCode::UnsupportedParameter,
        message: "Unsupported tool parameter".into(),
        step: None,
    }
}
fn unknown() -> ToolContractError {
    ToolContractError {
        code: ErrorCode::UnsupportedCapability,
        message: "Unknown or unsupported tool".into(),
        step: None,
    }
}

fn normalize(value: &Value, schema: &Value, cx: &ParseContext) -> Result<Value, ToolContractError> {
    let kind = schema["type"].as_str().ok_or_else(invalid)?;
    let value = match (kind, value) {
        ("string", Value::String(s))
            if s.chars().count() <= phone_use_protocol::tools::MAX_TEXT && !s.contains('\0') =>
        {
            value.clone()
        }
        ("number" | "integer", _) => {
            let n = value
                .as_f64()
                .or_else(|| if cx.args == ArgPolicy::Compatible { value.as_str()?.trim().parse().ok() } else { None })
                .filter(|v| v.is_finite())
                .ok_or_else(invalid)?;
            if kind == "integer" && (n < 0. || n.fract() != 0.) {
                return Err(invalid());
            }
            serde_json::json!(n)
        }
        ("boolean", Value::Bool(_)) => value.clone(),
        ("boolean", Value::String(s))
            if cx.args == ArgPolicy::Compatible
                && (s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("false")) =>
        {
            Value::Bool(s.eq_ignore_ascii_case("true"))
        }
        ("array", Value::Array(values)) => {
            if schema.get("minItems").and_then(Value::as_u64).is_some_and(|n| values.len() < n as usize)
                || schema.get("maxItems").and_then(Value::as_u64).is_some_and(|n| values.len() > n as usize)
            {
                return Err(invalid());
            }
            if schema["items"]["type"] == "number" {
                Value::Array(values.iter().map(|v| normalize(v, &schema["items"], cx)).collect::<Result<_, _>>()?)
            } else {
                value.clone()
            }
        }
        _ => return Err(invalid()),
    };
    if let Some(n) = value.as_f64()
        && (schema.get("minimum").and_then(Value::as_f64).is_some_and(|min| n < min)
            || schema.get("maximum").and_then(Value::as_f64).is_some_and(|max| n > max)
            || schema.get("exclusiveMinimum").and_then(Value::as_f64).is_some_and(|min| n <= min))
    {
        return Err(invalid());
    }
    if value.as_str().is_some_and(|s| {
        schema.get("maxLength").and_then(Value::as_u64).is_some_and(|n| s.chars().count() > n as usize)
    }) {
        return Err(invalid());
    }
    if schema["enum"].as_array().is_some_and(|xs| !xs.contains(&value)) {
        return Err(invalid());
    }
    Ok(value)
}
fn normalized(
    args: &Map<String, Value>,
    schema: &Map<String, Value>,
    cx: &ParseContext,
) -> Result<Map<String, Value>, ToolContractError> {
    let props = schema["properties"].as_object().ok_or_else(invalid)?;
    if args.keys().any(|key| !props.contains_key(key)) {
        return Err(unsupported());
    }
    let mut result = Map::new();
    for (key, value) in args {
        // Native legacy validation treats optional null as omission in BOTH modes. Required null stays an error.
        if value.is_null()
            && !schema["required"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|required| required.as_str() == Some(key.as_str()))
        {
            continue;
        }
        let value = if cx.args == ArgPolicy::Compatible && key == "then" && value == "" {
            Value::String("none".into())
        } else {
            value.clone()
        };
        let value = normalize(&value, &props[key], cx).map_err(|_| invalid_field(key))?;
        if matches!(key.as_str(), "x" | "y" | "from_x" | "from_y" | "to_x" | "to_y" | "width" | "height")
            && value.as_f64().is_some_and(|n| !(0.0..=phone_use_protocol::tools::MAX_COORDINATE).contains(&n))
        {
            return Err(invalid_field(key));
        }
        result.insert(key.clone(), value);
    }
    for key in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if !result.contains_key(key) {
            return Err(invalid_field(key));
        }
    }
    Ok(result)
}
pub fn validate_request(request: &Request, cx: &ParseContext) -> Result<(), ToolContractError> {
    validate_trust(request, cx)?;
    // Request validation remains in protocol. Local URL schemes are an explicit host permission.
    let policy = if matches!(request, Request::OpenUrl { .. }) && cx.trust == TrustPolicy::Local {
        ArgPolicy::Compatible
    } else {
        ArgPolicy::Strict
    };
    if matches!(request, Request::LaunchApp { app } | Request::TerminateApp { app } | Request::UninstallApp { app } if app.trim().is_empty())
    {
        return Err(invalid_field("app"));
    }
    request.validate(policy).map_err(|_| {
        if matches!(request, Request::Swipe { seconds, hold, .. } if seconds + hold > phone_use_protocol::tools::MAX_GESTURE_SECONDS) {
            invalid_field("hold")
        } else if matches!(request, Request::WaitFor { .. } | Request::WaitForDisappearance { .. } | Request::TapElement { .. }) { invalid_field("text") }
        else if matches!(request, Request::WebEval { .. }) { invalid_field("expression") }
        else if matches!(request, Request::OpenUrl { .. }) { invalid_field("url") } else { invalid() }
    })?;
    if let Request::OpenUrl { url } = request
        && (url.chars().count() > phone_use_protocol::tools::MAX_URL || phone_use_protocol::url_scheme(url).is_none())
    {
        return Err(invalid_field("url"));
    }
    Ok(())
}
pub fn convert_tool_call(
    name: &str,
    args: &Map<String, Value>,
    cx: &ParseContext,
) -> Result<ParsedInvocation, ToolContractError> {
    let name = crate::canonical_tool_name(name).ok_or_else(unknown)?;
    if !tool_allowed(name, cx) {
        return Err(unknown());
    }
    if name == "phone_request_human_takeover" {
        let schema = crate::takeover_tool().input_schema;
        let a = normalized(args, &schema, cx)?;
        let reason = a["reason"].as_str().unwrap();
        let timeout = a.get("timeout_seconds").and_then(Value::as_f64).unwrap_or(300.);
        if reason.trim().is_empty() || reason.chars().count() > 500 {
            return Err(invalid_field("reason"));
        }
        if !(1.0..=600.0).contains(&timeout) {
            return Err(invalid_field("timeout_seconds"));
        }
        return Ok(ParsedInvocation::Host(HostCommand::HumanTakeover {
            reason: reason.trim().into(),
            timeout_seconds: timeout,
            then: match a.get("then").and_then(Value::as_str).unwrap_or("screenshot") {
                "none" => crate::Then::None,
                "elements" => crate::Then::Elements(String::new()),
                _ => crate::Then::Screenshot(None),
            },
        }));
    }
    let tool = catalog().into_iter().find(|t| t.name == name).ok_or_else(unknown)?;
    let mut a = normalized(args, &tool.input_schema, cx)?;
    if name == crate::task::CONFIRM_TOOL {
        return Ok(ParsedInvocation::Host(HostCommand::Confirm {
            action: a["action"].as_str().unwrap().into(),
            detail: a["detail"].as_str().unwrap().into(),
        }));
    }
    let then = parse_then(&a)
        .map_err(|_| invalid_field(if a.contains_key("then_region") { "then_region" } else { "then_settle" }))?;
    if let Some(snapshot) = cx.capabilities {
        let readback = match &then.then {
            crate::Then::None => None,
            crate::Then::Screenshot(region) => Some(Request::Screenshot { region: *region }),
            crate::Then::Elements(filter) => {
                Some(Request::ListElements { filter: filter.clone(), limit: 150, max_age_ms: 0, keep_locked: false })
            }
        };
        if let Some(request) = readback {
            check_capabilities(&request, snapshot, cx.capability_age_ms)?;
        }
    }
    if let crate::Then::Screenshot(region) = then.then {
        validate_request(&Request::Screenshot { region }, cx).map_err(|_| invalid_field("then_region"))?;
    }
    let settle =
        if a.contains_key("then_settle") { SettlePolicy::Explicit(then.settle_ms) } else { SettlePolicy::Auto };
    if name == "phone_batch" {
        let steps = a.get_mut("steps").and_then(Value::as_array_mut).ok_or_else(invalid)?;
        for (i, step) in steps.iter_mut().enumerate() {
            (|| -> Result<(), ToolContractError> {
                let obj = step.as_object().ok_or_else(invalid)?;
                let raw_tool = obj.get("tool").and_then(Value::as_str).ok_or_else(invalid)?;
                let tool = if raw_tool == "wait" { "wait" } else {
                    crate::canonical_tool_name(raw_tool).ok_or_else(unknown)?
                }.to_owned();
                if !crate::BATCH_TOOLS.contains(&tool.as_str()) {
                    return Err(unknown());
                }
                let mut args = obj.clone();
                args.remove("tool");
                if tool == "wait" {
                    let schema = serde_json::json!({"properties":{"seconds":{"type":"number","minimum":0,"maximum":5}},"required":["seconds"]});
                    args = normalized(&args, schema.as_object().unwrap(), cx)?;
                } else {
                    if args.keys().any(|k| k.starts_with("then")) {
                        return Err(ToolContractError {
                            message: "Unsupported tool parameter: then".into(),
                            ..unsupported()
                        });
                    }
                    let invocation = convert_tool_call(&tool, &args, cx)?;
                    invocation.into_request()?;
                    let def = tools_with(true).into_iter().find(|t| t.name == tool).ok_or_else(unknown)?;
                    args = normalized(&args, &def.input_schema, cx)?;
                }
                args.insert("tool".into(), tool.into());
                *step = Value::Object(args);
                Ok(())
            })()
            .map_err(|mut e| {
                e.step = Some(i + 1);
                e
            })?;
        }
        return Ok(ParsedInvocation::Batch { steps: contract_batch_steps(&a).map_err(|_| invalid())?, then, settle });
    }
    let request = crate::args::request_from_args(name, &a).map_err(|_| {
        if name == "phone_screenshot"
            && ["x", "y", "width", "height"].iter().filter(|k| a.contains_key(**k)).count() != 4
        {
            ToolContractError {
                code: ErrorCode::InvalidArgument,
                step: None,
                message: phone_use_l10n::tr!(
                    "放大区域要同时给出 x、y、width、height",
                    "a zoom region needs all of x, y, width and height"
                )
                .into(),
            }
        } else {
            invalid()
        }
    })?;
    validate_request(&request, cx)?;
    if let Some(snapshot) = cx.capabilities {
        check_capabilities(&request, snapshot, cx.capability_age_ms)?;
    }
    if matches!(request, Request::ListDevices) {
        return Ok(ParsedInvocation::Host(HostCommand::ListDevices));
    }
    if let Request::SelectDevice { device, .. } = request {
        return Ok(ParsedInvocation::Host(HostCommand::SelectDevice(device)));
    }
    Ok(ParsedInvocation::Device { request, then, settle })
}

/// The tool directory is shared; host trust may only restrict it, independently of argument coercion.
pub fn tool_allowed(name: &str, cx: &ParseContext) -> bool {
    let Some(name) = crate::canonical_tool_name(name) else { return false };
    cx.trust == TrustPolicy::Local
        || (!REMOTE_BLOCKED_TOOLS.contains(&name)
            && (name != "phone_select_device" || cx.remote_scope == RemoteScope::Pool))
}
fn validate_trust(request: &Request, cx: &ParseContext) -> Result<(), ToolContractError> {
    if cx.trust == TrustPolicy::Local {
        return Ok(());
    }
    match request {
        Request::PressButton { button } if !REMOTE_BUTTONS.contains(&button.as_str()) => {
            return Err(invalid_field("button"));
        }
        Request::OpenUrl { url } => {
            if !phone_use_protocol::url_scheme(url)
                .is_some_and(|scheme| phone_use_protocol::tools::REMOTE_URL_SCHEMES.contains(&scheme.as_str()))
            {
                return Err(invalid_field("url"));
            }
        }
        Request::SelectDevice { .. } if cx.remote_scope == RemoteScope::Pool => {}
        Request::ListDevices | Request::Daemon => {} // safe discovery / cached diagnostics
        Request::AndroidUnlock { .. }
        | Request::AppLogs { .. }
        | Request::CrashReports { .. }
        | Request::InstallApp { .. }
        | Request::UninstallApp { .. }
        | Request::WebTargets
        | Request::WebEval { .. } => return Err(unknown()),
        other if request_owner(other) == RequestOwner::Host => return Err(unknown()),
        _ => {}
    }
    Ok(())
}
/// Advertise the same host restrictions that invocation validation enforces.
pub fn advertised_tools(tools: Vec<crate::Tool>, cx: &ParseContext) -> Vec<crate::Tool> {
    tools
        .into_iter()
        .filter(|tool| tool_allowed(&tool.name, cx))
        .map(|mut tool| {
            if cx.trust == TrustPolicy::Remote && tool.name == "phone_press_button" {
                let button = &mut std::sync::Arc::make_mut(&mut tool.input_schema)["properties"]["button"];
                button["enum"] = serde_json::json!(REMOTE_BUTTONS);
                button["description"] = serde_json::json!(phone_use_l10n::tr!(
                    "远程允许 home、back、volume_up、volume_down、lock；back 仍须平台支持",
                    "Remote buttons: home, back, volume_up, volume_down, lock; back still requires platform support"
                ));
            }
            if cx.trust == TrustPolicy::Remote && tool.name == "phone_batch" {
                let schema = std::sync::Arc::make_mut(&mut tool.input_schema);
                if let Some(steps) = schema["properties"]["steps"]["items"]["oneOf"].as_array_mut() {
                    for step in steps {
                        if step["properties"]["tool"]["const"] == "phone_press_button" {
                            step["properties"]["button"]["enum"] = serde_json::json!(REMOTE_BUTTONS);
                        }
                    }
                }
            }
            tool
        })
        .collect()
}

/// Native relay payloads keep accepting the released v1 Request shape. Tool-shaped legacy calls use the same contract.
pub fn read_payload(value: Value, cx: &ParseContext) -> Result<Request, ToolContractError> {
    if !value.as_object().is_some_and(|o| o.contains_key("op"))
        && let Some(tool) = value.get("tool").and_then(Value::as_str)
    {
        return convert_tool_call(tool, value.get("args").and_then(Value::as_object).ok_or_else(invalid)?, cx)?
            .into_plain_request();
    }
    let request: Request = serde_json::from_value(value).map_err(|_| invalid())?;
    // Serde enforces native wire types; the shared validator enforces lengths/NUL and local URL permission.
    validate_request(&request, cx)?;
    if let Some(snapshot) = cx.capabilities {
        check_capabilities(&request, snapshot, cx.capability_age_ms)?;
    }
    Ok(request)
}

/// Standard, developer, composed, and host entries share one argument directory.
pub fn catalog() -> Vec<crate::Tool> {
    tools_with(true).into_iter().chain([confirm_tool(), crate::takeover_tool()]).collect()
}

/// Known runtime facts can restrict the v1 contract. Missing legacy facts remain Unknown;
/// they do not advertise any v2 guarantees or streaming touch.
pub fn check_capabilities(
    request: &Request,
    snapshot: &phone_use_protocol::CapabilitySnapshot,
    age_ms: u64,
) -> Result<(), ToolContractError> {
    let id = match request {
        Request::Screenshot { .. } => "screenshot",
        Request::Tap { .. } | Request::TapSequence { .. } | Request::LongPress { .. } | Request::Swipe { .. } => {
            "coordinate_input"
        }
        Request::TapElement { .. } => "element_input",
        Request::ListElements { .. } | Request::WaitFor { .. } | Request::WaitForDisappearance { .. } => "elements",
        Request::TypeText { .. } | Request::ReplaceText { .. } => "text_insert",
        Request::ScrollCollect(_) => "scroll_collect",
        Request::PressButton { .. } => "buttons",
        Request::LaunchApp { .. } | Request::TerminateApp { .. } | Request::ListApps { .. } => "apps",
        Request::OpenUrl { .. } => "open_url",
        _ => "",
    };
    if request_owner(request) == RequestOwner::Device && !matches!(request, Request::Status) {
        check_capability("device", snapshot, age_ms, &mut std::collections::HashSet::new())?;
        // Released snapshots do not have per-button/app/link facts yet. Check their base WDA health;
        // explicit native capabilities instead declare their own dependencies and can stay independent.
        if !snapshot.entries.contains_key(id)
            && matches!(
                request,
                Request::PressButton { .. }
                    | Request::LaunchApp { .. }
                    | Request::TerminateApp { .. }
                    | Request::ListApps { .. }
                    | Request::OpenUrl { .. }
            )
        {
            check_capability("wda", snapshot, age_ms, &mut std::collections::HashSet::new())?;
        }
    }
    check_capability(id, snapshot, age_ms, &mut std::collections::HashSet::new())
}
fn check_capability(
    id: &str,
    snapshot: &phone_use_protocol::CapabilitySnapshot,
    age_ms: u64,
    seen: &mut std::collections::HashSet<String>,
) -> Result<(), ToolContractError> {
    use phone_use_protocol::{Availability, Support};
    if !seen.insert(id.into()) {
        return Ok(());
    }
    let Some(entry) = snapshot.entries.get(id) else {
        return Ok(());
    };
    let code = if entry.support == Support::Unsupported {
        Some(ErrorCode::UnsupportedCapability)
    } else if entry.support == Support::Unknown {
        Some(ErrorCode::CapabilityUnavailable)
    } else {
        match snapshot.availability(id, age_ms) {
            Availability::Stale => Some(ErrorCode::CapabilityStale),
            Availability::Available => None,
            _ => Some(ErrorCode::CapabilityUnavailable),
        }
    };
    match code {
        Some(code) => Err(ToolContractError { code, message: code.as_str().into(), step: None }),
        None => entry.dependencies.iter().try_for_each(|id| check_capability(id, snapshot, age_ms, seen)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestOwner {
    Device,
    Host,
    Internal,
}
/// Exhaustive so adding a Request requires deciding its execution owner.
pub fn request_owner(request: &Request) -> RequestOwner {
    match request {
        Request::Status
        | Request::Screenshot { .. }
        | Request::ListElements { .. }
        | Request::ScrollCollect(_)
        | Request::Tap { .. }
        | Request::TapSequence { .. }
        | Request::TapElement { .. }
        | Request::LongPress { .. }
        | Request::Swipe { .. }
        | Request::TypeText { .. }
        | Request::ReplaceText { .. }
        | Request::PressButton { .. }
        | Request::ListApps { .. }
        | Request::LaunchApp { .. }
        | Request::TerminateApp { .. }
        | Request::OpenUrl { .. }
        | Request::AppLogs { .. }
        | Request::CrashReports { .. }
        | Request::InstallApp { .. }
        | Request::UninstallApp { .. }
        | Request::WebTargets
        | Request::WebEval { .. }
        | Request::WaitFor { .. }
        | Request::WaitForDisappearance { .. } => RequestOwner::Device,
        Request::ListDevices
        | Request::SelectDevice { .. }
        | Request::Daemon
        | Request::Doctor
        | Request::WifiPair { .. }
        | Request::WifiIosPair { .. }
        | Request::WifiIosPin { .. }
        | Request::WifiIosList
        | Request::WifiPairQr { .. }
        | Request::WifiConnect { .. }
        | Request::WifiDisconnect { .. }
        | Request::WifiEnable { .. }
        | Request::WifiList
        | Request::Resign { .. }
        | Request::AndroidUnlock { .. }
        | Request::UnlockReset
        | Request::UnlockResetDevice { .. }
        | Request::SetupStep { .. }
        | Request::WdaForward { .. }
        | Request::PinCurrent { .. }
        | Request::TaskOpen { .. }
        | Request::TaskEvents { .. }
        | Request::TaskList
        | Request::TaskControl { .. }
        | Request::TaskAgent
        | Request::TaskCheck
        | Request::TaskStep { .. }
        | Request::TaskStepDone { .. }
        | Request::TaskConfirm { .. }
        | Request::TaskNote { .. }
        | Request::TaskFinish { .. } => RequestOwner::Host,
        Request::ScreenStream
        | Request::MjpegStream
        | Request::Observe { .. }
        | Request::Settle { .. }
        | Request::AlertCheck
        | Request::Touch { .. } => RequestOwner::Internal,
    }
}
