//! Strict Settings navigation. Neither OCR text nor a planner reply
//! can select the operation. Both the tree and OCR must independently agree.
use crate::{browser::AppProof, identity::Platform, model::Observation};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Row {
    pub app: &'static str,
    pub label: &'static str,
}

impl Row {
    pub fn parse(text: &str, platform: Platform) -> Option<Self> {
        let lower = text.trim().trim_end_matches(['。', '.']).to_ascii_lowercase();
        let name = lower
            .strip_prefix("在设置中点击「")
            .and_then(|s| s.strip_suffix('」'))
            .or_else(|| lower.strip_prefix("in settings, tap \"")?.strip_suffix('"'))?;
        let (app, labels): (_, &[&'static str]) = match platform {
            Platform::Ios => ("com.apple.Preferences", &["通用", "关于本机", "General", "About"]),
            Platform::Android => ("com.android.settings", &["关于手机", "关于平板电脑", "About phone", "About tablet"]),
            Platform::Harmony => ("com.huawei.hmos.settings", &["关于手机", "关于平板", "About phone", "About tablet"]),
        };
        let label = labels.iter().copied().find(|s| s.eq_ignore_ascii_case(name))?;
        Some(Self { app, label })
    }

    /// Only the existing Settings allowlist can follow the launch. No
    /// coordinates or element identity survive the app transition.
    pub fn after_launch(text: &str, platform: Platform) -> Option<Self> {
        let lower = text.trim().to_ascii_lowercase();
        if let Some(row) = lower.strip_prefix("打开设置，然后点击").or_else(|| lower.strip_prefix("打开设置并点击"))
        {
            Self::parse(&format!("在设置中点击{row}"), platform)
        } else {
            let row = lower.strip_prefix("open settings, then tap ")?;
            Self::parse(&format!("in settings, tap {row}"), platform)
        }
    }

    pub fn propose(&self, observation: &Observation, proof: &AppProof) -> Option<Value> {
        let row = proof.target.as_ref()?;
        if !proof.matched
            || !row.label.eq_ignore_ascii_case(self.label)
            || !matches!(row.kind.as_str(), "Button" | "TextView" | "Text" | "Cell" | "ListItem")
            || row.width < 8.
            || row.height < 8.
            || row.x < 0.
            || row.y < 0.
            || !observation.value["elementsError"].is_null()
            || observation.value["elementsText"].as_str()?.trim().is_empty()
        {
            return None;
        }
        let ocr = observation.ocr.as_ref()?.as_ref().ok()?;
        if ocr["truncated"] != false || ocr["coordinateSpace"] != "phonePoints" {
            return None;
        }
        let (cx, cy) = ((row.x + row.width / 2.).round(), (row.y + row.height / 2.).round());
        if !cx.is_finite() || !cy.is_finite() {
            return None;
        }
        let mut found = false;
        for line in ocr["lines"].as_array()? {
            let text = line["text"].as_str()?.trim();
            let polygon: [[f64; 2]; 4] = serde_json::from_value(line["phonePolygon"].clone()).ok()?;
            // A strict interior point in a convex quadrilateral, not just its
            // enclosing box. Reject another line crossing the same tap point.
            let mut sides = [false; 2];
            for i in 0..4 {
                let [x, y] = polygon[i];
                let [u, v] = polygon[(i + 1) % 4];
                let cross = (u - x) * (cy - y) - (v - y) * (cx - x);
                if !cross.is_finite() {
                    return None;
                }
                if cross != 0. {
                    sides[usize::from(cross > 0.)] = true;
                } else {
                    sides = [true, true];
                    break;
                }
            }
            let inside = sides[0] != sides[1];
            if text.eq_ignore_ascii_case(self.label) {
                if found || !inside || !(0.9..=1.).contains(&line["confidence"].as_f64()?) {
                    return None;
                }
                found = true;
            } else if inside {
                return None;
            }
        }
        if !found {
            return None;
        }
        Some(json!({"type":"action","tool":"phone_tap","args":{"x":cx as i64,"y":cy as i64},
            "reason":format!("设置中的「{}」：已匹配控件和截图文字。请核对标记位置后确认。",self.label),
            "requiresConfirmation":true}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_shortcuts_require_an_exact_platform_specific_instruction() {
        assert!(Row::parse("在设置中点击「通用」", Platform::Ios).is_some());
        assert!(Row::parse("In Settings, tap \"About phone\".", Platform::Android).is_some());
        assert!(Row::parse("在设置中点击「关于平板」", Platform::Harmony).is_some());
        for text in [
            "在设置中点击「通用」",
            "不要在设置中点击「关于手机」",
            "在设置中点击「关于手机」并重置",
            "在设置中点击「允许」",
            "点击关于手机",
            "在设置中点击「删除」",
        ] {
            assert!(Row::parse(text, Platform::Android).is_none(), "{text}");
        }
    }
    #[test]
    fn two_step_navigation_accepts_only_an_explicit_settings_row() {
        assert!(Row::after_launch("打开设置并点击「关于平板」", Platform::Harmony).is_some());
        assert!(Row::after_launch("Open Settings, then tap \"General\".", Platform::Ios).is_some());
        assert!(Row::after_launch("打开设置，然后点击「关于手机」", Platform::Android).is_some());
        for text in [
            "不要打开设置并点击「关于手机」",
            "打开设置并点击「删除」",
            "打开设置并点击「关于手机」再重置",
            "Open Settings, then tap \"General\"",
        ] {
            assert!(Row::after_launch(text, Platform::Android).is_none(), "{text}");
        }
    }
    #[test]
    fn semantic_tap_needs_a_unique_confident_line_at_the_native_target() {
        let row = Row::parse("在设置中点击「通用」", Platform::Ios).unwrap();
        let mut proof = AppProof {
            matched: true,
            calculator: None,
            target: Some(phone_use_protocol::ElementData {
                kind: "Button".into(),
                label: "通用".into(),
                x: 10.,
                y: 20.,
                width: 60.,
                height: 32.,
            }),
        };
        let mut obs = Observation::from_value(json!({"elementsText":"Button"}));
        let line = json!({"text":"通用","confidence":0.98,"phonePolygon":[[15,25],[65,25],[65,45],[15,45]]});
        let check = |obs: &mut Observation, lines: Value| {
            obs.ocr = Some(Ok(json!({"lines":lines,"truncated":false,"coordinateSpace":"phonePoints"})));
            row.propose(obs, &proof)
        };
        assert_eq!(check(&mut obs, json!([line])).unwrap()["args"], json!({"x":40,"y":36}));
        assert!(check(&mut obs, json!([line, line])).is_none());
        for (key, value) in [
            ("confidence", json!(0.89)),
            ("text", json!("通用设置")),
            ("phonePolygon", json!([[15, 1], [65, 1], [65, 20], [15, 20]])),
        ] {
            let mut bad = line.clone();
            bad[key] = value;
            assert!(check(&mut obs, json!([bad])).is_none());
        }
        let mut overlay = line.clone();
        overlay["text"] = json!("允许");
        assert!(check(&mut obs, json!([line, overlay])).is_none());
        assert!(check(&mut obs, json!([line])).is_some());
        proof.matched = false;
        assert!(row.propose(&obs, &proof).is_none());
    }
}
