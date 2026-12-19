use super::Pattern;
use crate::text::{bounds, input_viewport};
use quick_xml::{Reader, events::Event};
use std::fmt::Write;
use zeroize::Zeroizing;

#[derive(PartialEq, Eq)]
pub(super) struct Context {
    pub viewport: (u32, u32, u32),
    window: String,
}

/// System keyguard, primary user, one input display. An app's pattern view,
/// a different user, a biometric prompt or an occluding activity cannot qualify.
pub(super) fn context(report: &str) -> Option<Context> {
    let one = |prefix: &str| {
        let mut lines = report.lines().filter_map(|l| l.trim().strip_prefix(prefix));
        let value = lines.next()?;
        lines.next().is_none().then_some(value)
    };
    if one("user=")? != "0"
        || one("mWakefulness=")? != "Awake"
        || one("showing=")? != "true"
        || one("secure=")? != "true"
        || one("occluded=")? != "false"
        || one("mBouncerShowing=")? != "true"
        || one("Display: mDisplayId=")?.split_whitespace().next()? != "0"
    {
        return None;
    }
    let window = one("mCurrentFocus=")?.strip_prefix("Window{")?.strip_suffix('}')?;
    let mut parts = window.split_whitespace();
    if !parts.next()?.bytes().all(|v| v.is_ascii_hexdigit())
        || parts.next()? != "u0"
        || !matches!(parts.next()?, "NotificationShade" | "Keyguard" | "StatusBar")
        || parts.next().is_some()
    {
        return None;
    }
    let viewport = input_viewport(report)?;
    if viewport.0.min(viewport.1) < 240 || viewport.0.max(viewport.1) > 16384 || viewport.2 > 3 {
        return None;
    }
    for line in report.lines().filter(|l| l.contains("Viewport INTERNAL")) {
        if input_viewport(line)? != viewport {
            return None;
        }
    }
    Some(Context { viewport, window: window.to_owned() })
}

#[derive(PartialEq, Eq)]
pub(super) struct Grid {
    left: u32,
    top: u32,
    width: u32,
    height: u32,
}
impl Grid {
    fn center(&self, node: u8) -> (u32, u32) {
        let i = u32::from(node - b'1');
        (self.left + (self.width * (2 * (i % 3) + 1) + 3) / 6, self.top + (self.height * (2 * (i / 3) + 1) + 3) / 6)
    }

    // One contact, including the final MOVE. A failure in the middle must
    // cancel the stroke rather than submitting a shorter, different pattern.
    pub fn stroke(&self, pattern: &Pattern) -> Zeroizing<String> {
        let mut script = Zeroizing::new(String::with_capacity(1024));
        script.push_str("{\nset -e\ntrap 'cmd input touchscreen motionevent CANCEL 0 0' EXIT\n");
        let mut end = (0, 0);
        for (index, node) in pattern.0.iter().enumerate() {
            let action = if index == 0 { "DOWN" } else { "MOVE" };
            let (x, y) = self.center(*node);
            writeln!(script, "cmd input touchscreen motionevent {action} {x} {y}").unwrap();
            end = (x, y);
        }
        writeln!(script, "cmd input touchscreen motionevent UP {} {}", end.0, end.1).unwrap();
        script.push_str("trap - EXIT\necho OK\nexit 0\n}\n");
        script
    }
}

/// Parse only structural evidence. Never retain labels or infer a grid from
/// screen dimensions. The XML must be complete and have exactly one target.
pub(super) fn locate(xml: &str, ctx: &Context) -> Option<Grid> {
    let mut reader = Reader::from_str(xml);
    let mut root = false;
    let mut depth = 0usize;
    let mut grid = None;
    loop {
        match reader.read_event().ok()? {
            ev @ (Event::Start(_) | Event::Empty(_)) => {
                let empty = matches!(ev, Event::Empty(_));
                let (Event::Start(tag) | Event::Empty(tag)) = ev else { unreachable!() };
                let attr = |k: &str| tag.try_get_attribute(k).ok().flatten().map(|a| a.value.into_owned());
                for a in tag.attributes() {
                    a.ok()?;
                }
                if depth == 0 {
                    if root
                        || tag.name().as_ref() != "hierarchy"
                        || attr("rotation")?.parse::<u32>().ok()? != ctx.viewport.2
                    {
                        return None;
                    }
                    root = true;
                } else if tag.name().as_ref() != "node" || attr("package")? != "com.android.systemui" {
                    return None;
                } else if matches!(
                    attr("resource-id").as_deref(),
                    Some("com.android.systemui:id/lockPatternView" | "com.android.systemui:id/lock_pattern_view")
                ) {
                    if grid.is_some()
                        || attr("enabled")? != "true"
                        || attr("visible-to-user").as_deref() == Some("false")
                        || attr("selected").as_deref() == Some("true")
                    {
                        return None;
                    }
                    let [l, t, r, b] = bounds(&attr("bounds")?)?;
                    if r > f64::from(ctx.viewport.0)
                        || b > f64::from(ctx.viewport.1)
                        || (r - l).min(b - t) < 120.
                        || ((r - l) - (b - t)).abs() > 2.
                    {
                        return None;
                    }
                    grid = Some(Grid { left: l as u32, top: t as u32, width: (r - l) as u32, height: (b - t) as u32 });
                }
                if !empty {
                    depth += 1;
                }
            }
            Event::End(_) => depth = depth.checked_sub(1)?,
            Event::Eof if depth == 0 && root => return grid,
            Event::Decl(_) if !root => {}
            Event::Text(t) if t.as_ref().trim().is_empty() => {}
            _ => return None,
        }
    }
}
