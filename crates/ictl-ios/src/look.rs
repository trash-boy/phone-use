//! Looking at the screen alike on both routes (native, [`crate::WdaExecutor`]): screenshots, the picture's
//! fingerprint, settling by the picture, whether an action changed the screen, the gateway's observation. Each
//! executor brings how it gets a picture and reads the elements ([`Screen`]'s required methods); the decisions and
//! texts are [`ictl_look`]'s, shared with the daemon.

use std::time::Duration;

use base64::Engine;
use ictl_device::ScreenSize;
use ictl_look::change::{self, Repeats, Seen};
use ictl_look::settle::{self, PictureSettle, SETTLED_FRAME_FRESH};
use ictl_protocol::{Data, Request, Response};
use ictl_rt::Instant;
use ictl_ui::Tree;

use crate::codec::{Bitmap, ImageCodec};
use crate::error::Result;
use crate::imaging;
use crate::timing::Timings;
use ictl_look::observe::alert_note;

/// What was looked at around the current action
#[derive(Default)]
pub(crate) struct Look {
    pub seen: Seen,
    pub before_action: Option<Seen>,
    pub repeats: Repeats,
    /// The last frame looked at while waiting for the screen to settle, and when: a screenshot right after (no
    /// action in between) is that frame instead of a new capture
    pub settled_frame: Option<(Instant, Bitmap)>,
}

impl Look {
    /// An action starts: what was looked at becomes the screen before it
    pub fn start_action(&mut self, req: &Request) {
        self.settled_frame = None;
        self.before_action = self.seen.take_fresh();
        self.repeats.start(req);
    }

    /// An action is done: nothing was looked at since
    pub fn end_action(&mut self) {
        self.seen = Seen::default();
    }
}

pub(crate) trait Screen {
    /// What the screenshots say they came through
    const VIA: &'static str;

    fn look(&mut self) -> &mut Look;
    fn timings(&mut self) -> &mut Timings;
    fn images(&self) -> &dyn ImageCodec;
    fn udid(&self) -> &str;
    /// Keeps a settled tree for a `then=elements` right after
    fn keep_tree(&mut self, tree: Tree);

    /// Before a screenshot: the phone unlocked, or why not
    async fn unlocked(&mut self) -> Result<()>;
    /// The screen now as pixels, the fastest way there is
    async fn frame(&mut self) -> Result<Bitmap>;
    /// The screen now as pixels at full resolution (the screenshot service's PNG)
    async fn png_bitmap(&mut self) -> Result<Bitmap>;
    /// The screen in points, turned as `picture` is
    async fn screen_for(&mut self, picture: &Bitmap) -> Result<ScreenSize>;
    /// Every element on screen as listed for the agent, at most `limit`
    async fn all_elements(&mut self, limit: usize) -> Result<(String, Data)>;
    /// The observation's read of the elements took too long and was dropped: tidy up, say what timed out
    async fn elements_timed_out(&mut self) -> &'static str;

    /// The picture's fingerprint now (for screens without a tree); the frame is kept for a screenshot right after
    async fn thumb(&mut self) -> Result<Vec<u8>> {
        let b = self.frame().await?;
        let thumb = imaging::thumbnail(&b);
        self.look().settled_frame = Some((Instant::now(), b));
        Ok(thumb)
    }

    async fn screenshot(&mut self, region: Option<(f64, f64, f64, f64)>) -> Result<Response> {
        self.unlocked().await?;
        // the frame the settling just looked at (no action since) is the screen now; a region wants the PNG's
        // full resolution
        let reused =
            self.look().settled_frame.take().filter(|(at, _)| at.elapsed() < SETTLED_FRAME_FRESH && region.is_none());
        let bitmap = match reused {
            Some((_, b)) => {
                self.timings().add("reused_frame", Instant::now());
                b
            }
            None if region.is_some() => self.png_bitmap().await?,
            None => self.frame().await?,
        };
        let screen = self.screen_for(&bitmap).await?;
        let t0 = Instant::now();
        let plan = match region {
            None => imaging::plan_full(bitmap.width, bitmap.height, screen, Self::VIA),
            Some(r) => imaging::plan_region(bitmap.width, bitmap.height, screen, r, Self::VIA)?,
        };
        let jpeg = self.images().encode_jpeg(&bitmap, plan.crop, plan.out, plan.quality).await;
        self.timings().add("encode", t0);
        let jpeg = jpeg?;
        // a region is remembered as the whole screen: the next action compares the whole picture
        self.look().seen.saw_thumb(imaging::thumbnail(&bitmap));
        Ok(Response::Image {
            jpeg_base64: base64::engine::general_purpose::STANDARD.encode(jpeg),
            caption: plan.caption,
            geometry: Some(plan.geometry),
        })
    }

