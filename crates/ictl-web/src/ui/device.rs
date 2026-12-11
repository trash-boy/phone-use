//! 设备 tab: connection details, iOS setup wizard, disconnect and sign out.

use super::session::{LinkState, Platform};
use super::*;

#[component]
pub(super) fn DevicePanel(c: Console) -> impl IntoView {
    let d = c.device;
    let row = |label: &'static str, value: Signal<String>, mono: bool| {
        view! {
            <Show when=move || !value.with(String::is_empty)>
                <div class="info-row">
                    <dt>{move || tr(label)}</dt>
                    <dd class:mono=mono>{move || value.get()}</dd>
                </div>
            </Show>
        }
    };
    view! {
        <section class="device-panel" aria-labelledby="device-heading">
            <header class="panel-header">
                <h2 id="device-heading">{move || tr("设备")}</h2>
                <span class=move || format!("status-pill {}", d.state.with(|s| s.tone()))>
                    <span class="dot" aria-hidden="true" />
                    {move || d.state.with(|s| s.label())}
                </span>
            </header>
            <dl class="info-list">
                {row(tr("系统"), Signal::derive(move || d.platform.get().map_or("", Platform::label).into()), false)}
                {row(tr("名称"), Signal::derive(move || d.info.with(|i| i.name.clone())), false)}
                {row("序列号", Signal::derive(move || d.info.with(|i| i.serial.clone())), true)}
                {row("会话", Signal::derive(move || d.info.with(|i| i.session_id.clone())), true)}
                {row("链路", Signal::derive(move || d.info.with(|i| i.transport.clone())), false)}
                <Show when=move || d.occupied()>
                    {row("服务器", Signal::derive(move || c.origin()), true)}
                </Show>
            </dl>
            <Show when=move || !d.occupied()>
                <div class="field">
                    <label class="field-label" for="server-url">{move || tr("服务器地址")}</label>
                    <input
                        id="server-url"
                        type="url"
                        placeholder="留空使用当前网站"
                        autocomplete="off"
                        spellcheck="false"
                        prop:value=move || c.base.get()
                        on:input=move |e| c.base.set(event_target_value(&e))
                    />
                </div>
            </Show>
            <Show when=move || !d.info.with(|i| i.warning.is_empty())>
                <p class="notice warn" role="status">{move || d.info.with(|i| i.warning.clone())}</p>
            </Show>
            <Show when=move || !d.viewer_attached() && d.session.with(|s| matches!(s["health"]["capabilities"]["entries"]["wda"]["constraints"]["phase"].as_str(), Some("failed" | "needs_human")))>
                <p class="notice warn" role="status">{move || tr("WDA 需要人工处理。完成手机上的提示后重试；就绪后请重新观察屏幕。")}</p>
                <button class="button secondary" disabled=move || d.busy.get() on:click=move |_| d.retry_wda()>{move || tr("重试 WDA")}</button>
            </Show>
            <Show when=move || d.viewer_attached()>
                <super::local_setup::LocalSetup c />
                <super::local_panels::LocalPanels c />
            </Show>
            <Show when=move || !d.viewer_attached()>
                <super::apple::ApplePanel c />
            </Show>
            <div class="button-row">
                <Show when=move || d.occupied()>
                    <button class="button secondary" on:click=move |_| d.disconnect()>
                        {move || if d.state.with(LinkState::connecting) { tr("取消连接") } else { "断开连接" }}
                    </button>
                </Show>
                <button class="button ghost" on:click=move |_| c.logout()>{move || tr("退出登录")}</button>
            </div>
            <p class="hint">
                <Icon name="shield" />
                {move || tr("USB 数据只经过此浏览器；关闭或刷新页面会断开设备。")}
            </p>
        </section>
    }
}
