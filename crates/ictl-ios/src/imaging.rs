//! Screenshot geometry and captions (as the daemon's `imaging.rs`), and the picture fingerprints that tell whether a
//! screen without an element tree (a game, a map) still moves. Pure: pixels are decoded and encoded by the host's
//! [`crate::ImageCodec`].

use ictl_device::ScreenSize;
use ictl_protocol::{ImageGeometry, ImageRegion};

use crate::codec::{Bitmap, Crop};

pub const ZOOM_MIN_LONG_SIDE: f64 = 600.0;
pub const ZOOM_MAX_LONG_SIDE: f64 = 1200.0;
/// JPEG quality of a whole screen scaled to points: tens of KB, enough to read text (the daemon used 80)
pub const FULL_QUALITY: u8 = 70;
/// JPEG quality of a zoomed region: read for small print (the daemon used 90)
pub const REGION_QUALITY: u8 = 85;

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
/// (the phone turned between reading the size and taking the picture)
pub fn oriented(img_w: u32, img_h: u32, screen: ScreenSize) -> (u32, u32) {
    let (w, h) = (screen.width.round() as u32, screen.height.round() as u32);
    if img_w != img_h && w != h && (img_w > img_h) != (w > h) { (h, w) } else { (w, h) }
}

/// What a screenshot answer is made of: the part of the picture, the size it is scaled to, the JPEG quality, the
/// caption and the geometry
#[derive(Debug, Clone, PartialEq)]
pub struct ShotPlan {
    pub crop: Crop,
    pub out: (u32, u32),
    pub quality: u8,
    pub caption: String,
    pub geometry: ImageGeometry,
}

/// The whole screen scaled to points: image pixels are point coordinates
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

