//! A bounded, explicit multiplication goal. The plan owns symbols and a
//! comparison baseline only. A coordinate always comes from the current read.
use crate::{browser::AppProof, identity::Platform, model::Observation};
use phone_use_execution::calculator::{key, panel};
use phone_use_protocol::ElementData;
use serde_json::{Value, json};

pub(super) struct Calculation {
    pub app: &'static str,
    expression: String,
    result: String,
    home: bool,
    index: usize,
    baseline: Option<Baseline>,
    result_rows: Option<u32>,
}

struct Baseline {
    keys: Vec<ElementData>,
    context: u64,
    geometry: Value,
    raster: (u32, u32),
    mapping: Value,
}

impl Baseline {
    fn preview(&self) -> Option<(u32, u32)> {
        if self.mapping["scaleX"].as_f64()? != 1. || self.mapping["scaleY"].as_f64()? != 1. {
            return None;
        }
        phone_use_execution::calculator::preview_size(self.raster.0, self.raster.1)
    }

    fn matches_image(&self, raster: (u32, u32), map: &Value, allow_preview: bool) -> bool {
        // Older peers keep sending the full image and the original mapping.
        if raster == self.raster {
            return *map == self.mapping;
        }
        if !allow_preview || self.preview() != Some(raster) {
            return false;
        }
        let mut expected = self.mapping.clone();
        for (axis, full, small) in [("scaleX", self.raster.0, raster.0), ("scaleY", self.raster.1, raster.1)] {
            // Non-divisible dimensions cross multiple JSON encoders. Allow
            // only floating-point roundoff, far below one device pixel.
            let Some(scale) = map[axis].as_f64() else { return false };
            if (scale * f64::from(small) - f64::from(full)).abs() > 1e-9 {
                return false;
            }
            expected[axis] = map[axis].clone();
        }
        *map == expected
    }
}

