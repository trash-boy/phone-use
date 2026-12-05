//! Live device screen: shows the session's current [`Frame`], maps pointer
//! gestures to phone points and draws the external-MCP touch overlay.

use super::session::{DeviceSession, Frame, LOCAL_LIVE, Platform};
use super::*;
use crate::interaction::{Pointer, Rect, to_phone_point};
use web_sys::{Element, HtmlCanvasElement, HtmlImageElement, PointerEvent};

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
    let size = mapping_size(d, &image)?;
    pointer_on(event, image.unchecked_ref(), size)
}

/// `event` on `element` showing a phone screen of `size` points
fn pointer_on(event: &PointerEvent, element: &Element, (width, height): (f64, f64)) -> Option<Pointer> {
    let rect = element.get_bounding_client_rect();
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

/// The phone's own screen video decoded in this page (iOS): a canvas the local session draws on.
/// Gestures map through the device screen size in points, like the MJPEG stream did.
#[component]
fn LocalLive(
    c: Console,
    position: RwSignal<String>,
    disabled: Signal<bool>,
    screen_size: RwSignal<(f64, f64)>,
    loaded: RwSignal<bool>,
    landscape: RwSignal<bool>,
) -> impl IntoView {
    let d = c.device;
    let down = StoredValue::new_local(None::<Pointer>);
    let canvas_ref = NodeRef::<leptos::html::Canvas>::new();
    Effect::new(move |_| {
        let Some(canvas) = canvas_ref.get() else { return };
        let session = d.local_session();
        if session.is_null() {
            return;
        }
        let on_size = crate::js::callback2(move |w, h| {
            let (w, h) = (w.as_f64().unwrap_or(0.0), h.as_f64().unwrap_or(0.0));
            if w > 0.0 && h > 0.0 {
                // Android acts in the coordinates of its latest screenshot: after a turn, take one
                if loaded.get_untracked()
                    && matches!(d.platform.get_untracked(), Some(Platform::Android | Platform::Harmony))
                    && landscape.get_untracked() != (w > h)
                {
                    spawn_local(async move {
                        let _ = d.screenshot().await;
                    });
                }
                loaded.set(true);
                landscape.set(w > h);
                if let Some(size) = d.screen_points(w > h) {
                    screen_size.set(size);
                }
            }
            JsValue::UNDEFINED
        });
        // the video stopped by itself (decoder error, stream ended): back to screenshots
        let on_end = crate::js::callback(move |_| {
            if d.live() {
                c.toast("实时画面中断，已改回截图".to_string(), true);
                d.stop_live();
            }
            JsValue::UNDEFINED
        });
        // HarmonyOS reports its frame rate (its frames are screenshots, not video)
        let on_stats = crate::js::callback2(move |fps, mode| {
            let fps = fps.as_f64().unwrap_or(0.0);
            let how = if mode.as_string().as_deref() == Some("screenshots") { "（逐张截图）" } else { "" };
            d.live_rate.set(format!("{fps:.1} 帧/秒{how}"));
            JsValue::UNDEFINED
        });
        let canvas: JsValue = canvas.into();
        if let Ok(pending) = crate::js::call(&session, "startLive", &[canvas, on_size, on_end, on_stats]) {
            spawn_local(async move {
                if let Err(e) = crate::js::resolved(pending).await {
                    c.toast(format!("实时画面不可用：{}", crate::js::message(&e)), true);
                    d.stop_live();
                }
            });
        }
    });
    // unmounted without `stop_live` (another session, a cleared frame): the session stops drawing too
    on_cleanup(move || {
        let session = d.local_session();
        if !session.is_null()
            && let Ok(pending) = crate::js::call(&session, "stopLive", &[])
        {
            spawn_local(async move {
                let _ = crate::js::resolved(pending).await;
            });
        }
    });
    let at = move |e: &PointerEvent| {
        let canvas = e.current_target()?.dyn_into::<HtmlCanvasElement>().ok()?;
        let landscape = canvas.width() > canvas.height();
        // before Android's first request its coordinates are the video's (both fit the same 1280 px edge); iOS
        // video is in pixels, not the points it acts in, so it waits for its screen size
        let size = match d.screen_points(landscape) {
            Some(size) => size,
            // HarmonyOS draws its frames at the screenshot size: the canvas is in its coordinates
            None if matches!(d.platform.get_untracked(), Some(Platform::Android | Platform::Harmony)) => {
                (canvas.width() as f64, canvas.height() as f64)
            }
            None => return None,
        };
        pointer_on(e, canvas.unchecked_ref(), size)
    };
    view! {
        <canvas
            node_ref=canvas_ref
            class="phone-screen"
            aria-label="手机实时画面"
            on:pointerdown=move |e| {
                if disabled.get_untracked() || !loaded.get_untracked() {
                    return;
                }
                if let Some(canvas) = e.current_target().and_then(|v| v.dyn_into::<HtmlCanvasElement>().ok()) {
                    let _ = canvas.set_pointer_capture(e.pointer_id());
                }
                down.set_value(at(&e));
            }
            on:pointermove=move |e| {
                position.set(at(&e).and_then(|p| p.point).map(|p| format!("{}, {}", p.x, p.y)).unwrap_or_default())
            }
            on:pointerup=move |e| {
                let start = down.get_value();
                down.set_value(None);
                if disabled.get_untracked() {
                    return;
                }
                if let Some((start, end)) = start.zip(at(&e)) {
                    spawn_local(async move {
                        let _ = d.gesture(start, end).await;
                    });
                }
            }
            on:pointercancel=move |_| down.set_value(None)
        />
    }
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
    let local = move || matches!(d.frame.get(), Frame::Stream(ref url) if url == LOCAL_LIVE);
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
                <Show when=local>
                    <LocalLive c position disabled screen_size loaded landscape />
                </Show>
                <img
                    node_ref=image_ref
                    hidden=local
                    class="phone-screen"
                    src=move || if local() { String::new() } else { source().unwrap_or_default() }
                    alt="手机当前屏幕"
                    draggable="false"
                    on:load=move |e| {
                        if let Some(image) = e.current_target().and_then(|v| v.dyn_into::<HtmlImageElement>().ok()) {
                            measure(&image);
                        }
                    }
                    on:error=move |_| {
                        if local() {
                            return;
                        }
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
