//! Screenshot geometry and captions (a whole screen scaled to points, a region zoomed), and the picture fingerprints
//! that tell whether a screen without an element tree (a game, a map) still moves. Works on sizes and byte buffers:
//! decoding and encoding are the caller's (the daemon's `image` crate, the browser's canvas).

use phone_use_protocol::{ImageGeometry, ImageRegion};
use phone_use_ui::ScreenSize;

pub const ZOOM_MIN_LONG_SIDE: f64 = 600.0;
pub const ZOOM_MAX_LONG_SIDE: f64 = 1200.0;

/// Python's `{:g}`: whole numbers without a point, the shortest form otherwise
pub fn fmt_g(v: f64) -> String {
    format!("{v}")
}

/// Python's `{:.3g}`: 3 significant digits, trailing zeros dropped
pub fn fmt_3g(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let decimals = (2 - v.abs().log10().floor() as i32).max(0) as usize;
    let s = format!("{v:.decimals$}");
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_owned() } else { s }
}

/// The screen in points the way the picture is turned: swapped when the screenshot and the screen size disagree
/// (the phone turned between reading the size and taking the picture, or a HID screenshot)
pub fn oriented(img_w: u32, img_h: u32, screen: ScreenSize) -> (u32, u32) {
    let (w, h) = (screen.width.round() as u32, screen.height.round() as u32);
    if img_w != img_h && w != h && (img_w > img_h) != (w > h) { (h, w) } else { (w, h) }
}

/// A picture of `w`×`h` pixels is portrait when the screen is, landscape when it is; square counts as turned like
/// anything
pub fn turned_like(w: u32, h: u32, screen: ScreenSize) -> bool {
    w == h || screen.width == screen.height || (w > h) == (screen.width > screen.height)
}

/// Whether a picture of `w`×`h` pixels shows the screen as last read (in points, as turned then): the same aspect
/// within 5 %. Unknown screen: yes
pub fn fits_screen(w: u32, h: u32, screen: Option<ScreenSize>) -> bool {
    w > 0
        && h > 0
        && screen.is_none_or(|s| {
            let (picture, screen) = (f64::from(w) / f64::from(h), s.width / s.height);
            screen.is_finite() && (picture - screen).abs() < 0.05 * screen
        })
}

/// What a screenshot answer is made of: the part of the picture (x, y, width, height in its pixels), the size it is
/// scaled to, the caption and the geometry. The JPEG quality is the caller's
#[derive(Debug, Clone, PartialEq)]
pub struct Shot {
    pub crop: (u32, u32, u32, u32),
    pub out: (u32, u32),
    pub caption: String,
    pub geometry: ImageGeometry,
}

/// The whole screen scaled to points: image pixels are point coordinates
pub fn plan_full(img_w: u32, img_h: u32, screen: ScreenSize, via: &str) -> Shot {
    let (w, h) = oriented(img_w, img_h, screen);
    Shot {
        crop: (0, 0, img_w, img_h),
        out: (w, h),
        caption: phone_use_l10n::trf!(
            "{w}x{h} 点,图像像素即点坐标(经 {via})",
            "{w}x{h} points, image pixels are point coordinates (via {via})"
        ),
        geometry: ImageGeometry {
            width: w,
            height: h,
            point_width: f64::from(w),
            point_height: f64::from(h),
            region: ImageRegion { x: 0.0, y: 0.0, width: f64::from(w), height: f64::from(h) },
            coordinate_scale: 1.0,
        },
    }
}

