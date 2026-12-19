//! Hand-written parsers for Android shell/uiautomator output.
//!
//! These replace the former `regex` patterns (kept in the doc comments) so the
//! browser bundle does not carry a regex engine. They are target independent
//! and unit tested natively.

/// Regex `\w` (Unicode word character), close enough for identifiers in ADB output.
fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Decode `(?i)&(#x[0-9a-f]+|#\d+|amp|lt|gt|quot|apos);`. Named entities only
/// decode in lower case; invalid or NUL numeric references are dropped.
pub fn decode_xml(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        match entity(tail) {
            Some((len, replacement)) => {
                out.push_str(&replacement);
                rest = &tail[len..];
            }
            None => {
                out.push('&');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}
/// Parse one entity body after `&`; returns the consumed length (including `;`).
fn entity(tail: &str) -> Option<(usize, String)> {
    let end = tail.find(';')?;
    let key = &tail[..end];
    let replacement = if let Some(hex) = key.strip_prefix("#x").or_else(|| key.strip_prefix("#X")) {
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        numeric(u32::from_str_radix(hex, 16).ok())
    } else if let Some(dec) = key.strip_prefix('#') {
        if dec.is_empty() || !dec.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        numeric(dec.parse::<u32>().ok())
    } else {
        match key {
            "amp" => "&".into(),
            "lt" => "<".into(),
            "gt" => ">".into(),
            "quot" => "\"".into(),
            "apos" => "'".into(),
            // Upper/mixed-case names were matched but left unchanged.
            _ if ["amp", "lt", "gt", "quot", "apos"].iter().any(|n| n.eq_ignore_ascii_case(key)) => {
                format!("&{key};")
            }
            _ => return None,
        }
    };
    Some((end + 1, replacement))
}
fn numeric(code: Option<u32>) -> String {
    code.and_then(char::from_u32).filter(|c| *c != '\0').map(String::from).unwrap_or_default()
}

/// Attribute bodies of `<node\s+([^<>]*)/?\s*>` elements, in document order.
pub fn node_bodies(xml: &str) -> impl Iterator<Item = &str> {
    let mut rest = xml;
    std::iter::from_fn(move || {
        loop {
            let at = rest.find("<node")?;
            let after = &rest[at + 5..];
            let body = after.trim_start();
            if body.len() == after.len() {
                // `\s+` requires at least one whitespace character.
                rest = after;
                continue;
            }
            match body.find(['<', '>']) {
                Some(end) if body.as_bytes()[end] == b'>' => {
                    rest = &body[end + 1..];
                    return Some(&body[..end]);
                }
                _ => rest = after,
            }
        }
    })
}

/// `([\w:-]+)="([^"]*)"` matches within one node body, as `(name, raw value)`.
pub fn attributes(body: &str) -> Vec<(&str, &str)> {
    let name_char = |c: char| word(c) || c == ':' || c == '-';
    let mut found = Vec::new();
    let mut index = 0;
    while index < body.len() {
        let rest = &body[index..];
        let Some(c) = rest.chars().next() else { break };
        if !name_char(c) {
            index += c.len_utf8();
            continue;
        }
        let name_len = rest.find(|c: char| !name_char(c)).unwrap_or(rest.len());
        let name = &rest[..name_len];
        let after = &rest[name_len..];
        if let Some(value) = after.strip_prefix("=\"")
            && let Some(close) = value.find('"')
        {
            found.push((name, &value[..close]));
            index += name_len + 2 + close + 1;
        } else {
            // Any suffix of this name run fails the same way.
            index += name_len;
        }
    }
    found
}

/// `^\[(\d+),(\d+)\]\[(\d+),(\d+)\]$`
pub fn bounds(value: &str) -> Option<[f64; 4]> {
    let inner = value.strip_prefix('[')?.strip_suffix(']')?;
    let (first, second) = inner.split_once("][")?;
    let pair = |s: &str| -> Option<(f64, f64)> {
        let (a, b) = s.split_once(',')?;
        Some((digits(a)?, digits(b)?))
    };
    let ((x, y), (right, bottom)) = (pair(first)?, pair(second)?);
    Some([x, y, right, bottom])
}
fn digits(s: &str) -> Option<f64> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().unwrap_or(0.0))
}
/// Leading ASCII digits of `s` (at least one).
fn leading_number(s: &str) -> Option<(&str, &str)> {
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    (end > 0).then(|| s.split_at(end))
}