impl Calculation {
    fn app_id(platform: Platform) -> &'static str {
        match platform {
            Platform::Android => "com.miui.calculator",
            Platform::Ios => "com.apple.calculator",
            Platform::Harmony => "com.huawei.hmos.calculator",
        }
    }

    /// The launch grammar alone doesn't identify an Android calculator.
    /// Require the corresponding system launcher in a fresh foreground probe.
    pub fn from_home(goal: &str, platform: Platform) -> Option<(&'static str, Self)> {
        let home = match platform {
            Platform::Android => "com.miui.home",
            Platform::Ios => "com.apple.springboard",
            Platform::Harmony => "com.ohos.launcher",
        };
        Self::start(goal, platform, Some(Self::app_id(platform))).map(|calc| (home, calc))
    }

    pub fn launch(&self) -> Value {
        json!({"type":"action","tool":"phone_launch_app","args":{"app":self.app},
            "reason":"按指令打开计算器，随后核对前台和键盘","requiresConfirmation":false})
    }

    /// Validate the complete goal against the selected or already launched app.
    pub fn start(goal: &str, platform: Platform, launched: Option<&str>) -> Option<Self> {
        let app = Self::app_id(platform);
        let goal = goal.trim().trim_end_matches(['。', '.']).to_ascii_lowercase();
        let body = match launched {
            Some(bundle) if bundle == app => goal
                .strip_prefix("打开计算器，清零，计算")
                .or_else(|| goal.strip_prefix("open calculator, clear it, calculate "))?,
            Some(_) => return None,
            None => goal
                .strip_prefix("在计算器中清零并计算")
                .or_else(|| goal.strip_prefix("in calculator, clear it and calculate "))?,
        };
        let suffix = body
            .strip_suffix("，验证结果并返回桌面")
            .or_else(|| body.strip_suffix(", verify the answer, and return home"));
        let expression = suffix.unwrap_or(body).trim().replace(['×', 'x'], "*");
        let (a, b) = expression.split_once('*')?;
        let number = |s: &str| {
            let s = s.trim();
            if !(1..=3).contains(&s.len()) || s.starts_with('0') || !s.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            s.parse::<u32>().ok()
        };
        let (a, b) = (number(a)?, number(b)?);
        Some(Self {
            app,
            expression: format!("{a}*{b}"),
            result: (a * b).to_string(),
            home: suffix.is_some(),
            index: 0,
            baseline: None,
            result_rows: None,
        })
    }
    pub fn final_read(&self) -> bool {
        self.index == self.expression.len() + 2
    }
    /// Only the post-equals read may use the full-width display band.
    pub fn result_rows(&self) -> Option<u32> {
        self.result_rows.filter(|_| self.final_read())
    }
    pub fn preview(&self) -> bool {
        self.app == "com.miui.calculator"
            && self.index > 0
            && !self.final_read()
            && self.baseline.as_ref().is_some_and(|b| b.preview().is_some())
    }
    pub fn advance(&mut self) {
        self.index += 1;
    }
    /// Only fixed stage names may reach the diagnostic log. Never include a
    /// device identifier, window, coordinate, native text or recognized value.
    pub fn propose(&mut self, obs: &Observation, proof: Option<&AppProof>) -> Result<Value, &'static str> {
        let proof = proof.ok_or("foreground_missing")?;
        if !proof.matched {
            return Err("foreground_mismatch");
        }
        if !obs.value["elementsError"].is_null() || obs.value["elementsText"].as_str().is_none_or(str::is_empty) {
            return Err("tree");
        }
        let (context, evidence) = proof.calculator.as_ref().ok_or("panel_missing")?;
        let current = panel(evidence.keys.clone(), std::iter::once(evidence.display.clone())).ok_or("panel_invalid")?;
        let map = &obs.value["coordinateMapping"];
        let image = obs.value["imageBase64"].as_str().ok_or("image")?;
        let (w, h) = crate::ocr::image_dimensions(image, obs.jpeg.as_deref()).map_err(|_| "image")?;
        let width = f64::from(w) * map["scaleX"].as_f64().ok_or("mapping")?;
        let scale = map["scaleY"].as_f64().ok_or("mapping")?;
        let height = f64::from(h) * scale;
        if map["offsetX"].as_f64() != Some(0.)
            || map["offsetY"].as_f64() != Some(0.)
            || !width.is_finite()
            || !height.is_finite()
        {
            return Err("mapping");
        }
        if !valid_grid(&current.keys, &current.display, width, height) {
            return Err("grid");
        }
        // AC may become C after the first digit. The remaining 12 controls
        // must retain their exact labels, types, sizes and positions.
        let keys = &current.keys[..12];
        if let Some(original) = &self.baseline {
            if *context != original.context {
                return Err("context_changed");
            }
            if keys != original.keys.as_slice() {
                return Err("keys_changed");
            }
            if obs.value["geometry"] != original.geometry || !original.matches_image((w, h), map, self.preview()) {
                return Err("geometry_changed");
            }
        } else {
            // Keep the first row (including AC) as the upper keyboard edge,
            // even if AC later changes to C and disappears from the panel.
            let keyboard = current.keys.iter().map(|e| e.y).reduce(f64::min).ok_or("grid")?;
            let rows = (keyboard / scale).floor() as u32;
            self.result_rows = (rows >= 64 && rows <= h / 2).then_some(rows);
            self.baseline = Some(Baseline {
                keys: keys.to_vec(),
                context: *context,
                geometry: obs.value["geometry"].clone(),
                raster: (w, h),
                mapping: map.clone(),
            });
        }
        // Preview screenshots may be scaled. Compare in the original phone
        // coordinates, never in preview pixels. Disable the hint permanently
        // if the readout approaches the cut before equals.
        if !self.final_read()
            && let Some(rows) = self.result_rows
        {
            let scale = self.baseline.as_ref().ok_or("baseline")?.mapping["scaleY"].as_f64().ok_or("mapping")?;
            if !covers_display(&current.display, rows, scale) {
                self.result_rows = None;
            }
        }
        let shown = normalize(&current.display.label).ok_or("display_format")?;
        let symbol = if self.index == 0 {
            'A'
        } else if self.final_read() {
            if shown != self.result {
                return Err("result_mismatch");
            }
            if !verified_result(obs, &current.display, &self.result, h, self.result_rows()) {
                return Err("result_ocr");
            }
            let message = format!("{} = {}", self.expression.replace('*', " × "), self.result);
            return Ok(if self.home {
                json!({"type":"action","tool":"phone_press_button","args":{"button":"home"},"reason":format!("已核对 {message}，返回桌面"),"requiresConfirmation":false})
            } else {
                json!({"type":"done","message":message})
            });
        } else {
            let n = self.index - 1;
            let expected = if n == 0 { "0" } else { self.expression.get(..n).ok_or("sequence")? };
            if shown != expected {
                return Err("prefix_mismatch");
            }
            self.expression.as_bytes().get(n).copied().map(char::from).unwrap_or('=')
        };
        let target = current.keys.iter().find(|k| key(&k.label) == Some(symbol)).ok_or("key_missing")?;
        let (x, y) = target.center();
        Ok(json!({"type":"action","tool":"phone_tap","args":{"x":x.round() as i64,"y":y.round() as i64},
            "reason":format!("计算器按键 {}",target.label),"requiresConfirmation":false}))
    }
}

