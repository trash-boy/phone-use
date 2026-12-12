//! Device panels for the host-owned attachment. Remote and browser USB sessions keep their UI.
use super::*;
use crate::viewer_panels::{app_rows, element_rows};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

fn lifetime() -> Arc<AtomicBool> {
    let active = Arc::new(AtomicBool::new(true));
    let cleanup = active.clone();
    on_cleanup(move || cleanup.store(false, Ordering::Relaxed));
    active
}

fn key(d: session::DeviceSession) -> (String, String) {
    d.info.with(|i| (i.session_id.clone(), i.device_id.clone()))
}
fn current(d: session::DeviceSession, expected: &(String, String)) -> bool {
    untrack(|| d.viewer_attached() && key(d) == *expected)
}
fn disabled(d: session::DeviceSession) -> bool {
    !d.can_control() || d.busy.get() || d.input.with(|s| s.blocked)
}
fn act(c: Console, expected: (String, String), tool: &'static str, args: Value) {
    if !current(c.device, &expected) || untrack(|| disabled(c.device)) {
        return;
    }
    spawn_local(async move {
        if !current(c.device, &expected) {
            return;
        }
        let result = c.device.command_reply(tool, args).await;
        if !current(c.device, &expected) {
            return;
        }
        match result {
            Ok(reply) => {
                let text = string(&reply, "text");
                if !text.is_empty() {
                    c.toast(text, reply["outcome"]["tapped_nothing"] == true);
                }
            }
            Err(e) => c.toast(e, true),
        }
    });
}

