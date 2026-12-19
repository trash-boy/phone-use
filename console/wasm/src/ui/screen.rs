//! Live device screen: shows the session's current [`Frame`], maps pointer
//! gestures to phone points and draws the external-MCP touch overlay.

use super::session::{DeviceSession, Frame, LOCAL_LIVE, Platform, VIEWER_LIVE};
use super::*;
use crate::interaction::{
    Rect,
    safety::{Event as InputEvent, Geometry, Status},
};
use web_sys::{Element, HtmlCanvasElement, HtmlImageElement, PointerEvent};

/// Map screenshot pixels through explicit coordinate geometry, and video through the device's point size.
fn mapping_size(d: DeviceSession, image: &HtmlImageElement) -> Option<(f64, f64)> {
    let (width, height) = (image.natural_width() as f64, image.natural_height() as f64);
    if matches!(d.frame.get_untracked(), Frame::Stream(_)) {
        d.screen_points(width > height)
    } else {
        let mapping = d.frame.with_untracked(|f| match f {
            Frame::Still(s) => s.meta["coordinateMapping"].clone(),
            _ => Value::Null,
        });
        match (mapping["scaleX"].as_f64(), mapping["scaleY"].as_f64()) {
            (Some(x), Some(y)) if x.is_finite() && y.is_finite() && x > 0.0 && y > 0.0 => Some((width * x, height * y)),
            _ if d.platform.get_untracked() == Some(Platform::Ios) => {
                d.screen_points(width > height).or(Some((width, height)))
            }
            _ => Some((width, height)),
        }
    }
}

fn geometry(element: &Element, (width, height): (f64, f64), d: DeviceSession) -> Geometry {
    let rect = element.get_bounding_client_rect();
    let mapping = d.frame.with_untracked(|f| match f {
        Frame::Still(s) => s.meta["coordinateMapping"].clone(),
        _ => Value::Null,
    });
    d.bind_geometry(Geometry {
        platform: match d.platform.get_untracked() {
            Some(Platform::Android) => crate::interaction::safety::GesturePlatform::Android,
            Some(Platform::Harmony) => crate::interaction::safety::GesturePlatform::Harmony,
            _ => crate::interaction::safety::GesturePlatform::Ios,
        },
        rect: Rect { left: rect.left(), top: rect.top(), width: rect.width(), height: rect.height() },
        width,
        height,
        // Android/HDC density and legacy screenshots without geometry are not calibrated.
        dpt_scale: (d.platform.get_untracked() == Some(Platform::Ios)
            && (matches!(d.frame.get_untracked(), Frame::Stream(_))
                || d.screen_points(width > height).is_some()
                || ["scaleX", "scaleY"]
                    .iter()
                    .all(|key| mapping[key].as_f64().is_some_and(|s| s.is_finite() && s > 0.0))))
        .then_some(1.0),
        generation: d.geometry_generation(),
        offset_x: mapping["offsetX"].as_f64().unwrap_or(0.0),
        offset_y: mapping["offsetY"].as_f64().unwrap_or(0.0),
    })
}
fn begin(event: PointerEvent, d: DeviceSession, geometry: Option<Geometry>, loaded: bool) {
    if !loaded || !untrack(|| d.can_control()) || event.button() != 0 {
        return;
    }
    let Some(geometry) = geometry else {
        return;
    };
    d.input_event(InputEvent::Begin {
        now: now(),
        id: event.pointer_id(),
        primary: event.is_primary(),
        x: number(&event, "clientX"),
        y: number(&event, "clientY"),
        geometry,
        mode: d.input_mode.get_untracked(),
    });
    if d.input.with_untracked(|s| s.active.as_ref().is_some_and(|g| g.pointer == event.pointer_id())) {
        event.prevent_default();
        if let Some(target) = event.current_target().and_then(|v| v.dyn_into::<Element>().ok()) {
            if target.set_pointer_capture(event.pointer_id()).is_err() {
                d.cancel_input("无法捕获指针");
            } else {
                d.remember_capture(target.into(), event.pointer_id());
            }
        }
    }
}
fn sample(
    event: PointerEvent,
    d: DeviceSession,
    geometry: Option<Geometry>,
    position: RwSignal<String>,
    end: bool,
    feedback_at: StoredValue<f64, LocalStorage>,
) {
    let Some(geometry) = geometry else {
        d.cancel_input("画面尺寸不可用");
        return;
    };
    if !untrack(|| d.can_control()) {
        d.cancel_input("控制权被收回");
        return;
    }
    let (x, y) = (number(&event, "clientX"), number(&event, "clientY"));
    if end || now() - feedback_at.get_value() >= 20.0 {
        position.set(geometry.point(x, y, false).map(|p| format!("{}, {}", p.x, p.y)).unwrap_or_default());
        feedback_at.set_value(now());
    }
    let event_data = if end {
        InputEvent::End { now: now(), id: event.pointer_id(), x, y, geometry }
    } else {
        InputEvent::Move { now: now(), id: event.pointer_id(), x, y, geometry }
    };
    d.input_event(event_data);
    if end {
        if d.input.with_untracked(|s| s.active.is_none()) {
            d.release_capture();
        }
        d.pump_input();
    }
}
fn cancel_pointer(event: &PointerEvent, d: DeviceSession) {
    if d.input.with_untracked(|s| s.active.as_ref().is_some_and(|g| g.pointer == event.pointer_id())) {
        d.cancel_input("指针捕获取消");
    }
}

