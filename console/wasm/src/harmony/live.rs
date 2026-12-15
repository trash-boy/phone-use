//! The HarmonyOS live screen in the page: frames from the phone's capture loop ([`phone_use_harmony::live`]) drawn on the
//! live canvas as they come (only the newest when several arrived meanwhile), or, where that loop can't run, one
//! screenshot after another.

use super::HarmonyDevice;
use super::host::Sleep;
use crate::js::*;
use futures_channel::mpsc::UnboundedReceiver;
use futures_util::{FutureExt, StreamExt, future::Either, pin_mut};
use phone_use_harmony::{
    Abort, View,
    live::{LiveEvent, LiveFrames},
};
use wasm_bindgen::prelude::*;

/// The first frame of a stream within this, else the page falls back to screenshots
const FIRST_FRAME_MS: f64 = 10_000.0;
/// No output from a running stream this long: it stalled
const STALL_MS: f64 = 10_000.0;
/// Captures failing in a row (a payment or password screen): the live screen ends
const FAILURES: u32 = 3;
/// Screenshot fallback: at most this often, at least this long apart
const POLL_MIN_FRAME_MS: f64 = 250.0;
const POLL_GAP_MS: f64 = 60.0;
/// Stats for the page this often; a log line this often
const STATS_MS: f64 = 3_000.0;
const LOG_MS: f64 = 15_000.0;

/// What the live screen draws on and reports to
struct Canvas {
    watch: crate::frame_guard::ScreenWatch,
    live: std::rc::Rc<std::cell::Cell<u32>>,
    generation: u32,
    canvas: JsValue,
    ctx: JsValue,
    on_size: JsValue,
    on_stats: JsValue,
    size: (u32, u32),
    mode: &'static str,
    frames: u32,
    since: f64,
    logged: f64,
}

impl Canvas {
    async fn draw(&mut self, jpeg: &[u8], view: &View) -> Result<(), String> {
        let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(jpeg));
        let blob = ctor("Blob", &[parts.into(), obj(&[("type", "image/jpeg".into())])]).map_err(|e| message(&e))?;
        let bitmap = resolved(global_call("createImageBitmap", &[blob]).map_err(|e| message(&e))?)
            .await
            .map_err(|e| message(&e))?;
        if self.live.get() != self.generation {
            let _ = call(&bitmap, "close", &[]);
            return Err("Live view stopped".into());
        }
        let (w, h) = (view.width as u32, view.height as u32);
        if self.size != (w, h) {
            self.size = (w, h);
            set(&self.canvas, "width", &w.into());
            set(&self.canvas, "height", &h.into());
            if self.on_size.is_function() {
                let _ = apply(&self.on_size, &JsValue::NULL, &[w.into(), h.into()]);
            }
        }
        if call(&self.ctx, "drawImage", &[bitmap.clone(), 0.into(), 0.into(), w.into(), h.into()]).is_ok() {
            set(&self.canvas, "__ictlFrameAt", &now().into());
            self.watch.publish(&self.canvas);
        } else {
            self.watch.reset();
        }
        let _ = call(&bitmap, "close", &[]);
        self.frames += 1;
        Ok(())
    }

    /// Frames per second since the last report, to the page every few seconds and to the log now and then.
    fn report(&mut self, device: &HarmonyDevice) {
        let t = now();
        let elapsed = t - self.since;
        if elapsed < STATS_MS {
            return;
        }
        let fps = (self.frames as f64 * 1000.0 / elapsed * 10.0).round() / 10.0;
        if self.on_stats.is_function() {
            let _ = apply(&self.on_stats, &JsValue::NULL, &[fps.into(), self.mode.into()]);
        }
        if t - self.logged >= LOG_MS {
            self.logged = t;
            device.device.host().log(&format!("HarmonyOS live ({}): {fps} fps", self.mode));
        }
        self.frames = 0;
        self.since = t;
    }
}

/// A running capture loop on the phone
struct Stream {
    channel: u32,
    output: UnboundedReceiver<Vec<u8>>,
    frames: LiveFrames,
    view: View,
}

enum End {
    /// `stopLive`, another `startLive`, or the device closed
    Stopped,
    /// The loop ended by itself (its frame count) or the screen turned: start another
    Restart,
    /// Captures keep failing, or the stream stalled
    Failed(String),
}

