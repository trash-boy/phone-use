//! Browser presentation preferences. No gateway/device requests.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Language(RwSignal<bool>);

pub(super) fn read(key: &str) -> Option<String> {
    crate::js::call(&get(&global(), "localStorage"), "getItem", &[key.into()]).ok()?.as_string()
}
pub(super) fn write(key: &str, value: &str) {
    let _ = crate::js::call(&get(&global(), "localStorage"), "setItem", &[key.into(), value.into()]);
}

#[wasm_bindgen(module = "/src/ui/preferences.mjs")]
extern "C" {
    #[wasm_bindgen(js_name = applyPreferences)]
    fn apply_preferences(appearance: JsValue, lang: String);
}

pub(super) fn init() {
    provide_context(Language(RwSignal::new(read("ictl.lang").as_deref() == Some("en"))));
    apply_preferences(JsValue::UNDEFINED, String::new());
}

pub(super) fn tr(s: &str) -> &str {
    if !use_context::<Language>().is_some_and(|l| l.0.get()) {
        return s;
    }
    super::translations::english(s)
}

pub(super) fn trf(template: &str, values: &[String]) -> String {
    super::translations::interpolate(tr(template), values)
}

impl From<JsValue> for UiText {
    fn from(value: JsValue) -> Self {
        Self::Raw(message(&value))
    }
}

impl UiText {
    pub fn render(&self) -> String {
        self.resolve(tr)
    }
}

/// Interaction notices originate in the local input state machine, never in device/backend replies.
pub(super) fn input_notice(s: &str) -> String {
    if let Some(reason) = s
        .strip_prefix("输入已取消并清空缓冲（")
        .and_then(|s| s.strip_suffix("）；已发出的当前手势待结束，未知结果请先核对"))
    {
        trf("输入已取消并清空缓冲（{}）；已发出的当前手势待结束，未知结果请先核对", &[tr(reason).to_owned()])
    } else {
        tr(s).to_owned()
    }
}

#[component]
pub(super) fn Preferences() -> impl IntoView {
    let language = expect_context::<Language>();
    let appearance =
        read("ictl.appearance.v1").and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or_default();
    let theme = RwSignal::new(appearance["theme"].as_str().unwrap_or("system").to_string());
    let size = RwSignal::new(appearance["textSize"].as_str().unwrap_or("standard").to_string());
    let save = move || {
        write(
            "ictl.appearance.v1",
            &value!({"theme":theme.get_untracked(),"textSize":size.get_untracked()}).to_string(),
        );
        apply_preferences(
            json(value!({"theme":theme.get_untracked(),"textSize":size.get_untracked()})),
            if language.0.get_untracked() { "en" } else { "zh" }.into(),
        );
    };
    view! {
        <details class="console-preferences">
            <summary class="button ghost">{move || tr("设置")}</summary>
            <div class="field preferences-body">
                <label for="console-theme">{move || tr("明暗")}</label>
                <select id="console-theme" prop:value=move || theme.get() on:change=move |e| {theme.set(event_target_value(&e));save();}>
                    <option value="system">{move || tr("跟随系统")}</option><option value="light">{move || tr("浅色")}</option><option value="dark">{move || tr("深色")}</option>
                </select>
                <label for="console-text-size">{move || tr("文字大小")}</label>
                <select id="console-text-size" prop:value=move || size.get() on:change=move |e| {size.set(event_target_value(&e));save();}>
                    <option value="standard">{move || tr("标准")}</option><option value="large">{move || tr("大")}</option><option value="xlarge">{move || tr("特大")}</option>
                </select>
                <label for="console-language">{move || tr("界面语言")}</label>
                <select id="console-language" prop:value=move || if language.0.get() {"en"} else {"zh"} on:change=move |e| {
                    let lang=event_target_value(&e); write("ictl.lang", &lang); language.0.set(lang=="en"); save();
                }><option value="zh">"中文"</option><option value="en">"English"</option></select>
            </div>
        </details>
    }
}

#[component]
pub(super) fn LowBandwidth(c: Console) -> impl IntoView {
    let d = c.device;
    let low = RwSignal::new(read("ictl.lowBandwidth").as_deref() == Some("1"));
    view! {
        <label class="hint" title=move || tr("减少画面流量；原生 HEVC 会影响此设备的所有观看者，切换时短暂重连。")>
            <input type="checkbox" prop:checked=move || low.get() on:change=move |e| {
                let enabled=event_target_checked(&e); low.set(enabled); write("ictl.lowBandwidth", if enabled {"1"} else {"0"});
                d.reconnect_viewer_live();
            } />{move || tr("弱网模式")}
        </label>
    }
}
