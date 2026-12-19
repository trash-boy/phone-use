//! Screenshots and gateway observations on both routes (native, [`crate::WdaExecutor`]). Each
//! executor brings how it gets a picture and reads the elements ([`Screen`]'s required methods); the decisions and
//! texts are [`phone_use_perception`]'s, shared with the daemon.

use base64::Engine;
use phone_use_ios_device::ScreenSize;
use phone_use_perception::settle::SETTLED_FRAME_FRESH;
use phone_use_protocol::{Data, Response};
use phone_use_runtime::Instant;
use std::time::Duration;

use crate::codec::{Bitmap, CaptureFrame, ImageCodec};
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

pub(crate) fn navigation_target(tree: &phone_use_ui::Tree, limit: usize) {
    phone_use_execution::calculator::inspect(|| {
        use phone_use_execution::calculator;
        if tree.incomplete || tree.loading || tree.alert().is_some() || tree.elements.len() > limit {
            return None;
        }
        let mut keys = Vec::new();
        let mut fields = Vec::new();
        for e in &tree.elements {
            match e.kind.as_str() {
                "Button" if calculator::key(&e.label).is_some() => {
                    if !e.value.is_empty() || !matches!(tree.tap_point(e), phone_use_ui::TapPoint::Center(_)) {
                        return None;
                    }
                    keys.push(phone_use_perception::observe::element_data(e));
                }
                "StaticText" if !e.label.is_empty() => fields.push(phone_use_perception::observe::element_data(e)),
                "TextField" | "SecureTextField" | "TextView" | "WebView" | "Keyboard" => return None,
                _ => {}
            }
        }
        calculator::panel(keys, fields.into_iter())
    });
    phone_use_execution::context::inspect_navigation_target(|label| {
        if tree.incomplete || tree.loading || tree.alert().is_some() || tree.elements.len() > limit {
            return None;
        }
        let mut matches =
            tree.elements.iter().filter(|e| e.label.eq_ignore_ascii_case(label) || e.name.eq_ignore_ascii_case(label));
        let row = matches.next()?;
        if matches.next().is_some()
            || !matches!(row.kind.as_str(), "Button" | "Cell")
            || !row.label.eq_ignore_ascii_case(label)
            || !row.value.is_empty()
            || !matches!(tree.tap_point(row), phone_use_ui::TapPoint::Center(_))
        {
            return None;
        }
        Some(phone_use_perception::observe::element_data(row))
    });
}

pub(crate) trait Screen {
    /// What the screenshots say they came through
    const VIA: &'static str;

    fn look(&mut self) -> &mut Look;
    fn timings(&mut self) -> &mut Timings;
    fn images(&self) -> std::rc::Rc<dyn ImageCodec>;
    fn udid(&self) -> &str;

    /// Before a screenshot: the phone unlocked, or why not
    async fn unlocked(&mut self) -> Result<()>;
    /// Explicit pixel evidence, for callers that actually inspect RGBA.
    async fn frame(&mut self) -> Result<Bitmap> {
        Ok(self.capture_frame().await?.into_pixels()?)
    }
    async fn capture_frame(&mut self) -> Result<CaptureFrame>;
    async fn png_frame(&mut self) -> Result<CaptureFrame>;
    /// The screen in points, turned as `picture` is
    async fn screen_for(&mut self, picture: &CaptureFrame) -> Result<ScreenSize>;
    /// Every element on screen as listed for the agent, at most `limit`
    async fn all_elements(&mut self, limit: usize) -> Result<(String, Data)>;
    /// The observation's read of the elements took too long and was dropped: tidy up, say what timed out
    async fn elements_timed_out(&mut self) -> &'static str;

    async fn capture_plan(
        &mut self,
        region: Option<(f64, f64, f64, f64)>,
    ) -> Result<(CaptureFrame, imaging::ShotPlan)> {
        self.unlocked().await?;
        // the frame the settling just looked at (no action since) is the screen now; a region wants the PNG's
        // full resolution
        let reused =
            self.look().settled_frame.take().filter(|(at, _)| at.elapsed() < SETTLED_FRAME_FRESH && region.is_none());
        let bitmap = match reused {
            Some((_, b)) => {
                self.timings().add("reused_frame", Instant::now());
                CaptureFrame::Pixels(b)
            }
            None if region.is_some() => self.png_frame().await?,
            None => self.capture_frame().await?,
        };
        let screen = self.screen_for(&bitmap).await?;
        let (width, height) = bitmap.size();
        let plan = match region {
            None => imaging::plan_full(width, height, screen, Self::VIA),
            Some(r) => imaging::plan_region(width, height, screen, r, Self::VIA)?,
        };
        Ok((bitmap, plan))
    }

    async fn screenshot(&mut self, region: Option<(f64, f64, f64, f64)>) -> Result<Response> {
        let (bitmap, plan) = self.capture_plan(region).await?;
        let t0 = Instant::now();
        let jpeg = bitmap.encode(&*self.images(), &plan).await;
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
        let (bitmap, plan) = self.capture_plan(None).await?;
        let codec = self.images();
        let device = self.udid().to_owned();
        // Only host-side JPEG work overlaps the tree. The screenshot and
        // geometry are already frozen and the device still has a single owner.
        let encode = async move {
            let t = Instant::now();
            let bytes = bitmap.encode(&*codec, &plan).await?;
            drop(bitmap);
            let encode_ms = t.elapsed().as_millis() as u64;
            let geometry = plan.geometry;
            let value = serde_json::json!({
                "imageBase64": base64::engine::general_purpose::STANDARD.encode(bytes),
                "caption": plan.caption, "geometry": geometry,
                "coordinateMapping": {"offsetX": geometry.region.x, "offsetY": geometry.region.y,
                    "scaleX": 1.0 / geometry.coordinate_scale, "scaleY": 1.0 / geometry.coordinate_scale},
                "deviceId": device, "elementsText": "",
                "timings": {"screenshotMs": start.elapsed().as_millis() as u64}
            });
            if limit > 0 {
                phone_use_execution::context::observation_image_ready(&value);
            }
            Ok::<_, String>((value, encode_ms))
        };
        let tree = async {
            if limit == 0 {
                return None;
            }
            let t = Instant::now();
            let budget = Duration::from_millis(snapshot_timeout_ms.max(1));
            let result = match phone_use_runtime::time::timeout(budget, self.all_elements(limit)).await {
                Ok(Ok((text, _))) => Ok(text),
                Ok(Err(e)) => Err(e.message),
                Err(_) => Err(self.elements_timed_out().await.to_owned()),
            };
            Some((result, t.elapsed().as_millis() as u64))
        };
        let (image, elements) = futures_util::future::join(encode, Box::pin(tree)).await;
        let (mut value, encode_ms) = image?;
        self.timings().merge("encode", 1, encode_ms);
        if let Some((result, ms)) = elements {
            value["timings"]["elementsMs"] = ms.into();
            match result {
                Ok(text) => value["elementsText"] = text.into(),
                Err(message) => value["elementsError"] = message.into(),
            }
        }
        Ok(value.to_string())
    }
}
