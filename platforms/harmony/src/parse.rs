//! Text parsers for HarmonyOS shell output: `uitest dumpLayout` JSON, `aa dump -l`, `bm dump -n`, JPEG headers.

use anyhow::{Context, Result, anyhow, bail};
use phone_use_protocol::ElementData;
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

/// Node types that take text input: their text is what was typed, not something the app showed.
pub const EDITABLE_TYPES: [&str; 6] = ["TextInput", "TextArea", "Search", "RichEditor", "TextField", "SearchField"];
/// Node types of a popup layer (menu, dialog, popup, sheet): while one shows, a tap outside it only dismisses it.
pub const OVERLAY_TYPES: [&str; 10] = [
    "Menu",
    "MenuWrapper",
    "SelectMenu",
    "Dialog",
    "CustomDialog",
    "AlertDialog",
    "ActionSheet",
    "Popup",
    "Sheet",
    "SheetPage",
];

pub fn is_editable(kind: &str) -> bool {
    EDITABLE_TYPES.iter().any(|t| t.eq_ignore_ascii_case(kind))
}

fn is_overlay(kind: &str) -> bool {
    OVERLAY_TYPES.iter().any(|t| t.eq_ignore_ascii_case(kind))
}

/// One visible node of a `uitest dumpLayout` tree, in native pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutNode {
    pub kind: String,
    /// `text`, else `description`; an empty input shows its `hint`
    pub label: String,
    pub text: String,
    pub value_readable: bool,
    /// ArkUI `.id()` / `key` / accessibility id: what a selector's `id` matches exactly
    pub ids: Vec<String>,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub clickable: bool,
    /// The node or an ancestor is clickable: a tap on it reaches that handler
    pub in_clickable: bool,
    /// Bounds (x, y, width, height) of the innermost clickable ancestor or this node itself.
    pub clickable_area: Option<(f64, f64, f64, f64)>,
    pub focused: bool,
    pub enabled: Option<bool>,
    pub editable: bool,
    /// The node or an ancestor is a popup layer
    pub in_overlay: bool,
}

impl LayoutNode {
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }
    pub fn element(&self) -> ElementData {
        ElementData {
            kind: self.kind.clone(),
            label: self.label.clone(),
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        }
    }
}

/// A parsed `uitest dumpLayout`: the visible nodes in document order.
#[derive(Debug, Clone, Default)]
pub struct Layout {
    pub nodes: Vec<LayoutNode>,
    /// The root's size: the screen in native pixels
    pub screen: Option<(f64, f64)>,
    /// The type of a visible popup layer, if one shows
    pub overlay: Option<String>,
    /// Some node carried a `focused` attribute (this uitest reports focus)
    pub reports_focus: bool,
    /// A web view is on screen (its fields may not appear in the tree)
    pub has_web: bool,
    /// Structural validity of the received JSON tree, not global window coverage.
    pub core_complete: bool,
    pub raw_node_count: usize,
    pub core_windows: Vec<String>,
}

fn attr<'a>(attrs: &'a serde_json::Map<String, Value>, key: &str) -> &'a str {
    attrs.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

fn flag(attrs: &serde_json::Map<String, Value>, key: &str) -> bool {
    match attrs.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s == "true",
        _ => false,
    }
}

impl Layout {
    pub fn parse(root: &Value) -> Layout {
        let mut layout = Layout {
            screen: root
                .get("attributes")
                .and_then(|a| a.get("bounds"))
                .and_then(Value::as_str)
                .and_then(parse_bounds)
                .map(|(x, y, w, h)| (x + w, y + h)),
            ..Layout::default()
        };
        fn complete(node: &Value) -> bool {
            node.get("attributes")
                .and_then(Value::as_object)
                .is_some_and(|a| a.get("bounds").and_then(Value::as_str).and_then(parse_bounds).is_some())
                && node.get("children").is_none_or(|c| c.as_array().is_some_and(|nodes| nodes.iter().all(complete)))
        }
        fn raw_count(node: &Value) -> usize {
            usize::from(node.get("attributes").is_some())
                + node.get("children").and_then(Value::as_array).map_or(0, |a| a.iter().map(raw_count).sum())
        }
        layout.raw_node_count = raw_count(root);
        layout.core_complete = complete(root) && layout.raw_node_count < 5000;
        layout.walk(root, None, false);
        layout.core_windows.sort();
        layout.core_windows.dedup();
        layout
    }