/// A region in points, cut from the full-resolution picture and scaled so its long side is 600–1200 pixels
pub fn plan_region(
    img_w: u32,
    img_h: u32,
    screen: ScreenSize,
    (x, y, width, height): (f64, f64, f64, f64),
    via: &str,
) -> Result<Shot, String> {
    if ![x, y, width, height].iter().all(|v| v.is_finite()) {
        return Err(phone_use_l10n::tr!("放大区域要是有效的数", "The zoom region must be valid numbers").into());
    }
    let (pw, ph) = oriented(img_w, img_h, screen);
    let (w, h) = (f64::from(pw), f64::from(ph));
    let (x1, y1) = (x.max(0.0), y.max(0.0));
    let (x2, y2) = ((x + width).min(w), (y + height).min(h));
    if !(x2 - x1 >= 1.0 && y2 - y1 >= 1.0) {
        return Err(phone_use_l10n::trf!(
            "放大区域不在屏幕内(屏幕 {}x{} 点)",
            "The zoom region is outside the screen (screen {}x{} points)",
            w,
            h
        ));
    }
    // picture pixels per point, usually 3
    let px = f64::from(img_w) / w;
    let (cx1, cy1) = ((x1 * px).round() as u32, (y1 * px).round() as u32);
    let (cx2, cy2) = (((x2 * px).round() as u32).min(img_w), ((y2 * px).round() as u32).min(img_h));
    let (cw, ch) = (cx2.saturating_sub(cx1).max(1), cy2.saturating_sub(cy1).max(1));
    let long = f64::from(cw.max(ch));
    let k = if long < ZOOM_MIN_LONG_SIDE { ZOOM_MIN_LONG_SIDE / long } else { (ZOOM_MAX_LONG_SIDE / long).min(1.0) };
    let out = (((f64::from(cw) * k).round() as u32).max(1), ((f64::from(ch) * k).round() as u32).max(1));
    let zoom = f64::from(out.0) / (x2 - x1);
    let (rw, rh) = (x2 - x1, y2 - y1);
    let (sx, sy, z) = (fmt_g(x1), fmt_g(y1), fmt_3g(zoom));
    let caption = phone_use_l10n::trf!(
        "区域 ({sx},{sy}) 起 {}x{} 点,放大 {z} 倍;图中像素 (u,v) 对应屏幕点 ({sx}+u/{z}, {sy}+v/{z})(经 {via})",
        "Region from ({sx},{sy}), {}x{} points, zoomed {z}x; image pixel (u,v) is screen point ({sx}+u/{z}, {sy}+v/{z}) (via {via})",
        fmt_g(rw),
        fmt_g(rh)
    );
    Ok(Shot {
        crop: (cx1, cy1, cw, ch),
        out,
        caption,
        geometry: ImageGeometry {
            width: out.0,
            height: out.1,
            point_width: w,
            point_height: h,
            region: ImageRegion { x: x1, y: y1, width: rw, height: rh },
            coordinate_scale: zoom,
        },
    })
}

/// A picture's fingerprint: scaled to THUMB_W×THUMB_H, grey. Compared between frames to tell whether a screen
/// without an element tree (a game, a map) still moves
pub const THUMB_W: u32 = 48;
pub const THUMB_H: u32 = 104;

/// The fingerprint of a decoded RGBA picture: nearest neighbour (only two frames are compared, quality doesn't
/// matter; an order of magnitude faster than a triangle filter), ITU-R BT.709 luma as the `image` crate's. Empty when
/// the buffer doesn't hold `width`×`height` pixels
pub fn thumbnail_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity((THUMB_W * THUMB_H) as usize);
    if width == 0 || height == 0 || rgba.len() < (width as usize * height as usize * 4) {
        return out;
    }
    for ty in 0..THUMB_H {
        let y = ((u64::from(ty) * 2 + 1) * u64::from(height) / (u64::from(THUMB_H) * 2)) as usize;
        for tx in 0..THUMB_W {
            let x = ((u64::from(tx) * 2 + 1) * u64::from(width) / (u64::from(THUMB_W) * 2)) as usize;
            let i = (y * width as usize + x) * 4;
            let (r, g, bl) = (u32::from(rgba[i]), u32::from(rgba[i + 1]), u32::from(rgba[i + 2]));
            out.push(((2126 * r + 7152 * g + 722 * bl) / 10000) as u8);
        }
    }
    out
}

/// The mean difference of two fingerprints per pixel (0–255); different sizes are completely different
pub fn thumb_diff(a: &[u8], b: &[u8]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 255.0;
    }
    a.iter().zip(b).map(|(x, y)| f64::from(x.abs_diff(*y))).sum::<f64>() / a.len() as f64
}

/// The change between two frames: on average, and in the 8×8 tile (about 70×70 points) that changed most. A spinner
/// hardly shows in the average, plainly in its tile
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Motion {
    pub mean: f64,
    pub max_tile: f64,
}

const TILE: usize = 8;