#[component]
pub(super) fn LocalPanels(c: Console) -> impl IntoView {
    let d = c.device;
    let mounted = lifetime();
    let apps = RwSignal::new(Vec::<Value>::new());
    let elements = RwSignal::new(Vec::<Value>::new());
    let app_query = RwSignal::new(String::new());
    let element_query = RwSignal::new(String::new());
    let system = RwSignal::new(false);
    let app_status = RwSignal::new(UiText::Key("读取已安装的 App。"));
    let element_status = RwSignal::new(UiText::Key("读取当前界面的元素。"));
    let revision = RwSignal::new(0u64);
    let url = RwSignal::new(String::new());
    let target = RwSignal::new(String::new());
    Effect::new(move |_| {
        let _ = key(d);
        revision.update(|r| *r += 1);
        apps.set(vec![]);
        elements.set(vec![]);
        d.element_highlight.set(Value::Null);
        app_status.set("读取已安装的 App。".into());
        element_status.set("读取当前界面的元素。".into());
    });
    let app_lifetime = mounted.clone();
    let load_apps = move |_| {
        let active = app_lifetime.clone();
        if d.busy.get_untracked() {
            return;
        }
        let expected = untrack(|| key(d));
        let include_system = system.get_untracked();
        let version = revision.get_untracked();
        app_status.set("正在读取 App…".into());
        spawn_local(async move {
            let result = async {
                let user = d.panel_read("phone_list_apps", value!({"include_system":false})).await?;
                let extra = if include_system {
                    d.panel_read("phone_list_apps", value!({"include_system":true})).await?
                } else {
                    Value::Null
                };
                Ok::<_, UiText>(app_rows(&user, &extra))
            }
            .await;
            if !active.load(Ordering::Relaxed)
                || !current(d, &expected)
                || revision.get_untracked() != version
                || system.get_untracked() != include_system
            {
                return;
            }
            match result {
                Ok(rows) => {
                    app_status.set(UiText::count(rows.len() as u64, "1 个 App", "{} 个 App"));
                    apps.set(rows);
                }
                Err(e) => {
                    apps.set(vec![]);
                    app_status.set(e);
                }
            }
        });
    };
    on_cleanup(move || d.element_highlight.set(Value::Null));
    let load_elements = move |_| {
        d.element_highlight.set(Value::Null);
        let active = mounted.clone();
        if d.busy.get_untracked() {
            return;
        }
        let expected = untrack(|| key(d));
        let version = revision.get_untracked();
        element_status.set("正在读取元素…".into());
        spawn_local(async move {
            let result = d.panel_read("phone_list_elements", value!({})).await;
            if !active.load(Ordering::Relaxed) || !current(d, &expected) || revision.get_untracked() != version {
                return;
            }
            match result {
                Ok(data) => {
                    let rows = element_rows(&data);
                    let (one, many) = if data["truncated"] == true || data["incomplete"] == true {
                        ("1 个元素 · 列表不完整", "{} 个元素 · 列表不完整")
                    } else {
                        ("1 个元素", "{} 个元素")
                    };
                    element_status.set(UiText::count(rows.len() as u64, one, many));
                    elements.set(rows);
                }
                Err(e) => {
                    elements.set(vec![]);
                    element_status.set(e);
                }
            }
        });
    };
    view! {
        <section aria-label=move || tr("应用") class="field">
            <h3>{move || tr("应用")}</h3>
            <label class="field-label" for="local-url">{move || tr("打开链接")}</label>
            <input id="local-url" type="url" prop:value=move || url.get() on:input=move |e| url.set(event_target_value(&e)) />
            <button class="button secondary small" disabled=move || disabled(d) || url.with(|v| v.trim().is_empty()) on:click=move |_| act(c, untrack(|| key(d)), "phone_open_url", value!({"url":url.get_untracked()}))>{move || tr("打开链接")}</button>
            <label class="field-label" for="local-app-query">{move || tr("搜索 App")}</label>
            <input id="local-app-query" type="search" prop:value=move || app_query.get() on:input=move |e| app_query.set(event_target_value(&e)) />
            <label><input type="checkbox" prop:checked=move || system.get() on:change=move |e| {system.set(event_target_checked(&e)); apps.set(vec![]); app_status.set("请重新读取 App。".into());} />{move || tr("包含系统 App")}</label>
            <button class="button secondary small" disabled=move || !d.ready() || d.busy.get() on:click=load_apps>{move || tr("读取 App")}</button>
            <p class="hint" role="status">{move || app_status.with(UiText::render)}</p>
            <ul class="step-list">{move || {
                let q = app_query.get().to_lowercase();
                let expected = key(d);
                apps.get().into_iter().filter(|a| format!("{} {}", string(a,"name"), string(a,"bundle_id")).to_lowercase().contains(&q)).map(|a| {
                    let name = string(&a,"name"); let id = string(&a,"bundle_id");
                    let launch = id.clone(); let terminate = id.clone();
                    let first = expected.clone(); let second = expected.clone();
                    view! { <li><span><strong>{name}</strong><p class="mono">{id}</p></span><div class="button-row">
                        <button class="button secondary small" disabled=move || disabled(d) on:click=move |_| act(c,first.clone(),"phone_launch_app",value!({"app":launch}))>{move || tr("启动")}</button>
                        <button class="button ghost small" disabled=move || disabled(d) on:click=move |_| act(c,second.clone(),"phone_terminate_app",value!({"app":terminate}))>{move || tr("结束")}</button>
                    </div></li> }
                }).collect_view()
            }}</ul>
        </section>
        <section aria-label=move || tr("元素") class="field">
            <h3>{move || tr("元素")}</h3>
            <label class="field-label" for="local-element-query">{move || tr("筛选元素")}</label>
            <input id="local-element-query" type="search" prop:value=move || element_query.get() on:input=move |e| { element_query.set(event_target_value(&e)); d.element_highlight.set(Value::Null); } />
            <button class="button secondary small" disabled=move || !d.ready() || d.busy.get() on:click=load_elements>{move || tr("读取元素")}</button>
            <p class="hint" role="status">{move || element_status.with(UiText::render)}</p>
            <ul class="step-list">{move || {
                let q = element_query.get().to_lowercase();
                let expected = key(d);
                elements.get().into_iter().filter(|e| format!("{} {}",string(e,"label"),string(e,"type")).to_lowercase().contains(&q)).map(|e| {
                    let label = string(&e,"label"); let kind = string(&e,"type"); let args = e["tapArgs"].clone(); let expected = expected.clone();
                    let hover = e.clone(); let focus = e.clone();
                    view! { <li tabindex="0"
                        on:pointerenter=move |_| d.element_highlight.set(hover.clone())
                        on:pointerleave=move |_| d.element_highlight.set(Value::Null)
                        on:focusin=move |_| d.element_highlight.set(focus.clone())
                        on:focusout=move |_| d.element_highlight.set(Value::Null)
                    ><span><strong>{label}</strong><p>{kind}</p></span>
                        <button class="button secondary small" disabled=move || disabled(d) on:click=move |_| { act(c,expected.clone(),"phone_tap_element",args.clone()); elements.set(vec![]); d.element_highlight.set(Value::Null); element_status.set("界面可能已变化，请重新读取。".into()); }>{move || tr("点它")}</button>
                    </li> }
                }).collect_view()
            }}</ul>
            <label class="field-label" for="local-element-name">{move || tr("按名称点击 / 等待文字")}</label>
            <input id="local-element-name" prop:value=move || target.get() on:input=move |e| target.set(event_target_value(&e)) />
            <div class="button-row">
                <button class="button secondary small" disabled=move || disabled(d) || target.with(|v| v.trim().is_empty()) on:click=move |_| act(c,untrack(|| key(d)),"phone_tap_element",value!({"text":target.get_untracked()}))>{move || tr("按名称点击")}</button>
                <button class="button secondary small" disabled=move || disabled(d) || target.with(|v| v.trim().is_empty()) on:click=move |_| act(c,untrack(|| key(d)),"phone_wait_for",value!({"text":target.get_untracked(),"timeout":5}))>{move || tr("等待 5 秒")}</button>
            </div>
        </section>
    }
}

