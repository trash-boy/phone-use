//! Apple ID on the gateway: signs WebDriverAgent for iPhones on iOS 26 and earlier.

use super::session::Platform;
use super::*;

fn message(e: &JsValue) -> String {
    let m = text(e, "message");
    if m.is_empty() { "请求失败，请稍后重试。".into() } else { m }
}

#[component]
pub(super) fn ApplePanel(c: Console) -> impl IntoView {
    let d = c.device;
    // Null while loading or unavailable.
    let status = RwSignal::new(Value::Null);
    let email = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let code = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let failure = RwSignal::new(String::new());
    let call = move |action: &'static str, data: JsValue| {
        d.client().apple(Some(c.base.get_untracked()), c.token.get_untracked(), action.into(), data)
    };
    let load = move || {
        spawn_local(async move {
            match resolved(call("status", JsValue::UNDEFINED).into()).await {
                Ok(v) => status.set(value_from_js(v)),
                Err(_) => status.set(Value::Null),
            }
        });
    };
    Effect::new(move |_| {
        let _ = (c.base.get(), c.token.get());
        load();
    });
    let run = move |action: &'static str, data: JsValue| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        failure.set(String::new());
        spawn_local(async move {
            match resolved(call(action, data).into()).await {
                Ok(v) => {
                    let v = value_from_js(v);
                    if v["state"] == "signed_in" {
                        c.toast("Apple ID 已登录", false);
                    }
                    code.set(String::new());
                }
                Err(e) => failure.set(message(&e)),
            }
            password.set(String::new());
            busy.set(false);
            load();
        });
    };
    let signed_in = move || status.with(|s| s["signedIn"] == true);
    let needs_code = move || status.with(|s| s["pending"] == "code");
    let shown = move || d.platform.get().is_none_or(|p| p == Platform::Ios);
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
                                                {move || if busy.get() { "正在登录…" } else { "登录 Apple ID" }}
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
                                        {move || if busy.get() { "正在验证…" } else { "验证" }}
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
                <Show when=move || !failure.get().is_empty()>
                    <p class="inline-error" role="alert">{move || failure.get()}</p>
                </Show>
            </section>
        </Show>
    }
}