fn normalize(label: &str) -> Option<String> {
    let label = label.trim();
    let value = label.strip_prefix('=').unwrap_or(label).trim().replace('×', "*");
    if value.contains(',') {
        let (left, right) = value.split_once(',')?;
        if !(1..=3).contains(&left.len())
            || right.len() != 3
            || !left.bytes().chain(right.bytes()).all(|c| c.is_ascii_digit())
        {
            return None;
        }
        return Some(format!("{left}{right}"));
    }
    let value = if let Some((a, b)) = value.split_once('*') { format!("{}*{}", a.trim(), b.trim()) } else { value };
    (!value.is_empty() && value.bytes().all(|c| c.is_ascii_digit() || c == b'*')).then_some(value)
}

fn valid_grid(keys: &[ElementData], display: &ElementData, w: f64, h: f64) -> bool {
    let fits = |e: &ElementData| {
        e.x >= 0.
            && e.y >= 0.
            && e.width >= 8.
            && e.height >= 8.
            && e.x + e.width <= w + 0.5
            && e.y + e.height <= h + 0.5
    };
    if !fits(display) || !matches!(display.kind.as_str(), "StaticText" | "Text" | "TextView") {
        return false;
    }
    for (i, e) in keys.iter().enumerate() {
        if !fits(e)
            || !matches!(e.kind.as_str(), "Button" | "TextView" | "Text")
            || keys[..i]
                .iter()
                .any(|k| e.x < k.x + k.width && k.x < e.x + e.width && e.y < k.y + k.height && k.y < e.y + e.height)
        {
            return false;
        }
    }
    // Sorted by symbol: multiply, 0..9, equals, optional AC.
    let digit = |n: usize| keys[1 + n].center();
    for n in 1..=9 {
        let (x, y) = digit(n);
        if n % 3 != 0 && (digit(n + 1).0 <= x || (digit(n + 1).1 - y).abs() > keys[1 + n].height * 0.25) {
            return false;
        }
        if n > 3 && (digit(n - 3).1 <= y || (digit(n - 3).0 - x).abs() > keys[1 + n].width * 0.25) {
            return false;
        }
    }
    digit(0).1 > digit(1).1 && keys[0].center().0 > digit(9).0 && keys[11].center().0 > digit(3).0
}

fn covers_display(display: &ElementData, rows: u32, scale: f64) -> bool {
    scale.is_finite()
        && scale > 0.
        && display.y + display.height + (display.height * 0.2).max(12. * scale) <= f64::from(rows) * scale
}

