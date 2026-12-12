//! Control-page actions (`POST /api/…`) and update status (`GET /api/updates`), turned into daemon requests.

use std::path::Path;
use std::time::Duration;

use phone_use_daemon::protocol::{self, Request, Response, TouchPhase};
use phone_use_mcp::contract::ToolContractError;
use serde_json::{Value, json};

use super::{Ctx, routes};

/// Only these canonical tools are exposed by the viewer's action routes.
const ACTION_TOOLS: [&str; 10] = [
    "phone_tap",
    "phone_long_press",
    "phone_swipe",
    "phone_type_text",
    "phone_press_button",
    "phone_launch_app",
    "phone_terminate_app",
    "phone_open_url",
    "phone_tap_element",
    "phone_wait_for",
];

/// The release cache belongs to the host user; process versions belong to this Viewer and socket.
pub(super) async fn updates(ctx: &Ctx) -> Result<Value, String> {
    // Sample before reading cached metadata: a check that finishes while this GET
    // awaits the daemon still needs one final poll to display its committed result.
    let checking = ctx.checking.try_lock().is_err();
    let lang = phone_use_l10n::lang();
    let mut report = tokio::task::spawn_blocking(move || phone_use_l10n::with_lang(lang, crate::update::cached))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    crate::report_daemon(&mut report, &ctx.socket).await;
    let mut v = json!(report);
    v["checking"] = json!(checking);
    v["check_error"] = json!(*ctx.check_error.lock().unwrap_or_else(|p| p.into_inner()));
    Ok(v)
}

pub(super) async fn post(
    ctx: &Ctx,
    name: &str,
    b: &Value,
    device: Option<&str>,
    caller: routes::Caller,
) -> (u16, Value) {
    let conflict = |m: String| (409, json!({"ok": false, "message": m}));
    if name == "updates/check" {
        if !b.as_object().is_some_and(serde_json::Map::is_empty) {
            return (400, json!({"message": "Expected {}"}));
        }
        if let Ok(guard) = ctx.checking.clone().try_lock_owned() {
            let error = ctx.check_error.clone();
            tokio::spawn(async move {
                let result = crate::update::check(false).await;
                *error.lock().unwrap_or_else(|p| p.into_inner()) = result.err().map(|e| e.to_string());
                drop(guard);
            });
        }
        return (202, json!({"checking": true}));
    }
    // how much of an H.264 stream the page has read (see `crate::video`)
    if name == "video/ack" {
        let ok = match (b["stream"].as_str(), b["bytes"].as_u64()) {
            (Some(id), Some(n)) => ctx.acks.report(id, n),
            _ => false,
        };
        return (if ok { 200 } else { 404 }, json!({"ok": ok}));
    }
    if name == "agent/tasks" {
        let prompt = b["prompt"].as_str().unwrap_or_default();
        let backend = b["agent"].as_str().unwrap_or("claude");
        // the apps the task is limited to (bundle IDs from the page's picker); absent or empty: no limit
        let apps: Vec<String> = match &b["apps"] {
            Value::Null => Vec::new(),
            Value::Array(a) if a.iter().all(Value::is_string) => {
                a.iter().filter_map(Value::as_str).map(str::to_owned).collect()
            }
            _ => return (400, json!({"ok": false, "message": "apps must be a list of strings"})),
        };
        return match ctx.agents.start(prompt, backend, &apps).await {
            Ok(id) => (200, json!({"ok": true, "id": id})),
            Err(m) => conflict(m),
        };
    }
    if let Some(rest) = name.strip_prefix("agent/tasks/")
        && let Some((id, action)) = rest.split_once('/')
    {
        return match ctx.agents.control(id, action, b, caller.by, caller.pid).await {
            Ok(()) => (200, json!({"ok": true})),
            Err(m) => conflict(m),
        };
    }
    // while a task runs the daemon refuses switching devices, signing and acting (unless the user took over), and
    // says why; the page shows that message
    if name == "select" {
        let Some(device) = b["device"].as_str() else { return (400, json!({"ok": false, "message": "bad action"})) };
        let v = run_action(
            &ctx.socket,
            &Request::SelectDevice { device: device.to_owned(), exact: b["exact"] == true },
            None,
            SHORT,
        )
        .await;
        // the page follows the device it picked
        if v["ok"] == true
            && let Ok(s) = crate::client::snapshot(&ctx.socket).await
            && let Some(d) = s.device
        {
            *ctx.udid.lock().unwrap_or_else(|p| p.into_inner()) = d.udid;
        }
        return (200, v);
    }
    let udid = device.map(str::to_owned).unwrap_or_else(|| ctx.udid());
    // not known yet (the daemon wasn't up when this started): no device check rather than one that always fails
    let udid = Some(udid.as_str()).filter(|u| !u.is_empty());
    if name == "sign" {
        // signing for the page's device: refused if the daemon has moved on to another one
        return (200, run_action(&ctx.socket, &Request::Resign { force: true }, udid, SIGN).await);
    }
    if matches!(name, "wda-retry" | "reconcile") {
        let Some(req) = maintenance_request(name, b, caller) else {
            return (400, json!({"ok":false,"message":"generation required"}));
        };
        return (200, run_action(&ctx.socket, &req, udid, SHORT).await);
    }
    let req = match action(name, b) {
        Some(Ok(req)) => req,
        Some(Err(error)) => {
            let error = error.envelope(protocol::current_trace().unwrap_or_default());
            return (
                400,
                json!({
                    "ok": false, "message": error.message,
                    "failure": {"delivery": error.delivery, "stage": error.stage},
                    "error": error, "retry_as_gesture": false,
                }),
            );
        }
        None => return (400, json!({"ok": false, "message": "bad action"})),
    };
    if matches!(req, Request::TapElement { .. }) {
        // The daemon resolves the name in a fresh accessibility tree on this device.
        let Some(target) = device.filter(|id| !id.is_empty()) else {
            return conflict(phone_use_l10n::tr!("请先选择设备", "Select a device first.").into());
        };
        return (200, run_action(&ctx.socket, &req, Some(target), SHORT).await);
    }
    let positional = matches!(
        req,
        Request::Tap { .. }
            | Request::LongPress { .. }
            | Request::Swipe { .. }
            | Request::Touch { phase: TouchPhase::Down | TouchPhase::Move | TouchPhase::Up, .. }
    );
    if positional {
        let (Some(target), Some(view)) = (device, b["view"].as_str().filter(|id| !id.is_empty())) else {
            return conflict(
                phone_use_l10n::tr!("画面已变化，请刷新后重试", "Display changed. Refresh the viewer and try again.")
                    .into(),
            );
        };
        let reply = protocol::call_in_view(&ctx.socket, &req, Some(SHORT), target, view).await;
        return (200, action_result(&req, reply));
    }
    (200, run_action(&ctx.socket, &req, udid, SHORT).await)
}

