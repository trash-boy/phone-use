//! Live device screen: shows the session's current [`Frame`], maps pointer
//! gestures to phone points and draws the external-MCP touch overlay.

use super::session::{DeviceSession, Frame};
use super::*;
use crate::interaction::{Pointer, Rect, to_phone_point};
use web_sys::{HtmlImageElement, PointerEvent};

/// Natural size used for mapping: MJPEG pixels are scaled, so a stream maps
/// through the device screen size in points; screenshots are already in points.
fn mapping_size(d: DeviceSession, image: &HtmlImageElement) -> Option<(f64, f64)> {
    let (width, height) = (image.natural_width() as f64, image.natural_height() as f64);
    if matches!(d.frame.get_untracked(), Frame::Stream(_)) {
        d.screen_points(width > height)
    } else {
        Some((width, height))
    }
}

fn pointer(event: &PointerEvent, d: DeviceSession) -> Option<Pointer> {
    let image = event.current_target()?.dyn_into::<HtmlImageElement>().ok()?;
    let rect = image.get_bounding_client_rect();
    let (width, height) = mapping_size(d, &image)?;
    Some(Pointer {
        point: to_phone_point(
            event.client_x() as f64,
            event.client_y() as f64,
            Rect { left: rect.left(), top: rect.top(), width: rect.width(), height: rect.height() },
            width,
            height,
        ),
        x: event.client_x() as f64,
        y: event.client_y() as f64,
        time: now(),
    })
}

#[component]
pub(super) fn LiveScreen(
    c: Console,
    /// Last pointer position in phone points, for the coordinate readout.
    position: RwSignal<String>,
    /// Gestures are ignored while this is true.
    disabled: Signal<bool>,
) -> impl IntoView {
    let d = c.device;
    let down = StoredValue::new_local(None::<Pointer>);
    let loaded = RwSignal::new(false);
    let landscape = RwSignal::new(false);
    // Overlay coordinate space: phone points of the shown frame.
    let screen_size = RwSignal::new((0.0_f64, 0.0_f64));
    let image_ref = NodeRef::<leptos::html::Img>::new();
    let measure = move |image: &HtmlImageElement| {
        if image.natural_width() == 0 || image.natural_height() == 0 {
            return;
        }
        loaded.set(true);
        landscape.set(image.natural_width() > image.natural_height());
        if let Some(size) = mapping_size(d, image) {
            screen_size.set(size);
        }
    };
    // Chrome only emits `load` for the first MJPEG image: re-measure on every
    // status poll so rotations during a stream update the layout.
    Effect::new(move |_| {
        d.view.track();
        if let Some(image) = image_ref.get() {
            measure(&image);
        }
    });
    let source = move || match d.frame.get() {
        Frame::Stream(url) => Some(url),
        Frame::Still(still) => Some(still.src),
        Frame::Empty => None,
    };
    view! {
        <div
            class="phone-frame"
            class:has-screen=move || source().is_some()
            class:wide=move || landscape.get()
            style=move || {
                let (w, h) = screen_size.get();
                (w > 0.0 && h > 0.0).then(|| format!("--ar: {w} / {h}"))
            }
        >
            <Show
                when=move || source().is_some()
                fallback=move || view! {
                    <div class="empty-phone">
                        <Icon name="phone" />
                        <strong>{move || d.state.with(|s| s.label())}</strong>
                        <p>
                            {move || if d.ready() {
                                "点击刷新获取当前屏幕。"
                            } else {
                                "设备准备好后即可查看和操作屏幕。"
                            }}
                        </p>
                    </div>
                }
            >
                <img
                    node_ref=image_ref
                    class="phone-screen"
                    src=move || source().unwrap_or_default()
                    alt="手机当前屏幕"
                    draggable="false"
                    on:load=move |e| {
                        if let Some(image) = e.current_target().and_then(|v| v.dyn_into::<HtmlImageElement>().ok()) {
                            measure(&image);
                        }
                    }
                    on:error=move |_| {
                        if d.live() {
                            c.toast("实时画面中断，已改回截图", true);
                            d.stop_live();
                        }
                        loaded.set(false);
                        landscape.set(false);
                    }
                    on:pointerdown=move |e| {
                        if disabled.get_untracked() || !loaded.get_untracked() {
                            return;
                        }
                        if let Some(image) = e.current_target().and_then(|v| v.dyn_into::<HtmlImageElement>().ok()) {
                            let _ = image.set_pointer_capture(e.pointer_id());
                        }
                        down.set_value(pointer(&e, d));
                    }
                    on:pointermove=move |e| {
                        position.set(
                            pointer(&e, d)
                                .and_then(|p| p.point)
                                .map(|p| format!("{}, {}", p.x, p.y))
                                .unwrap_or_default(),
                        )
                    }
                    on:pointerup=move |e| {
                        let start = down.get_value();
                        down.set_value(None);
                        if disabled.get_untracked() {
                            return;
                        }
                        if let Some((start, end)) = start.zip(pointer(&e, d)) {
                            spawn_local(async move {
                                let _ = d.gesture(start, end).await;
                            });
                        }
                    }
                    on:pointercancel=move |_| down.set_value(None)
                />
                <TouchOverlay c size=screen_size loaded />
            </Show>
        </div>
    }
}

/// Red dot (and swipe line) for the latest external MCP touch.
#[component]
fn TouchOverlay(c: Console, size: RwSignal<(f64, f64)>, loaded: RwSignal<bool>) -> impl IntoView {
    move || {
        let (w, h) = size.get();
        if !loaded.get() || w <= 0.0 || h <= 0.0 {
            return None;
        }
        let latest = c.device.session.with(|s| {
            s["mcpActivity"]["events"]
                .as_array()
                .and_then(|events| events.iter().rev().find(|e| e["point"].is_object()).cloned())
        })?;
        let p = &latest["point"];
        let (x, y) = (p["x"].as_f64()?, p["y"].as_f64()?);
        let to = p["toX"].as_f64().zip(p["toY"].as_f64());
        let r = (w.min(h) * 0.032).clamp(8.0, 22.0);
        Some(view! {
            <svg class="touch-overlay" viewBox=format!("0 0 {w} {h}") preserveAspectRatio="xMidYMid meet" aria-hidden="true">
                {to.map(|(x2, y2)| view! {
                    <line class="touch-line" x1=x.to_string() y1=y.to_string() x2=x2.to_string() y2=y2.to_string() />
                    <circle class="touch-end" cx=x2.to_string() cy=y2.to_string() r=format!("{:.1}", r * 0.65) />
                })}
                <circle class="touch-ring" cx=x.to_string() cy=y.to_string() r=format!("{:.1}", r * 1.45) />
                <circle class="touch-dot" cx=x.to_string() cy=y.to_string() r=format!("{:.1}", r * 0.55) />
            </svg>
        })
    }
}
