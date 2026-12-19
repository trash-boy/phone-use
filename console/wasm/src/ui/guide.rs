//! One frozen, user-reviewed screen. Never call a device method from here.
use super::*;

struct Snapshot {
    session: String,
    url: String,
    width: u32,
    height: u32,
}

fn freeze(d: session::DeviceSession) -> Result<Snapshot, JsValue> {
    // Read only the underlying raster, never the live UI or its overlays.
    let live = d.live() && d.stream_is_local();
    let selector = if live { "canvas.phone-screen" } else { "img.phone-screen:not([hidden])" };
    let source = document()
        .query_selector(&format!(".phone-frame[data-frame-state=fresh] {selector}"))?
        .ok_or_else(|| error("请先刷新手机画面"))?;
    let w = number(&source, if live { "width" } else { "naturalWidth" });
    let h = number(&source, if live { "height" } else { "naturalHeight" });
    if !w.is_finite() || !h.is_finite() || w < 1. || h < 1. {
        return Err(error("请先刷新手机画面"));
    }
    let scale = (1280. / w.max(h)).min(1.);
    let (width, height) = ((w * scale).round() as u32, (h * scale).round() as u32);
    raster(d.session_id(), &source, [0, 0, w as u32, h as u32], width, height)
}

fn raster(
    session: String,
    source: &web_sys::Element,
    [x, y, w, h]: [u32; 4],
    width: u32,
    height: u32,
) -> Result<Snapshot, JsValue> {
    let canvas = document().create_element("canvas")?;
    set(&canvas, "width", &width.into());
    set(&canvas, "height", &height.into());
    let ctx = call(&canvas, "getContext", &["2d".into()])?;
    call(
        &ctx,
        "drawImage",
        &[
            source.clone().into(),
            x.into(),
            y.into(),
            w.into(),
            h.into(),
            0.into(),
            0.into(),
            width.into(),
            height.into(),
        ],
    )?;
    for quality in [0.88, 0.7, 0.5] {
        let url = call(&canvas, "toDataURL", &["image/jpeg".into(), quality.into()])?.as_string().unwrap_or_default();
        if url.starts_with("data:image/jpeg;base64,") && url.len() <= 960 * 1024 {
            return Ok(Snapshot { session, url, width, height });
        }
    }
    Err(error("无法准备指导截图"))
}

#[derive(Clone, Copy)]
struct Crop {
    pointer: i32,
    start: (f64, f64),
    end: (f64, f64),
}

impl Crop {
    fn point(e: &web_sys::PointerEvent, element: &web_sys::Element) -> Option<(f64, f64)> {
        let r = element.get_bounding_client_rect();
        if r.width() <= 0. || r.height() <= 0. {
            return None;
        }
        Some((
            ((e.client_x() as f64 - r.left()) / r.width()).clamp(0., 1.),
            ((e.client_y() as f64 - r.top()) / r.height()).clamp(0., 1.),
        ))
    }
    fn bounds(self) -> [f64; 4] {
        let ((x, y), (a, b)) = (self.start, self.end);
        [x.min(a), y.min(b), x.max(a), y.max(b)]
    }
    fn preview(self) -> String {
        let [x, y, a, b] = self.bounds();
        format!("inset:{}% {}% {}% {}%", y * 100., (1. - a) * 100., (1. - b) * 100., x * 100.)
    }
    fn apply(self, source: &web_sys::Element, original: &Snapshot) -> Option<Snapshot> {
        if text(source, "src") != original.url || !truth(&get(source, "complete")) {
            return None;
        }
        // Round inward. The output canvas contains only the actual selection,
        // not a full screenshot obscured with a visual mask.
        let [x, y, a, b] = self.bounds();
        let (width, height) = (original.width as f64, original.height as f64);
        let (x, y) = ((x * width).ceil() as u32, (y * height).ceil() as u32);
        let w = ((a * width).floor() as u32).checked_sub(x)?;
        let h = ((b * height).floor() as u32).checked_sub(y)?;
        if w < 8 || h < 8 {
            return None;
        }
        raster(original.session.clone(), source, [x, y, w, h], w, h).ok()
    }
}

