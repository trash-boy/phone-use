//! Apple ID on the gateway: signs WebDriverAgent for iPhones on iOS 26 and earlier.

use super::session::Platform;
use super::*;

fn message(e: &JsValue) -> UiText {
    let m = text(e, "message");
    if m.is_empty() { "请求失败，请稍后重试。".into() } else { m.into() }
}

#[component]
pub(super) fn ApplePanel(c: Console) -> impl IntoView {
    let d = c.device;
    // Attachment pages can open their daemon session asynchronously. They're not browser setup pages.
    let browser_setup = !crate::mount::embedded()
        || text(&get(&global(), "location"), "pathname").trim_end_matches('/') == crate::mount::page_url("/connect");
    let eligible = Signal::derive(move || {
        browser_setup
            && c.tab.get() == Tab::Device
            && d.platform.get().is_none_or(|p| p == Platform::Ios)
            && d.session.with(|s| s["localAttached"] != true && s["canAdmin"] != false)
    });
    view! {
        <For each=move || eligible.get().then(|| (c.base.get(), c.token.get()))
            key=Clone::clone
            children=move |(base, token)| view! { <AppleSetup c eligible base token /> } />
    }
}

#[component]
fn AppleSetup(c: Console, eligible: Signal<bool>, base: String, token: String) -> impl IntoView {
    // The keyed owner disposes drafts and status together on an identity change.
    let principal = StoredValue::new((base, token));
    let revision = RwSignal::new(0u64);
    let status = RwSignal::new(Value::Null);
    let forbidden = RwSignal::new(false);
    let email = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let code = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let failure = RwSignal::new(UiText::Empty);
    let current = move |expected| {
        revision.try_get_untracked() == Some(expected)
            && eligible.try_get_untracked() == Some(true)
            && principal.with_value(|(base, token)| {
                c.base.with_untracked(|value| value == base) && c.token.with_untracked(|value| value == token)
            })
    };
    let next_revision = move || {
        let next = revision.get_untracked().wrapping_add(1);
        revision.set(next);
        next
    };
    let call = move |action: &'static str, data: JsValue| {
        let (base, token) = principal.get_value();
        c.device.client().apple(Some(base), token, action.into(), data)
    };
    let deny = move || {
        forbidden.set(true);
        status.set(Value::Null);
        failure.set(UiText::Empty);
        email.set(String::new());
        password.set(String::new());
        code.set(String::new());
    };
    let load = move |check_role: bool| {
        let expected = next_revision();
        spawn_local(async move {
            if !current(expected) || forbidden.get_untracked() {
                return;
            }
            let host_setup = check_role
                && crate::mount::embedded()
                && principal.with_value(|(base, token)| {
                    token.is_empty() && crate::mount::absolute_base(base) == crate::mount::absolute_base("")
                });
            if host_setup {
                let role = c.device.client().viewer_login_role().await;
                if !current(expected) {
                    return;
                }
                if matches!(role.as_deref(), Some("operate" | "view")) {
                    deny();
                    return;
                }
            }
            let result = resolved(call("status", JsValue::UNDEFINED).into()).await;
            if !current(expected) {
                return;
            }
            match result {
                Ok(v) => status.set(value_from_js(v)),
                Err(e) if matches!(number(&e, "status"), 401.0 | 403.0) => deny(),
                Err(_) => status.set(Value::Null),
            }
        });
    };
    load(true);
    let run = move |action: &'static str, data: JsValue| {
        if busy.get_untracked() || forbidden.get_untracked() || !status.with_untracked(Value::is_object) {
            return;
        }
        let expected = next_revision();
        if !current(expected) {
            return;
        }
        busy.set(true);
        failure.set(UiText::Empty);
        let pending = call(action, data);
        spawn_local(async move {
            let result = resolved(pending.into()).await;
            if !current(expected) {
                return;
            }
            match result {
                Ok(v) => {
                    let v = value_from_js(v);
                    if v["state"] == "signed_in" {
                        c.toast("Apple ID 已登录", false);
                    }
                    code.set(String::new());
                }
                Err(e) if matches!(number(&e, "status"), 401.0 | 403.0) => {
                    deny();
                    return;
                }
                Err(e) => failure.set(message(&e)),
            }
            password.set(String::new());
            busy.set(false);
            load(false);
        });
    };
    let signed_in = move || status.with(|s| s["signedIn"] == true);
    let needs_code = move || status.with(|s| s["pending"] == "code");
    let shown = move || {
        eligible.get()
            && principal
                .with_value(|(base, token)| c.base.with(|value| value == base) && c.token.with(|value| value == token))
            && !forbidden.get()
            && status.with(Value::is_object)
    };
    view! {
        <Show when=shown>
            <section class="apple-panel" aria-labelledby="apple-heading">
                <h3 id="apple-heading">{move || tr("Apple ID（iOS 26 及以下需要）")}</h3>
                <p class="muted">{move || tr("服务器用它给 WebDriverAgent 签名。密码只用于这次登录，不会保存。")}</p>
                <Show
                    when=signed_in
                    fallback=move || {
                        view! {
                            <Show
                                when=needs_code
                                fallback=move || {
                                    view! {
                                        <form
                                            class="apple-form"
                                            on:submit=move |e| {
                                                e.prevent_default();
                                                run(
                                                    "login",
                                                    json(value!({"email": email.get_untracked().trim(), "password": password.get_untracked()})),
                                                );
                                            }
                                        >
                                            <label class="field-label" for="apple-email">{move || tr("Apple ID 邮箱")}</label>
                                            <input
                                                id="apple-email"
                                                type="email"
                                                autocomplete="username"
                                                spellcheck="false"
                                                prop:value=move || email.get()
                                                on:input=move |e| email.set(event_target_value(&e))
                                            />
                                            <label class="field-label" for="apple-password">{move || tr("密码")}</label>
                                            <input
                                                id="apple-password"
                                                type="password"
                                                autocomplete="current-password"
                                                prop:value=move || password.get()
                                                on:input=move |e| password.set(event_target_value(&e))
                                            />
                                            <button
                                                class="button primary"
                                                type="submit"
                                                disabled=move || {
                                                    busy.get() || email.get().trim().is_empty() || password.get().is_empty()
                                                }
                                            >
                                                {move || if busy.get() { tr("正在登录…") } else { tr("登录 Apple ID") }}
                                            </button>
                                        </form>
                                    }
                                }
                            >
                                <form
                                    class="apple-form"
                                    on:submit=move |e| {
                                        e.prevent_default();
                                        run("code", json(value!({"code": code.get_untracked().trim()})));
                                    }
                                >
                                    <label class="field-label" for="apple-code">{move || tr("验证码")}</label>
                                    <p class="muted">{move || tr("输入受信任设备上显示的 6 位验证码。")}</p>
                                    <input
                                        id="apple-code"
                                        inputmode="numeric"
                                        autocomplete="one-time-code"
                                        maxlength="7"
                                        prop:value=move || code.get()
                                        on:input=move |e| code.set(event_target_value(&e))
                                    />
                                    <button
                                        class="button primary"
                                        type="submit"
                                        disabled=move || busy.get() || code.get().trim().len() < 6
                                    >
                                        {move || if busy.get() { tr("正在验证…") } else { tr("验证") }}
                                    </button>
                                </form>
                            </Show>
                        }
                    }
                >
                    <dl class="info-list">
                        <div class="info-row">
                            <dt>{move || tr("已登录")}</dt>
                            <dd>{move || status.with(|s| string(s, "email"))}</dd>
                        </div>
                    </dl>
                    <div class="button-row">
                        <button class="button ghost" disabled=move || busy.get() on:click=move |_| run("logout", JsValue::UNDEFINED)>
                            {move || tr("退出 Apple ID")}
                        </button>
                    </div>
                </Show>
                <Show when=move || !failure.with(UiText::is_empty)>
                    <p class="inline-error" role="alert">{move || failure.with(UiText::render)}</p>
                </Show>
            </section>
        </Show>
    }
}