#[component]
pub(super) fn LocalAlert(c: Console) -> impl IntoView {
    let d = c.device;
    let alert = RwSignal::new(Value::Null);
    Effect::new(move |_| {
        let expected = key(d);
        alert.set(Value::Null);
        let active = Arc::new(AtomicBool::new(true));
        let cleanup = active.clone();
        on_cleanup(move || cleanup.store(false, Ordering::Relaxed));
        spawn_local(async move {
            while active.load(Ordering::Relaxed) && current(d, &expected) {
                if !truth(&get(&get(&global(), "document"), "hidden")) && !d.busy.get_untracked() {
                    let result = resolved(d.client().viewer_panel("alert", false).into()).await;
                    if !active.load(Ordering::Relaxed) || !current(d, &expected) {
                        return;
                    }
                    if let Ok(v) = result {
                        let v = value_from_js(v);
                        if v["busy"] != true {
                            alert.set(v["alert"].clone());
                        }
                    }
                }
                let _ = resolved(timeout(2000.0).into()).await;
            }
        });
    });
    view! {
        <Show when=move || !alert.with(Value::is_null)>
            <section class="notice warn" role="alertdialog" aria-label=move || tr("系统弹窗")>
                <div><strong>{move || tr("系统弹窗")}</strong><p>{move || alert.with(|a| string(a,"text"))}</p>
                <div class="button-row">{move || {
                    let expected = key(d);
                    alert.with(|a| a["buttons"].as_array().cloned().unwrap_or_default()).into_iter().map(|b| {
                        let expected = expected.clone();
                        view! { <button class="button secondary small" disabled=move || disabled(d) on:click=move |_| {act(c,expected.clone(),"phone_tap",value!({"x":b["x"],"y":b["y"]})); alert.set(Value::Null);}>{string(&b,"label")}</button> }
                    }).collect_view()
                }}</div></div>
            </section>
        </Show>
    }
}