    fn walk(&mut self, node: &Value, clickable_area: Option<(f64, f64, f64, f64)>, in_overlay: bool) {
        let (mut clickable_area, mut in_overlay) = (clickable_area, in_overlay);
        if let Some(attrs) = node.get("attributes").and_then(Value::as_object) {
            let visible = attrs.get("visible").and_then(Value::as_str) != Some("false");
            let kind = attr(attrs, "type");
            if attrs.contains_key("hostWindowId") || attrs.contains_key("bundleName") {
                self.core_windows.push(format!("{}:{}", attr(attrs, "hostWindowId"), attr(attrs, "bundleName")));
            }
            self.reports_focus |= attrs.contains_key("focused");
            let bounds = attrs.get("bounds").and_then(Value::as_str).and_then(parse_bounds);
            if visible && let Some((x, y, width, height)) = bounds {
                if is_overlay(kind) {
                    in_overlay = true;
                    self.overlay.get_or_insert_with(|| kind.to_owned());
                }
                self.has_web |= kind.eq_ignore_ascii_case("Web");
                let clickable = flag(attrs, "clickable");
                if clickable {
                    clickable_area = Some((x, y, width, height));
                }
                let text = attrs.get("text").and_then(Value::as_str).unwrap_or("");
                let editable = is_editable(kind);
                let label = [text, attr(attrs, "description")]
                    .into_iter()
                    .chain(editable.then(|| attr(attrs, "hint")))
                    .find(|s| !s.is_empty())
                    .unwrap_or("");
                let ids = ["id", "key", "accessibilityId"]
                    .iter()
                    .map(|k| attr(attrs, k))
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
                    .collect();
                self.nodes.push(LayoutNode {
                    kind: if kind.is_empty() { "Component".into() } else { kind.to_owned() },
                    label: label.to_owned(),
                    text: text.to_owned(),
                    value_readable: attrs.get("text").is_some_and(Value::is_string)
                        && !flag(attrs, "truncated")
                        && !text.ends_with('…'),
                    ids,
                    x,
                    y,
                    width,
                    height,
                    clickable,
                    in_clickable: clickable_area.is_some(),
                    clickable_area,
                    focused: flag(attrs, "focused"),
                    enabled: attrs.get("enabled").and_then(|v| match v {
                        Value::Bool(v) => Some(*v),
                        Value::String(v) if v == "true" => Some(true),
                        Value::String(v) if v == "false" => Some(false),
                        _ => None,
                    }),
                    editable,
                    in_overlay,
                });
            }
        }
        if let Some(children) = node.get("children").and_then(Value::as_array) {
            for child in children {
                self.walk(child, clickable_area, in_overlay);
            }
        }
    }

    /// The labelled nodes (and empty inputs), as `list_elements` shows them.
    pub fn labelled(&self) -> impl Iterator<Item = &LayoutNode> {
        self.nodes.iter().filter(|n| !n.label.is_empty())
    }

    /// The input that has the focus.
    pub fn focused_input(&self) -> Option<&LayoutNode> {
        self.nodes.iter().rev().find(|n| n.editable && n.focused)
    }

    /// Where to tap `node` (native pixels). Clickable/editable nodes use their own centre. Labels
    /// inside a clickable area only consider small Image/Icon nodes fully inside that same area.
    /// Other labels may also use nearby clickable nodes, subject to the existing width cap.
    /// Candidates must span the label's centre x, lie above or below without vertical overlap, and
    /// be within 1.5 × max(label height, 24) edge-to-edge. Icons must have positive dimensions at
    /// most 4 × max(label height, 24). The smallest gap wins, preferring clickable candidates on
    /// ties; without a candidate, use the node's own centre.
    pub fn tap_point(&self, node: &LayoutNode) -> (f64, f64) {
        self.tap_target(node).center()
    }