/// The next chunk of `output`, `None` when it ended, `Err` after `ms` without one.
async fn next_chunk(output: &mut UnboundedReceiver<Vec<u8>>, ms: f64) -> Result<Option<Vec<u8>>, ()> {
    let chunk = output.next().fuse();
    let timer = Sleep::new(ms).fuse();
    pin_mut!(chunk, timer);
    match futures_util::future::select(chunk, timer).await {
        Either::Left((chunk, _)) => Ok(chunk),
        Either::Right(_) => Err(()),
    }
}

impl HarmonyDevice {
    fn live_current(&self, generation: u32) -> bool {
        self.live.get() == generation && !self.device.is_closed()
    }

    pub(super) async fn retire_live(&self, generation: u32) -> Result<(), JsValue> {
        let close = async {
            let mut active = self.live_channel.lock().await;
            if self.live.get() == generation
                && let Some(channel) = active.take()
            {
                self.device.close_shell_stream(channel).await;
            }
        };
        // A blocked WebUSB write must not prevent disconnect and interface release.
        let deadline = Sleep::new(2000.);
        pin_mut!(close, deadline);
        match futures_util::future::select(close, deadline).await {
            Either::Left(_) => Ok(()),
            Either::Right(_) => {
                if self.live.get() == generation {
                    self.device.fail("HDC live channel close timed out");
                }
                Err(error("HDC live channel close timed out"))
            }
        }
    }

    /// Start the phone's loop and draw its first frame.
    async fn open_stream(&self, canvas: &mut Canvas, abort: &Abort) -> Result<Stream, String> {
        let view = self.device.live_view(abort).await.map_err(|e| format!("{e:#}"))?;
        let (channel, output) = {
            let mut active = self.live_channel.lock().await;
            if !self.live_current(canvas.generation) {
                return Err("Live view stopped".into());
            }
            if let Some(previous) = active.take() {
                self.device.close_shell_stream(previous).await;
            }
            if !self.live_current(canvas.generation) {
                return Err("Live view stopped".into());
            }
            let opened = self.device.open_live_stream(&view).await.map_err(|e| format!("{e:#}"))?;
            *active = Some(opened.0);
            opened
        };
        let mut stream = Stream { channel, output, frames: LiveFrames::default(), view };
        let deadline = now() + FIRST_FRAME_MS;
        let mut failures = 0;
        loop {
            let left = deadline - now();
            let chunk = match next_chunk(&mut stream.output, left.max(1.0)).await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => return Err("鸿蒙截屏循环没有启动".into()),
                Err(()) => {
                    self.device.close_shell_stream(channel).await;
                    return Err("鸿蒙截屏循环没有输出画面".into());
                }
            };
            stream.frames.push(&chunk);
            while let Some(event) = stream.frames.next_event() {
                match event {
                    LiveEvent::Frame(jpeg) => {
                        if let Err(e) = canvas.draw(&jpeg, &view).await {
                            self.device.close_shell_stream(channel).await;
                            return Err(e);
                        }
                        return Ok(stream);
                    }
                    LiveEvent::Failed => {
                        failures += 1;
                        if failures >= FAILURES {
                            self.device.close_shell_stream(channel).await;
                            return Err("鸿蒙截屏失败（当前可能是支付/密码等隐私界面）".into());
                        }
                    }
                }
            }
        }
    }

    /// Draw the stream's frames until it ends, the screen turns or the live screen stops.
    async fn pump(&self, stream: &mut Stream, canvas: &mut Canvas, generation: u32) -> End {
        let mut failures = 0;
        loop {
            if !self.live_current(generation) {
                // The channel owner (stop, close, or replacement start) retires it.
                return End::Stopped;
            }
            // the screen turned (a request read its new size): a loop for the new size
            if self.device.view().is_some_and(|v| v != stream.view) {
                self.device.close_shell_stream(stream.channel).await;
                return End::Restart;
            }
            let chunk = match next_chunk(&mut stream.output, STALL_MS).await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => return End::Restart,
                Err(()) => {
                    self.device.close_shell_stream(stream.channel).await;
                    return End::Failed("鸿蒙实时画面停止更新".into());
                }
            };
            stream.frames.push(&chunk);
            // everything that arrived meanwhile: only the newest frame is drawn
            while let Some(Some(more)) = stream.output.next().now_or_never() {
                stream.frames.push(&more);
            }
            let mut newest = None;
            while let Some(event) = stream.frames.next_event() {
                match event {
                    LiveEvent::Frame(jpeg) => {
                        failures = 0;
                        newest = Some(jpeg);
                    }
                    LiveEvent::Failed => failures += 1,
                }
            }
            if failures >= FAILURES {
                self.device.close_shell_stream(stream.channel).await;
                return End::Failed("鸿蒙截屏失败（当前可能是支付/密码等隐私界面）".into());
            }
            if let Some(jpeg) = newest
                && self.live_current(generation)
            {
                if let Err(e) = canvas.draw(&jpeg, &stream.view).await {
                    self.device.close_shell_stream(stream.channel).await;
                    return End::Failed(e);
                }
                canvas.report(self);
            }
        }
    }

    /// One screenshot drawn (the fallback).
    async fn poll_frame(&self, canvas: &mut Canvas, abort: &Abort) -> Result<(), String> {
        let view = self.device.live_view(abort).await.map_err(|e| format!("{e:#}"))?;
        let jpeg = self.device.live_frame(&view, abort).await.map_err(|e| format!("{e:#}"))?;
        canvas.draw(&jpeg, &view).await
    }

    async fn poll(&self, canvas: &mut Canvas, generation: u32, abort: &Abort) -> End {
        let mut failures = 0;
        while self.live_current(generation) {
            let started = now();
            match self.poll_frame(canvas, abort).await {
                Ok(()) => {
                    failures = 0;
                    canvas.report(self);
                }
                Err(e) => {
                    failures += 1;
                    if failures >= FAILURES {
                        return End::Failed(e);
                    }
                }
            }
            // a short breath between frames: commands share the phone
            Sleep::new((POLL_MIN_FRAME_MS - (now() - started)).max(POLL_GAP_MS)).await;
        }
        End::Stopped
    }
}

