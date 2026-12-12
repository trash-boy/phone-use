use super::*;

/// Access-token gate shown before the workspace.
#[component]
pub(super) fn Login(c: Console) -> impl IntoView {
    let token = RwSignal::new(String::new());
    let remember = RwSignal::new(false);
    let checking = RwSignal::new(false);
    let failure = RwSignal::new(UiText::Empty);
    let submit = move || {
        let value = token.get_untracked().trim().to_string();
        if value.is_empty() || checking.get_untracked() {
            return;
        }
        checking.set(true);
        failure.set(UiText::Empty);
        spawn_local(async move {
            match c.check_token(&value).await {
                Ok(()) => {
                    token.set(String::new());
                    c.login(value, remember.get_untracked());
                }
                Err(e) => failure.set(e),
            }
            checking.set(false);
        });
    };
    view! {
        <main class="login" id="workspace">
            <form
                class="login-card"
                aria-labelledby="login-title"
                on:submit=move |e| {
                    e.prevent_default();
                    submit();
                }
            >
                <span class="brand-mark large"><Icon name="phone" /></span>
                <h1 id="login-title">{move || tr("设备工作台")}</h1>
                <p class="muted">{move || tr("用浏览器连接 USB 上的手机，交给 AI 或亲自操作。")}</p>
                <label class="field-label" for="access-token">{move || tr("访问令牌")}</label>
                <input
                    id="access-token"
                    type="password"
                    placeholder=move || tr("由服务器管理员提供")
                    autocomplete="current-password"
                    spellcheck="false"
                    prop:value=move || token.get()
                    on:input=move |e| token.set(event_target_value(&e))
                />
                <label class="check">
                    <input
                        type="checkbox"
                        prop:checked=move || remember.get()
                        on:change=move |e| remember.set(event_target_checked(&e))
                    />
                    {move || tr("在此浏览器记住令牌")}
                </label>
                <details class="advanced">
                    <summary>{move || tr("服务器地址")}</summary>
                    <label class="sr-only" for="server-url">{move || tr("服务器地址")}</label>
                    <input
                        id="server-url"
                        type="url"
                        placeholder=move || tr("留空使用当前网站")
                        autocomplete="off"
                        spellcheck="false"
                        prop:value=move || c.base.get()
                        on:input=move |e| c.base.set(event_target_value(&e))
                    />
                </details>
                <Show when=move || !failure.with(UiText::is_empty)>
                    <p class="inline-error" role="alert">{move || failure.with(UiText::render)}</p>
                </Show>
                <button
                    class="button primary block"
                    type="submit"
                    disabled=move || checking.get() || token.get().trim().is_empty()
                >
                    {move || if checking.get() { tr("正在验证…") } else { tr("进入") }}
                </button>
                <p class="hint">{move || tr("令牌只保存在本页内存中；勾选「记住」后才会存入此浏览器。")}</p>
            </form>
        </main>
    }
}
