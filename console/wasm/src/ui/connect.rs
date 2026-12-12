use super::session::{LinkState, Platform};
use super::*;

/// Why this browser cannot open USB devices, if it cannot.
fn webusb_blocker() -> Option<&'static str> {
    let navigator = get(&global(), "navigator");
    if !truth(&get(&global(), "isSecureContext")) {
        return Some("USB 连接需要安全页面：请通过 HTTPS 或 localhost 打开此页面。");
    }
    if truth(&get(&navigator, "usb")) {
        return None;
    }
    let agent = text(&navigator, "userAgent");
    Some(if agent.contains("iPhone") || agent.contains("iPad") {
        "iPhone / iPad 上的浏览器都不支持 WebUSB，无法在这里连接手机。请在电脑或 Android 手机上用 Chrome / Edge 打开。"
    } else if agent.contains("Firefox") {
        "Firefox 不支持 WebUSB。请改用 Chrome 或 Edge 打开此页面。"
    } else if agent.contains("Safari") && !agent.contains("Chrome") {
        "Safari 不支持 WebUSB。请改用 Chrome 或 Edge 打开此页面。"
    } else {
        "当前浏览器不支持 WebUSB。请改用最新版 Chrome 或 Edge。"
    })
}

/// Platform picker shown while no device is connected.
#[component]
pub(super) fn ConnectView(c: Console) -> impl IntoView {
    let d = c.device;
    let blocker = webusb_blocker();
    let releasing = move || d.state.with(|s| *s == LinkState::Releasing);
    let failure = move || match d.state.get() {
        LinkState::Error(e) => Some(e.render()),
        _ => None,
    };
    view! {
        <section class="connect" aria-labelledby="connect-title">
            <h2 id="connect-title">{move || tr("连接设备")}</h2>
            <p class="muted">{move || tr("用 USB 数据线把手机接到这台设备，选择系统后在浏览器弹窗中选中它。")}</p>
            {blocker.map(|reason| view! { <p class="notice warn" role="alert"><Icon name="info" />{move || tr(reason)}</p> })}
            <Show when=move || failure().is_some()>
                <div class="notice error" role="alert">
                    <Icon name="info" />
                    <div>
                        <strong>{move || failure().unwrap_or_default()}</strong>
                        <Show when=move || {
                            let e = failure().unwrap_or_default().to_lowercase();
                            e.contains("claim") || e.contains("exclusive usb")
                        }>
                            <p>
                                {move || tr("请保持手机解锁，关闭占用设备的其他浏览器标签页，然后重新连接。USB 接口访问成功后，请按对应系统完成手机授权。")}
                            </p>
                        </Show>
                    </div>
                </div>
            </Show>
            <ul class="platforms">
                {Platform::ALL
                    .into_iter()
                    .map(|platform| {
                        view! {
                            <li class="platform-card">
                                <div class="platform-head">
                                    <span class=format!("platform-icon {}", platform.id())>
                                        <Icon name="phone" />
                                    </span>
                                    <strong>{platform.label()}</strong>
                                </div>
                                <p>{move || tr(platform.hint())}</p>
                                <button
                                    class="button primary"
                                    disabled=move || blocker.is_some() || releasing()
                                    on:click=move |_| c.connect(platform)
                                >
                                    <Icon name="plug" />
                                    {move || if releasing() { tr("等待 USB 释放") } else { tr(platform.connect_label()) }}
                                </button>
                            </li>
                        }
                    })
                    .collect_view()}
            </ul>
            <p class="hint">
                <Icon name="shield" />
                {move || tr("USB 数据只经过此浏览器。关闭页面会断开设备。")}
            </p>
        </section>
    }
}

/// Steps while the USB link and gateway session are being established.
#[component]
pub(super) fn ConnectProgress(c: Console) -> impl IntoView {
    let d = c.device;
    let step = Memo::new(move |_| match d.state.get() {
        LinkState::Selecting => 0usize,
        LinkState::Pairing => 1,
        LinkState::Setup(_) => 2,
        _ => 3,
    });
    let steps = ["选择 USB 设备", "授权与配对", "启动控制服务"];
    view! {
        <div class="progress-card" role="status" aria-live="polite">
            <div class="spinner" aria-hidden="true" />
            <strong>{move || d.state.with(|s| s.label())}</strong>
            <ol class="steps">
                {steps
                    .into_iter()
                    .enumerate()
                    .map(move |(index, label)| {
                        view! {
                            <li
                                class:done={move || step.get() > index}
                                class:current=move || step.get() == index
                            >
                                {move || tr(label)}
                            </li>
                        }
                    })
                    .collect_view()}
            </ol>
            <Show when=move || !d.info.with(|i| i.transport.is_empty())>
                <p class="muted">{move || d.info.with(|i| tr(&i.transport).to_owned())}</p>
            </Show>
            <Show when=move || !d.info.with(|i| i.warning.is_empty())>
                <p class="notice warn">{move || d.info.with(|i| i.warning.clone())}</p>
            </Show>
            <Show when=move || d.state.with(LinkState::connecting)>
                <button class="button secondary" on:click=move |_| d.disconnect()>{move || tr("取消连接")}</button>
            </Show>
        </div>
    }
}