pub(super) async fn start(
    this: HarmonyDevice,
    generation: u32,
    canvas: JsValue,
    on_size: JsValue,
    on_end: JsValue,
    on_stats: JsValue,
) -> Result<(), String> {
    let ctx = call(&canvas, "getContext", &["2d".into()]).map_err(|e| message(&e))?;
    let t = now();
    let mut canvas = Canvas {
        watch: this.watch.clone(),
        live: this.live.clone(),
        generation,
        canvas,
        ctx,
        on_size,
        on_stats,
        size: (0, 0),
        mode: "stream",
        frames: 0,
        since: t,
        logged: t,
    };
    let abort = Abort::new();
    // the first frame decides: an error rejects (the page stays on screenshots)
    let first = match this.open_stream(&mut canvas, &abort).await {
        Ok(stream) => Some(stream),
        Err(e) => {
            if !this.live_current(generation) {
                return Err(e);
            }
            this.device.host().log(&format!("HarmonyOS live stream unavailable, using screenshots: {e}"));
            canvas.mode = "screenshots";
            this.poll_frame(&mut canvas, &abort).await?;
            None
        }
    };
    wasm_bindgen_futures::spawn_local(async move {
        let mut stream = first;
        let end = loop {
            if canvas.mode == "screenshots" {
                break this.poll(&mut canvas, generation, &abort).await;
            }
            let mut current = match stream.take() {
                Some(s) => s,
                None => match this.open_stream(&mut canvas, &abort).await {
                    Ok(s) => s,
                    Err(e) => {
                        if !this.live_current(generation) {
                            break End::Stopped;
                        }
                        // a stream that ran before won't start again: screenshots from now on
                        this.device.host().log(&format!("HarmonyOS live stream ended, using screenshots: {e}"));
                        canvas.mode = "screenshots";
                        continue;
                    }
                },
            };
            match this.pump(&mut current, &mut canvas, generation).await {
                End::Restart => {
                    if !this.live_current(generation) {
                        break End::Stopped;
                    }
                    this.watch.reset();
                    continue;
                }
                end => break end,
            }
        };
        if this.live.get() == generation {
            this.watch.reset();
        }
        if let End::Failed(reason) = end {
            this.device.host().log(&format!("HarmonyOS live screen stopped: {reason}"));
            if this.live.get() == generation && on_end.is_function() {
                let _ = apply(&on_end, &JsValue::NULL, &[]);
            }
        }
    });
    Ok(())
}
