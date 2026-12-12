//! Host device selection and setup. Only mounted for an embedded daemon attachment.
use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy)]
struct Setup {
    c: Console,
    daemon: RwSignal<Value>,
    status: RwSignal<Value>,
    info: RwSignal<Value>,
    result: RwSignal<UiText>,
    error: RwSignal<UiText>,
    pending: RwSignal<bool>,
}
impl Setup {
    fn key(self) -> (String, String) {
        self.c.device.info.with(|i| (i.session_id.clone(), i.device_id.clone()))
    }
    fn current(self, expected: &(String, String)) -> bool {
        self.pending.try_get_untracked().is_some()
            && untrack(|| self.c.device.viewer_attached() && self.key() == *expected)
    }
    fn allowed(self) -> bool {
        self.c.device.session.with(|s| s["canOperate"] == true)
            && !self.pending.get()
            && !self.c.device.busy.get()
            && !self.c.device.local_task_guard.get()
    }
    async fn request(self, route: &str, body: Option<Value>, signal: JsValue) -> Result<Value, UiText> {
        resolved(self.c.device.client().viewer_setup(route, body.map(json), signal).into())
            .await
            .map(value_from_js)
            .map_err(UiText::from)
    }
    async fn read(self, expected: &(String, String), signal: JsValue) -> Result<(), UiText> {
        let daemon = self.request("daemon", None, signal.clone()).await?;
        if !self.current(expected) {
            return Ok(());
        }
        // Host snapshots describe the selected device, not necessarily this old attachment.
        if !crate::local_tasks::same_device(daemon["device"]["udid"].as_str().unwrap_or_default(), &expected.1) {
            self.daemon.set(Value::Null);
            self.status.set(Value::Null);
            self.info.set(Value::Null);
            return Err("设备已变化，正在等待本机会话…".into());
        }
        self.daemon.set(daemon);
        let status = self.request("status", None, signal.clone()).await?;
        if !self.current(expected) {
            return Ok(());
        }
        if status["busy"] != true {
            self.status.set(status);
        }
        let info = self.request("info", None, signal).await?;
        if self.current(expected)
            && crate::local_tasks::same_device(info["udid"].as_str().unwrap_or_default(), &expected.1)
        {
            self.info.set(info);
        }
        Ok(())
    }
    fn act(self, route: &'static str, body: Value) {
        if !untrack(|| self.allowed()) {
            return;
        }
        let expected = untrack(|| self.key());
        self.pending.set(true);
        self.error.set(UiText::Empty);
        self.result.set(
            match route {
                "sign" => "正在签名并安装 WebDriverAgent，大约 1–2 分钟，保持手机解锁…",
                "select" => "正在切换设备，等待本机会话更新…",
                _ => "正在请求 WDA 恢复…",
            }
            .into(),
        );
        self.c.device.cancel_input("本机设备设置");
        spawn_local(async move {
            let result = async {
                let body = if route == "wda-retry" {
                    // Human retry must use a freshly read generation, never a stale rendered snapshot.
                    let daemon = self.request("daemon", None, JsValue::UNDEFINED).await?;
                    if !self.current(&expected)
                        || !crate::local_tasks::same_device(
                            daemon["device"]["udid"].as_str().unwrap_or_default(),
                            &expected.1,
                        )
                    {
                        return Err("设备已变化，请刷新状态。".into());
                    }
                    let generation = daemon["control"]["generation"]
                        .as_u64()
                        .filter(|g| *g <= 9_007_199_254_740_991)
                        .ok_or(UiText::Key("缺少有效的控制 generation，请刷新状态。"))?;
                    value!({"generation":generation})
                } else {
                    body
                };
                if !self.current(&expected) {
                    return Err("设备已变化，请刷新状态。".into());
                }
                self.request(route, Some(body), JsValue::UNDEFINED).await
            }
            .await;
            if !self.current(&expected) {
                return;
            }
            self.pending.set(false);
            match result {
                Ok(v) => {
                    self.result.set(
                        v["message"]
                            .as_str()
                            .map(|s| UiText::Raw(s.to_owned()))
                            .unwrap_or_else(|| "请求已完成；请核对设备状态。".into()),
                    );
                }
                Err(e) => {
                    self.result.set(UiText::Format("请求失败：{}", vec![e.clone()]));
                    self.error.set(e);
                }
            }
            let _ = self.read(&expected, JsValue::UNDEFINED).await;
        });
    }
}

