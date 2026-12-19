//! One Android task observation, local to this browser. No export, encoding
//! or history. Keep the original resolution for the not-yet-known target.
use super::*;
use crate::video_noise::{self, Area, PATCH};

struct Pixels {
    canvas: JsValue,
    ctx: JsValue,
    thumbnail: Vec<u8>,
}
impl Drop for Pixels {
    fn drop(&mut self) {
        self.thumbnail.fill(0);
        // Release backing storage even if the JS wrapper outlives the guard.
        set(&self.canvas, "width", &0.into());
        set(&self.canvas, "height", &0.into());
    }
}

pub(super) struct Reference {
    pixels: Rc<RefCell<Option<Pixels>>>,
    signal: JsValue,
    release: JsValue,
    timer: JsValue,
}
impl Drop for Reference {
    fn drop(&mut self) {
        clear_timer(&self.timer);
        let _ = call(&self.signal, "removeEventListener", &["abort".into(), self.release.clone()]);
        self.pixels.borrow_mut().take();
    }
}
impl Reference {
    pub(super) fn new(signal: &JsValue, bitmap: &JsValue, thumbnail: &[u8], remaining: f64) -> Option<Self> {
        let (w, h) = (number(bitmap, "width"), number(bitmap, "height"));
        if ![w, h].iter().all(|v| (PATCH as f64..=1280.).contains(v) && v.fract() == 0.) || remaining <= 0. {
            return None;
        }
        let canvas = ctor("OffscreenCanvas", &[w.into(), h.into()]).ok()?;
        let settings = json(value!({"willReadFrequently":true,"alpha":false}));
        let ctx = call(&canvas, "getContext", &["2d".into(), settings]).ok()?;
        call(&ctx, "drawImage", &[bitmap.clone(), 0.into(), 0.into()]).ok()?;
        let pixels = Rc::new(RefCell::new(Some(Pixels { canvas, ctx, thumbnail: thumbnail.to_vec() })));
        let weak = Rc::downgrade(&pixels);
        let release = callback(move |_| {
            if let Some(pixels) = weak.upgrade() {
                pixels.borrow_mut().take();
            }
            JsValue::UNDEFINED
        });
        let timer = global_call("setTimeout", &[release.clone(), remaining.into()]).ok()?;
        // In Node a pending expiry must not keep a closed host alive.
        if timer.is_object() && get(&timer, "unref").is_function() {
            let _ = call(&timer, "unref", &[]);
        }
        let result = Self { pixels, signal: signal.clone(), release, timer };
        call(signal, "addEventListener", &["abort".into(), result.release.clone(), json(value!({"once":true}))])
            .ok()?;
        abort_check(signal).ok()?;
        Some(result)
    }
    pub(super) fn contact_brightness(&self, (x, y): (usize, usize)) -> Option<u8> {
        let pixels = self.pixels.borrow();
        Some(Scene::brightness(&pixels.as_ref()?.thumbnail, x, y, CONTACT_SIDE))
    }
    pub(super) fn noise(&self, pixels: &[u8]) -> bool {
        self.pixels.borrow().as_ref().is_some_and(|base| video_noise::compatible(&base.thumbnail, pixels, Area::Screen))
    }
    pub(super) fn check(&self, live: &JsValue, path: &JsValue) -> bool {
        let pixels = self.pixels.borrow();
        let Some(base) = pixels.as_ref() else { return false };
        let size = JsValue::from(PATCH as u32);
        let Ok(patch) = ctor("OffscreenCanvas", &[size.clone(), size.clone()]) else { return false };
        let Ok(ctx) =
            call(&patch, "getContext", &["2d".into(), json(value!({"willReadFrequently":true,"alpha":false}))])
        else {
            return false;
        };
        let (w, h) = (number(live, "width") as u32, number(live, "height") as u32);
        let from = (number(path, "x"), number(path, "y"));
        let to = (number(path, "endX"), number(path, "endY"));
        let mut before = vec![0; PATCH * PATCH * 4];
        let mut after = vec![0; PATCH * PATCH * 4];
        let result = video_noise::path(w, h, from, to, |x, y| {
            let rect = [x.into(), y.into(), size.clone(), size.clone()];
            let origin = [0.into(), 0.into(), size.clone(), size.clone()];
            if call(
                &ctx,
                "drawImage",
                &[
                    live.clone(),
                    x.into(),
                    y.into(),
                    size.clone(),
                    size.clone(),
                    0.into(),
                    0.into(),
                    size.clone(),
                    size.clone(),
                ],
            )
            .is_err()
            {
                return false;
            }
            let read = |context: &JsValue, region: &[JsValue], buf: &mut [u8]| -> Option<()> {
                let data = call(context, "getImageData", region).ok()?;
                let rgba = get(&data, "data").dyn_into::<Uint8ClampedArray>().ok()?;
                if rgba.length() as usize != buf.len() {
                    return None;
                }
                rgba.copy_to(buf);
                Some(())
            };
            read(&base.ctx, &rect, &mut before).is_some()
                && read(&ctx, &origin, &mut after).is_some()
                && video_noise::compatible(&before, &after, Area::Target)
        });
        set(&patch, "width", &0.into());
        before.fill(0);
        after.fill(0);
        result
    }
}