/// Viewport of display 0 from `dumpsys input`: `(width, height, orientation)`.
pub fn input_viewport(input: &str) -> Option<(u32, u32, u32)> {
    let line = input.lines().find(|s| {
        s.contains("Viewport") && display_zero(s) && s.contains("logicalFrame") && !s.contains("valid=false")
    })?;
    let (width, height) = logical_frame(line)?;
    let orientation = line
        .match_indices("orientation=")
        .find_map(|(at, key)| leading_number(&line[at + key.len()..]).map(|(n, _)| n.parse::<u32>().unwrap_or(0)))?;
    Some((width, height, orientation))
}
/// `displayId[=: ]+0\b`
fn display_zero(line: &str) -> bool {
    line.match_indices("displayId").any(|(at, key)| {
        let rest = &line[at + key.len()..];
        let value = rest.trim_start_matches(['=', ':', ' ']);
        value.len() < rest.len() && value.strip_prefix('0').is_some_and(|after| !after.chars().next().is_some_and(word))
    })
}
/// `logicalFrame=\[0,\s*0,\s*(\d+),\s*(\d+)\]`
fn logical_frame(line: &str) -> Option<(u32, u32)> {
    line.match_indices("logicalFrame=[0,").find_map(|(at, key)| {
        let rest = line[at + key.len()..].trim_start().strip_prefix("0,")?.trim_start();
        let (width, rest) = leading_number(rest)?;
        let (height, rest) = leading_number(rest.strip_prefix(',')?.trim_start())?;
        rest.starts_with(']').then(|| (width.parse().unwrap_or(0), height.parse().unwrap_or(0)))
    })
}

/// `^[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z0-9_]+)+$`
pub fn package_id(app: &str) -> bool {
    let mut parts = app.split('.');
    let first = parts.next().unwrap_or_default();
    let segment = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    first.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && segment(first)
        && app.contains('.')
        && parts.all(segment)
}
/// `^[\w.$]+/[\w.$]+$`
pub fn component(value: &str) -> bool {
    let part = |s: &str| !s.is_empty() && s.chars().all(|c| word(c) || c == '.' || c == '$');
    value.split_once('/').is_some_and(|(a, b)| part(a) && part(b))
}
/// `^[\w.]+$`
pub fn loose_package(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|c| word(c) || c == '.')
}

/// Require one actual focused window. A resumed activity can be covered by a dialog.
pub fn focused_window(output: &str) -> Option<&str> {
    let mut display = None;
    let mut window = None;
    let mut pending = false;
    for line in output.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix("Display:") {
            if pending || (display.is_none() && window.is_some()) {
                return None;
            }
            display = Some(header.trim().strip_prefix("mDisplayId=")?.split_whitespace().next()?.parse::<u32>().ok()?);
            pending = true;
            continue;
        }
        let Some((field, value)) = line.split_once('=') else { continue };
        if field.trim() != "mCurrentFocus" {
            continue;
        }
        if display.is_some() && !pending {
            return None;
        }
        pending = false;
        if display.is_some_and(|id| id != 0) {
            if value.trim() != "null" {
                return None;
            }
            continue;
        }
        if window.is_some() || foreground_package(line).is_none() {
            return None;
        }
        window = Some(line);
    }
    if pending { None } else { window }
}

/// Foreground package from `dumpsys window` or `dumpsys activity activities`.
/// Match exact field names: HyperOS also prints `mCurrentFocusedWindow`, without a component.
pub fn foreground_package(output: &str) -> Option<&str> {
    for (field, record) in
        [("mCurrentFocus", "Window{"), ("mFocusedApp", "ActivityRecord{"), ("topResumedActivity", "ActivityRecord{")]
    {
        if let Some(package) = output.lines().find_map(|line| {
            let (name, value) = line.trim().split_once('=')?;
            if name.trim() != field {
                return None;
            }
            let value = value.trim().strip_prefix(record)?.split('}').next()?;
            value.split_whitespace().find(|token| component(token))?.split_once('/').map(|(package, _)| package)
        }) {
            return Some(package);
        }
    }
    None
}
/// `(?i)Error:|Exception`
pub fn reports_error(output: &str) -> bool {
    let lower = output.to_lowercase();
    lower.contains("error:") || lower.contains("exception")
}