#[component]
pub(super) fn UpdateBanner(c: Console) -> impl IntoView {
    let d = c.device;
    let report = RwSignal::new(Value::Null);
    let error_text = RwSignal::new(String::new());
    let checking = RwSignal::new(false);
    let copy_status = RwSignal::new(String::new());
    let mounted = StoredValue::new_local(lifetime());
    let read = move |check: bool| {
        let active = mounted.get_value();
        if checking.get_untracked() {
            return;
        }
        let expected = untrack(|| key(d));
        checking.set(true);
        spawn_local(async move {
            let result = async {
                if check {
                    resolved(d.client().viewer_panel("updates", true).into()).await?;
                }
                loop {
                    let v = resolved(d.client().viewer_panel("updates", false).into()).await?;
                    if !check
                        || !truth(&get(&v, "checking"))
                        || !active.load(Ordering::Relaxed)
                        || !current(d, &expected)
                    {
                        break Ok(v);
                    }
                    let _ = resolved(timeout(700.0).into()).await;
                }
            }
            .await;
            if !active.load(Ordering::Relaxed) || !current(d, &expected) {
                return;
            }
            checking.set(false);
            match result {
                Ok(v) => {
                    let v = value_from_js(v);
                    if report.with_untracked(|r| r["upgrade_command"] != v["upgrade_command"]) {
                        copy_status.set(String::new());
                    }
                    report.set(v);
                    error_text.set(String::new());
                }
                Err(e) => error_text.set(message(&e)),
            }
        });
    };
    Effect::new(move |_| {
        let expected = key(d);
        report.set(Value::Null);
        checking.set(false);
        let active = Arc::new(AtomicBool::new(true));
        let cleanup = active.clone();
        on_cleanup(move || cleanup.store(false, Ordering::Relaxed));
        read(false);
        spawn_local(async move {
            while active.load(Ordering::Relaxed) && current(d, &expected) {
                let delay = if report.with_untracked(|r| r["checking"] == true) { 1000.0 } else { 60000.0 };
                let _ = resolved(timeout(delay).into()).await;
                if active.load(Ordering::Relaxed)
                    && current(d, &expected)
                    && !truth(&get(&get(&global(), "document"), "hidden"))
                {
                    read(false);
                }
            }
        });
    });
    view! {
        <details class="notice" aria-label=move || tr("版本更新")>
            <summary>{move || report.with(|r| if r["availability"] == "available" {trf("可更新到 {}", &[(string(r,"available_version")).to_string()])} else {tr("版本更新").into()})}</summary>
            <div class="field">
                <p>{move || report.with(|r| trf("Viewer {} · 已安装 {} · daemon {}", &[(string(r,"running_version")).to_string(), (string(r,"installed_version")).to_string(), (string(r,"daemon_version")).to_string()]))}</p>
                <p role="status">{move || if checking.get() || report.with(|r| r["checking"] == true) {tr("检查中…").into()} else {report.with(|r| [string(r,"availability"),string(r,"error_code"),string(r,"check_error"),string(r,"guidance")].into_iter().filter(|s|!s.is_empty()).collect::<Vec<_>>().join(" · "))}}</p>
                <p class="hint">{move || error_text.get()}</p>
                <p class="update-excerpt">{move || report.with(|r| crate::viewer_panels::update_excerpt(&string(r,"release_notes")))}</p>
                <dl class="update-facts">{move || report.with(|r| update_facts(r).into_iter().map(|(label,text)| view! {
                    <div class="info-row"><dt>{label}</dt><dd>{text}</dd></div>
                }).collect_view())}</dl>
                <p>{move || report.with(|r| {
                    let last=&r["last_update"];
                    [string(last,"target_version"), tr(match last["status"].as_str().unwrap_or_default() {
                        "installed"=>tr("安装成功"), "restored"=>tr("升级失败，已恢复旧版本"), "failed"=>tr("更新失败"),
                        "needs_operator"=>tr("需手动运行 phone-use update"), "busy"=>tr("等待空闲"), "recovery_failed"=>tr("需要手动恢复"), other=>other
                    }).to_string(), string(last,"detail")].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
                })}</p>
                <p>{move || report.with(|r| ["installed_version","daemon_version"].iter().any(|k| r[*k].as_str().is_some_and(|v| !v.is_empty() && r["running_version"] != v))).then(|| tr("版本不一致。重新打开 Viewer，重连 MCP 客户端，并按安装渠道重启 daemon。"))}</p>
                <p class="mono">{move || report.with(|r| (r["install_method"]=="managed" && r["pinned"]!=true).then(|| format!("phone-use update policy {}",if r["policy"]=="auto-patch" {"manual"} else {"auto-patch"})))}</p>
                <Show when=move || report.with(|r| !update_command(r).is_empty())>
                    <code id="viewer-upgrade-command">{move || report.with(update_command)}</code>
                    <button class="button secondary small" on:click=move |_| {
                        let command=report.with_untracked(update_command);
                        spawn_local(async move {
                            if copy_text(command).await {copy_status.set("已复制".into());}
                            else {copy_status.set("请选中命令并手动复制。".into());}
                        });
                    }>{move || tr("复制升级命令")}</button>
                    <p role="status">{move || copy_status.with(|s| tr(s).to_owned())}</p>
                </Show>
                <Show when=move || report.with(|r| string(r,"release_url").starts_with("https://"))>
                    <a href=move || report.with(|r| string(r,"release_url")) target="_blank" rel="noopener noreferrer">{move || tr("发行说明")}</a>
                </Show>
                <button class="button secondary small" disabled=move || checking.get() || report.with(|r| r["checking"] == true || r["publisher"].is_null()) || d.session.with(|s| s["canOperate"] == false) on:click=move |_| read(true)>{move || tr("检查更新")}</button>
            </div>
        </details>
    }
}