/// Most of the picture is one colour (a white or grey loading page, a blank page). A spinner and the small idle
/// animations of a game or a map move alike (on a real phone: Xiaohongshu's search spinner and a match-3 map's idle
/// animation both about 4 in their tile); a loading page is nearly blank, a game or a map full of picture
pub fn mostly_blank(thumb: &[u8]) -> bool {
    if thumb.is_empty() {
        return false;
    }
    let mut hist = [0usize; 256];
    for &p in thumb {
        hist[p as usize] += 1;
    }
    let mode = (0..256).max_by_key(|&v| hist[v]).unwrap_or(0);
    let near: usize = hist[mode.saturating_sub(12)..=(mode + 12).min(255)].iter().sum();
    near as f64 >= thumb.len() as f64 * 0.7
}

pub fn thumb_motion(a: &[u8], b: &[u8]) -> Motion {
    let mean = thumb_diff(a, b);
    if a.len() != b.len() || a.len() != (THUMB_W * THUMB_H) as usize {
        return Motion { mean, max_tile: mean };
    }
    let (w, h) = (THUMB_W as usize, THUMB_H as usize);
    let mut max_tile = 0f64;
    for ty in (0..h).step_by(TILE) {
        for tx in (0..w).step_by(TILE) {
            let (mut sum, mut n) = (0u32, 0u32);
            for y in ty..(ty + TILE).min(h) {
                for x in tx..(tx + TILE).min(w) {
                    sum += u32::from(a[y * w + x].abs_diff(b[y * w + x]));
                    n += 1;
                }
            }
            max_tile = max_tile.max(f64::from(sum) / f64::from(n));
        }
    }
    Motion { mean, max_tile }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: ScreenSize = ScreenSize { width: 430.0, height: 932.0 };

    #[test]
    fn full_screen_is_scaled_to_points() {
        let p = plan_full(1290, 2796, SCREEN, "WDA");
        assert_eq!(p.out, (430, 932));
        assert_eq!(p.crop, (0, 0, 1290, 2796));
        assert_eq!(p.geometry.coordinate_scale, 1.0);
        assert_eq!(p.geometry.region, ImageRegion { x: 0.0, y: 0.0, width: 430.0, height: 932.0 });
        assert_eq!(p.caption, "430x932 点,图像像素即点坐标(经 WDA)");
        // landscape picture with a portrait size: the picture wins
        assert_eq!(plan_full(2796, 1290, SCREEN, "HID").out, (932, 430));
    }

    /// iPad: the size still reads landscape 1024x768 while the picture is portrait already: 768x1024, not squashed
    #[test]
    fn portrait_screenshot_with_landscape_size_is_not_squashed() {
        let land = ScreenSize { width: 1024.0, height: 768.0 };
        let p = plan_full(1536, 2048, land, "WDA");
        assert_eq!(p.out, (768, 1024));
        assert_eq!(p.caption, "768x1024 点,图像像素即点坐标(经 WDA)");
        assert_eq!(plan_full(2048, 1536, land, "WDA").out, (1024, 768));
    }

    #[test]
    fn wide_region_is_capped_at_1200() {
        let p = plan_region(1290, 2796, SCREEN, (0.0, 55.0, 430.0, 40.0), "x").unwrap();
        assert_eq!(p.geometry.region, ImageRegion { x: 0.0, y: 55.0, width: 430.0, height: 40.0 });
        assert_eq!(p.out.0, 1200);
        assert!((p.geometry.coordinate_scale - 1200.0 / 430.0).abs() < 1e-9);
        assert_eq!((p.geometry.point_width, p.geometry.point_height), (430.0, 932.0));
        let whole = plan_region(1290, 2796, SCREEN, (0.0, 0.0, 430.0, 932.0), "x").unwrap();
        assert_eq!(whole.out.1, 1200);
    }

    #[test]
    fn small_region_is_upscaled_to_600() {
        let p = plan_region(1290, 2796, SCREEN, (115.0, 108.0, 50.0, 20.0), "x").unwrap();
        assert_eq!(p.out.0, 600);
        assert!((p.geometry.coordinate_scale - 12.0).abs() < 1e-9);
        let p = plan_region(1290, 2796, SCREEN, (10.0, 20.0, 50.0, 40.0), "x").unwrap();
        assert_eq!(p.crop, (30, 60, 150, 120));
    }

    #[test]
    fn region_is_clamped_to_screen() {
        let p = plan_region(1290, 2796, SCREEN, (-10.0, 900.0, 100.0, 100.0), "x").unwrap();
        assert_eq!(p.geometry.region, ImageRegion { x: 0.0, y: 900.0, width: 90.0, height: 32.0 });
    }

    #[test]
    fn region_outside_screen_or_not_a_number_errors() {
        assert_eq!(
            plan_region(1290, 2796, SCREEN, (500.0, 10.0, 50.0, 50.0), "x").unwrap_err(),
            "放大区域不在屏幕内(屏幕 430x932 点)"
        );
        assert!(plan_region(1290, 2796, SCREEN, (f64::NAN, 0.0, 10.0, 10.0), "x").is_err());
    }

    /// Regression #16: the zoom keeps 3 significant digits (2 would put the right edge about 1.4 points off)
    #[test]
    fn zoom_caption_uses_three_significant_digits() {
        let p = plan_region(1290, 2796, SCREEN, (0.0, 55.0, 430.0, 40.0), "WDA").unwrap();
        assert_eq!(
            p.caption,
            "区域 (0,55) 起 430x40 点,放大 2.79 倍;图中像素 (u,v) 对应屏幕点 (0+u/2.79, 55+v/2.79)(经 WDA)"
        );
    }

    #[test]
    fn python_like_number_formatting() {
        assert_eq!((fmt_g(215.0), fmt_g(0.3), fmt_g(10.5)), ("215".into(), "0.3".into(), "10.5".into()));
        assert_eq!(
            (fmt_3g(2.790697), fmt_3g(12.0), fmt_3g(3.0), fmt_3g(0.5)),
            ("2.79".into(), "12".into(), "3".into(), "0.5".into())
        );
        assert_eq!((fmt_3g(13.953_488), fmt_3g(1.395), fmt_3g(0.0)), ("14".into(), "1.4".into(), "0".into()));
    }

    #[test]
    fn pictures_fit_and_turn_like_a_screen_of_their_shape_only() {
        let portrait = ScreenSize { width: 393.0, height: 852.0 };
        let landscape = ScreenSize { width: 852.0, height: 393.0 };
        assert!(fits_screen(1179, 2556, Some(portrait)));
        assert!(!fits_screen(1179, 2556, Some(landscape)));
        assert!(!fits_screen(1179, 2000, Some(portrait)));
        assert!(fits_screen(1179, 2556, None));
        assert!(!fits_screen(0, 2556, Some(portrait)));
        assert!(turned_like(1179, 2000, portrait) && !turned_like(1179, 2000, landscape));
        assert!(turned_like(100, 100, landscape));
    }

    /// Only a small area changes (a spinner): the mean stays under the still threshold, the tile shows it
    #[test]
    fn small_spinner_shows_up_in_tiles_only() {
        let len = (THUMB_W * THUMB_H) as usize;
        let a = vec![200u8; len];
        let mut b = a.clone();
        for (x, y) in [(24, 50), (25, 50), (24, 51), (25, 52)] {
            b[y * THUMB_W as usize + x] = 40;
        }
        let m = thumb_motion(&a, &b);
        assert!(m.mean < 3.0, "{m:?}");
        assert!(m.max_tile >= 4.0, "{m:?}");
        assert_eq!(thumb_motion(&a, &a), Motion { mean: 0.0, max_tile: 0.0 });
        assert_eq!(thumb_diff(&a, &[]), 255.0);
    }

    #[test]
    fn blank_page_vs_busy_picture() {
        let len = (THUMB_W * THUMB_H) as usize;
        let mut page = vec![245u8; len];
        page[..len / 5].fill(30);
        assert!(mostly_blank(&page));
        let busy: Vec<u8> = (0..len).map(|i| (i * 37 % 251) as u8).collect();
        assert!(!mostly_blank(&busy));
        assert!(!mostly_blank(&[]));
    }

    #[test]
    fn rgba_thumbnails_are_grey_and_sized() {
        let t = thumbnail_rgba(96, 208, &vec![255; 96 * 208 * 4]);
        assert_eq!(t.len(), (THUMB_W * THUMB_H) as usize);
        assert!(t.iter().all(|&p| p == 255));
        assert!(thumbnail_rgba(0, 0, &[]).is_empty());
        assert!(thumbnail_rgba(10, 10, &[0; 12]).is_empty());
    }
}
