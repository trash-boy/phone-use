//! U1's pure, clock-injected discrete input state machine. No device I/O or DOM state.
use super::{Point, Rect, to_phone_point};
use phone_use_protocol::{Delivery, DeliveryFacts};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const SLOP_DPT: f64 = 8.0;
pub const LONG_SLOP_DPT: f64 = 6.0;
pub const LONG_MS: f64 = 500.0;
pub const QUEUE_LIMIT: usize = 4;
pub const QUEUE_MS: f64 = 250.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GesturePlatform {
    #[default]
    Ios,
    Android,
    Harmony,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct Geometry {
    #[serde(default)]
    pub platform: GesturePlatform,
    pub rect: Rect,
    pub width: f64,
    pub height: f64,
    /// Native coordinate units per Dpt. None requires an explicit semantic mode.
    pub dpt_scale: Option<f64>,
    pub generation: u64,
    #[serde(default)]
    pub offset_x: f64,
    #[serde(default)]
    pub offset_y: f64,
}
impl Geometry {
    /// Page translation changes coordinate mapping, not device geometry. Uniform idle resizing is safe;
    /// during a gesture even a rendered scale change invalidates its frozen mapping.
    pub fn changed(self, other: Self, active: bool) -> bool {
        self.width != other.width
            || self.height != other.height
            || self.platform != other.platform
            || self.dpt_scale != other.dpt_scale
            || self.generation != other.generation
            || self.offset_x != other.offset_x
            || self.offset_y != other.offset_y
            || (self.rect.width / self.rect.height - other.rect.width / other.rect.height).abs() > 0.0001
            || (active
                && ((self.rect.width - other.rect.width).abs() > 0.5
                    || (self.rect.height - other.rect.height).abs() > 0.5))
    }
    pub fn point(self, x: f64, y: f64, clamp: bool) -> Option<Point> {
        if ![
            x,
            y,
            self.offset_x,
            self.offset_y,
            self.rect.left,
            self.rect.top,
            self.rect.width,
            self.rect.height,
            self.width,
            self.height,
        ]
        .iter()
        .all(|v| v.is_finite())
            || !(self.width > 0.0 && self.height > 0.0 && self.rect.width > 0.0 && self.rect.height > 0.0)
        {
            return None;
        }
        let (x, y) = if clamp {
            let scale = (self.rect.width / self.width).min(self.rect.height / self.height);
            if !(scale.is_finite() && scale > 0.0) {
                return None;
            }
            let left = self.rect.left + (self.rect.width - self.width * scale) / 2.0;
            let top = self.rect.top + (self.rect.height - self.height * scale) / 2.0;
            (x.clamp(left, left + self.width * scale), y.clamp(top, top + self.height * scale))
        } else {
            (x, y)
        };
        let mut point = to_phone_point(x, y, self.rect, self.width, self.height)?;
        point.x += self.offset_x;
        point.y += self.offset_y;
        Some(point)
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Gesture {
    pub id: u64,
    pub pointer: i32,
    pub geometry: Geometry,
    pub from: Point,
    pub to: Point,
    pub started: f64,
    pub max_offset: f64,
    pub moving: bool,
    pub long_eligible: bool,
    pub hold: Option<f64>,
    pub outside_since: Option<f64>,
    pub mode: String,
}
impl Gesture {
    fn sample(&mut self, x: f64, y: f64, now: f64) -> bool {
        // Time eligibility is evaluated before a new movement crosses the threshold.
        if !self.moving && self.long_eligible && now - self.started >= LONG_MS {
            self.hold.get_or_insert(LONG_MS / 1000.0);
        }
        if self.geometry.point(x, y, false).is_none() {
            let since = self.outside_since.get_or_insert(now);
            if now - *since >= 500.0 {
                return false;
            }
        } else {
            self.outside_since = None;
        }
        let Some(to) = self.geometry.point(x, y, true) else {
            return false;
        };
        self.to = to;
        let scale = self.geometry.dpt_scale.unwrap_or(1.0);
        self.max_offset = self.max_offset.max((to.x - self.from.x).hypot(to.y - self.from.y) / scale);
        if self.max_offset > LONG_SLOP_DPT {
            self.long_eligible = false;
        }
        if self.max_offset > SLOP_DPT {
            self.moving = true;
        }
        true
    }
    fn command(&self, now: f64) -> Value {
        let seconds = ((now - self.started) / 1000.0).clamp(0.1, 10.0);
        let long = self.mode == "long_press" || self.mode == "drag" || (self.mode == "auto" && self.hold.is_some());
        let moving = self.mode == "swipe" || self.mode == "drag" || (self.mode == "auto" && self.moving);
        if moving {
            let hold = if long {
                match self.geometry.platform {
                    GesturePlatform::Android => 0.,
                    GesturePlatform::Harmony => 1.,
                    GesturePlatform::Ios => self.hold.unwrap_or(0.5),
                }
            } else {
                0.
            };
            json!({"tool":"phone_swipe","args":{"from_x":self.from.x,"from_y":self.from.y,"to_x":self.to.x,"to_y":self.to.y,"seconds":(seconds-hold).max(0.1),"hold":hold}})
        } else if long {
            json!({"tool":"phone_long_press","args":{"x":self.from.x,"y":self.from.y,"seconds":if self.geometry.platform==GesturePlatform::Ios {seconds.max(0.5)} else {phone_use_protocol::tools::DEFAULT_LONG_PRESS_SECONDS}}})
        } else {
            json!({"tool":"phone_tap","args":self.from})
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Queued,
    Sent,
    NotSent,
    Unknown,
}
impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Queued => "queued",
            Self::Sent => "sent",
            Self::NotSent => "not_sent",
            Self::Unknown => "unknown",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "Pending · 离散模式",
            Self::Queued => "排队中",
            Self::Sent => "已发出 · 未核验效果",
            Self::NotSent => "未发送",
            Self::Unknown => "Unknown · 先核对",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Overlay {
    pub id: u64,
    pub from: Point,
    pub to: Point,
    pub status: Status,
    pub changed: f64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Operation {
    pub id: u64,
    pub command: Value,
    pub queued: f64,
    pub geometry: Geometry,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Interaction {
    pub active: Option<Gesture>,
    pub queue: Vec<Operation>,
    pub flight: Option<Operation>,
    pub overlays: Vec<Overlay>,
    pub notice: String,
    pub stale: bool,
    pub blocked: bool,
    pub frame_stamp: Option<f64>,
    /// A verified current observation (on-demand still or healthy static stream), never a retained cache.
    pub frame_current: bool,
    pub frame_decoded: bool,
    pub retired_frame_stamp: Option<f64>,
    pub connected: bool,
    pub video: bool,
    pub next_id: u64,
}
impl Default for Interaction {
    fn default() -> Self {
        Self {
            active: None,
            queue: Vec::new(),
            flight: None,
            overlays: Vec::new(),
            notice: String::new(),
            stale: false,
            blocked: false,
            frame_stamp: None,
            frame_current: false,
            frame_decoded: true,
            retired_frame_stamp: None,
            connected: true,
            video: false,
            next_id: 0,
        }
    }
}
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Begin { now: f64, id: i32, primary: bool, x: f64, y: f64, geometry: Geometry, mode: String },
    Move { now: f64, id: i32, x: f64, y: f64, geometry: Geometry },
    End { now: f64, id: i32, x: f64, y: f64, geometry: Geometry },
    Cancel { now: f64, reason: String },
    Dispatch { now: f64 },
    Reply { now: f64, id: u64, status: Status },
    CommandReply { now: f64, status: Status },
    Tick { now: f64 },
    Frame { now: f64, stamp: f64, connected: bool, video: bool },
    Reconcile { now: f64 },
}
impl Interaction {
    /// Publish the session and decoder facts together, without device I/O.
    pub fn observe_frame(&mut self, now: f64, stamp: f64, connected: bool, decoded: bool, video: bool, current: bool) {
        let was_decoded = self.frame_decoded;
        self.frame_decoded = decoded;
        self.connected = connected;
        if connected && !decoded {
            // DOM decoding is not a transport loss. Keep the incoming stamp unpublished so
            // on:load can admit it, but prevent ticks/queued work from authorizing old pixels.
            self.stale = true;
            self.tick(now);
            return;
        }
        if !connected {
            self.frame_current = false;
        } else if self.frame_stamp != Some(stamp) || !was_decoded {
            self.frame_current = current && now - stamp <= if video { 2000.0 } else { 5000.0 };
        }
        self.apply(Event::Frame { now, stamp, connected, video });
    }

    fn status(&mut self, id: u64, status: Status, now: f64) {
        if let Some(o) = self.overlays.iter_mut().find(|o| o.id == id) {
            o.status = status;
            o.changed = now;
        }
    }
    pub fn cancel(&mut self, now: f64, reason: &str) {
        if self.active.is_none() && self.queue.is_empty() && self.flight.is_none() {
            return;
        }
        if let Some(active) = self.active.take() {
            self.status(active.id, Status::NotSent, now);
        }
        for op in std::mem::take(&mut self.queue) {
            self.status(op.id, Status::NotSent, now);
        }
        if let Some(op) = self.flight.as_ref() {
            self.status(op.id, Status::Unknown, now);
            self.blocked = true;
        }
        self.notice = format!("输入已取消并清空缓冲（{reason}）；已发出的当前手势待结束，未知结果请先核对");
    }
    pub fn tick(&mut self, now: f64) {
        if self.frame_stamp.is_some() {
            self.stale = !self.connected
                || !self.frame_decoded
                || self
                    .retired_frame_stamp
                    .is_some_and(|retired| self.frame_stamp.is_some_and(|stamp| stamp <= retired))
                || (!self.frame_current
                    && now - self.frame_stamp.unwrap_or(0.0) > if self.video { 2000.0 } else { 5000.0 });
        }
        if self.stale && (self.active.is_some() || !self.queue.is_empty()) {
            self.cancel(now, "画面过期");
        }
        let expired: Vec<_> = self.queue.iter().filter(|op| now - op.queued > QUEUE_MS).map(|op| op.id).collect();
        self.queue.retain(|op| !expired.contains(&op.id));
        for id in &expired {
            self.status(*id, Status::NotSent, now);
        }
        if !expired.is_empty() {
            self.notice = "排队超过250ms，未发送的操作已丢弃".into();
        }
        self.overlays.retain(|o| {
            matches!(o.status, Status::Pending | Status::Queued | Status::Unknown) || now - o.changed < 1250.0
        });
        if self.active.as_ref().is_some_and(|g| g.outside_since.is_some_and(|t| now - t >= 500.0)) {
            self.cancel(now, "离开画面");
        }
    }
    fn step(&mut self, event: Event) {
        match event {
            Event::Begin { now, id, primary, x, y, geometry, mode } => {
                self.tick(now);
                if !primary || self.active.is_some() || self.stale || self.blocked {
                    return;
                }
                if !["auto", "tap", "long_press", "swipe", "drag"].contains(&mode.as_str()) {
                    return;
                }
                if mode == "auto" && !geometry.dpt_scale.is_some_and(|s| s.is_finite() && s > 0.0) {
                    self.notice = "设备点单位未校准，请选择显式手势模式".into();
                    return;
                }
                let Some(from) = geometry.point(x, y, false) else {
                    return;
                };
                if self.overlays.len() >= 16 {
                    if let Some(index) =
                        self.overlays.iter().position(|o| matches!(o.status, Status::Sent | Status::NotSent))
                    {
                        self.overlays.remove(index);
                    } else {
                        self.notice = "反馈缓冲达到上限，操作未发送".into();
                        return;
                    }
                }
                self.next_id += 1;
                let op = self.next_id;
                self.notice.clear();
                self.active = Some(Gesture {
                    id: op,
                    pointer: id,
                    geometry,
                    from,
                    to: from,
                    started: now,
                    max_offset: 0.0,
                    moving: false,
                    long_eligible: true,
                    hold: None,
                    outside_since: None,
                    mode,
                });
                self.overlays.push(Overlay { id: op, from, to: from, status: Status::Pending, changed: now });
            }
            Event::Move { now, id, x, y, geometry } => {
                self.sample(now, id, x, y, geometry);
            }
            Event::End { .. } => unreachable!("end is handled in apply"),
            Event::Cancel { now, reason } => self.cancel(now, &reason),
            Event::Dispatch { now } => {
                self.tick(now);
                if self.flight.is_none() && !self.blocked && !self.stale && !self.queue.is_empty() {
                    self.flight = Some(self.queue.remove(0));
                }
            }
            Event::Reply { now, id, status } => {
                if !matches!(status, Status::Sent | Status::NotSent | Status::Unknown) {
                    return;
                }
                if self.flight.as_ref().is_none_or(|op| op.id != id) {
                    return;
                }
                self.flight = None;
                if self.overlays.iter().any(|o| o.id == id && o.status == Status::Unknown) {
                    return;
                }
                self.status(id, status, now);
                if status == Status::Unknown {
                    self.blocked = true;
                    self.cancel(now, "结果未知，先核对");
                    self.notice = "操作结果未知，先核对并刷新画面后再输入".into();
                }
                if status == Status::NotSent {
                    self.notice = "操作未发送".into();
                }
            }
            Event::CommandReply { now, status } => {
                if status == Status::Unknown {
                    self.blocked = true;
                    self.cancel(now, "结果未知，先核对");
                    self.notice = "操作结果未知，先核对并刷新画面后再输入".into();
                }
            }
            Event::Tick { now } => self.tick(now),
            Event::Frame { now, stamp, connected, video } => {
                self.frame_stamp = Some(stamp);
                if !connected {
                    self.retired_frame_stamp = Some(self.retired_frame_stamp.map_or(stamp, |old| old.max(stamp)));
                    self.frame_current = false;
                }
                self.connected = connected;
                self.video = video;
                self.tick(now);
            }
            Event::Reconcile { now } => {
                self.tick(now);
                let unknown_at =
                    self.overlays.iter().filter(|o| o.status == Status::Unknown).map(|o| o.changed).fold(0.0, f64::max);
                if !self.stale
                    && self.connected
                    && self.flight.is_none()
                    && self.frame_stamp.is_some_and(|t| t > unknown_at)
                {
                    self.blocked = false;
                    self.overlays.retain(|o| o.status != Status::Unknown);
                }
            }
        }
    }
    fn sample(&mut self, now: f64, id: i32, x: f64, y: f64, geometry: Geometry) {
        let Some(g) = self.active.as_mut() else {
            return;
        };
        if g.pointer != id {
            return;
        }
        if g.geometry.changed(geometry, true) {
            self.cancel(now, "画面几何改变或捕获失效");
            return;
        }
        g.geometry.rect.left = geometry.rect.left;
        g.geometry.rect.top = geometry.rect.top;
        if !g.sample(x, y, now) {
            self.cancel(now, "画面几何改变或捕获失效");
            return;
        }
        if let Some(o) = self.overlays.iter_mut().find(|o| o.id == g.id) {
            o.to = g.to;
        }
    }
    pub fn apply(&mut self, event: Event) {
        if let Event::End { now, id, x, y, geometry } = event {
            self.tick(now);
            self.sample(now, id, x, y, geometry);
            if self.active.as_ref().is_none_or(|g| g.pointer != id) {
                return;
            }
            let g = self.active.take().unwrap();
            if self.stale || self.blocked {
                self.status(g.id, Status::NotSent, now);
                return;
            }
            if self.queue.len() >= QUEUE_LIMIT {
                self.status(g.id, Status::NotSent, now);
                self.notice = "输入缓冲达到4项上限，操作未发送".into();
                return;
            }
            self.queue.push(Operation { id: g.id, command: g.command(now), queued: now, geometry: g.geometry });
            self.status(g.id, Status::Queued, now);
        } else {
            self.step(event);
        }
    }
}

/// Timestamp evidence for a completed observation; `previous` identifies an unchanged capture.
pub fn observation_stamp(now: f64, requested: f64, cutoff: f64, fresh: bool, age: f64, previous: Option<f64>) -> f64 {
    if !fresh || !age.is_finite() || !(0.0..=5000.0).contains(&age) || requested < cutoff {
        -1.0e12
    } else {
        previous.unwrap_or(now - age)
    }
}

/// A side effect can require review even when the requested text was definitely sent.
pub struct Receipt {
    pub primary: Delivery,
    pub status: Status,
}

pub fn receipt(value: &Value) -> Receipt {
    let facts = DeliveryFacts::reported(value);
    // Older executors acknowledge a successful input with a plain text reply.
    let primary = facts.primary.unwrap_or(if value["kind"] == "text" { Delivery::Sent } else { Delivery::Unknown });
    let status = match primary {
        _ if facts.uncertain() => Status::Unknown,
        Delivery::NotSent => Status::NotSent,
        Delivery::Sent => Status::Sent,
        Delivery::Unknown => Status::Unknown,
    };
    Receipt { primary, status }
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(js_name = interactionStep)]
pub fn interaction_step(
    state: wasm_bindgen::JsValue,
    event: wasm_bindgen::JsValue,
) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue> {
    let mut state: Interaction = if state.is_null() || state.is_undefined() {
        Interaction::default()
    } else {
        serde_wasm_bindgen::from_value(state).map_err(|_| crate::js::error("Invalid interaction state"))?
    };
    let event = serde_wasm_bindgen::from_value(event).map_err(|_| crate::js::error("Invalid interaction event"))?;
    state.apply(event);
    Ok(crate::js::to_value(&state))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn p1b_explicit_modes_use_supported_android_and_harmony_parameters() {
        for platform in ["android", "harmony"] {
            for mode in ["drag", "long_press"] {
                let mut v = serde_json::to_value(geometry()).unwrap();
                v["platform"] = json!(platform);
                let g: Geometry = serde_json::from_value(v).unwrap();
                let mut state = Interaction::default();
                state.apply(Event::Begin {
                    now: 0.,
                    id: 1,
                    primary: true,
                    x: 100.,
                    y: 100.,
                    geometry: g,
                    mode: mode.into(),
                });
                state.apply(Event::End { now: 700., id: 1, x: 100., y: 120., geometry: g });
                let c = &state.queue[0].command;
                if mode == "drag" {
                    assert_eq!(c["args"]["hold"], if platform == "android" { 0. } else { 1. }, "{c}");
                } else {
                    assert_eq!(c["args"]["seconds"], 1., "{c}");
                }
            }
        }
    }
    #[test]
    fn p0b_pending_decode_does_not_retire_the_arriving_frame() {
        let mut state = Interaction::default();
        state.observe_frame(100., 100., true, false, false, true);
        assert!(state.stale, "undecoded pixels cannot authorize input");
        assert_eq!(state.frame_stamp, None, "do not publish an undecoded frame");
        assert_eq!(state.retired_frame_stamp, None, "decoding is not a disconnect");
        state.apply(Event::Tick { now: 105. });
        assert!(state.stale);
        state.observe_frame(110., 100., true, true, false, true);
        assert!(state.frame_current);
        assert!(!state.stale);
        // A real disconnect still retires the capture, including while its replacement decodes.
        state.observe_frame(120., 100., false, false, false, true);
        state.observe_frame(125., 100., true, true, false, true);
        assert!(state.stale);
        state.observe_frame(130., 130., true, false, false, true);
        state.observe_frame(135., 130., true, true, false, true);
        assert!(!state.stale);
    }

    #[test]
    fn p0b_slow_current_capture_is_valid_but_explicit_old_cache_is_not() {
        assert_eq!(observation_stamp(6000., 0., 0., true, 0., None), 6000.);
        assert_eq!(observation_stamp(9000., 9000., 0., true, 6000., Some(0.)), -1.0e12);
        assert_eq!(observation_stamp(9000., 0., 5000., true, 0., None), -1.0e12);
        assert_eq!(observation_stamp(1000., 900., 0., true, 100., Some(100.)), 100.);
    }

    #[test]
    fn p0b_idle_unmount_does_not_restore_a_notice_after_connection_reset() {
        let mut state = Interaction::default();
        state.cancel(1., "组件卸载");
        assert!(state.notice.is_empty());
    }

    #[test]
    fn p0b_page_translation_does_not_cancel_a_gesture() {
        let mut state = Interaction::default();
        let g = geometry();
        state.apply(Event::Begin { now: 0., id: 1, primary: true, x: 100., y: 100., geometry: g, mode: "auto".into() });
        let moved = Geometry { rect: Rect { top: g.rect.top + 40., left: g.rect.left + 10., ..g.rect }, ..g };
        state.apply(Event::End { now: 10., id: 1, x: 110., y: 140., geometry: moved });
        assert_eq!(state.queue.len(), 1);
        assert_eq!(state.queue[0].command["tool"], "phone_tap");
    }

    #[test]
    fn p0b_current_still_and_healthy_static_video_do_not_expire() {
        for video in [false, true] {
            let mut state: Interaction = serde_json::from_value(json!({"frame_current":true})).unwrap();
            state.apply(Event::Frame { now: 0., stamp: 0., connected: true, video });
            state.apply(Event::Tick { now: 60_000. });
            assert!(!state.stale);
            state.apply(Event::Frame { now: 60_001., stamp: 0., connected: false, video });
            assert!(state.stale);
        }
    }

    #[test]
    fn x1_lifecycle_matrix_clears_only_unsent_work_and_rejects_late_receipts() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../../../core/execution/tests/fixtures/x1.json")).unwrap();
        for reason in fixture["lifecycle"].as_array().unwrap() {
            for phase in ["pressed", "queued", "in_flight"] {
                let mut state = Interaction::default();
                let g = geometry();
                state.apply(Event::Begin {
                    now: 0.,
                    id: 1,
                    primary: true,
                    x: 100.,
                    y: 100.,
                    geometry: g,
                    mode: "auto".into(),
                });
                if phase != "pressed" {
                    state.apply(Event::End { now: 1., id: 1, x: 100., y: 100., geometry: g });
                }
                if phase == "in_flight" {
                    state.apply(Event::Dispatch { now: 2. });
                }
                for _ in 0..2 {
                    state.apply(Event::Cancel { now: 3., reason: reason.as_str().unwrap().into() });
                }
                assert!(state.active.is_none());
                assert!(state.queue.is_empty());
                assert_eq!(state.blocked, phase == "in_flight");
                // Out-of-order and duplicate callbacks may not invent a new operation or clear Unknown.
                for id in [99, 1, 1] {
                    state.apply(Event::Reply { now: 4., id, status: Status::Sent });
                }
                state.apply(Event::Dispatch { now: 5. });
                assert!(state.flight.is_none());
                assert_eq!(state.overlays.len(), 1);
                assert_eq!(
                    state.overlays[0].status,
                    if phase == "in_flight" { Status::Unknown } else { Status::NotSent }
                );
                assert!(state.queue.is_empty());
            }
        }
    }
    fn geometry() -> Geometry {
        Geometry {
            platform: GesturePlatform::Ios,
            rect: Rect { left: 20.0, top: 10.0, width: 200.0, height: 200.0 },
            width: 100.0,
            height: 200.0,
            dpt_scale: Some(1.0),
            generation: 1,
            offset_x: 0.0,
            offset_y: 0.0,
        }
    }
    #[test]
    fn frozen_geometry_clamps_only_after_a_valid_press() {
        let g = geometry();
        assert_eq!(g.point(25.0, 110.0, false), None);
        assert_eq!(g.point(25.0, 300.0, true), Some(Point { x: 0.0, y: 200.0 }));
        assert_eq!(g.point(f64::NAN, 10.0, true), None);
    }
    #[test]
    fn receipts_distinguish_not_sent_unknown_and_accepted_input() {
        let status = |value: Value| receipt(&value).status;
        assert_eq!(status(json!({"kind":"error","failure":{"delivery":"not_sent"}})), Status::NotSent);
        assert_eq!(status(json!({"kind":"error","failure":{"delivery":"sent"}})), Status::Sent);
        assert_eq!(status(json!({"kind":"error"})), Status::Unknown);
        assert_eq!(status(json!({"ok":true})), Status::Unknown);
        assert_eq!(status(json!({"kind":"text","text":"accepted"})), Status::Sent);
        assert_eq!(status(json!({"kind":"text","delivery":"sent","outcome":{"delivery":"not_sent"}})), Status::Unknown);
        let side = receipt(&json!({"kind":"error","error":{"delivery":"sent","sideEffectDelivery":"unknown"}}));
        assert_eq!((side.primary, side.status), (Delivery::Sent, Status::Unknown));
    }
    #[test]
    fn frame_expiry_does_not_grant_authority_and_reconnect_needs_new_frame() {
        let mut state = Interaction::default();
        state.apply(Event::Frame { now: 0.0, stamp: 0.0, connected: false, video: true });
        assert!(state.stale);
        state.apply(Event::Frame { now: 1.0, stamp: 0.0, connected: true, video: true });
        assert!(state.stale, "reconnect cannot authorize even a young retained frame");
        state.apply(Event::Frame { now: 2001.0, stamp: 0.0, connected: true, video: true });
        assert!(state.stale);
        state.apply(Event::Frame { now: 2001.0, stamp: 2001.0, connected: true, video: true });
        assert!(!state.stale);
    }
}
