//! Screenshots and gateway observations on both routes (native, [`crate::WdaExecutor`]). Each
//! executor brings how it gets a picture and reads the elements ([`Screen`]'s required methods); the decisions and
//! texts are [`phone_use_perception`]'s, shared with the daemon.

use base64::Engine;
use phone_use_ios_device::ScreenSize;
use phone_use_perception::settle::SETTLED_FRAME_FRESH;
use phone_use_protocol::{Data, Response};
use phone_use_runtime::Instant;
use std::time::Duration;

use crate::codec::{Bitmap, ImageCodec};
use crate::error::Result;
use crate::imaging;
use crate::timing::Timings;

/// The frame retained by shared settle for the next screenshot
#[derive(Default)]
pub(crate) struct Look {
    /// The last frame looked at while waiting for the screen to settle, and when: a screenshot right after (no
    /// action in between) is that frame instead of a new capture
    pub settled_frame: Option<(Instant, Bitmap)>,
}

pub(crate) trait Screen {
    /// What the screenshots say they came through
    const VIA: &'static str;

    fn look(&mut self) -> &mut Look;
    fn timings(&mut self) -> &mut Timings;
    fn images(&self) -> &dyn ImageCodec;
    fn udid(&self) -> &str;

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
            match phone_use_runtime::time::timeout(budget, self.all_elements(limit)).await {
                Ok(Ok((text, _))) => value["elementsText"] = text.into(),
                Ok(Err(e)) => value["elementsError"] = e.message.into(),
                Err(_) => value["elementsError"] = self.elements_timed_out().await.into(),
            }
        }
        Ok(value.to_string())
    }
}
