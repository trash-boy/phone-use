//! Fleet requests include reading the response body in their deadline. Aborting
//! a POST only stops waiting for the receipt. It does not undo a submitted task.
use super::*;
use phone_use_protocol::Delivery;

const SNAPSHOT_MS: f64 = 5_000.0;
const STOP_MS: f64 = 5_000.0;
const FRAME_MS: f64 = 8_000.0;
const SUBMIT_MS: f64 = 45_000.0;

fn init(token: &str, method: &str) -> JsValue {
    let headers = object();
    if !token.is_empty() {
        set(&headers, "Authorization", &format!("Bearer {token}").into());
    }
    obj(&[("method", method.into()), ("headers", headers), ("cache", "no-store".into())])
}

pub(super) async fn api(token: &str, method: &str, path: &str, body: Option<Value>) -> Result<Value, UiText> {
    request(token, method, path, body).await.map_err(|(_, message)| message)
}

pub(super) async fn request(
    token: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<Value, (Delivery, UiText)> {
    let init = init(token, method);
    if let Some(body) = body {
        set(&get(&init, "headers"), "Content-Type", &"application/json".into());
        set(&init, "body", &body.to_string().into());
    }
    let stop = path.ends_with("/stop") || path.ends_with("/stop-all");
    let ms = if stop {
        STOP_MS
    } else if method == "GET" {
        SNAPSHOT_MS
    } else {
        SUBMIT_MS
    };
    bounded_fetch(ms, async |signal| {
        set(&init, "signal", &signal);
        let response = resolved(
            global_call("fetch", &[api_url("", path).into(), init.clone()])
                .map_err(|e| (Delivery::Unknown, UiText::from(e)))?,
        )
        .await
        .map_err(|e| (Delivery::Unknown, UiText::Format("网络错误：{}", vec![message(&e).into()])))?;
        let status = number(&response, "status") as u16;
        if matches!(status, 401 | 403) {
            return Err((Delivery::NotSent, "访问令牌无效".into()));
        }
        let value = invoke(&response, "json", &[]).await.map(value_from_js).unwrap_or(Value::Null);
        if (200..300).contains(&status) {
            if path == "/api/fleet" && !crate::fleet::valid_snapshot(&value) {
                return Err((Delivery::Unknown, "设备列表响应无效，已暂停下达任务。".into()));
            }
            Ok(value)
        } else {
            let error = value["error"]
                .as_str()
                .map(|s| UiText::Raw(s.to_owned()))
                .unwrap_or_else(|| UiText::Format("服务器返回 {}", vec![status.to_string().into()]));
            // A generic 503 may come from an intermediary after a batch was
            // submitted. Only an explicit capability preflight proves refusal.
            let failure = &value["executionError"];
            let refused = matches!(status, 400 | 404 | 409 | 413 | 422 | 429)
                || (status == 503
                    && path == "/api/fleet/tasks"
                    && value["code"] == "CAPABILITY_UNAVAILABLE"
                    && failure["code"] == value["code"]
                    && failure["stage"] == "preflight"
                    && failure["delivery"] == "not_sent");
            Err((if refused { Delivery::NotSent } else { Delivery::Unknown }, error))
        }
    })
    .await
    .unwrap_or_else(|| {
        Err((
            Delivery::Unknown,
            if stop {
                "停止请求超时，结果未知。请核对任务状态，必要时再次停止。".into()
            } else {
                "请求超时，请检查网络连接。".into()
            },
        ))
    })
}

/// An old gateway may omit tags. Once a snapshot supplies a tag, an untagged
/// response or a different tag must never be assigned that snapshot's revision.
pub(super) async fn frame_url(token: &str, session: &str, tag: Option<&str>) -> Option<String> {
    let init = init(token, "GET");
    if let Some(tag) = tag {
        set(&get(&init, "headers"), "If-Match", &tag.into());
    }
    let path = format!("/api/sessions/{}/frame.jpg", js_sys::encode_uri_component(session));
    let blob = bounded_fetch(FRAME_MS, async |signal| {
        set(&init, "signal", &signal);
        let response = resolved(global_call("fetch", &[api_url("", &path).into(), init.clone()]).ok()?).await.ok()?;
        if !truth(&get(&response, "ok")) {
            return None;
        }
        if let Some(expected) = tag {
            let actual = call(&get(&response, "headers"), "get", &["etag".into()]).ok()?.as_string()?;
            if actual != expected {
                return None;
            }
        }
        let blob = invoke(&response, "blob", &[]).await.ok()?;
        (number(&blob, "size") > 0.0 && matches!(text(&blob, "type").as_str(), "image/jpeg" | "image/png"))
            .then_some(blob)
    })
    .await??;
    call(&get(&global(), "URL"), "createObjectURL", &[blob]).ok()?.as_string()
}