/// Only explicit CLI incompatibility retires multi-window support. Read/idle failures are transient.
pub(crate) fn windows_dump_unsupported(output: &str) -> bool {
    // Inspect diagnostics, never text/labels inside the returned UI.
    let diagnostics = output.split('<').next().unwrap_or_default();
    let lower = diagnostics.to_ascii_lowercase();
    if lower.contains("usage:")
        || [
            "unknown option",
            "unknown argument",
            "unknown flag",
            "unrecognized option",
            "invalid option",
            "invalid argument",
            "invalid flag",
        ]
        .iter()
        .any(|error| lower.contains(error))
    {
        return true;
    }
    // Some older binaries silently ignore --windows and return a successful plain hierarchy.
    !output.contains("<displays") && !reports_error(diagnostics) && sections(output, "hierarchy").next().is_some()
}

/// `value` as one single-quoted `sh` word
pub fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Width and height of a PNG (from its header) or a JPEG (from its first start-of-frame marker)
pub fn image_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") && &bytes[12..16] == b"IHDR" {
        let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        return (w > 0 && h > 0).then_some((w, h));
    }
    if !bytes.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut i = 2;
    while i + 9 < bytes.len() {
        if bytes[i] != 0xff {
            i += 1;
            continue;
        }
        let marker = bytes[i + 1];
        if matches!(marker, 0xd8 | 0x01 | 0xd0..=0xd7 | 0xff) {
            i += if marker == 0xff { 1 } else { 2 };
            continue;
        }
        let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        if matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
            return (w > 0 && h > 0).then_some((w, h));
        }
        i += 2 + len;
    }
    None
}

/// One element of a `uiautomator dump`, in the display's pixels
#[derive(Clone, PartialEq)]
pub struct UiNode {
    pub text: String,
    pub desc: String,
    /// `resource-id` (`com.app:id/name`)
    pub id: String,
    /// The class's last part (`Button` for `android.widget.Button`)
    pub kind: String,
    /// Full platform class; retained before the short kind projection.
    pub raw_type: String,
    pub x: f64,
    pub y: f64,
    pub right: f64,
    pub bottom: f64,
    pub enabled: bool,
    pub enabled_known: bool,
    pub clickable: bool,
    /// Takes focus (a text field, empty ones included)
    pub focusable: bool,
    pub focused: Option<bool>,
    pub password: Option<bool>,
    /// False for missing values, local truncation and explicit upstream truncation markers.
    pub text_complete: bool,
    pub identity_complete: bool,
    pub explicitly_editable: bool,
    pub package: String,
    /// Explicit multi-window ID, when supplied by uiautomator.
    pub window: Option<String>,
    /// Stable provenance for cross-snapshot comparisons; uiautomator's window ID may change on every dump.
    pub window_key: Option<String>,
}

impl std::fmt::Debug for UiNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiNode")
            .field("focused", &self.focused)
            .field("password", &self.password)
            .field("text_complete", &self.text_complete)
            .finish_non_exhaustive()
    }
}
impl UiNode {
    /// What an agent calls it: its text, else its description, else its id's name
    pub fn label(&self) -> &str {
        if !self.text.trim().is_empty() {
            &self.text
        } else if !self.desc.trim().is_empty() {
            &self.desc
        } else {
            self.id.rsplit_once(":id/").map_or(self.id.as_str(), |(_, name)| name)
        }
    }
}

/// Stronger evidence than an ordinary element listing. A plain hierarchy
/// doesn't describe other windows, so it cannot prove this shortcut safe.
pub(crate) fn navigation_row<'a>(xml: &str, nodes: &'a [UiNode], label: &str) -> Option<&'a UiNode> {
    let (_, displays) = sections(xml, "displays").next()?;
    let (_, display) = sections(displays, "display").find(|(d, _)| attribute(d, "id") == Some("0"))?;
    let mut matching = nodes.iter().filter(|n| n.label().eq_ignore_ascii_case(label));
    let row = matching.next()?;
    if matching.next().is_some()
        || row.package != "com.android.settings"
        || !row.enabled_known
        || !row.enabled
        || !row.text_complete
        || row.editable()
        || row.password == Some(true)
        || !matches!(row.kind.as_str(), "Button" | "TextView")
        || !row.text.eq_ignore_ascii_case(label)
    {
        return None;
    }
    let (x, y) = ((row.x + row.right) / 2., (row.y + row.bottom) / 2.);
    let mut app = false;
    for (attrs, _) in sections(display, "window") {
        let [l, t, r, b] = bounds(attribute(attrs, "bounds")?)?;
        if x >= l && x < r && y >= t && y < b {
            if app || attribute(attrs, "type") != Some("TYPE_APPLICATION") {
                return None;
            }
            app = true;
        }
    }
    let mut controls = nodes.iter().filter(|n| n.clickable && x >= n.x && x < n.right && y >= n.y && y < n.bottom);
    let control = controls.next()?;
    (app && controls.next().is_none()
        && control.window_key == row.window_key
        && control.package == row.package
        && control.enabled_known
        && control.enabled
        && !control.editable()
        && matches!(
            control.kind.as_str(),
            "Button" | "TextView" | "LinearLayout" | "RelativeLayout" | "FrameLayout" | "ViewGroup"
        ))
    .then_some(row)
}