fn update_command(r: &Value) -> String {
    if ["error_code", "check_error"].iter().any(|k| r[*k].as_str().is_some_and(|s| !s.is_empty())) {
        String::new()
    } else {
        string(r, "upgrade_command")
    }
}
fn update_facts(r: &Value) -> Vec<(String, String)> {
    let date = |key: &str| {
        r[key]
            .as_f64()
            .filter(|n| n.is_finite() && *n > 0.0 && *n < 8.64e12)
            .map(|n| js_sys::Date::new(&(n * 1000.0).into()).to_iso_string().as_string().unwrap_or_default())
            .unwrap_or_else(|| "—".into())
    };
    let mut rows = vec![
        (tr("发布者").into(), string(r, "publisher")),
        (
            tr("安装方式").into(),
            format!(
                "{}{}",
                tr(match r["install_method"].as_str().unwrap_or_default() {
                    "managed" => tr("受管脚本安装"),
                    "script" => tr("手动脚本安装"),
                    "development" => tr("源码构建"),
                    "homebrew" => "Homebrew",
                    "debian" => "Debian",
                    _ => tr("未知"),
                }),
                if r["pinned"] == true { format!(" · {}", tr("固定版本")) } else { String::new() }
            ),
        ),
        (
            tr("更新策略").into(),
            tr(match r["policy"].as_str().unwrap_or_default() {
                "manual" => tr("仅手动检查"),
                "notify" => tr("后台检查，不自动安装"),
                "auto-patch" => tr("空闲时自动安装补丁版"),
                _ => tr("未知"),
            })
            .into(),
        ),
        (tr("上次检查成功").into(), date("last_success_at")),
        (tr("公开稳定版").into(), format!("{} {}", string(r, "available_version"), string(r, "published_at"))),
    ];
    if r["retry_after"].as_f64().is_some_and(|n| n * 1000.0 > js_sys::Date::now()) {
        rows.push((tr("可重试时间").into(), date("retry_after")));
    }
    rows
}