    /// The gateway's observation: a screenshot and the element list in one answer (the daemon's JSON)
    async fn observe(&mut self, limit: usize, snapshot_timeout_ms: u64) -> Result<String> {
        let start = Instant::now();
        let Response::Image { jpeg_base64: jpeg, caption, geometry: Some(geometry) } = self.screenshot(None).await?
        else {
            return Err("Invalid screenshot response".into());
        };
        let screenshot_ms = start.elapsed().as_millis() as u64;
        let mut value = serde_json::json!({
            "imageBase64": jpeg, "caption": caption, "geometry": geometry,
            "coordinateMapping": {"offsetX": geometry.region.x, "offsetY": geometry.region.y,
                "scaleX": 1.0 / geometry.coordinate_scale, "scaleY": 1.0 / geometry.coordinate_scale},
            "deviceId": self.udid(), "elementsText": "",
            "timings": {"screenshotMs": screenshot_ms}
        });
        if limit > 0 {
            let budget = Duration::from_millis(snapshot_timeout_ms.max(1));
            match ictl_rt::time::timeout(budget, self.all_elements(limit)).await {
                Ok(Ok((text, _))) => value["elementsText"] = text.into(),
                Ok(Err(e)) => value["elementsError"] = e.message.into(),
                Err(_) => value["elementsError"] = self.elements_timed_out().await.into(),
            }
        }
        Ok(value.to_string())
    }

    /// The end of settling after an action, `t0` the start, the tree's part done: `msg` what the tree said (empty:
    /// a screen with few elements that stay the same, the picture decides then), `tree` the last read. Says whether
    /// the screen changed since before the action, and notes an alert
    async fn settled(&mut self, t0: Instant, max: Duration, msg: String, tree: Tree) -> Result<String> {
        let note = alert_note(&tree);
        if msg.is_empty() {
            let msg = self.settle_visually(Instant::now(), settle::picture_time_left(t0, max)).await?;
            let change = self.change_note(None).await;
            return Ok(msg + &change + &note);
        }
        let change = self.change_note(Some(&tree)).await;
        self.look().seen.saw_tree(&tree);
        // a then=elements right after uses this tree
        self.keep_tree(tree);
        Ok(msg + &change + &note)
    }

    /// Settled by the picture: two fingerprints in a row nearly alike
    async fn settle_visually(&mut self, t0: Instant, max: Duration) -> Result<String> {
        let mut picture = PictureSettle::new(t0, max);
        loop {
            let cur = self.thumb().await?;
            self.look().seen.saw_thumb(cur.clone());
            if let Some(msg) = picture.next(cur) {
                return Ok(msg);
            }
            ictl_rt::time::sleep(settle::PICTURE_GAP).await;
        }
    }

    /// Whether the screen changed since before the action, after it settled (`tree`: the settled tree; none when the
    /// picture decided)
    async fn change_note(&mut self, tree: Option<&Tree>) -> String {
        let Some(before) = self.look().before_action.take() else { return String::new() };
        let mut thumb = self.look().seen.thumb.clone();
        if before.tree.as_ref().zip(tree).is_none()
            && before.thumb.is_some()
            && thumb.is_none()
            && let Ok(t) = self.thumb().await
        {
            self.look().seen.saw_thumb(t.clone());
            thumb = Some(t);
        }
        let c = change::compare(&before, tree, thumb.as_deref());
        let n = self.look().repeats.settled(c);
        change::change_text(c) + &change::repeat_text(n)
    }
}