pub fn plan_full(img_w: u32, img_h: u32, screen: ScreenSize, via: &str) -> ShotPlan {
    let (w, h) = oriented(img_w, img_h, screen);
    ShotPlan {
        crop: Crop { x: 0, y: 0, width: img_w, height: img_h },
        out: (w, h),
        quality: FULL_QUALITY,
        caption: ictl_l10n::trf!(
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
) -> Result<ShotPlan, String> {
    if ![x, y, width, height].iter().all(|v| v.is_finite()) {
        return Err(ictl_l10n::tr!("放大区域要是有效的数", "The zoom region must be valid numbers").into());
    }
    let (pw, ph) = oriented(img_w, img_h, screen);
    let (w, h) = (f64::from(pw), f64::from(ph));
    let (x1, y1) = (x.max(0.0), y.max(0.0));
    let (x2, y2) = ((x + width).min(w), (y + height).min(h));
    if !(x2 - x1 >= 1.0 && y2 - y1 >= 1.0) {
        return Err(ictl_l10n::trf!(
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
    let caption = ictl_l10n::trf!(
        "区域 ({sx},{sy}) 起 {}x{} 点,放大 {z} 倍;图中像素 (u,v) 对应屏幕点 ({sx}+u/{z}, {sy}+v/{z})(经 {via})",
        "Region from ({sx},{sy}), {}x{} points, zoomed {z}x; image pixel (u,v) is screen point ({sx}+u/{z}, {sy}+v/{z}) (via {via})",
        fmt_g(rw),
        fmt_g(rh)
    );
    Ok(ShotPlan {
        crop: Crop { x: cx1, y: cy1, width: cw, height: ch },
        out,
        quality: REGION_QUALITY,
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

/// A picture's fingerprint: scaled to THUMB_W×THUMB_H, grey
pub const THUMB_W: u32 = 48;
pub const THUMB_H: u32 = 104;

/// The fingerprint of a decoded picture (nearest neighbour: only two frames are compared, quality doesn't matter)
pub fn thumbnail(b: &Bitmap) -> Vec<u8> {
    let mut out = Vec::with_capacity((THUMB_W * THUMB_H) as usize);
    if b.width == 0 || b.height == 0 || b.rgba.len() < (b.width as usize * b.height as usize * 4) {
        return out;
    }
    for ty in 0..THUMB_H {
        let y = ((u64::from(ty) * 2 + 1) * u64::from(b.height) / (u64::from(THUMB_H) * 2)) as usize;
        for tx in 0..THUMB_W {
            let x = ((u64::from(tx) * 2 + 1) * u64::from(b.width) / (u64::from(THUMB_W) * 2)) as usize;
            let i = (y * b.width as usize + x) * 4;
            let (r, g, bl) = (u32::from(b.rgba[i]), u32::from(b.rgba[i + 1]), u32::from(b.rgba[i + 2]));
            // ITU-R BT.709, as the `image` crate's luma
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

/// The change between two frames: on average, and in the 8×8 tile that changed most (a spinner hardly shows in the
/// average)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Motion {
    pub mean: f64,
    pub max_tile: f64,
}

const TILE: usize = 8;

/// Most of the picture is one colour (a loading page, a blank page): a game or a map is full of picture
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
        let p = plan_full(1290, 2796, SCREEN, "CoreDevice");
        assert_eq!(p.out, (430, 932));
        assert_eq!(p.crop, Crop { x: 0, y: 0, width: 1290, height: 2796 });
        assert_eq!(p.geometry.coordinate_scale, 1.0);
        assert_eq!(p.quality, FULL_QUALITY);
        assert!(p.caption.contains("430x932"), "{}", p.caption);
        // landscape picture with a portrait size: the picture wins
        assert_eq!(plan_full(2796, 1290, SCREEN, "x").out, (932, 430));
    }

    #[test]
    fn regions_are_clamped_and_zoomed_into_600_to_1200() {
        let small = plan_region(1290, 2796, SCREEN, (10.0, 20.0, 50.0, 40.0), "x").unwrap();
        assert_eq!(small.crop, Crop { x: 30, y: 60, width: 150, height: 120 });
        assert_eq!(small.out.0, 600);
        assert_eq!(small.geometry.region, ImageRegion { x: 10.0, y: 20.0, width: 50.0, height: 40.0 });
        assert!((small.geometry.coordinate_scale - 12.0).abs() < 1e-9);
        let wide = plan_region(1290, 2796, SCREEN, (0.0, 0.0, 430.0, 932.0), "x").unwrap();
        assert_eq!(wide.out.1, 1200);
        let clamped = plan_region(1290, 2796, SCREEN, (-10.0, 900.0, 100.0, 100.0), "x").unwrap();
        assert_eq!(clamped.geometry.region, ImageRegion { x: 0.0, y: 900.0, width: 90.0, height: 32.0 });
        assert!(plan_region(1290, 2796, SCREEN, (500.0, 0.0, 10.0, 10.0), "x").is_err());
        assert!(plan_region(1290, 2796, SCREEN, (f64::NAN, 0.0, 10.0, 10.0), "x").is_err());
    }

    #[test]
    fn numbers_print_like_python() {
        assert_eq!(fmt_g(430.0), "430");
        assert_eq!(fmt_g(12.5), "12.5");
        assert_eq!(fmt_3g(13.953_488), "14");
        assert_eq!(fmt_3g(1.395), "1.4");
        assert_eq!(fmt_3g(0.0), "0");
    }

    #[test]
    fn thumbnails_tell_still_from_changed_and_spinners_show_in_tiles() {
        let white = Bitmap { width: 96, height: 208, rgba: vec![255; 96 * 208 * 4] };
        let t = thumbnail(&white);
        assert_eq!(t.len(), (THUMB_W * THUMB_H) as usize);
        assert!(t.iter().all(|&p| p == 255));
        assert!(mostly_blank(&t));
        let mut spot = t.clone();
        for y in 0..4 {
            for x in 0..4 {
                spot[y * THUMB_W as usize + x] = 0;
            }
        }
        let m = thumb_motion(&t, &spot);
        assert!(m.mean < 3.0 && m.max_tile > 60.0, "{m:?}");
        assert_eq!(thumb_motion(&t, &t), Motion { mean: 0.0, max_tile: 0.0 });
        assert_eq!(thumb_diff(&t, &[]), 255.0);
        assert!(thumbnail(&Bitmap { width: 0, height: 0, rgba: vec![] }).is_empty());
    }

    #[test]
    fn a_picture_fits_a_screen_of_its_shape_only() {
        let portrait = Some(ScreenSize { width: 393.0, height: 852.0 });
        let landscape = Some(ScreenSize { width: 852.0, height: 393.0 });
        assert!(fits_screen(1179, 2556, portrait));
        assert!(!fits_screen(1179, 2556, landscape));
        assert!(!fits_screen(1179, 2000, portrait));
        assert!(fits_screen(1179, 2556, None));
        assert!(!fits_screen(0, 2556, portrait));
    }
}
