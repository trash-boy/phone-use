//! Display-only gesture projections. Never produce a command or an input grant.
use crate::model::Observation;
use base64::Engine;
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

/// Guide coordinates are already image pixels. A task's coordinates are
/// device points; invert the mapping of that exact capture, including crops.
pub(crate) fn mark(action: &Value, width: u32, height: u32, mapping: Option<&Value>) -> Option<Value> {
    let axis = |key: &str, size: u32, offset: &str, scale: &str| {
        let original = &action["args"][key];
        let mut pixel = original.as_f64()?;
        if let Some(map) = mapping {
            let origin = map[offset].as_f64()?;
            let ratio = map[scale].as_f64()?;
            if !origin.is_finite() || origin < 0. || !ratio.is_finite() || ratio <= 0. {
                return None;
            }
            pixel = (pixel - origin) / ratio;
        }
        if !(0.0..f64::from(size)).contains(&pixel) {
            return None;
        }
        Some(if mapping.is_none() { original.clone() } else { json!(pixel) })
    };
    let point = |x: &str, y: &str| -> Option<Value> {
        Some(json!({"x":axis(x,width,"offsetX","scaleX")?,"y":axis(y,height,"offsetY","scaleY")?}))
    };
    Some(match action["tool"].as_str() {
        Some("phone_tap") => json!({"kind":"tap","at":point("x","y")?}),
        Some("phone_long_press") => json!({"kind":"hold","at":point("x","y")?}),
        Some("phone_swipe") => json!({"kind":"swipe","at":point("from_x","from_y")?,"to":point("to_x","to_y")?}),
        _ => Value::Null,
    })
}

/// Shared bytes, not a second capture. Neither this struct nor the preview
/// belongs in TaskState, chat, the fleet card, a log, or a persisted receipt.
pub(crate) struct Review {
    bytes: Arc<[u8]>,
    width: u32,
    height: u32,
    mark: Value,
    started: Instant,
    changed: CancellationToken,
}
impl Review {
    pub(crate) fn new(
        observation: &Observation,
        action: &Value,
        started: Instant,
        changed: CancellationToken,
    ) -> Option<Self> {
        let bytes = observation.jpeg.clone()?;
        let (width, height) =
            crate::ocr::image_dimensions(observation.value["imageBase64"].as_str()?, Some(&bytes)).ok()?;
        let mapping = crate::gateway::coordinate_mapping(&observation.value);
        let mark = mark(action, width, height, Some(&mapping))?;
        if mark.is_null() {
            return None;
        }
        Some(Self { bytes, width, height, mark, started, changed })
    }
    pub(crate) fn expires_at(&self) -> Instant {
        self.started + Duration::from_secs(30)
    }
    pub(crate) fn valid(&self) -> bool {
        !self.changed.is_cancelled() && Instant::now() < self.expires_at()
    }
    pub(crate) fn render(&self) -> Option<Value> {
        let remaining = self.expires_at().saturating_duration_since(Instant::now()).as_millis() as u64;
        if remaining == 0 || !self.valid() {
            return None;
        }
        Some(json!({"width":self.width,"height":self.height,"mark":self.mark,"remainingMs":remaining,
            "mime":phone_use_http::image_type(&self.bytes),
            "imageBase64":base64::engine::general_purpose::STANDARD.encode(&self.bytes)}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_inverts_crop_mapping_and_refuses_invalid_or_outside_targets() {
        let mut map = json!({"offsetX":100,"offsetY":50,"scaleX":0.5,"scaleY":0.25});
        let mut action = json!({"tool":"phone_swipe","args":{"from_x":105,"from_y":55,"to_x":125,"to_y":65}});
        assert_eq!(
            mark(&action, 60, 80, Some(&map)).unwrap(),
            json!({"kind":"swipe","at":{"x":10.0,"y":20.0},"to":{"x":50.0,"y":60.0}})
        );
        action["args"]["to_x"] = json!(130);
        assert!(mark(&action, 60, 80, Some(&map)).is_none());
        action["args"]["to_x"] = json!(99);
        assert!(mark(&action, 60, 80, Some(&map)).is_none());
        action["args"]["to_x"] = json!(105);
        map["scaleY"] = json!(0);
        assert!(mark(&action, 60, 80, Some(&map)).is_none());
        assert!(mark(&action, 60, 80, Some(&Value::Null)).is_none());
    }
    #[test]
    fn review_expires_and_latched_changes_cannot_be_revived() {
        let obs = Observation::from_value(json!({"imageBase64":crate::gateway::boundary_tests::test_jpeg(),
            "coordinateMapping":{"offsetX":0,"offsetY":0,"scaleX":1,"scaleY":1}}));
        let action = json!({"tool":"phone_tap","args":{"x":0,"y":0}});
        let change = CancellationToken::new();
        let mut target = Review::new(&obs, &action, Instant::now(), change.clone()).unwrap();
        assert!(target.render().is_some());
        target.started -= Duration::from_secs(31);
        assert!(target.render().is_none());
        target.started = Instant::now();
        change.cancel();
        assert!(target.render().is_none());
    }
}