fn verified_result(
    obs: &Observation,
    display: &ElementData,
    expected: &str,
    full_height: u32,
    requested: Option<u32>,
) -> bool {
    let Some(Ok(ocr)) = &obs.ocr else { return false };
    let Some(lines) = ocr["lines"].as_array() else { return false };
    // The final panel can move while OCR is in flight. Never accept a
    // partial readout or a detection touching the artificial lower edge.
    let Some(height) = ocr["height"].as_u64().and_then(|h| u32::try_from(h).ok()) else { return false };
    let cut = if height == full_height {
        None
    } else {
        let Some(scale) = obs.value["coordinateMapping"]["scaleY"].as_f64() else { return false };
        if requested != Some(height) || height >= full_height || !covers_display(display, height, scale) {
            return false;
        }
        Some((f64::from(height) - 2.) * scale)
    };
    if ocr["truncated"] != false || ocr["coordinateSpace"] != "phonePoints" {
        return false;
    }
    let mut matched = false;
    for line in lines {
        let Ok(points) = serde_json::from_value::<[[f64; 2]; 4]>(line["phonePolygon"].clone()) else { return false };
        let x = points.iter().map(|p| p[0]).sum::<f64>() / 4.;
        let y = points.iter().map(|p| p[1]).sum::<f64>() / 4.;
        if x > display.x && x < display.x + display.width && y > display.y && y < display.y + display.height {
            let mut winding = 0.;
            for i in 0..4 {
                let [ax, ay] = points[i];
                let [bx, by] = points[(i + 1) % 4];
                let cross = (bx - ax) * (y - ay) - (by - ay) * (x - ax);
                if !cross.is_finite() || cross == 0. || cross * winding < 0. {
                    return false;
                }
                winding = cross.signum();
            }
            if matched
                || cut.is_some_and(|edge| points.iter().any(|p| p[1] >= edge))
                || !line["confidence"].as_f64().is_some_and(|c| (0.9..=1.).contains(&c))
                || line["text"].as_str().and_then(normalize).as_deref() != Some(expected)
            {
                return false;
            }
            matched = true;
        }
    }
    matched
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_explicit_clear_and_integer_multiplication_can_start_a_local_plan() {
        let goal = "打开计算器，清零，计算 123×456，验证结果并返回桌面";
        for (platform, app) in [
            (Platform::Android, "com.miui.calculator"),
            (Platform::Ios, "com.apple.calculator"),
            (Platform::Harmony, "com.huawei.hmos.calculator"),
        ] {
            let calc = Calculation::start(goal, platform, Some(app)).unwrap();
            assert!(calc.home);
            assert_eq!(calc.result, "56088");
            assert!(Calculation::start(goal, platform, Some("com.example.calculator")).is_none());
            assert!(Calculation::start(goal, platform, None).is_none());
            let calc = Calculation::start("In Calculator, clear it and calculate 12 x 34.", platform, None).unwrap();
            assert!(!calc.home);
            assert_eq!(calc.result, "408");
        }
        for bad in [
            "不要在计算器中清零并计算 1×2",
            "在计算器中计算 1×2",
            "在计算器中清零并计算 001×2",
            "在计算器中清零并计算 1234×2",
            "在计算器中清零并计算 1×2 并发送",
            "在计算器中清零并计算 1×2×3",
            "在计算器中清零并计算 1.2×3",
        ] {
            assert!(Calculation::start(bad, Platform::Android, None).is_none());
        }
    }
    #[test]
    fn calculator_launch_requires_the_complete_goal_and_platform_launcher() {
        for (platform, home, app) in [
            (Platform::Android, "com.miui.home", "com.miui.calculator"),
            (Platform::Ios, "com.apple.springboard", "com.apple.calculator"),
            (Platform::Harmony, "com.ohos.launcher", "com.huawei.hmos.calculator"),
        ] {
            let goal = "Open calculator, clear it, calculate 12 × 34, verify the answer, and return home";
            let (launcher, calc) = Calculation::from_home(goal, platform).unwrap();
            assert_eq!(launcher, home);
            assert_eq!(calc.launch()["args"], json!({"app":app}));
            assert_eq!(calc.index, 0);
            assert!(calc.baseline.is_none());
            for other in [
                "在计算器中清零并计算 2×3",
                "打开计算器，清零，计算 2×3 并发送",
                "打开计算器，清零，计算 1×2×3",
                "Open calculator, clear it, calculate 02 × 3",
                "Do not open calculator, clear it, calculate 12 × 34",
            ] {
                assert!(Calculation::from_home(other, platform).is_none());
            }
        }
    }
    #[test]
    fn calculator_preview_is_bounded_by_the_first_full_view_and_never_used_for_the_result() {
        let mut calc = Calculation::start("在计算器中清零并计算 2×3", Platform::Android, None).unwrap();
        let full = json!({"offsetX":0.,"offsetY":0.,"scaleX":1.,"scaleY":1.});
        let baseline =
            Baseline { keys: vec![], context: 7, geometry: Value::Null, raster: (1280, 853), mapping: full.clone() };
        let small = json!({"offsetX":0.,"offsetY":0.,"scaleX":4.,"scaleY":853./214.});
        assert!(baseline.matches_image((1280, 853), &full, true));
        assert!(baseline.matches_image((320, 214), &small, true));
        assert!(!baseline.matches_image((320, 214), &small, false));
        assert!(!baseline.matches_image((320, 213), &small, true));
        for (field, value) in [("scaleY", 4.), ("scaleX", 4.000001), ("offsetX", 1.)] {
            let mut wrong = small.clone();
            wrong[field] = json!(value);
            assert!(!baseline.matches_image((320, 214), &wrong, true));
        }
        calc.baseline = Some(baseline);
        assert!(!calc.preview());
        for _ in 0..4 {
            calc.advance();
            assert!(calc.preview());
        }
        calc.advance();
        assert!(calc.final_read());
        assert!(!calc.preview());
    }

    #[test]
    fn calculator_band_must_cover_the_current_display_with_room_below_the_digits() {
        let mut display =
            ElementData { kind: "Text".into(), label: "42".into(), x: 5., y: 20., width: 130., height: 40. };
        let mut obs = Observation::from_value(json!({"coordinateMapping":{"scaleY":0.5}}));
        let check = |height, bottom| {
            Ok(json!({"coordinateSpace":"phonePoints", "height":height,"truncated":false,
            "lines":[{"text":"42","confidence":0.98,"phonePolygon":[[10,22],[60,22],[60,bottom],[10,bottom]]}]}))
        };
        obs.ocr = Some(check(150, 56));
        assert!(verified_result(&obs, &display, "42", 700, Some(150)));
        assert!(!verified_result(&obs, &display, "42", 700, None));
        assert!(!verified_result(&obs, &display, "42", 700, Some(149)));
        obs.ocr = Some(check(150, 74));
        assert!(!verified_result(&obs, &display, "42", 700, Some(150)), "edge-clipped detection");
        obs.ocr = Some(check(150, 56));
        display.height = 54.;
        assert!(!verified_result(&obs, &display, "42", 700, Some(150)), "display grew during OCR");
        obs.ocr = Some(check(700, 56));
        assert!(verified_result(&obs, &display, "42", 700, Some(150)), "full worker reply");
    }

    #[test]
    fn calculator_result_needs_unique_confident_ocr_inside_the_display() {
        let display =
            ElementData { kind: "Text".into(), label: "56088".into(), x: 10., y: 20., width: 300., height: 80. };
        let good = json!({"text":"= 56,088","confidence":0.97,"phonePolygon":[[20,30],[130,30],[130,68],[20,68]]});
        let check = |lines: Value| {
            let mut obs = Observation::from_value(json!({}));
            obs.ocr = Some(Ok(json!({"coordinateSpace":"phonePoints","height":600,"truncated":false,"lines":lines})));
            verified_result(&obs, &display, "56088", 600, None)
        };
        assert!(check(json!([good])));
        assert!(!check(json!([good, good])));
        for (field, value) in [
            ("text", json!("5608,8")),
            ("text", json!("56.088")),
            ("confidence", json!(0.2)),
            ("phonePolygon", json!([[30, 50], [30, 50], [30, 50], [30, 50]])),
            ("phonePolygon", json!([[20, 110], [130, 110], [130, 140], [20, 140]])),
        ] {
            let mut bad = good.clone();
            bad[field] = value;
            assert!(!check(json!([bad])));
        }
    }
}