/// Require every calculator key to be the only clickable control at its
/// centre, in one application window on the primary display.
pub(crate) fn calculator_panel(
    xml: &str,
    nodes: &[UiNode],
    map: impl Fn(&UiNode) -> phone_use_protocol::ElementData,
) -> Option<phone_use_protocol::CalculatorPanel> {
    use phone_use_execution::calculator;
    let (_, displays) = sections(xml, "displays").next()?;
    let (_, display) = sections(displays, "display").find(|(a, _)| attribute(a, "id") == Some("0"))?;
    let windows: Vec<_> = sections(display, "window")
        .map(|(a, _)| Some((attribute(a, "type")?, bounds(attribute(a, "bounds")?)?)))
        .collect::<Option<_>>()?;
    if windows.iter().filter(|(kind, _)| *kind == "TYPE_APPLICATION").count() != 1 {
        return None;
    }
    let mut keys = Vec::new();
    let mut fields = Vec::new();
    for n in nodes.iter().filter(|n| n.package == "com.miui.calculator") {
        if n.password == Some(true) || n.editable() || n.kind == "WebView" {
            return None;
        }
        if !n.text_complete || n.text.is_empty() && n.desc.is_empty() {
            continue;
        }
        let (x, y) = ((n.x + n.right) / 2., (n.y + n.bottom) / 2.);
        let is_key = n.clickable && calculator::key(n.label()).is_some();
        if !is_key && (n.clickable || n.kind != "TextView" || n.text.is_empty()) {
            continue;
        }
        let mut covering = windows.iter().filter(|(_, [l, t, r, b])| x >= *l && x < *r && y >= *t && y < *b);
        if covering.next()?.0 != "TYPE_APPLICATION" || covering.next().is_some() {
            return None;
        }
        if is_key {
            if !n.enabled_known
                || !n.enabled
                || !matches!(n.kind.as_str(), "Button" | "TextView")
                || nodes.iter().filter(|v| v.clickable && x >= v.x && x < v.right && y >= v.y && y < v.bottom).count()
                    != 1
            {
                return None;
            }
            keys.push(map(n));
        } else {
            fields.push(map(n));
        }
    }
    calculator::panel(keys, fields.into_iter())
}

/// A dump's visible nodes and the screen size it was taken at
pub type UiDump = (Vec<UiNode>, Option<(f64, f64)>);

/// The visible nodes of a `uiautomator dump` (at most 5000). Plain dumps use the first node's bounds as the
/// screen size; multi-window dumps need the actual display geometry, since each root covers only its window.
/// Multi-window nodes are from display 0, topmost first, with occluded lower-window nodes removed.
pub fn ui_nodes(xml: &str) -> Option<UiDump> {
    if let Some((_, displays)) = sections(xml, "displays").next() {
        let (_, display) = sections(displays, "display").find(|(body, _)| attribute(body, "id") == Some("0"))?;
        let mut windows: Vec<_> = sections(display, "window")
            .map(|(body, content)| {
                let layer = attribute(body, "layer").and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
                let kind = attribute(body, "type").unwrap_or_default();
                let area = attribute(body, "bounds").and_then(bounds);
                let title = attribute(body, "title").map(decode_xml).unwrap_or_default();
                let window_key = format!("{kind:?}:{title:?}:{layer}:{area:?}");
                (layer, kind, area, content, attribute(body, "id"), window_key)
            })
            .collect();
        windows.sort_by_key(|window| std::cmp::Reverse(window.0));
        let mut nodes = Vec::new();
        let mut occluders: Vec<(i32, [f64; 4])> = Vec::new();
        for (layer, kind, area, content, window_id, window_key) in windows {
            let mut window_nodes = node_bodies(content).filter_map(ui_node).peekable();
            let has_content = window_nodes.peek().is_some();
            for mut node in window_nodes {
                node.window = window_id.map(decode_xml);
                node.window_key = Some(window_key.clone());
                let cx = (node.x + node.right) / 2.0;
                let cy = (node.y + node.bottom) / 2.0;
                // System bars stay available even when an application window overlaps their bounds.
                if kind != "TYPE_SYSTEM"
                    && occluders.iter().any(|&(higher, [x, y, right, bottom])| {
                        higher > layer && cx >= x && cx < right && cy >= y && cy < bottom
                    })
                {
                    continue;
                }
                nodes.push(node);
                if nodes.len() == 5000 {
                    return Some((nodes, None));
                }
            }
            if let Some(area) = area
                && (has_content || kind == "TYPE_APPLICATION" || kind.contains("DIALOG"))
            {
                occluders.push((layer, area));
            }
        }
        return Some((nodes, None));
    }
    hierarchy_nodes(xml)
}

