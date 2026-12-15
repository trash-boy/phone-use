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
    let edits = StoredValue::new(0u64);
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
    let send_text = move |submit: bool, enter_only: bool| {
        let value = if enter_only { String::new() } else { text.get_untracked() };
        if disabled.get_untracked()
            || (!submit && if d.viewer_attached() { value.is_empty() } else { value.trim().is_empty() })
        {
            return;
        }
        if !enter_only {
            text.set(String::new());
        }
        let current = d.input_guard();
        let revision = edits.get_value();
        spawn_local(async move {
            if !current() {
                return;
            }
            let delivery = d.type_text(value.clone(), submit).await;
            if delivery != phone_use_protocol::Delivery::Sent
                && !enter_only
                && current()
                && edits.try_get_value() == Some(revision)
            {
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
                <h2 id="stage-heading">{move || if d.live() { tr("实时画面") } else { tr("设备截图") }}</h2>
                <span class="muted device-name">
                    {move || {
                        let name = d.info.with(|i| i.name.clone());
                        if name.is_empty() { d.platform.get().map_or("", Platform::label).to_string() } else { name }
                    }}
                </span>
            </div>
            <div class="toolbar-actions">
                <Show when=move || d.viewer_attached() || crate::interaction::view::live_button_available(ios(), matches!(d.platform.get(), Some(Platform::Android | Platform::Harmony)),  !d.local_session().is_null(), d.live())>
                    <button
                        class="button ghost small"
                        aria-pressed=move || d.live().to_string()
                        title=move || tr("连续画面会持续占用 USB 链路；拥塞时自动暂停并改回截图")
                        disabled=move || live_pending.get() || (!d.live() && !d.ready())
                        on:click=toggle_live
                    >
                        <span class="live-dot" class:on=move || d.live() aria-hidden="true" />
                        {move || if d.live() { tr("停止实时") } else { tr("实时画面") }}
                    </button>
                </Show>
                <button class="icon-button" aria-label=move || tr("刷新屏幕") title=move || tr("刷新屏幕") disabled=move || !d.ready() || d.busy.get() on:click=refresh>
                    <Icon name="refresh" />
                </button>
            </div>
        </div>
        <Show when=move || d.wda_retry_available()>
            <div class="notice warn" role="status">
                <p>{move || d.state.with(|s| s.label())}</p>
                <button class="button secondary small" disabled=move || d.busy.get() on:click=move |_| d.retry_wda()>{move || tr("重试 WDA")}</button>
            </div>
        </Show>
        <screen::InputControls c />
        <Show when=move || d.viewer_attached()><screen::ZoomControls c /><preferences::LowBandwidth c /></Show>
        <div class="stage-body">
        <div class="screen-area" class:viewer-zoom-area=move || d.viewer_attached()>
            <screen::LiveScreen c position />
            <Show when=move || matches!(d.state.get(), LinkState::Setup(_) | LinkState::Offline)>
                <div class="screen-overlay" role="status">
                    <div class="spinner" aria-hidden="true" />
                    <strong>{move || d.state.with(|s| s.label())}</strong>
                    <Show when=ios>
                        <button class="button secondary small" on:click=move |_| c.tab.set(Tab::Device)>
                            {move || tr("查看准备向导")}
                        </button>
                    </Show>
                </div>
            </Show>
        </div>
        <div class="hardware-buttons" role="group" aria-label=move || tr("设备按键")>
            {move || {
                buttons()
                    .into_iter()
                    .map(|button| view! {
                        <button
                            aria-label=move || tr(button.label())
                            title=move || tr(button.label())
                            disabled=disabled
                            on:click=move |_| {
                                spawn_local(async move {
                                    let _ = d.press(button).await;
                                })
                            }
                        >
                            <Icon name=button.icon() />
                            <span>{move || tr(button.label())}</span>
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
                            tr("实时画面连接中").to_string()
                        } else if rate.is_none() {
                            tr("实时画面").to_string()
                        } else {
                            let (fps, screenshots) = rate.unwrap();
                            let how = if screenshots { tr("（逐张截图）") } else { "" };
                            let rate = trf("{} 帧/秒{}", &[format!("{fps:.1}"), how.into()]);
                            trf("实时画面 · {}", &[rate])
                        }
                    } else if c.running() {
                        tr("任务最近一次观察").into()
                    } else if matches!(d.frame.get(), Frame::Empty) {
                        tr("按需截图").into()
                    } else {
                        tr("最近一次截图（非实时）").into()
                    }
                }}
                {move || {
                    meta()["timings"]["screenshotMs"]
                        .as_f64()
                        .filter(|ms| ms.is_finite() && !d.live())
                        .map(|ms| view! { <span title=move || tr("采集设备画面的耗时，不含模型推理")>{trf(" · 采图 {} ms", &[format!("{:.0}", ms)])}</span> })
                }}
            </span>
            <code>{move || if position.get().is_empty() { tr("坐标随指针显示").into() } else { position.get() }}</code>
        </div>
        <Show when=move || !string(&meta(), "elementsError").is_empty()>
            <p class="hint elements-hint">{move || tr("画面可用，界面元素暂时不可用。")}</p>
        </Show>
        <form
            class="text-control"
            on:submit=move |e| {
                e.prevent_default();
                send_text(false, false);
            }
        >
            <label class="sr-only" for="phone-text">{move || tr("输入文字到手机")}</label>
            <input
                id="phone-text"
                placeholder=move || tr("输入文字到手机…")
                autocomplete="off"
                maxlength="10000"
                disabled=disabled
                prop:value=move || text.get()
                on:input=move |e| {
                    edits.update_value(|revision| *revision += 1);
                    text.set(event_target_value(&e));
                }
                on:keydown=move |e| {
                    if d.viewer_attached() && e.key() == "Enter" && !e.is_composing() && e.key_code() != 229 {
                        e.prevent_default();
                        send_text(e.ctrl_key() || e.meta_key(), false);
                    }
                }
            />
            <button class="button secondary" type="submit" disabled=move || disabled.get() || text.with(|v| if d.viewer_attached() {v.is_empty()} else {v.trim().is_empty()})>
                {move || tr("输入")}
            </button>
            <Show when=move || d.viewer_attached()>
                <button class="button secondary" type="button" disabled=disabled on:click=move |_| send_text(true, true)>{move || tr("回车")}</button>
                <button class="button secondary" type="button" title="Ctrl/⌘ + Enter" disabled=disabled on:click=move |_| send_text(true, false)>{move || tr("输入并回车")}</button>
            </Show>
        </form>
        <Show when=move || d.platform.get() == Some(Platform::Android)>
            <p class="hint">{move || tr("请先点选手机上的输入框。中文通过粘贴输入，会覆盖手机剪贴板。")}</p>
        </Show>
    }
}