fn fact(label: &'static str, value: String) -> impl IntoView {
    view! { <div class="info-row"><dt>{move || tr(label)}</dt><dd>{value}</dd></div> }
}
fn yes_no(v: &Value) -> String {
    match v.as_bool() {
        Some(true) => tr("是"),
        Some(false) => tr("否"),
        None => tr("未知"),
    }
    .into()
}

#[component]
pub(super) fn LocalSetup(c: Console) -> impl IntoView {
    let s = Setup {
        c,
        daemon: RwSignal::new(Value::Null),
        status: RwSignal::new(Value::Null),
        info: RwSignal::new(Value::Null),
        result: RwSignal::new(UiText::Empty),
        error: RwSignal::new(UiText::Empty),
        pending: RwSignal::new(false),
    };
    Effect::new(move |_| {
        let expected = s.key();
        s.daemon.set(Value::Null);
        s.status.set(Value::Null);
        s.info.set(Value::Null);
        s.pending.set(false);
        s.result.set(UiText::Empty);
        s.error.set(UiText::Empty);
        let active = Arc::new(AtomicBool::new(true));
        let cleanup = active.clone();
        let controller = web_sys::AbortController::new().ok();
        let signal: JsValue = controller.as_ref().map(|c| c.signal().into()).unwrap_or(JsValue::UNDEFINED);
        on_cleanup(move || {
            cleanup.store(false, Ordering::Relaxed);
            if let Some(c) = controller {
                c.abort();
            }
        });
        spawn_local(async move {
            while active.load(Ordering::Relaxed) && s.current(&expected) {
                if !truth(&get(&get(&global(), "document"), "hidden")) {
                    let result = s.read(&expected, signal.clone()).await;
                    if !active.load(Ordering::Relaxed) || !s.current(&expected) {
                        return;
                    }
                    s.error.set(result.err().unwrap_or_default());
                }
                let _ = resolved(timeout(2000.0).into()).await;
            }
        });
    });
    view! {
        <section class="field" aria-label=move || tr("本机设备设置")>
            <h3>{move || tr("本机设备设置")}</h3>
            <p class="hint">{move || tr("选择守护进程控制的 USB 设备。切换后画面和本机会话会跟随新设备。")}</p>
            <label class="field-label" for="local-device-select">{move || tr("控制设备")}</label>
            <select id="local-device-select" disabled=move || !s.allowed() || s.daemon.with(|d| d.is_null() || d["fixed"] == true)
                on:change=move |e| {
                    let device=event_target_value(&e);
                    if !device.is_empty() { s.act("select",value!({"device":device,"exact":true})); }
                    if let Some(select)=e.target().and_then(|t| t.dyn_into::<web_sys::HtmlSelectElement>().ok()) { select.set_value(""); }
                }>
                <option value="">{move || if s.daemon.with(|d| d["auto"] == true) {tr("自动选择")} else {tr("选择已连接设备")}}</option>
                {move || s.daemon.with(|d| d["devices"].as_array().cloned().unwrap_or_default()).into_iter().map(|d| {
                    let id=string(&d,"udid"); let label=format!("{} · {}{}",string(&d,"name"),id,if d["controlled"] == true {tr(" · 当前")} else {""});
                    view! { <option value=id>{label}</option> }
                }).collect_view()}
            </select>
            <button class="button secondary small" disabled=move || !s.allowed() || s.daemon.with(|d| d.is_null() || d["fixed"] == true) on:click=move |_| s.act("select",value!({"device":"auto"}))>{move || tr("自动选择")}</button>
            <Show when=move || s.daemon.with(|d| d["fixed"] == true)><p class="hint">{move || tr("设备已由主机配置固定，不能切换。")}</p></Show>
            <dl class="info-list">{move || {
                let d=s.daemon.get(); let status=s.status.get(); let info=s.info.get();
                let native=d["native"] == true || status["route"] == "native";
                let ios=c.device.platform.get() == Some(session::Platform::Ios);
                let mut rows=vec![
                    fact("连接 / 就绪",format!("{} · {}",string(&d,"state"),string(&d,"state_text"))).into_any(),
                    fact("前台 App",status["foreground"].as_str().unwrap_or(tr("未知")).into()).into_any(),
                    fact("屏幕锁定",yes_no(&status["locked"])).into_any(),
                    fact("自动解锁已配置",yes_no(&d["auto_unlock"])).into_any(),
                    fact("操作通道",status["route"].as_str().unwrap_or(tr("未知")).into()).into_any(),
                    fact("屏幕尺寸",format!("{} × {} pt",info["width"],info["height"])).into_any(),
                    fact("Android ADB 可用",yes_no(&d["adb_available"])).into_any(),
                    fact("HarmonyOS HDC 可用",yes_no(&d["hdc_available"])).into_any(),
                ];
                if ios {
                    let profile=&d["device_profile"];
                    let expires=profile["Expires"].as_u64().or_else(|| if profile == "Missing" {None} else {d["profile_expires"].as_u64()});
                    let profile_state=if native {tr("原生控制，无需 WDA")} else if profile == "Missing" {tr("未安装")} else if expires.is_some_and(|e| e as f64 * 1000.0 <= js_sys::Date::now()) {tr("已过期")} else if profile.get("Expires").is_some() {tr("已安装")} else if profile.get("Unknown").is_some() {tr("读取失败，使用签名记录")} else {tr("尚未检查")};
                    rows.push(fact("WDA / 描述文件",format!("{} · {}",if native {tr("无需 WDA")} else if status["wda_ready"] == true {tr("WDA 就绪")} else {tr("WDA 未就绪")},profile_state)).into_any());
                    if !native && let Some(expires)=expires { rows.push(fact("描述文件到期",js_sys::Date::new(&(expires as f64 * 1000.0).into()).to_iso_string().as_string().unwrap_or_default()).into_any()); }
                }
                rows.collect_view()
            }}</dl>
            <p class="hint">{move || s.daemon.with(|d| string(d,"last_error"))}</p>
            <Show when=move || c.device.platform.get() == Some(session::Platform::Ios) && s.daemon.with(|d| !d.is_null())>
                <ol class="step-list">{move || {
                    let d=s.daemon.get(); let state=string(&d,"state");
                    let labels = if d["native"] == true { vec![tr("USB 连接"),tr("信任这台电脑"),tr("开发者模式"),tr("开发者镜像、无障碍服务")] } else { vec![tr("USB 连接"),tr("信任这台电脑"),tr("开发者模式"),tr("WDA 已签名安装"),tr("WDA 运行中")] };
                    let failed=match state.as_str() {"Absent"=>0,"NeedsTrust"=>1,"DeveloperModeOff"=>2,"NeedsSigning"=>3,_=>labels.len()-1};
                    labels.into_iter().enumerate().filter(|(i,_)| state=="Ready" || *i<=failed).map(|(i,label)| view! {<li>{format!("{} · {}",label,if state=="Ready" || i<failed {tr("已完成")} else if matches!(state.as_str(), "WdaStarting" | "Preparing") {tr("进行中")} else {tr("需要处理")})}</li>}).collect_view()
                }}</ol>
                <p class="hint">{move || tr("信任与开发者模式：在手机上完成提示。需要登录 Apple ID 时，在主机运行 phone-use setup --reconfigure。")}</p>
                <Show when=move || s.daemon.with(|d| d["native"] != true)>
                <button class="button secondary small" disabled=move || !s.allowed() || s.daemon.with(|d| d["signed_in"] != true) on:click=move |_| s.act("sign",value!({}))>{move || tr("签名并安装 WDA")}</button>
                <button class="button secondary small" disabled=move || !s.allowed() || s.daemon.with(|d| !matches!(d["wda_supervisor"]["phase"].as_str(),Some("failed"|"needs_human"))) on:click=move |_| s.act("wda-retry",value!({}))>{move || tr("重试 WDA")}</button>
                </Show>
            </Show>
            <p role="status">{move || s.result.with(UiText::render)}</p>
            <p role="alert" class="hint">{move || s.error.with(UiText::render)}</p>
        </section>
    }
}