/// Non-nested XML containers, including empty windows (`<window ... />`).
fn sections<'a>(xml: &'a str, tag: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> {
    let mut rest = xml;
    let opening = format!("<{tag}");
    let closing = format!("</{tag}>");
    std::iter::from_fn(move || {
        loop {
            let at = rest.find(&opening)?;
            rest = &rest[at + opening.len()..];
            if !rest.starts_with(|c: char| c.is_whitespace() || c == '>' || c == '/') {
                continue;
            }
            let end = rest.find('>')?;
            let body = &rest[..end];
            rest = &rest[end + 1..];
            if body.trim_end().ends_with('/') {
                return Some((body, ""));
            }
            let end = rest.find(&closing)?;
            let content = &rest[..end];
            rest = &rest[end + closing.len()..];
            return Some((body, content));
        }
    })
}

fn attribute<'a>(body: &'a str, name: &str) -> Option<&'a str> {
    attributes(body).into_iter().find(|(key, _)| *key == name).map(|(_, value)| value)
}

fn hierarchy_nodes(xml: &str) -> Option<UiDump> {
    if !xml.contains("<hierarchy") || !xml.contains("</hierarchy>") {
        return None;
    }
    let screen = node_bodies(xml)
        .find_map(|body| bounds(&decode_xml(attribute(body, "bounds")?)))
        .map(|[_, _, right, bottom]| (right, bottom));
    let nodes = node_bodies(xml).filter_map(ui_node).take(5000).collect();
    Some((nodes, screen))
}

fn ui_node(body: &str) -> Option<UiNode> {
    use std::borrow::Cow;
    let attrs = attributes(body);
    // Most attributes, including bounds and boolean flags, can be inspected
    // directly in the current XML. Decode escaped values before comparing.
    let get = |name: &str| {
        let value = attrs.iter().find(|(n, _)| *n == name).map_or("", |(_, v)| *v);
        if value.contains('&') { Cow::Owned(decode_xml(value)) } else { Cow::Borrowed(value) }
    };
    let [x, y, right, bottom] = bounds(&get("bounds"))?;
    if get("visible-to-user") == "false" || right <= x || bottom <= y {
        return None;
    }
    let short = |s: Cow<'_, str>, max: usize| {
        if s.len() <= max { s.into_owned() } else { s.chars().take(max).collect::<String>() }
    };
    let class = get("class");
    let id = get("resource-id");
    let value = get("text");
    let hint = get("hint");
    let hint = if hint.is_empty() { get("android:hint") } else { hint };
    let placeholder = !hint.is_empty() && value == hint;
    let flag = |name: &str| match get(name).as_ref() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    };
    Some(UiNode {
        text_complete: attrs.iter().any(|(n, _)| *n == "text")
            && value.chars().count() <= 1024
            && flag("text-truncated") != Some(true)
            && flag("truncated") != Some(true)
            && (placeholder || (!value.ends_with('…') && !value.ends_with("..."))),
        explicitly_editable: flag("editable") == Some(true),
        identity_complete: id.chars().count() <= 512,
        focused: flag("focused"),
        password: flag("password"),
        package: get("package").into_owned(),
        window: None,
        window_key: None,
        text: if placeholder { String::new() } else { short(value, 1024) },
        desc: short(get("content-desc"), 1024),
        id: short(id, 512),
        kind: short(Cow::Borrowed(class.rsplit('.').next().unwrap_or_default()), 128),
        raw_type: class.into_owned(),
        x,
        y,
        right,
        bottom,
        enabled: get("enabled") != "false",
        enabled_known: flag("enabled").is_some(),
        clickable: get("clickable") == "true",
        focusable: get("focusable") == "true",
    })
}

