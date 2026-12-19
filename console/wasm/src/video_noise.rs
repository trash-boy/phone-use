//! Android H.264 only. Compare to the frozen read, never to the preceding
//! frame. These bounds are a conservative noise envelope, not an input grant.
pub const THUMB: usize = 96;
pub const PATCH: usize = 64;
const MAX_DELTA: u8 = 8;

#[derive(Clone, Copy)]
pub enum Area {
    Screen,
    Target,
}

// H.264 ringing can be dense around lettering. Distinguish alternating
// errors on an existing edge from a new mark on a flat background. Never
// apply this exception to the downsampled full-screen comparison.
fn edge_ringing(before: &[u8], after: &[u8], right: usize, bottom: usize) -> bool {
    let (mut low, mut high) = (u16::MAX, 0);
    let (mut lighter, mut darker, mut strong_up, mut strong_down) = (0, 0, 0, 0);
    for y in bottom - 2..=bottom {
        for x in right - 2..=right {
            let at = (y * PATCH + x) * 4;
            let brightness = |data: &[u8]| u16::from(data[at]) + 2 * u16::from(data[at + 1]) + u16::from(data[at + 2]);
            let a = brightness(before);
            low = low.min(a);
            high = high.max(a);
            let b = brightness(after);
            lighter += usize::from(b > a);
            darker += usize::from(b < a);
            strong_up += usize::from(b >= a + 12);
            strong_down += usize::from(a >= b + 12);
        }
    }
    high - low >= 16 * 4 && lighter >= 2 && darker >= 2 && strong_up < 6 && strong_down < 6
}

pub fn compatible(before: &[u8], after: &[u8], area: Area) -> bool {
    let (side, max_changed, max_total) = match area {
        // The tablet produced 16–136 changed samples out of 9216, max Δ 1–7.
        Area::Screen => (THUMB, THUMB * THUMB / 40, THUMB * THUMB / 8),
        // Decoder noise can concentrate along text edges at full resolution.
        Area::Target => (PATCH, PATCH * PATCH / 10, PATCH * PATCH / 6),
    };
    if before.len() != side * side * 4 || after.len() != before.len() {
        return false;
    }
    if before == after {
        return true;
    }
    let (mut changed, mut total) = (0, 0);
    // Sliding 3×3 density, including clusters crossing block boundaries.
    // Low byte counts changed pixels; high byte counts stronger changes.
    let mut rows = [[0u16; THUMB]; 3];
    let mut columns = [0u16; THUMB];
    for (i, (a, b)) in before.as_chunks::<4>().0.iter().zip(after.as_chunks::<4>().0).enumerate() {
        if a[3] != b[3] {
            return false;
        }
        let delta = a[0].abs_diff(b[0]).max(a[1].abs_diff(b[1])).max(a[2].abs_diff(b[2]));
        if delta > MAX_DELTA {
            return false;
        }
        let x = i % side;
        let row = &mut rows[(i / side) % 3];
        columns[x] -= row[x];
        row[x] = 0;
        if delta != 0 {
            changed += 1;
            total += delta as usize;
            if changed > max_changed || total > max_total {
                return false;
            }
            row[x] = if delta >= 3 { 257 } else { 1 };
            columns[x] += row[x];
        }
        if x >= 2 {
            let sum = columns[x] + columns[x - 1] + columns[x - 2];
            if (sum >> 8 >= 6 || sum & 255 == 9)
                && !(matches!(area, Area::Target) && i / side >= 2 && edge_ringing(before, after, x, i / side))
            {
                return false;
            }
        }
    }
    true
}