    pub(crate) fn tap_target<'a>(&'a self, node: &'a LayoutNode) -> &'a LayoutNode {
        if node.clickable || node.editable {
            return node;
        }
        let (cx, _) = node.center();
        let height = node.height.max(24.0);
        let reach = height * 1.5;
        let wide = node.width.max(node.height * 4.0) * 2.0;
        self.nodes
            .iter()
            .filter(|n| {
                let kind = n.kind.to_ascii_lowercase();
                let icon = (kind.contains("image") || kind.contains("icon"))
                    && n.width > 0.0
                    && n.height > 0.0
                    && n.width <= height * 4.0
                    && n.height <= height * 4.0;
                let eligible = if node.in_clickable {
                    icon && node.clickable_area.is_some_and(|(x, y, width, height)| {
                        n.x >= x && n.y >= y && n.x + n.width <= x + width && n.y + n.height <= y + height
                    })
                } else {
                    (n.clickable && n.width <= wide) || icon
                };
                eligible && cx >= n.x && cx <= n.x + n.width
            })
            .filter_map(|n| {
                let gap = if n.y + n.height <= node.y {
                    node.y - (n.y + n.height)
                } else if n.y >= node.y + node.height {
                    n.y - (node.y + node.height)
                } else {
                    return None;
                };
                (gap <= reach).then_some((gap, n))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0).then_with(|| b.1.clickable.cmp(&a.1.clickable)))
            .map_or(node, |(_, n)| n)
    }
}

/// Recursively extract labeled/interactive nodes from `uitest dumpLayout` JSON.
pub fn collect_layout_elements(node: &Value, out: &mut Vec<ElementData>) {
    out.extend(Layout::parse(node).labelled().map(LayoutNode::element));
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
    Ok(parse_launch_candidates(output, bundle_name)?.remove(0))
}

/// Every `(ability, module)` worth trying to start `bundle_name`, best first: the entry module's declared main
/// ability, abilities with the home skill, other modules' main abilities, each module's first ability, then the
/// same abilities without a module (`aa` resolves it). A declared main element can name an ability `aa` doesn't
/// find (the system calculator answers 10104001), so the caller tries them in turn.
pub fn parse_launch_candidates(output: &str, bundle_name: &str) -> Result<Vec<(String, Option<String>)>> {
    let start = output.find('{').ok_or_else(|| anyhow!("Cannot parse bm dump JSON for {bundle_name}"))?;
    // the first JSON value: `bm dump` may print more (a status line, a second module) after it
    let info: Value = serde_json::Deserializer::from_str(&output[start..])
        .into_iter::<Value>()
        .next()
        .ok_or_else(|| anyhow!("Cannot parse bm dump JSON for {bundle_name}"))?
        .context("parse bm dump JSON")?;
    let entry_name = info["entryModuleName"].as_str().or_else(|| info["mainEntry"].as_str());
    let modules = info["hapModuleInfos"].as_array().ok_or_else(|| anyhow!("No hapModuleInfos for {bundle_name}"))?;
    let module_name = |m: &Value| m["moduleName"].as_str().or_else(|| m["name"].as_str()).map(str::to_owned);
    // 1. the declared entry module; 2. moduleType == 1 / "entry"; 3. the rest
    let rank = |m: &Value| {
        if entry_name.is_some() && module_name(m).as_deref() == entry_name {
            0
        } else if m["moduleType"] == 1 || m["moduleType"] == "entry" {
            1
        } else {
            2
        }
    };
    let mut ordered: Vec<&Value> = modules.iter().collect();
    ordered.sort_by_key(|m| rank(m));
    let abilities = |m: &Value| m["abilityInfos"].as_array().cloned().unwrap_or_default();
    let is_home = |ab: &Value| {
        ab["skills"].as_array().is_some_and(|skills| {
            skills.iter().any(|sk| {
                let home_ent = sk["entities"].as_array().is_some_and(|e| e.iter().any(|v| v == "entity.system.home"));
                let home_act = sk["actions"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == "action.system.home" || v == "ohos.want.action.home"));
                home_ent && home_act
            })
        })
    };
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    fn add(out: &mut Vec<(String, Option<String>)>, name: Option<&str>, module: Option<String>) {
        if let Some(name) = name.filter(|s| !s.is_empty()) {
            let candidate = (name.to_owned(), module);
            if !out.contains(&candidate) {
                out.push(candidate);
            }
        }
    }
    for m in &ordered {
        add(&mut out, m["mainElementName"].as_str().or_else(|| m["mainAbility"].as_str()), module_name(m));
    }
    for m in &ordered {
        for ab in abilities(m).iter().filter(|ab| is_home(ab)) {
            add(&mut out, ab["name"].as_str(), module_name(m));
        }
    }
    for m in &ordered {
        add(&mut out, abilities(m).first().and_then(|ab| ab["name"].as_str()), module_name(m));
    }
    let without: Vec<String> = out.iter().map(|(a, _)| a.clone()).collect();
    for ability in without {
        add(&mut out, Some(&ability), None);
    }
    if out.is_empty() {
        bail!("No launchable ability found for {bundle_name}");
    }
    Ok(out)
}