/// The phone's own screen video decoded in this page (iOS): a canvas the local session draws on.
/// Gestures map through the device screen size in points, like the MJPEG stream did.
#[component]
fn LocalLive(
    c: Console,
    position: RwSignal<String>,
    screen_size: RwSignal<(f64, f64)>,
    loaded: RwSignal<bool>,
    landscape: RwSignal<bool>,
) -> impl IntoView {
    let d = c.device;
    let feedback_at = StoredValue::new_local(-100.0);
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
                d.cancel_input("画面几何改变");
                d.frame_at.set(None);
                if let Some(canvas) = canvas_ref.get() {
                    let canvas: JsValue = canvas.into();
                    set(&canvas, "__ictlFrameAt", &(-1.0e12).into());
                }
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
                screen_size.set(d.screen_points(w > h).unwrap_or((w, h)));
            }
            JsValue::UNDEFINED
        });
        // the video stopped by itself (decoder error, stream ended): back to screenshots
        let on_end = crate::js::callback(move |_| {
            if d.live() {
                c.toast("实时画面中断，已改回截图", true);
                d.stop_live();
            }
            JsValue::UNDEFINED
        });
        // HarmonyOS reports its frame rate (its frames are screenshots, not video)
        let on_stats = crate::js::callback2(move |fps, mode| {
            let fps = fps.as_f64().unwrap_or(0.0);
            d.live_rate.set(Some((fps, mode.as_string().as_deref() == Some("screenshots"))));
            JsValue::UNDEFINED
        });
        let canvas: JsValue = canvas.into();
        if let Ok(pending) = crate::js::call(&session, "startLive", &[canvas, on_size, on_end, on_stats]) {
            spawn_local(async move {
                if let Err(e) = crate::js::resolved(pending).await {
                    c.toast(UiText::Format("实时画面不可用：{}", vec![crate::js::message(&e).into()]), true);
                    d.stop_live();
                }
            });
        }
    });
    let alive = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let running = alive.clone();
    spawn_local(async move {
        while running.load(std::sync::atomic::Ordering::Relaxed) {
            if let Some(canvas) = canvas_ref.get() {
                let canvas: JsValue = canvas.into();
                let element: Element = canvas.clone().unchecked_into();
                let w = number(&canvas, "width");
                let h = number(&canvas, "height");
                if let Some(size) = d
                    .screen_points(w > h)
                    .or_else(|| (d.platform.get_untracked() != Some(Platform::Ios)).then_some((w, h)))
                {
                    geometry(&element, size, d);
                }
                if let Some(at) = get(&canvas, "__ictlFrameAt").as_f64() {
                    d.frame_at.set(Some(at));
                }
            }
            let _ = resolved(timeout(20.0).into()).await;
        }
    });
    on_cleanup(move || {
        alive.store(false, std::sync::atomic::Ordering::Relaxed);
        d.cancel_input("画布卸载");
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
        if !loaded.get_untracked() {
            return None;
        }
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
        Some(geometry(canvas.unchecked_ref(), size, d))
    };
    view! {
        <canvas
            node_ref=canvas_ref
            class="phone-screen"
            aria-label=move || tr("手机实时画面")
            tabindex="0"
            aria-describedby="keyboard-ownership"
            on:pointerdown=move |e| { let g = at(&e); begin(e, d, g, loaded.get_untracked()); }
            on:pointermove=move |e| { let g = at(&e); sample(e, d, g, position, false, feedback_at); }
            on:pointerup=move |e| { let g = at(&e); sample(e, d, g, position, true, feedback_at); }
            on:pointercancel=move |e| cancel_pointer(&e, d)
            on:lostpointercapture=move |e| cancel_pointer(&e, d)
        />
    }
}

