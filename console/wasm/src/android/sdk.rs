use crate::js::*;
use js_sys::{Array, Promise, Uint8Array};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::future_to_promise;
#[wasm_bindgen(js_name=readBytes)]
pub fn read_bytes(stream: JsValue, max: f64) -> Promise {
    future_to_promise(async move {
        read_bytes_inner(stream, max as usize).await.map(|v| Uint8Array::from(v.as_slice()).into())
    })
}
async fn read_bytes_inner(stream: JsValue, max: usize) -> Result<Vec<u8>, JsValue> {
    let reader = call(&stream, "getReader", &[])?;
    let result = async {
        let mut bytes = Vec::new();
        loop {
            let part = invoke(&reader, "read", &[]).await?;
            if truth(&get(&part, "done")) {
                break;
            }
            let data = Uint8Array::new(&get(&part, "value")).to_vec();
            if bytes.len() + data.len() > max {
                let _ = invoke(&reader, "cancel", &[]).await;
                return Err(error("Android response too large"));
            }
            bytes.extend(data);
        }
        Ok(bytes)
    }
    .await;
    let _ = call(&reader, "releaseLock", &[]);
    result
}
#[wasm_bindgen(js_name=runShell)]
pub fn run_shell(
    adb: JsValue,
    command: String,
    signal: JsValue,
    timeout_ms: Option<f64>,
    binary: Option<bool>,
) -> Promise {
    future_to_promise(async move {
        let binary = binary.unwrap_or(false);
        let bytes = run_shell_inner(adb, command, signal, timeout_ms.unwrap_or(5000.0), binary, true).await?;
        Ok(if binary {
            Uint8Array::from(bytes.as_slice()).into()
        } else {
            String::from_utf8_lossy(&bytes).into_owned().into()
        })
    })
}
/// A command's standard output whatever its exit status (the Android executor reads failures from the output, as
/// it does over a native adb server)
pub(crate) async fn shell_output(
    adb: JsValue,
    command: String,
    signal: JsValue,
    timeout_ms: f64,
) -> Result<Vec<u8>, JsValue> {
    run_shell_inner(adb, command, signal, timeout_ms, true, false).await
}
async fn run_shell_inner(
    adb: JsValue,
    command: String,
    signal: JsValue,
    timeout_ms: f64,
    binary: bool,
    check_exit: bool,
) -> Result<Vec<u8>, JsValue> {
    abort_check(&signal)?;
    let protocol = get(&get(&adb, "subprocess"), "shellProtocol");
    if !truth(&protocol) {
        return Err(error("Android 8 or newer with shell v2 is required"));
    }
    let abort = ctor("AbortController", &[])?;
    let abort_callback = abort.clone();
    let parent = signal.clone();
    let cancel = callback(move |_| {
        let _ = call(&abort_callback, "abort", &[get(&parent, "reason")]);
        JsValue::UNDEFINED
    });
    let _ =
        call(&signal, "addEventListener", &["abort".into(), cancel.clone(), json(serde_json::json!({"once":true}))]);
    let timeout_abort = abort.clone();
    let timer = global_call(
        "setTimeout",
        &[
            callback(move |_| {
                let _ =
                    call(&timeout_abort, "abort", &[error("Android shell timed out; sent actions are not retried")]);
                JsValue::UNDEFINED
            }),
            timeout_ms.into(),
        ],
    )?;
    let mut process = JsValue::UNDEFINED;
    let result = async {
        if phone_use_android::execution_core::control::shell_changes_device(&command) {
            phone_use_android::execution_core::control::shell_input_boundary(&command)
                .map_err(|e| error(e.to_string()))?;
        }
        process = invoke(&protocol, "spawn", &[command.into(), get(&abort, "signal")]).await?;
        abort_check(&get(&abort, "signal"))?;
        let stdout =
            read_bytes(get(&process, "stdout"), if binary { 32.0 * 1024.0 * 1024.0 } else { 2.0 * 1024.0 * 1024.0 });
        let stderr = read_bytes(get(&process, "stderr"), 16384.0);
        let all = resolved(Promise::all(&Array::of3(&stdout, &stderr, &get(&process, "exited"))).into()).await?;
        abort_check(&get(&abort, "signal"))?;
        let all = Array::from(&all);
        let code = all.get(2).as_f64().unwrap_or(0.0);
        if check_exit && code != 0.0 {
            let stderr =
                String::from_utf8_lossy(&Uint8Array::new(&all.get(1)).to_vec()).chars().take(500).collect::<String>();
            return Err(error(format!("Android shell failed ({code}): {stderr}")));
        }
        Ok(Uint8Array::new(&all.get(0)).to_vec())
    }
    .await;
    clear_timer(&timer);
    let _ = call(&signal, "removeEventListener", &["abort".into(), cancel]);
    if truth(&process) {
        let kill = invoke(&process, "kill", &[]).await;
        if result.is_ok() {
            kill?;
        }
    }
    result
}