/// Text input uses every raw node, including hidden/occluded duplicates. A partial XML document cannot bind focus.
pub(crate) fn focused_node(xml: &str) -> Option<UiNode> {
    use quick_xml::{Reader, events::Event};
    let mut reader = Reader::from_str(xml);
    let (mut depth, mut root, mut count) = (0usize, false, 0usize);
    let mut nodes = Vec::new();
    let mut windows = Vec::new();
    let mut identities = Vec::new();
    loop {
        match reader.read_event().ok()? {
            event @ (Event::Start(_) | Event::Empty(_)) => {
                let empty = matches!(event, Event::Empty(_));
                let (Event::Start(tag) | Event::Empty(tag)) = event else { unreachable!() };
                // Reject malformed/duplicate attributes and invalid entities, rather than inferring missing flags.
                for attr in tag.attributes() {
                    attr.ok()?.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok()?;
                }
                let body = tag.attributes_raw();
                root |= tag.name().as_ref() == "hierarchy" || tag.name().as_ref() == "displays";
                if tag.name().as_ref() == "display" && attribute(body, "id") != Some("0") {
                    return None;
                }
                if tag.name().as_ref() == "window" && !empty {
                    windows.push(attribute(body, "id").map(decode_xml));
                }
                if tag.name().as_ref() == "node" {
                    count += 1;
                    if count >= 5000 {
                        return None;
                    }
                    identities.push((
                        attribute(body, "resource-id").map(decode_xml).unwrap_or_default(),
                        windows.last().cloned().flatten(),
                    ));
                    if let Some(mut node) = ui_node(body) {
                        node.window = windows.last().cloned().flatten();
                        nodes.push(node);
                    } else if attribute(body, "focused") == Some("true") {
                        return None;
                    }
                }
                if !empty {
                    depth += 1;
                }
            }
            Event::End(tag) => {
                depth = depth.checked_sub(1)?;
                if tag.name().as_ref() == "window" {
                    windows.pop();
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !root || depth != 0 {
        return None;
    }
    let focused: Vec<_> = nodes.iter().filter(|n| n.focused == Some(true)).collect();
    let [field] = focused.as_slice() else {
        return None;
    };
    if !field.enabled || !field.enabled_known || !field.editable() {
        return None;
    }
    let mut field = (*field).clone();
    if (!field.id.is_empty()
        && identities.iter().filter(|(id, window)| *id == field.id && *window == field.window).count() != 1)
        || (field.id.is_empty()
            && nodes
                .iter()
                .filter(|n| {
                    n.window == field.window
                        && n.raw_type == field.raw_type
                        && (n.x, n.y, n.right, n.bottom) == (field.x, field.y, field.right, field.bottom)
                })
                .count()
                != 1)
        || nodes.iter().any(|n| n.editable() && n.focused.is_none())
    {
        field.identity_complete = false;
    }
    if xml.contains("<displays") && field.window.is_none() {
        field.identity_complete = false;
    }
    Some(field)
}

impl UiNode {
    pub(crate) fn editable(&self) -> bool {
        self.explicitly_editable
            || self.kind.ends_with("EditText")
            || matches!(self.kind.as_str(), "EditText" | "AutoCompleteTextView" | "MultiAutoCompleteTextView")
    }
}

/// Full-screen windows above the application need visible, parseable content to rule out an opaque cover.
pub(crate) fn unresolved_window_cover(xml: &str) -> bool {
    if !xml.contains("<displays") {
        return false;
    }
    let Some((_, display)) = sections(xml, "display").find(|(a, _)| attribute(a, "id") == Some("0")) else {
        return true;
    };
    let windows: Vec<_> = sections(display, "window").collect();
    let Some((app_layer, app_area)) = windows
        .iter()
        .filter(|(a, content)| {
            attribute(a, "type") == Some("TYPE_APPLICATION") && node_bodies(content).any(|body| ui_node(body).is_some())
        })
        .filter_map(|(a, _)| Some((attribute(a, "layer")?.parse::<i32>().ok()?, bounds(attribute(a, "bounds")?)?)))
        .min_by_key(|(layer, _)| *layer)
    else {
        return true;
    };
    windows.iter().any(|(a, content)| {
        let layer = attribute(a, "layer").and_then(|v| v.parse::<i32>().ok());
        if layer.is_some_and(|v| v <= app_layer) {
            return false;
        }
        attribute(a, "bounds").and_then(bounds).is_none_or(|b| {
            b[0] <= app_area[0]
                && b[1] <= app_area[1]
                && b[2] >= app_area[2]
                && b[3] >= app_area[3]
                && !node_bodies(content).any(|body| ui_node(body).is_some())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p1b_parsed_visible_overlay_is_not_unresolved_cover() {
        let node = r#"<hierarchy><node class="android.widget.FrameLayout" bounds="[0,0][1080,2400]" visible-to-user="true"/></hierarchy>"#;
        for (content, area, unresolved) in [
            (node.to_owned(), r#"bounds="[0,0][1080,2400]""#, false),
            (String::new(), r#"bounds="[0,0][1080,2400]""#, true),
            (node.replace("true", "false"), r#"bounds="[0,0][1080,2400]""#, true),
            (node.replace("[1080,2400]", "[0,0]"), r#"bounds="[0,0][1080,2400]""#, true),
            (node.to_owned(), "", true),
            (String::new(), r#"bounds="[0,0][1080,1200]""#, false),
        ] {
            let xml = format!(
                r#"<displays><display id="0"><window id="app" type="TYPE_APPLICATION" layer="0" bounds="[0,0][1080,2400]">{node}</window><window id="overlay" type="TYPE_APPLICATION" layer="9" {area}>{content}</window></display></displays>"#
            );
            assert_eq!(unresolved_window_cover(&xml), unresolved, "{xml}");
        }
        let xml = format!(
            r#"<displays><display id="0"><window id="app" type="TYPE_APPLICATION" layer="0" bounds="[0,0][1080,2400]">{node}</window><window id="overlay" layer="9" bounds="[0,0][1080,2400]"/></display></displays>"#
        );
        assert!(unresolved_window_cover(&xml));
    }

    #[test]
    fn entities_decode_like_the_former_pattern() {
        assert_eq!(decode_xml("搜索 &amp; 设置"), "搜索 & 设置");
        assert_eq!(decode_xml("&lt;a&gt; &quot;q&quot; &apos;"), "<a> \"q\" '");
        assert_eq!(decode_xml("&#x4e2d;&#X4E2D;&#25991;"), "中中文");
        assert_eq!(decode_xml("&#0;&#x110000;x"), "x");
        assert_eq!(decode_xml("&AMP; &amp &nbsp; & &#12a; &#x;"), "&AMP; &amp &nbsp; & &#12a; &#x;");
        assert_eq!(decode_xml("&&amp;;"), "&&;");
    }

    #[test]
    fn hierarchy_nodes_and_attributes() {
        let xml = r#"<hierarchy><node text="a &amp; b" bounds="[0,0][1,2]"/><nodex a="1"/><node
            class="x" k:y-z="v" >"#;
        let bodies: Vec<_> = node_bodies(xml).collect();
        assert_eq!(bodies.len(), 2);
        assert_eq!(attributes(bodies[0]), vec![("text", "a &amp; b"), ("bounds", "[0,0][1,2]")]);
        assert_eq!(attributes(bodies[1]), vec![("class", "x"), ("k:y-z", "v")]);
        assert_eq!(attributes(r#"broken a ="1" b="2" c="open"#), vec![("b", "2")]);
        assert_eq!(node_bodies("<node a=\"1\" <node b=\"2\">").collect::<Vec<_>>(), vec!["b=\"2\""]);
        assert_eq!(bounds("[10,20][210,120]"), Some([10.0, 20.0, 210.0, 120.0]));
        for bad in ["[1,2][3]", "[1,2][3,4", "[a,2][3,4]", "[1,2] [3,4]", "[,2][3,4]"] {
            assert_eq!(bounds(bad), None, "{bad}");
        }
    }

    #[test]
    fn node_attributes_preserve_decoded_flags_and_unicode_limits() {
        let body = r#"bounds="[0,0][30,40]" class="android.widget.&#66;utton" package="a.b" text="清零 &amp; 重试" enabled="fals&#101;" clickable="tru&#101;" password="tr&#117;e" resource-id="a.b:id/x&amp;y""#;
        let n = ui_node(body).unwrap();
        assert!(n.enabled_known && !n.enabled && n.clickable && n.password == Some(true));
        assert_eq!(n.kind, "Button");
        assert_eq!(n.id, "a.b:id/x&y");
        assert_eq!(n.label(), "清零 & 重试");
        assert!(ui_node(&format!(r#"{body} visible-to-user="fa&#108;se""#)).is_none());
        for extra in ["", "多"] {
            let text = "列".repeat(1024);
            let id = "名".repeat(512);
            let n =
                ui_node(&format!(r#"bounds="[0,0][30,40]" text="{text}{extra}" resource-id="{id}{extra}""#)).unwrap();
            assert_eq!((n.text, n.id), (text, id));
            assert_eq!((n.text_complete, n.identity_complete), (extra.is_empty(), extra.is_empty()));
        }
    }

    #[test]
    fn viewport_from_dumpsys_input() {
        let input = "  Viewport INTERNAL: displayId=0, uniqueId=local:1, port=1, orientation=1, logicalFrame=[0, 0, 2800, 1752], valid=true\n";
        assert_eq!(input_viewport(input), Some((2800, 1752, 1)));
        assert_eq!(input_viewport(&input.replace("displayId=0", "displayId=01")), None);
        assert_eq!(input_viewport(&input.replace("valid=true", "valid=false")), None);
        assert_eq!(input_viewport(&input.replace("orientation=1", "orientation=")), None);
        let second = "Viewport: displayId: 0 logicalFrame=[0,1,2,3] logicalFrame=[0,0,5,6] orientation=x orientation=3";
        assert_eq!(input_viewport(second), Some((5, 6, 3)));
    }

    #[test]
    fn identifiers_and_errors() {
        assert!(package_id("com.android.settings"));
        assert!(package_id("a.b_1"));
        for bad in ["settings", "1com.x", "com..x", "com.x.", "com.x-y", ".com.x"] {
            assert!(!package_id(bad), "{bad}");
        }
        assert!(component("com.android.settings/.Settings$Main"));
        assert!(!component("com.x/"));
        assert!(!component("com.x/a/b"));
        assert!(!component("com x/a"));
        assert!(loose_package("com.example_1"));
        assert!(!loose_package("com example"));
        assert!(!loose_package(""));
        assert!(reports_error("ERROR: no activity"));
        assert!(reports_error("java.lang.SecurityException"));
        assert!(!reports_error("Status: ok"));
    }

    #[test]
    fn guarded_focus_only_ignores_explicitly_unfocused_mirrors() {
        let focus = "mCurrentFocus=Window{42 u0 com.miui.calculator/.Calculator}";
        let main = format!("Display: mDisplayId=0 (organized)\n    {focus}");
        let mirror = "Display: mDisplayId=9\n    mCurrentFocus=null";
        assert_eq!(focused_window(&format!("{main}\n{mirror}")), Some(focus));
        assert_eq!(focused_window(&format!("{mirror}\n{main}")), Some(focus));
        assert_eq!(focused_window(focus), Some(focus));
        for invalid in [
            format!("{main}\nDisplay: mDisplayId=1\n{focus}"),
            format!("Display: mDisplayId=0\nmCurrentFocus=null\nDisplay: mDisplayId=2\n{focus}"),
            format!("{main}\nDisplay: mDisplayId=1"),
            format!("{focus}\nmCurrentFocus=null"),
            format!("Display: mDisplayId=1\n{focus}"),
            format!("{main}\nmCurrentFocus=Window{{88 u0 com.example/.Popup}}"),
        ] {
            assert_eq!(focused_window(&invalid), None);
        }
    }

    #[test]
    fn foreground_from_hyperos_and_aosp() {
        let hyperos = "      mCurrentFocusedWindow = com.android.settings\n\
          mCurrentFocus=Window{82298d6 u0 com.android.settings/com.android.settings.Settings$WifiSettingsActivity}\n\
          mFocusedApp=ActivityRecord{aaead1c u0 com.android.settings/.Settings$WifiSettingsActivity t990}";
        assert_eq!(foreground_package(hyperos), Some("com.android.settings"));
        assert_eq!(foreground_package("      mCurrentFocusedWindow = com.android.settings"), None);
        assert_eq!(foreground_package("  mCurrentFocus=Window{42 u0 com.example/.MainActivity}"), Some("com.example"));
        assert_eq!(foreground_package("  mCurrentFocus=null"), None);
        assert_eq!(
            foreground_package("mCurrentFocus=null\nmFocusedApp=ActivityRecord{42 u0 com.example/.Main t1}"),
            Some("com.example")
        );
        assert_eq!(
            foreground_package("topResumedActivity=ActivityRecord{42 u0 com.resumed/.Main t1}"),
            Some("com.resumed")
        );
        // Field priority, independent of the order of lines.
        assert_eq!(
            foreground_package(
                "mFocusedApp=ActivityRecord{42 u0 com.other/.Main t1}\n\
                mCurrentFocus=Window{42 u0 com.focused/.Main}"
            ),
            Some("com.focused")
        );
        assert_eq!(foreground_package("mCurrentFocus=Window{42 u0 invalid/}"), None);
    }
}
