//! Device stage: connect flow, live screen, hardware buttons and text input.

use super::session::{Button, Frame, LinkState, Platform};
use super::*;

#[component]
pub(super) fn Stage(c: Console) -> impl IntoView {
    let d = c.device;
    view! {
        <section class="stage" aria-labelledby="stage-heading">
            <Show when=move || d.occupied() fallback=move || view! { <connect::ConnectView c /> }>
                <Show when=move || !d.state.with(LinkState::connecting) fallback=move || view! { <connect::ConnectProgress c /> }>
                    <DeviceView c />
                </Show>
            </Show>
        </section>
    }
}

#[component]
fn DeviceView(c: Console) -> impl IntoView {
    let d = c.device;
    let position = RwSignal::new(String::new());
    let text = RwSignal::new(String::new());
    let live_pending = RwSignal::new(false);
    let disabled = Signal::derive(move || {
        !d.can_control() || d.busy.get() || d.input.with(|s| s.blocked) || (d.live() && !d.live_fresh())
    });
    let ios = move || d.platform.get() == Some(Platform::Ios);
    let meta = move || match d.frame.get() {
        Frame::Still(still) => still.meta,
        _ => Value::Null,
    };
    let refresh = move |_| {
        spawn_local(async move {
            if let Err(e) = d.screenshot().await {
                c.toast(e, true);
            }
        })
    };
    let toggle_live = move |_| {
        if d.live() {
            d.stop_live();
            return;
        }
        live_pending.set(true);
        spawn_local(async move {
            if let Err(e) = d.start_live().await {
                c.toast(e, true);
            }
            live_pending.set(false);
        });
    };
    let send_text = move || {
        let value = text.get_untracked();
        if disabled.get_untracked() || value.trim().is_empty() {
            return;
        }
        text.set(String::new());
        spawn_local(async move {
            if d.type_text(value.clone()).await.is_err() && text.get_untracked().is_empty() {
                text.set(value);
            }
        });
    };
    let buttons = move || {
        let mut list = vec![];
        if d.platform.get().is_some_and(Platform::has_back) {
            list.push(Button::Back);
        }
        list.extend([Button::Home, Button::Lock, Button::VolumeDown, Button::VolumeUp]);
        list
    };
    view! {
        <div class="stage-toolbar">
            <div class="stage-title">
                <h2 id="stage-heading">{move || if d.live() { "实时画面" } else { "设备截图" }}</h2>
                <span class="muted device-name">
                    {move || {
                        let name = d.info.with(|i| i.name.clone());
                        if name.is_empty() { d.platform.get().map_or("", Platform::label).to_string() } else { name }
                    }}
                </span>
            </div>
            <div class="toolbar-actions">
                <Show when=move || d.viewer_attached() || crate::interaction::view::live_button_available(ios(), d.platform.get() == Some(Platform::Android), !d.local_session().is_null(), d.live())>
                    <button
                        class="button ghost small"
                        aria-pressed=move || d.live().to_string()
                        title="连续画面会持续占用 USB 链路；拥塞时自动暂停并改回截图"
                        disabled=move || live_pending.get() || (!d.live() && !d.ready())
                        on:click=toggle_live
                    >
                        <span class="live-dot" class:on=move || d.live() aria-hidden="true" />
                        {move || if d.live() { "停止实时" } else { "实时画面" }}
                    </button>
                </Show>
                <button class="icon-button" aria-label="刷新屏幕" title="刷新屏幕" disabled=move || !d.ready() || d.busy.get() on:click=refresh>
                    <Icon name="refresh" />
                </button>
            </div>
        </div>
        <Show when=move || d.wda_retry_available()>
            <div class="notice warn" role="status">
                <p>{move || d.state.with(|s| s.label())}</p>
                <button class="button secondary small" disabled=move || d.busy.get() on:click=move |_| d.retry_wda()>"重试 WDA"</button>
            </div>
        </Show>
        <screen::InputControls c />
        <div class="stage-body">
        <div class="screen-area">
            <screen::LiveScreen c position />
            <Show when=move || matches!(d.state.get(), LinkState::Setup(_) | LinkState::Offline)>
                <div class="screen-overlay" role="status">
                    <div class="spinner" aria-hidden="true" />
                    <strong>{move || d.state.with(|s| s.label())}</strong>
                    <Show when=ios>
                        <button class="button secondary small" on:click=move |_| c.tab.set(Tab::Device)>
                            "查看准备向导"
                        </button>
                    </Show>
                </div>
            </Show>
        </div>
        <div class="hardware-buttons" role="group" aria-label="设备按键">
            {move || {
                buttons()
                    .into_iter()
                    .map(|button| view! {
                        <button
                            aria-label=button.label()
                            title=button.label()
                            disabled=disabled
                            on:click=move |_| {
                                spawn_local(async move {
                                    let _ = d.press(button).await;
                                })
                            }
                        >
                            <Icon name=button.icon() />
                            <span>{button.label()}</span>
                        </button>
                    })
                    .collect_view()
            }}
        </div>
        </div>
        <div class="screen-meta">
            <span>
                <i class="live-dot" class:on=move || !matches!(d.frame.get(), Frame::Empty) />
                {move || {
                    if d.live() {
                        let rate = d.live_rate.get();
                        if !d.live_fresh() {
                            "实时画面连接中".to_string()
                        } else if rate.is_empty() {
                            "实时画面".to_string()
                        } else {
                            format!("实时画面 · {rate}")
                        }
                    } else if c.running() {
                        "任务最近一次观察".into()
                    } else if matches!(d.frame.get(), Frame::Empty) {
                        "按需截图".into()
                    } else {
                        "最近一次截图（非实时）".into()
                    }
                }}
                {move || {
                    meta()["timings"]["screenshotMs"]
                        .as_f64()
                        .filter(|ms| ms.is_finite() && !d.live())
                        .map(|ms| view! { <span title="采集设备画面的耗时，不含模型推理">{format!(" · 采图 {ms:.0} ms")}</span> })
                }}
            </span>
            <code>{move || if position.get().is_empty() { "坐标随指针显示".into() } else { position.get() }}</code>
        </div>
        <Show when=move || !string(&meta(), "elementsError").is_empty()>
            <p class="hint elements-hint">"画面可用，界面元素暂时不可用。"</p>
        </Show>
        <form
            class="text-control"
            on:submit=move |e| {
                e.prevent_default();
                send_text();
            }
        >
            <label class="sr-only" for="phone-text">"输入文字到手机"</label>
            <input
                id="phone-text"
                placeholder="输入文字到手机…"
                autocomplete="off"
                maxlength="10000"
                disabled=disabled
                prop:value=move || text.get()
                on:input=move |e| text.set(event_target_value(&e))
            />
            <button class="button secondary" type="submit" disabled=move || disabled.get() || text.get().trim().is_empty()>
                "输入"
            </button>
        </form>
        <Show when=move || d.platform.get() == Some(Platform::Android)>
            <p class="hint">"请先点选手机上的输入框。中文通过粘贴输入，会覆盖手机剪贴板。"</p>
        </Show>
    }
}