/// The viewer adapter draws both WebCodecs and MJPEG on this canvas; gestures
/// still pass through the console's existing admission queue and session command.
#[component]
fn ViewerLive(
    c: Console,
    position: RwSignal<String>,
    screen_size: RwSignal<(f64, f64)>,
    loaded: RwSignal<bool>,
    landscape: RwSignal<bool>,
) -> impl IntoView {
    let d = c.device;
    let feedback_at = StoredValue::new_local(-100.0);
    let canvas_ref = NodeRef::<leptos::html::Canvas>::new();
    let points = StoredValue::new_local(None::<(f64, f64)>);
    let display_id = StoredValue::new_local(String::new());
    let disposer = StoredValue::new_local(JsValue::NULL);
    let identity = Memo::new(move |_| d.session.with(|s| (string(s, "id"), string(s, "deviceId"))));
    Effect::new(move |_| {
        let (session, device) = identity.get();
        d.viewer_live_revision.track();
        let old = disposer.get_value();
        if old.is_function() {
            let _ = apply(&old, &JsValue::UNDEFINED, &[]);
        }
        points.set_value(None);
        loaded.set(false);
        let Some(canvas) = canvas_ref.get() else { return };
        let origin = session.clone();
        let frame = callback(move |v| {
            if !d.is_current(&origin) || !d.stream_is_local() {
                return JsValue::UNDEFINED;
            }
            let p = get(&v, "points");
            let id = text(&p, "id");
            if display_id.get_value() != id {
                d.cancel_input("显示几何改变");
                d.element_highlight.set(Value::Null);
                display_id.set_value(id);
            }
            let size = match (get(&p, "width").as_f64(), get(&p, "height").as_f64()) {
                (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some((w, h)),
                _ => None,
            };
            points.set_value(size);
            let (w, h) = (number(&v, "width"), number(&v, "height"));
            if w > 0.0 && h > 0.0 {
                loaded.set(true);
                landscape.set(w > h);
                screen_size.set(size.unwrap_or((w, h)));
                if let Some(canvas) = canvas_ref.get()
                    && let Some(size) = size
                {
                    geometry(canvas.unchecked_ref(), size, d);
                }
                d.frame_at.set(Some(now()));
            }
            JsValue::UNDEFINED
        });
        let end = callback(move |_| {
            if d.is_current(&session) {
                d.stop_live();
            }
            JsValue::UNDEFINED
        });
        match apply(
            &get(&global(), "IctlStartViewerLive"),
            &JsValue::UNDEFINED,
            &[canvas.into(), device.into(), frame, end],
        ) {
            Ok(stop) => disposer.set_value(stop),
            Err(_) => d.stop_live(),
        }
    });
    on_cleanup(move || {
        let stop = disposer.get_value();
        if stop.is_function() {
            let _ = apply(&stop, &JsValue::UNDEFINED, &[]);
        }
        d.cancel_input("本地画面卸载");
        loaded.set(false);
    });
    let at = move |e: &PointerEvent| {
        let canvas = e.current_target()?.dyn_into::<HtmlCanvasElement>().ok()?;
        Some(geometry(canvas.unchecked_ref(), points.get_value()?, d))
    };
    view! {
        <canvas
            node_ref=canvas_ref
            class="phone-screen"
            aria-label=move || tr("手机实时画面")
            tabindex="0"
            aria-describedby="keyboard-ownership"
            on:pointerdown=move |e| { let g = at(&e); begin(e, d, g, loaded.get_untracked()); }
            on:pointermove=move |e| { let g = at(&e); sample(e, d, g, position, false, feedback_at); }
            on:pointerup=move |e| { let g = at(&e); sample(e, d, g, position, true, feedback_at); }
            on:pointercancel=move |e| cancel_pointer(&e, d)
            on:lostpointercapture=move |e| cancel_pointer(&e, d)
        />
    }
}

/// CSS sizing leaves input in the canvas's measured client rectangle; no transformed coordinates.
#[component]
pub(super) fn ZoomControls(c: Console) -> impl IntoView {
    let d = c.device;
    let zoom = move |value: String| {
        d.cancel_input("画面缩放改变");
        preferences::write("ictl.zoom", &value);
        d.viewer_zoom.set(value);
    };
    view! {
        <div class="button-row" role="group" aria-label=move || tr("画面缩放")>
            <label for="viewer-zoom">{move || tr("缩放")}</label>
            <select id="viewer-zoom" prop:value=move || d.viewer_zoom.get() on:change=move |e| zoom(event_target_value(&e))>
                <option value="fit">{move || tr("适应")}</option>
                {[0.5,0.67,0.75,0.9,1.0,1.1,1.25,1.5,1.75,2.0].into_iter().map(|z| view! { <option value=z.to_string()>{format!("{:.0}%",z*100.0)}</option> }).collect_view()}
            </select>
            <button class="button secondary small" on:click=move |_| zoom("1".into())>{move || tr("实际大小")}</button>
            <button class="button secondary small" on:click=move |_| zoom("fit".into())>{move || tr("适应")}</button>
        </div>
    }
}

#[component]
pub(super) fn LiveScreen(
    c: Console,
    /// Last pointer position in phone points, for the coordinate readout.
    position: RwSignal<String>,
) -> impl IntoView {
    let d = c.device;
    let feedback_at = StoredValue::new_local(-100.0);
    let loaded = RwSignal::new(false);
    let landscape = RwSignal::new(false);
    // Overlay coordinate space: phone points of the shown frame.
    let screen_size = RwSignal::new((0.0_f64, 0.0_f64));
    let image_ref = NodeRef::<leptos::html::Img>::new();
    let outline_geometry =
        Memo::new(move |_| (d.info.with(|i| (i.session_id.clone(), i.device_id.clone())), screen_size.get()));
    Effect::new(move |_| {
        outline_geometry.track();
        d.element_highlight.set(Value::Null);
    });

    let load_state = StoredValue::new_local(crate::interaction::view::ScreenLoad::default());
    Effect::new(move |_| {
        let (local, source) = match d.frame.get() {
            Frame::Stream(url) => (url == LOCAL_LIVE || url == VIEWER_LIVE, Some(url)),
            Frame::Still(still) => (false, Some(still.src)),
            Frame::Empty => (false, None),
        };
        let decoded = loaded.get_untracked()
            || (!local
                && image_ref.get().is_some_and(|image| {
                    image.get_attribute("src") == source && image.complete() && image.natural_width() > 0
                }));
        load_state.update_value(|state| loaded.set(state.sync(local, source, decoded)));
    });
    let at = move |e: &PointerEvent| {
        if !loaded.get_untracked() {
            return None;
        }
        let image = e.current_target()?.dyn_into::<HtmlImageElement>().ok()?;
        Some(geometry(image.unchecked_ref(), mapping_size(d, &image)?, d))
    };
    let alive = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let running = alive.clone();
    let targets = [(global(), "blur"), (global(), "pagehide"), (get(&global(), "document"), "visibilitychange")];
    let mut listeners = Vec::new();
    for (target, name) in targets {
        let handler = callback(move |_| {
            if name != "visibilitychange" || truth(&get(&get(&global(), "document"), "hidden")) {
                d.cancel_input(name);
            }
            JsValue::UNDEFINED
        });
        let _ = call(&target, "addEventListener", &[name.into(), handler.clone()]);
        listeners.push((target, name, handler));
    }
    on_cleanup(move || {
        alive.store(false, std::sync::atomic::Ordering::Relaxed);
        d.cancel_input("组件卸载");
        for (target, name, handler) in &listeners {
            let _ = call(target, "removeEventListener", &[(*name).into(), handler.clone()]);
        }
    });
    let measure = move |image: &HtmlImageElement| {
        if image.natural_width() == 0 || image.natural_height() == 0 {
            return;
        }
        loaded.set(true);
        landscape.set(image.natural_width() > image.natural_height());
        if let Some(size) = mapping_size(d, image) {
            geometry(image.unchecked_ref(), size, d);
            screen_size.set(size);
        }
    };
    let publish_frame = move || {
        let connected = untrack(|| d.ready());
        let at = d.frame_at.get_untracked();
        let stamp = at.filter(|at| *at >= d.frame_cutoff.get_untracked()).unwrap_or(-1.0e12);
        let live = untrack(|| d.live());
        d.input.update(|s| {
            s.observe_frame(
                now(),
                stamp,
                connected,
                loaded.get_untracked(),
                live,
                !live || (d.platform.get_untracked() == Some(Platform::Android) && d.stream_is_local()),
            )
        });
        at
    };
    spawn_local(async move {
        while running.load(std::sync::atomic::Ordering::Relaxed) {
            if loaded.get_untracked()
                && let Some(image) = image_ref.get()
                && !matches!(d.frame.get_untracked(),Frame::Stream(ref url) if url==LOCAL_LIVE || url==VIEWER_LIVE)
            {
                measure(&image);
            }
            let at = publish_frame();
            if d.input.with_untracked(|s| s.active.is_none()) {
                d.release_capture();
            }
            if d.reconcile_after.get_untracked().is_some_and(|after| at.is_some_and(|at| at >= after))
                && loaded.get_untracked()
            {
                d.input_event(InputEvent::Reconcile { now: now() });
                d.reconcile_after.set(None);
            }
            d.pump_input();
            let _ = resolved(timeout(20.0).into()).await;
        }
    });
    // Chrome only emits `load` for the first MJPEG image: re-measure on every
    // status poll so rotations during a stream update the layout.
    Effect::new(move |_| {
        d.view.track();
        if matches!(d.frame.get_untracked(),Frame::Stream(ref url) if url!=LOCAL_LIVE && url!=VIEWER_LIVE)
            && let Some(image) = image_ref.get()
        {
            measure(&image);
        }
    });
    let usb = move || matches!(d.frame.get(), Frame::Stream(ref url) if url == LOCAL_LIVE);
    let viewer = move || matches!(d.frame.get(), Frame::Stream(ref url) if url == VIEWER_LIVE);
    let local = move || usb() || viewer();
    let source = move || match d.frame.get() {
        Frame::Stream(url) => Some(url),
        Frame::Still(still) => Some(still.src),
        Frame::Empty => None,
    };
    view! {
        <div
            class="phone-frame"
            data-frame-state=move || {
                if source().is_none() { "empty" }
                else if !loaded.get() { "loading" }
                else if d.input.with(|s| s.stale) { "stale" }
                else { "fresh" }
            }
            data-frame-stamp=move || d.frame_at.get().map(|at| at.to_string())
            data-input-state=move || {
                if !loaded.get() { "loading" }
                else if !d.can_control() { "unavailable" }
                else if d.input.with(|s| s.blocked) { "blocked" }
                else if d.input.with(|s| s.stale) { "stale" }
                else { "ready" }
            }
            data-dispatch-state=move || if d.busy.get() { "busy" } else { "idle" }
            data-active-pointer=move || d.input.with(|s| s.active.as_ref().map(|g| g.pointer.to_string()))
            class:has-screen=move || source().is_some()
            class:wide=move || landscape.get()
            class:viewer-zoomed=move || d.viewer_attached() && d.viewer_zoom.get() != "fit"
            style=move || {
                let (w, h) = screen_size.get();
                (w > 0.0 && h > 0.0).then(|| {
                    let z = d.viewer_zoom.get().parse::<f64>().ok().filter(|z| z.is_finite() && (0.5..=2.0).contains(z)).unwrap_or(1.0);
                    format!("--ar: {w} / {h}; --viewer-width: {}px",w*z)
                })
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
                                tr("点击刷新获取当前屏幕。")
                            } else {
                                tr("设备准备好后即可查看和操作屏幕。")
                            }}
                        </p>
                    </div>
                }
            >
                <Show when=usb>
                    <LocalLive c position screen_size loaded landscape />
                </Show>
                <Show when=viewer>
                    <ViewerLive c position screen_size loaded landscape />
                </Show>
                <img
                    node_ref=image_ref
                    hidden=local
                    class="phone-screen"
                    tabindex="0"
                    aria-describedby="keyboard-ownership"
                    src=move || if local() { String::new() } else { source().unwrap_or_default() }
                    alt=move || tr("手机当前屏幕")
                    draggable="false"
                    on:load=move |e| {
                        if let Some(image) = e.current_target().and_then(|v| v.dyn_into::<HtmlImageElement>().ok()) {
                            // Decode may finish between ticks. Only admit the exact current
                            // still, using its original timestamp, not the load event's time.
                            let still = match d.frame.get_untracked() {
                                Frame::Still(s) if image.complete() && image.natural_width() > 0 && image.current_src() == s.src => Some(s.src),
                                Frame::Stream(url) if url != LOCAL_LIVE && url != VIEWER_LIVE => None,
                                _ => return,
                            };
                            measure(&image);
                            if let Some(src) = still {
                                load_state.update_value(|state| { state.sync(false,Some(src),true); });
                                publish_frame();
                            }
                            fade_frame(image.as_ref());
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
                    on:pointerdown=move |e| { let g = at(&e); begin(e, d, g, loaded.get_untracked()); }
                    on:pointermove=move |e| { let g = at(&e); sample(e, d, g, position, false, feedback_at); }
                    on:pointerup=move |e| { let g = at(&e); sample(e, d, g, position, true, feedback_at); }
                    on:pointercancel=move |e| cancel_pointer(&e, d)
                    on:lostpointercapture=move |e| cancel_pointer(&e, d)
                />
                <TouchOverlay c size=screen_size loaded />
                <Show when=move || d.live() && d.frame_at.get().is_some_and(|at| now() - at > 500.0) && !d.input.with(|s| s.stale)>
                    <span class="frame-stale" role="status">{move || tr("画面延迟")}</span>
                </Show>
                <Show when=move || d.input.with(|s| s.stale)>
                    <span class="frame-stale" role="status">{move || tr("过期 · 旧画面不可操作，请刷新")}</span>
                </Show>
            </Show>
        </div>
    }
}

/// State feedback is separate from phone pixels. One SVG group per operation, no success prediction.
#[component]
fn TouchOverlay(c: Console, size: RwSignal<(f64, f64)>, loaded: RwSignal<bool>) -> impl IntoView {
    let d = c.device;
    view! {
        <svg class="touch-overlay" viewBox=move || { let (w,h)=size.get(); format!("0 0 {w} {h}") }
            preserveAspectRatio="xMidYMid meet" hidden=move || !loaded.get() aria-label=move || tr("输入状态反馈")>
            {move || (d.viewer_attached() && loaded.get()).then(|| d.element_highlight.with(|e| {
                let (x,y,w,h)=(e["x"].as_f64()?,e["y"].as_f64()?,e["width"].as_f64()?,e["height"].as_f64()?);
                let (sw,sh)=size.get();
                if ![x,y,w,h].iter().all(|n| n.is_finite()) || w <= 0.0 || h <= 0.0 || x >= sw || y >= sh || x+w <= 0.0 || y+h <= 0.0 { return None; }
                Some(view! { <rect class="element-highlight" x=x y=y width=w height=h /> })
            })).flatten()}
            <For each=move || d.input.with(|s| s.overlays.iter().map(|o| o.id).collect::<Vec<_>>()) key=move |id| item_key("overlay", &[&d.session_id(), &id.to_string()])
                children=move |id| view! { <InputMark d id size /> } />
            {move || {
                // Event ids are scoped by session. Repeated status polls update a single group.
                let event = d.session.with(|s| s["mcpActivity"]["events"].as_array()
                    .and_then(|e| e.iter().rev().find(|e| e["point"].is_object()).cloned()));
                event.and_then(|e| {
                    let p=&e["point"]; let (x,y)=(p["x"].as_f64()?,p["y"].as_f64()?);
                    let status= match e["status"].as_str() { Some("ok")=>Status::Sent, Some("running")=>Status::Queued, _=>Status::Unknown };
                    Some(view! { <g class=format!("input-mark {:?}",status).to_lowercase() data-operation=format!("external-{}",e["id"]) data-state=status.as_str()>
                        <circle cx=x cy=y r="12" /><text x=x+16.0 y=y>{move || tr(status.label())}</text>
                    </g> })
                })
            }}
        </svg>
    }
}

#[component]
fn InputMark(d: DeviceSession, id: u64, size: RwSignal<(f64, f64)>) -> impl IntoView {
    let mark = Memo::new(move |_| d.input.with(|s| s.overlays.iter().find(|o| o.id == id).cloned()));
    let x = move || mark.with(|o| o.as_ref().map_or(0.0, |o| o.to.x));
    let y = move || mark.with(|o| o.as_ref().map_or(0.0, |o| o.to.y));
    let status = move || mark.with(|o| o.as_ref().map_or(Status::NotSent, |o| o.status));
    view! {
        <g class=move || format!("input-mark {:?}",status()).to_lowercase() data-operation=id.to_string() data-state=move || status().as_str()>
            <line x1=move || mark.with(|o| o.as_ref().map_or(0.0,|o|o.from.x))
                y1=move || mark.with(|o| o.as_ref().map_or(0.0,|o|o.from.y)) x2=x y2=y />
            <circle cx=x cy=y r=move || { let(w,h)=size.get(); (w.min(h)*0.025).clamp(8.0,22.0) } />
            <text x=move || x()+20.0 y=y>{move || tr(status().label())}</text>
        </g>
    }
}

#[component]
pub(super) fn InputControls(c: Console) -> impl IntoView {
    let d = c.device;
    view! {
        <div class="input-mode">
            <label>{move || tr("离散模式 ")}
                <select aria-label=move || tr("手势模式") prop:value=move || d.input_mode.get()
                    on:change=move |e| { d.cancel_input("手势模式改变"); d.input_mode.set(event_target_value(&e)); }>
                    <option value="auto">{move || tr("自动（需已校准设备点）")}</option>
                    <option value="tap">{move || tr("点击")}</option><option value="long_press">{move || tr("长按")}</option>
                    <option value="swipe">{move || tr("滑动")}</option><option value="drag">{move || match d.platform.get() {Some(Platform::Android)=> tr("拖动（映射为滑动）"),Some(Platform::Harmony)=> tr("拖动（系统默认长按）"),_=> tr("长按后拖动")}}</option>
                </select>
            </label>
            <Show when=move || d.platform.get() != Some(Platform::Ios)>
                <span>{move || tr("设备点单位未校准，请显式选择手势")}</span>
            </Show>
            <Show when=move || d.input.with(|s| s.blocked)>
                <button class="button secondary small" disabled=move || d.busy.get() || !d.ready()
                    on:click=move |_| spawn_local(async move {
                        let since = now();
                        if d.screenshot().await.is_ok() { d.reconcile_after.set(Some(since)); }
                    })>{move || tr("已核对，刷新画面")}</button>
            </Show>
        </div>
        <p id="keyboard-ownership" class="keyboard-ownership">{move || tr("键盘归浏览器；手机文字仅通过输入框显式发送，未启用键盘转发。")}</p>
        <p class="input-notice" role="status" aria-live="polite">{move || d.input.with(|s| preferences::input_notice(&s.notice))}</p>
    }
}