fn mark(answer: &Value) -> Option<impl IntoView + use<>> {
    let mark = &answer["mark"];
    let (w, h) = (answer["width"].as_f64()?, answer["height"].as_f64()?);
    let point = |key: &str| {
        let x = mark[key]["x"].as_f64()?;
        let y = mark[key]["y"].as_f64()?;
        ((0.0..w).contains(&x) && (0.0..h).contains(&y)).then_some((x, y))
    };
    let (x, y) = point("at")?;
    // Wide crops (often a single line of text) still need a visible ring.
    let r = (w.max(h) * 0.045).min(w.min(h) * 0.28);
    let arrow = match mark["kind"].as_str()? {
        "tap" | "hold" => None,
        "swipe" => {
            let (tx, ty) = point("to")?;
            let angle = (ty - y).atan2(tx - x);
            let (s, c) = angle.sin_cos();
            let path = format!(
                "M {x} {y} L {tx} {ty} m {} {} L {tx} {ty} l {} {}",
                (-c + s * 0.6) * r,
                (-s - c * 0.6) * r,
                (-c - s * 0.6) * r,
                (-s + c * 0.6) * r
            );
            Some(view! {<path d=path />})
        }
        _ => return None,
    };
    Some(view! {
        <svg class="guide-mark" viewBox=format!("0 0 {w} {h}") aria-hidden="true">
            <circle cx=x cy=y r=r />
            <circle cx=x cy=y r=r*0.19 fill="currentColor" />
            {arrow}
        </svg>
    })
}

/// Keep this entirely separate from the live device canvas. A replacement
/// approval must unmount the previous image even within the same task.
#[component]
pub(super) fn ConfirmationTarget(c: Console) -> impl IntoView {
    let d = c.device;
    let pending = move || {
        if d.viewer_attached() || !d.ready() || d.recovery_review.get() || d.session.with(|s| s["canApprove"] == false)
        {
            return None;
        }
        let session = d.session.with(|s| string(s, "id"));
        d.task.with(|t| {
            let confirm = &t["confirmation"];
            (t["state"] == "awaiting_confirmation" && confirm["canPreview"] == true)
                .then(|| (session, string(t, "id"), string(confirm, "actionId")))
        })
    };
    view! {
        <For each=move || pending().into_iter() key=|identity| identity.clone()
            children=move |identity| {
                let identity = StoredValue::new(identity);
                let expanded = RwSignal::new(false);
                view! {
                    <button type="button" class="button small secondary" data-testid="review-toggle"
                        aria-expanded=move || expanded.get().to_string()
                        on:click=move |_| expanded.update(|open| *open = !*open)>
                        {move || if expanded.get() { tr("收起位置预览") } else { tr("查看操作位置") }}
                    </button>
                    <Show when=move || expanded.get()><ReviewImage c identity=identity.get_value() /></Show>
                }
            } />
    }
}

#[component]
fn ReviewImage(c: Console, identity: (String, String, String)) -> impl IntoView {
    let (session, task, action) = identity;
    let src = RwSignal::new(None::<String>);
    let target = RwSignal::new(Value::Null);
    let loaded = RwSignal::new(false);
    let failed = RwSignal::new(false);
    let timer = StoredValue::new_local(JsValue::UNDEFINED);
    let controller = StoredValue::new_local(ctor("AbortController", &[]).unwrap_or_default());
    let retire = move || {
        if let Some(a) = controller.try_get_value() {
            let _ = call(&a, "abort", &[]);
        }
        if let Some(handle) = timer.try_get_value() {
            clear_timer(&handle);
        }
    };
    on_cleanup(retire);
    let unavailable = move || {
        failed.set(true);
        src.set(None);
        target.set(Value::Null);
        loaded.set(false);
    };
    let schedule = move |ms: f64| {
        clear_timer(&timer.get_value());
        let expire = callback(move |_| {
            retire();
            unavailable();
            JsValue::UNDEFINED
        });
        if let Ok(id) = global_call("setTimeout", &[expire, ms.into()]) {
            timer.set_value(id);
        } else {
            retire();
            unavailable();
        }
    };
    let signal = get(&controller.get_value(), "signal");
    if truth(&signal) {
        let started = now();
        schedule(8000.);
        let client = c.device.client();
        spawn_local(async move {
            let result = client.confirmation_preview(&session, &task, &action, signal.clone()).await;
            if abort_check(&signal).is_err() || !c.device.is_current(&session) {
                return;
            }
            let mut reply = result.map(value_from_js).unwrap_or_default();
            let left = reply["remainingMs"].as_f64().unwrap_or_default() - (now() - started);
            if reply["taskId"] != task
                || reply["actionId"] != action
                || !(1.0..=30_000.).contains(&left)
                || !matches!(reply["mime"].as_str(), Some("image/png" | "image/jpeg"))
                || !reply["imageBase64"].is_string()
                || mark(&reply).is_none()
            {
                unavailable();
                return;
            }
            let data = format!("data:{};base64,{}", string(&reply, "mime"), string(&reply, "imageBase64"));
            reply["imageBase64"] = Value::Null;
            target.set(reply);
            src.set(Some(data));
            schedule(left);
        });
    } else {
        unavailable();
    }
    view! {
        <div class="review-target" data-testid="review-target">
            <small>{move || if failed.get() { tr("位置预览不可用或已过期") } else if loaded.get() { tr("操作依据 · 静态截图，非实时画面") } else { tr("加载位置预览…") }}</small>
            <div class="guide-picture">
                <img alt=move || tr("待确认的操作位置") src=move || src.get() hidden=move || !loaded.get()
                    on:load=move |event| {
                        if let Some(image) = event.current_target()
                            && target.with_untracked(|v| v["width"].as_f64()==Some(number(&image,"naturalWidth")) && v["height"].as_f64()==Some(number(&image,"naturalHeight"))) {
                            loaded.set(true);
                        } else {unavailable();}
                    }
                    on:error=move |_| unavailable() />
                {move || loaded.get().then(|| target.with(mark)).flatten()}
            </div>
        </div>
    }
}