/// Overlap patches even along a diagonal, and shift the patch (never the
/// gesture) inward near screen edges. No unbounded allocation for long swipes.
pub fn path(
    width: u32,
    height: u32,
    from: (f64, f64),
    to: (f64, f64),
    mut check: impl FnMut(u32, u32) -> bool,
) -> bool {
    let side = PATCH as u32;
    if width.min(height) < side
        || width.max(height) > 1280
        || [from.0, from.1, to.0, to.1].iter().any(|n| !(0.0..1.0).contains(n))
    {
        return false;
    }
    let (w, h) = (f64::from(width), f64::from(height));
    let (x, y) = (from.0 * w, from.1 * h);
    let (dx, dy) = (to.0 * w - x, to.1 * h - y);
    let steps = (dx.abs().max(dy.abs()) / (PATCH / 2) as f64).ceil() as u32;
    for i in 0..=steps {
        let t = f64::from(i) / f64::from(steps.max(1));
        let offset = |p: f64, extent: u32| (p as u32).saturating_sub(side / 2).min(extent - side);
        if !check(offset(x + dx * t, width), offset(y + dy * t, height)) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sampled_tablet_noise_is_not_a_scene_change() {
        let base = vec![100; THUMB * THUMB * 4];
        for (count, peak) in [(116, 3), (136, 7), (16, 1)] {
            let mut next = base.clone();
            for i in 0..count {
                next[(i * 53) * 4] += peak;
            }
            assert!(compatible(&base, &next, Area::Screen));
            next[0] = 109;
            assert!(!compatible(&base, &next, Area::Screen));
        }
    }
    #[test]
    fn reject_a_faint_overlay_or_single_high_contrast_pixel_at_either_scale() {
        for (side, area) in [(THUMB, Area::Screen), (PATCH, Area::Target)] {
            let base = vec![70; side * side * 4];
            let mut next = base.clone();
            assert!(compatible(&base, &next, area));
            next[2] += 4;
            assert!(compatible(&base, &next, area));
            next[3] += 1;
            assert!(!compatible(&base, &next, area));
            next[3] -= 1;
            next[2] += 7;
            assert!(!compatible(&base, &next, area));
            next = base.clone();
            for y in 15..18 {
                for x in 31..34 {
                    next[(y * side + x) * 4] += 1;
                }
            }
            assert!(!compatible(&base, &next, area));
            assert!(!compatible(&base, &vec![71; base.len()], area));
            assert!(!compatible(&base, &next[..100], area));
        }
    }
    #[test]
    fn only_balanced_ringing_along_an_existing_edge_is_tolerated() {
        let mut base = vec![90; PATCH * PATCH * 4];
        let jitter = |base: &[u8], uniform: bool| {
            let mut next = base.to_owned();
            for y in 30..33 {
                for x in 30..33 {
                    for ch in 0..3 {
                        let i = (y * PATCH + x) * 4 + ch;
                        next[i] = if uniform || (x + y) % 2 == 0 { base[i] + 2 } else { base[i] - 2 };
                    }
                }
            }
            next
        };
        assert!(!compatible(&base, &jitter(&base, false), Area::Target));
        for y in 0..PATCH {
            for x in 31..PATCH {
                let i = (y * PATCH + x) * 4;
                base[i..i + 3].fill(200);
            }
        }
        assert!(compatible(&base, &jitter(&base, false), Area::Target));
        assert!(!compatible(&base, &jitter(&base, true), Area::Target));
    }
    #[test]
    fn actual_contact_and_entire_swipe_path_are_checked() {
        let mut patches = vec![];
        assert!(path(1280, 852, (0., 0.), (0.999, 0.999), |x, y| {
            patches.push((x, y));
            true
        }));
        assert_eq!(patches.first(), Some(&(0, 0)));
        assert_eq!(patches.last(), Some(&(1216, 788)));
        assert!(patches.windows(2).all(|p| p[0].0.abs_diff(p[1].0) <= 32 && p[0].1.abs_diff(p[1].1) <= 32));
        assert!(!path(1280, 852, (0., 0.), (0.999, 0.999), |x, _| !(600..650).contains(&x)));
        assert!(!path(1280, 852, (f64::NAN, 0.), (0.5, 0.5), |_, _| true));
        assert!(!path(1280, 852, (1., 0.), (0.5, 0.5), |_, _| true));
    }
}