/// Local caller identity is required even for human maintenance: a child agent shares the viewer token.
pub(super) fn maintenance_request(name: &str, b: &Value, caller: routes::Caller) -> Option<Request> {
    Some(Request::TaskControl {
        id: "current".into(),
        action: match name {
            "wda-retry" => "retry_wda",
            "reconcile" => "reconcile",
            _ => return None,
        }
        .into(),
        step: Some(b.get("generation")?.as_u64()?),
        approve: true,
        by: Some(caller.by),
        for_pid: caller.pid,
    })
}

/// Adapt the released viewer body, then use the same contract as MCP and gateway commands.
/// None is an unknown route/bad body shape; Err preserves the shared contract's input diagnostic.
/// Field translations and validation changes: docs/design/platform-neutral-architecture.md (E4).
pub(super) fn action(name: &str, b: &Value) -> Option<Result<Request, ToolContractError>> {
    use phone_use_mcp::contract::{ParseContext, ParsedInvocation, TrustPolicy, convert_tool_call};

    let num = |k: &str| b.get(k).and_then(Value::as_f64).filter(|v| v.is_finite());
    let text = |k: &str| b.get(k).and_then(Value::as_str);
    let (tool, args) = match name {
        "tap" => ("phone_tap", json!({"x":num("x")?, "y":num("y")?})),
        "long_press" => (
            "phone_long_press",
            json!({
                "x":num("x")?, "y":num("y")?, "seconds":num("seconds")?.clamp(0.3, 5.0)
            }),
        ),
        "swipe" => (
            "phone_swipe",
            json!({
                "from_x":num("x1")?, "from_y":num("y1")?, "to_x":num("x2")?, "to_y":num("y2")?,
                "seconds":num("seconds")?.clamp(0.05, 3.0)
            }),
        ),
        "type" => (
            "phone_type_text",
            json!({
                "text":text("text")?, "submit":b.get("submit").and_then(Value::as_bool).unwrap_or(false)
            }),
        ),
        "button" => ("phone_press_button", json!({"button":text("button")?})),
        // Continuous pointer samples have no MCP tool. This is the sole direct action mapping.
        "touch" => {
            return Some(Ok(Request::Touch {
                phase: match text("phase")? {
                    "prepare" => TouchPhase::Prepare,
                    "down" => TouchPhase::Down,
                    "move" => TouchPhase::Move,
                    "up" => TouchPhase::Up,
                    _ => return None,
                },
                x: num("x").unwrap_or(0.0),
                y: num("y").unwrap_or(0.0),
            }));
        }
        "launch_app" => ("phone_launch_app", json!({"app":text("app")?.trim()})),
        "terminate_app" => ("phone_terminate_app", json!({"app":text("app")?.trim()})),
        "open_url" => ("phone_open_url", json!({"url":text("url")?.trim()})),
        "tap_element" | "wait_for" => {
            let kind = text("kind").unwrap_or_default().trim();
            let id = text("id").unwrap_or_default();
            let t = text("text").or_else(|| (!kind.is_empty() || !id.is_empty()).then_some(""))?;
            let mode = text("match").filter(|m| matches!(*m, "exact" | "contains")).unwrap_or("auto");
            let mut args = json!({"text":t, "kind":kind, "id":id, "match":mode});
            if name == "tap_element" {
                args["index"] = json!(b.get("index").and_then(Value::as_u64).unwrap_or(0) as usize);
                ("phone_tap_element", args)
            } else {
                args["timeout"] = json!(num("timeout").unwrap_or(5.0).clamp(0.5, 30.0));
                ("phone_wait_for", args)
            }
        }
        _ => return None,
    };
    if !ACTION_TOOLS.contains(&tool) {
        return None;
    }
    // Rebuild only the fields the viewer has always read: view is a transport fence, and extra
    // fields (including then/readback, count, hold, replace, scroll and state) remain ignored.
    Some(
        convert_tool_call(tool, args.as_object()?, &ParseContext::new(protocol::ArgPolicy::Strict, TrustPolicy::Local))
            .and_then(ParsedInvocation::into_plain_request),
    )
}