#[component]
pub(super) fn Guide(c: Console, model: Signal<String>) -> impl IntoView {
    let d = c.device;
    let dialog = NodeRef::<leptos::html::Dialog>::new();
    let snapshot = RwSignal::new(None::<Snapshot>);
    let question = RwSignal::new(String::new());
    let answer = RwSignal::new(Value::Null);
    let find = RwSignal::new(false);
    let index = RwSignal::new(None::<crate::guide_text::Index>);
    let selected_line = RwSignal::new(0usize);
    let hits = Memo::new(move |_| {
        index
            .with(|idx| idx.as_ref().map(|idx| (idx.width, idx.height, idx.partial, question.with(|q| idx.matches(q)))))
    });
    let has_index = move || hits.with(Option::is_some);
    let multiple = move || hits.with(|hits| hits.as_ref().is_some_and(|(_, _, _, rows)| rows.len() > 1));
    let reset_results = move || {
        index.set(None);
        selected_line.set(0);
        answer.set(Value::Null);
    };
    let busy = RwSignal::new(false);
    let active = StoredValue::new_local(JsValue::NULL);
    let loaded = RwSignal::new(false);
    let cropping = RwSignal::new(false);
    let selection = RwSignal::new(None::<Crop>);
    let start = move |e: web_sys::PointerEvent| {
        if !cropping.get_untracked() || !e.is_primary() || e.button() != 0 {
            return;
        }
        let Some(target) = e.current_target().and_then(|el| el.dyn_into::<web_sys::Element>().ok()) else { return };
        let Some(point) = Crop::point(&e, &target) else { return };
        if target.set_pointer_capture(e.pointer_id()).is_ok() {
            selection.set(Some(Crop { pointer: e.pointer_id(), start: point, end: point }));
        }
    };
    let drag = move |e: web_sys::PointerEvent, finish: bool| {
        let Some(mut rect) = selection.get_untracked().filter(|r| r.pointer == e.pointer_id()) else { return };
        let Some(target) = e.current_target().and_then(|el| el.dyn_into::<web_sys::Element>().ok()) else { return };
        let Some(point) = Crop::point(&e, &target) else { return };
        rect.end = point;
        if !finish {
            selection.set(Some(rect));
            return;
        }
        selection.set(None);
        let cropped = snapshot.with_untracked(|s| rect.apply(&target.query_selector("img").ok()??, s.as_ref()?));
        if let Some(image) = cropped {
            reset_results();
            loaded.set(false);
            snapshot.set(Some(image));
            cropping.set(false);
        } else {
            c.toast("请框选更大的区域", true);
        }
    };
    let cancel_drag = move |e: web_sys::PointerEvent| {
        if selection.get_untracked().is_some_and(|r| r.pointer == e.pointer_id()) {
            selection.set(None);
        }
    };
    let can_ask = move || c.ai.with(|a| a["snapshotGuide"] == true) && c.ai_ready();
    let can_find = move || c.ai.with(|a| a["snapshotText"] == true);
    let mode_allowed = move || if find.get() { can_find() } else { can_ask() };
    let available = move || {
        (can_ask() || can_find())
            && d.can_control()
            && !d.viewer_attached()
            && !d.session.with(|s| s["localAttached"] == true)
    };
    let abort = move || {
        if let Some(controller) = active.try_get_value().filter(truth) {
            let _ = call(&controller, "abort", &[]);
        }
    };
    on_cleanup(abort);
    let clear = move || {
        abort();
        active.set_value(JsValue::NULL);
        busy.set(false);
        loaded.set(false);
        cropping.set(false);
        selection.set(None);
        snapshot.set(None);
        question.set(String::new());
        reset_results();
    };
    let mode = move |search: bool| {
        if !busy.get_untracked() && find.get_untracked() != search {
            // Never carry a private search term into a planner request.
            question.set(String::new());
            reset_results();
            find.set(search);
        }
    };
    Effect::new(move |_| {
        let session = d.session.with(|s| string(s, "id"));
        if snapshot.with(|s| s.as_ref().is_some_and(|s| s.session != session || !available() || !mode_allowed())) {
            if let Some(node) = dialog.get_untracked() {
                node.close();
            }
            clear();
        }
    });
    let open = move |_| {
        if !available() || d.busy.get_untracked() {
            return;
        }
        match freeze(d) {
            Ok(image) => {
                clear();
                find.set(!can_ask() || (find.get_untracked() && can_find()));
                snapshot.set(Some(image));
                if let Some(node) = dialog.get_untracked() {
                    open_dialog(node.as_ref());
                }
            }
            Err(_) => c.toast("请先刷新手机画面", true),
        }
    };
    let submit = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        if busy.get_untracked()
            || !loaded.get_untracked()
            || cropping.get_untracked()
            || !available()
            || !mode_allowed()
        {
            return;
        }
        let search = find.get_untracked();
        if search && let Some(count) = hits.with_untracked(|rows| rows.as_ref().map(|r| r.3.len())) {
            if count > 1 {
                selected_line.update(|i| *i = (*i + 1) % count);
            }
            return;
        }
        let q = question.get_untracked();
        if q.trim().is_empty() {
            return;
        }
        let Some((id, w, h, image)) = snapshot.with_untracked(|s| {
            s.as_ref().map(|s| {
                (s.session.clone(), s.width, s.height, s.url.trim_start_matches("data:image/jpeg;base64,").to_owned())
            })
        }) else {
            return;
        };
        if !d.is_current(&id) {
            clear();
            return;
        }
        let Ok(controller) = ctor("AbortController", &[]) else { return };
        let signal = get(&controller, "signal");
        active.set_value(controller);
        let selected = model.get_untracked();
        busy.set(true);
        answer.set(Value::Null);
        let client = d.client();
        spawn_local(async move {
            let result = if search {
                client.snapshot_text(&id, image, signal.clone()).await
            } else {
                let data = obj(&[("instruction", q.into()), ("imageBase64", image.into())]);
                if !selected.is_empty() {
                    set(&data, "model", &selected.into());
                }
                client.guide(&id, data, signal.clone()).await
            };
            if abort_check(&signal).is_err() || !d.is_current(&id) {
                return;
            }
            busy.set(false);
            active.set_value(JsValue::NULL);
            let reply = result.map(value_from_js).unwrap_or_default();
            if search {
                if let Some(rows) = crate::guide_text::Index::parse(reply, w, h) {
                    index.set(Some(rows));
                } else {
                    answer.set(value!({"message":tr("文字识别不可用，请检查网关 OCR。未调用 AI。") }));
                }
            } else if reply["width"] == w && reply["height"] == h && reply["message"].is_string() {
                answer.set(reply);
            } else {
                answer.set(value!({"message":tr("未能获取指导，请重试。没有执行手机操作。") }));
            }
        });
    };
    view! {
        <Show when=available>
            <button type="button" class="button secondary small guide-trigger" data-testid="guide-open" disabled=move||d.busy.get() on:click=open>{move||tr("只指导")}</button>
        </Show>
        <dialog node_ref=dialog class="dialog guide-dialog" aria-labelledby="guide-title" on:close=move |_| clear()>
            <header class="dialog-header">
                <h2 id="guide-title">{move||tr("只指导，不操作手机")}</h2>
                <form method="dialog"><button class="icon-button" type="submit" aria-label=move||tr("关闭")><Icon name="close" /></button></form>
            </header>
            <Show when=move||can_find() && can_ask()>
                <div class="guide-modes" role="group" aria-label=move||tr("指导方式")>
                    <button type="button" disabled=move||busy.get() aria-pressed=move||(!find.get()).to_string() on:click=move |_| mode(false)>{move||tr("AI 指导")}</button>
                    <button type="button" disabled=move||busy.get() aria-pressed=move||find.get().to_string() on:click=move |_| mode(true)>{move||tr("查找文字")}</button>
                </div>
            </Show>
            <p>{move||if find.get(){tr("仅将预览图发送给网关 OCR，不调用大模型。关键词留在浏览器，识别后可随时换词。")}
                else {tr("这是静态截图。点击获取指导后，截图和问题会发送到网关，模型按当前识别设置接收图像或文字。请先检查隐私内容。")}}</p>
            <div class="guide-picture" class:selecting=move||cropping.get()
                on:pointerdown=start on:pointermove=move|e|drag(e,false) on:pointerup=move|e|drag(e,true)
                on:pointercancel=cancel_drag on:lostpointercapture=cancel_drag>
                <img src=move || snapshot.with(|s|s.as_ref().map(|s|s.url.clone())) alt=move||tr("本次指导截图") draggable="false"
                    on:load=move|e| {
                        if let Some(img)=e.current_target() {
                            loaded.set(snapshot.with_untracked(|s|s.as_ref().is_some_and(|s| text(&img,"src")==s.url && number(&img,"naturalWidth")==s.width as f64 && number(&img,"naturalHeight")==s.height as f64)));
                        }
                    } />
                {move|| answer.with(mark)}
                {move || hits.get().filter(|(_,_,_,rows)| !rows.is_empty() && !cropping.get()).map(|(w,h,_,rows)| view!{
                    <svg class="guide-hits" viewBox=format!("0 0 {w} {h}") aria-hidden="true">
                        {rows.into_iter().enumerate().map(|(i, points)| view!{
                            <polygon points=points class:current=move || i==selected_line.get() />
                        }).collect_view()}
                    </svg>
                })}
                {move||selection.get().map(|s|view!{<span class="guide-crop" style=s.preview()></span>})}
            </div>
            <div class="guide-tools">
                <button type="button" class="button secondary small" disabled=move||busy.get() || !loaded.get()
                    on:click=move |_| {
                        selection.set(None);
                        answer.set(Value::Null);
                        cropping.update(|v| *v = !*v);
                    }>
                    {move||if cropping.get(){tr("取消框选")}else{tr("框选局部")}}
                </button>
                <span>{move||if cropping.get(){tr("拖动框选，松开后预览要发送的部分。")}else{tr("仅发送预览范围")}}</span>
            </div>
            <div class="guide-answer" role="status" aria-live="polite">
                {move||answer.with(|a|match a["mark"]["kind"].as_str(){Some("tap")=>tr("点击标记处"),Some("hold")=>tr("长按标记处"),Some("swipe")=>tr("沿箭头滑动"),_=>""})}
                <p>{move||answer.with(|a|string(a,"message"))}</p>
                {move || hits.with(|hits|hits.as_ref().map(|(_,_,partial,rows)|{
                    let message = if question.with(|s| s.trim().is_empty()) {tr("输入关键词继续查找").to_owned()}
                        else if rows.is_empty(){tr("未找到匹配的文字行").to_owned()}
                        else {trf("匹配行 {} / {}",&[(selected_line.get()+1).to_string(),rows.len().to_string()])};
                    let partial=*partial;
                    view! { <span>{message}</span> {partial.then(||view!{<p>{move||tr("部分结果被截断或置信度较低，请核对截图。")}</p>})} }
                }))}
            </div>
            <form class="guide-question" on:submit=submit>
                <input type="text" maxlength=move||if find.get(){"128"}else{"4000"} autocomplete="off" spellcheck="false"
                    aria-label=move||if find.get(){tr("查找关键词")}else{tr("指导问题")}
                    placeholder=move||if find.get(){tr("输入截图中的文字")}else{tr("例如：在哪里切换排序？")}
                    prop:value=move||question.get() disabled=move||busy.get() on:input=move|e|{
                        selected_line.set(0);
                        question.set(event_target_value(&e));
                    } />
                <button class="button primary" type="submit" disabled=move||busy.get() || cropping.get() || !loaded.get() || question.with(|s| s.trim().is_empty()) || (has_index() && !multiple())>
                    {move||if busy.get(){tr("分析中…")}else if !find.get(){tr("获取指导")}else if !has_index(){tr("识别并查找")}else if multiple(){tr("下一处")}else{tr("已识别")}}
                </button>
            </form>
        </dialog>
    }
}
