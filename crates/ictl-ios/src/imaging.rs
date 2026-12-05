//! Screenshot plans and picture fingerprints on the host's [`crate::ImageCodec`] bitmaps. The geometry, captions and
//! fingerprint comparisons are [`ictl_look::imaging`] (shared with the daemon); what is the browser's own is the
//! JPEG quality and the [`Bitmap`] type.

use ictl_device::ScreenSize;
use ictl_protocol::ImageGeometry;

use crate::codec::{Bitmap, Crop};

pub use ictl_look::imaging::{fits_screen, fmt_g};

/// JPEG quality of a whole screen scaled to points: tens of KB, enough to read text (the daemon uses 80)
pub const FULL_QUALITY: u8 = 70;
/// JPEG quality of a zoomed region: read for small print (the daemon uses 90)
pub const REGION_QUALITY: u8 = 85;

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

impl ShotPlan {
    fn of(s: ictl_look::imaging::Shot, quality: u8) -> Self {
        let (x, y, width, height) = s.crop;
        Self { crop: Crop { x, y, width, height }, out: s.out, quality, caption: s.caption, geometry: s.geometry }
    }
}

/// The whole screen scaled to points: image pixels are point coordinates
pub fn plan_full(img_w: u32, img_h: u32, screen: ScreenSize, via: &str) -> ShotPlan {
    ShotPlan::of(ictl_look::imaging::plan_full(img_w, img_h, screen, via), FULL_QUALITY)
}

/// A region in points, cut from the full-resolution picture and scaled so its long side is 600–1200 pixels
pub fn plan_region(
    img_w: u32,
    img_h: u32,
    screen: ScreenSize,
    rect: (f64, f64, f64, f64),
    via: &str,
) -> Result<ShotPlan, String> {
    Ok(ShotPlan::of(ictl_look::imaging::plan_region(img_w, img_h, screen, rect, via)?, REGION_QUALITY))
}

/// The fingerprint of a decoded picture
pub fn thumbnail(b: &Bitmap) -> Vec<u8> {
    ictl_look::imaging::thumbnail_rgba(b.width, b.height, &b.rgba)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ictl_look::imaging::{THUMB_H, THUMB_W};

    const SCREEN: ScreenSize = ScreenSize { width: 430.0, height: 932.0 };

    #[test]
    fn plans_carry_the_browsers_quality_and_crop() {
        let p = plan_full(1290, 2796, SCREEN, "CoreDevice");
        assert_eq!((p.crop, p.out, p.quality), (Crop { x: 0, y: 0, width: 1290, height: 2796 }, (430, 932), 70));
        let small = plan_region(1290, 2796, SCREEN, (10.0, 20.0, 50.0, 40.0), "x").unwrap();
        assert_eq!((small.crop, small.quality), (Crop { x: 30, y: 60, width: 150, height: 120 }, 85));
        assert!(plan_region(1290, 2796, SCREEN, (500.0, 0.0, 10.0, 10.0), "x").is_err());
    }

    #[test]
    fn bitmaps_are_fingerprinted() {
        let white = Bitmap { width: 96, height: 208, rgba: vec![255; 96 * 208 * 4] };
        let t = thumbnail(&white);
        assert_eq!(t.len(), (THUMB_W * THUMB_H) as usize);
        assert!(t.iter().all(|&p| p == 255));
        assert!(thumbnail(&Bitmap { width: 0, height: 0, rgba: vec![] }).is_empty());
    }
}