/// Sends one action to the daemon; `udid` limits it to the viewer's device (see the module docs)
/// How long a page action may take; signing and installing WDA has its own, longer limit in the daemon
pub(super) const SHORT: Duration = Duration::from_secs(120);
const SIGN: Duration = Duration::from_secs(16 * 60);

/// An action from the page: the person sees the screen ([`protocol::WATCHED`])
async fn run_action(socket: &Path, req: &Request, udid: Option<&str>, timeout: Duration) -> Value {
    action_result(req, protocol::call_watched(socket, req, Some(timeout), udid).await)
}

pub(super) fn action_result(req: &Request, result: Result<Response, impl std::fmt::Display>) -> Value {
    let result = result.map(|r| {
        if matches!(req, Request::SelectDevice { .. }) {
            let mut r = r.with_select_device_failure();
            if let Response::Error { failure, error, .. } = &mut r
                && error.is_none()
            {
                *error = Some(Box::new(protocol::ExecutionError::legacy_error_adapter(
                    *failure,
                    protocol::current_trace().unwrap_or_default(),
                )));
            }
            r
        } else {
            r
        }
    });
    match result {
        // tapping by text that found nothing is an ordinary answer for the agent, a failure for the page
        Ok(Response::Text { text, outcome, .. }) => {
            let missed = matches!(req, Request::TapElement { .. }) && outcome.is_some_and(|o| o.tapped_nothing);
            json!({"ok": !missed, "message": text})
        }
        Ok(Response::Image { caption, .. }) => json!({"ok": true, "message": caption}),
        Ok(Response::Error { message, retry_as_gesture, failure, error }) => {
            json!({"ok": false, "message": message, "failure":failure, "error":error,
            "retry_as_gesture": retry_as_gesture && matches!(req, Request::Touch { phase: TouchPhase::Down, .. })})
        }
        Err(e) if matches!(req, Request::SelectDevice { .. }) => {
            let failure = protocol::ActionFailure {
                delivery: protocol::Delivery::NotSent,
                stage: protocol::FailureStage::Preflight,
            };
            let error = protocol::ExecutionError::legacy_error_adapter(
                Some(failure),
                protocol::current_trace().unwrap_or_default(),
            );
            json!({"ok":false,"message":e.to_string(),"failure":failure,"error":error,"retry_as_gesture":false})
        }
        Err(e) => json!({"ok": false, "message": e.to_string()}),
    }
}
