//! Text parsers for HarmonyOS shell output: `uitest dumpLayout` JSON, `aa dump -l`, `bm dump -n`, JPEG headers.

use anyhow::{Context, Result, anyhow, bail};
use ictl_protocol::ElementData;
use serde_json::Value;

/// Single-quote `s` for the device's `sh`.
pub fn shell_quote(s: &str) -> Result<String> {
    if s.contains('\0') {
        bail!("Invalid NUL character in shell argument");
    }
    Ok(format!("'{}'", s.replace('\'', "'\\''")))
}

/// `(width, height)` from a baseline/progressive JPEG's SOF segment, without decoding it.
pub fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return None;
    }
    let mut i = 2usize;
    while i + 4 <= bytes.len() {
        if bytes[i] != 0xff {
            i += 1;
            continue;
        }
        let marker = bytes[i + 1];
        match marker {
            0xff => {
                i += 1;
                continue;
            }
            0x01 | 0xd0..=0xd8 => {
                i += 2;
                continue;
            }
            0xd9 | 0xda => return None,
            _ => {}
        }
        let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        let is_sof = matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc);
        if is_sof {
            let seg = bytes.get(i + 4..i + 9)?;
            let h = u16::from_be_bytes([seg[1], seg[2]]) as u32;
            let w = u16::from_be_bytes([seg[3], seg[4]]) as u32;
            return (w > 0 && h > 0).then_some((w, h));
        }
        if len < 2 {
            return None;
        }
        i += 2 + len;
    }
    None
}

/// Parse HarmonyOS `bounds` string `"[x1,y1][x2,y2]"` into `(x, y, width, height)`.
pub fn parse_bounds(bounds: &str) -> Option<(f64, f64, f64, f64)> {
    let inner = bounds.trim().strip_prefix('[')?.strip_suffix(']')?;
    let (p1, p2) = inner.split_once("][")?;
    let (x1, y1) = p1.split_once(',')?;
    let (x2, y2) = p2.split_once(',')?;
    let (x1, y1, x2, y2): (f64, f64, f64, f64) =
        (x1.trim().parse().ok()?, y1.trim().parse().ok()?, x2.trim().parse().ok()?, y2.trim().parse().ok()?);
    let (w, h) = (x2 - x1, y2 - y1);
    (w > 0.0 && h > 0.0).then_some((x1, y1, w, h))
}

/// Recursively extract labeled/interactive nodes from `uitest dumpLayout` JSON.
pub fn collect_layout_elements(node: &Value, out: &mut Vec<ElementData>) {
    if let Some(attrs) = node.get("attributes").and_then(Value::as_object) {
        let text = attrs.get("text").and_then(Value::as_str).unwrap_or("").trim();
        let desc = attrs.get("description").and_then(Value::as_str).unwrap_or("").trim();
        let label = if !text.is_empty() { text } else { desc };
        let visible = attrs.get("visible").and_then(Value::as_str) != Some("false");
        if visible
            && !label.is_empty()
            && let Some(bounds) = attrs.get("bounds").and_then(Value::as_str).and_then(parse_bounds)
        {
            let kind = attrs.get("type").and_then(Value::as_str).unwrap_or("Component").to_owned();
            out.push(ElementData {
                kind,
                label: label.to_owned(),
                x: bounds.0,
                y: bounds.1,
                width: bounds.2,
                height: bounds.3,
            });
        }
    }
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for child in children {
            collect_layout_elements(child, out);
        }
    }
}

/// Parse foreground bundle name from `aa dump -l`.
pub fn parse_foreground_bundle(output: &str) -> Option<String> {
    let mut current: Option<String> = None;
    for line in output.lines() {
        let t = line.trim();
        if t.contains("Mission ID") {
            current = None;
        }
        if let Some(rest) = t.strip_prefix("app name [").or_else(|| t.strip_prefix("bundle name ["))
            && let Some(name) = rest.strip_suffix(']')
            && !name.is_empty()
        {
            current = Some(name.to_owned());
        }
        if (t.contains("state #FOREGROUND") || t.to_ascii_lowercase().contains("state #foreground"))
            && let Some(bundle) = current.clone()
        {
            return Some(bundle);
        }
    }
    None
}

/// Resolve the launcher Ability and optional moduleName from `bm dump -n <bundle>`.
pub fn parse_launch_ability(output: &str, bundle_name: &str) -> Result<(String, Option<String>)> {
    let start = output.find('{').ok_or_else(|| anyhow!("Cannot parse bm dump JSON for {bundle_name}"))?;
    // the first JSON value: `bm dump` may print more (a status line, a second module) after it
    let info: Value = serde_json::Deserializer::from_str(&output[start..])
        .into_iter::<Value>()
        .next()
        .ok_or_else(|| anyhow!("Cannot parse bm dump JSON for {bundle_name}"))?
        .context("parse bm dump JSON")?;
    let entry_name = info["entryModuleName"].as_str().or_else(|| info["mainEntry"].as_str());
    let modules = info["hapModuleInfos"].as_array().ok_or_else(|| anyhow!("No hapModuleInfos for {bundle_name}"))?;

    let pick_from_module = |m: &Value| -> Option<(String, Option<String>)> {
        let mod_name = m["moduleName"].as_str().or_else(|| m["name"].as_str()).map(str::to_owned);
        let declared = m["mainElementName"].as_str().or_else(|| m["mainAbility"].as_str()).filter(|s| !s.is_empty());
        if let Some(a) = declared {
            return Some((a.to_owned(), mod_name));
        }
        if let Some(abilities) = m["abilityInfos"].as_array() {
            for ab in abilities {
                let is_home = ab["skills"].as_array().is_some_and(|skills| {
                    skills.iter().any(|sk| {
                        let home_ent =
                            sk["entities"].as_array().is_some_and(|e| e.iter().any(|v| v == "entity.system.home"));
                        let home_act = sk["actions"].as_array().is_some_and(|a| {
                            a.iter().any(|v| v == "action.system.home" || v == "ohos.want.action.home")
                        });
                        home_ent && home_act
                    })
                });
                if is_home && let Some(name) = ab["name"].as_str().filter(|s| !s.is_empty()) {
                    return Some((name.to_owned(), mod_name));
                }
            }
            if let Some(name) = abilities.first().and_then(|ab| ab["name"].as_str()).filter(|s| !s.is_empty()) {
                return Some((name.to_owned(), mod_name));
            }
        }
        None
    };

    // 1. Prefer declared entry module; 2. moduleType == 1 / "entry"; 3. any module.
    if let Some(en) = entry_name
        && let Some(found) = modules
            .iter()
            .find(|m| m["moduleName"].as_str() == Some(en) || m["name"].as_str() == Some(en))
            .and_then(pick_from_module)
    {
        return Ok(found);
    }
    if let Some(found) =
        modules.iter().find(|m| m["moduleType"] == 1 || m["moduleType"] == "entry").and_then(pick_from_module)
    {
        return Ok(found);
    }
    modules.iter().find_map(pick_from_module).ok_or_else(|| anyhow!("No launchable ability found for {bundle_name}"))
}
