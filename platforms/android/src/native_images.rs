//! [`Images`] on the `image` crate, for native hosts: decoding and encoding run on tokio's blocking pool (a
//! full-resolution PNG takes a while)

use std::sync::Arc;

use anyhow::bail;
use image::DynamicImage;

use crate::{Images, MAX_JPEG_BYTES, Rect};

/// JPEG qualities tried in turn until the picture fits [`MAX_JPEG_BYTES`] (as the browser does)
const QUALITIES: [u8; 4] = [80, 65, 50, 35];

#[derive(Debug, Clone, Copy, Default)]
pub struct NativeImages;

impl Images for NativeImages {
    type Bitmap = Arc<DynamicImage>;

    async fn decode(&self, image: Vec<u8>) -> anyhow::Result<Self::Bitmap> {
        tokio::task::spawn_blocking(move || Ok(Arc::new(image::load_from_memory(&image)?))).await?
    }

    fn rgba(&self, bitmap: &Self::Bitmap) -> Option<Vec<u8>> {
        Some(bitmap.to_rgba8().into_raw())
    }

    fn size(&self, bitmap: &Self::Bitmap) -> (u32, u32) {
        (bitmap.width(), bitmap.height())
    }

    async fn render_jpeg(&self, bitmap: &Self::Bitmap, crop: Rect, width: u32, height: u32) -> anyhow::Result<Vec<u8>> {
        let bitmap = bitmap.clone();
        tokio::task::spawn_blocking(move || render(&bitmap, crop, width, height)).await?
    }
}

fn render(decoded: &DynamicImage, crop: Rect, width: u32, height: u32) -> anyhow::Result<Vec<u8>> {
    let (w, h) = (decoded.width(), decoded.height());
    let x = (crop.x.max(0.0).round() as u32).min(w.saturating_sub(1));
    let y = (crop.y.max(0.0).round() as u32).min(h.saturating_sub(1));
    let cw = (crop.width.round() as u32).clamp(1, (w - x).max(1));
    let ch = (crop.height.round() as u32).clamp(1, (h - y).max(1));
    // Avoid copying the entire native tablet framebuffer before scaling it.
    let cropped;
    let source = if (x, y, cw, ch) == (0, 0, w, h) {
        decoded
    } else {
        cropped = decoded.crop_imm(x, y, cw, ch);
        &cropped
    };
    let rgb = if (cw, ch) == (width, height) {
        source.to_rgb8()
    } else {
        source.resize_exact(width.max(1), height.max(1), image::imageops::FilterType::Triangle).into_rgb8()
    };
    for quality in QUALITIES {
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality).encode_image(&rgb)?;
        if out.len() <= MAX_JPEG_BYTES {
            return Ok(out);
        }
    }
    bail!("the Android screenshot is over {} KB even at the lowest quality", MAX_JPEG_BYTES / 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jpeg_matches_explicit_crop_for_full_frames_and_regions() {
        let image = DynamicImage::ImageRgba8(image::RgbaImage::from_fn(47, 31, |x, y| {
            image::Rgba([(x * 5) as u8, (y * 8) as u8, (x ^ y) as u8, 255])
        }));
        for (x, y, w, h) in [(0, 0, 47, 31), (5, 7, 32, 21)] {
            let rect = Rect { x: x.into(), y: y.into(), width: w.into(), height: h.into() };
            for (width, height) in [(w, h), (23, 15)] {
                let mut reference = image.crop_imm(x, y, w, h);
                if (w, h) != (width, height) {
                    reference = reference.resize_exact(width, height, image::imageops::FilterType::Triangle);
                }
                let mut expected = Vec::new();
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut expected, 80)
                    .encode_image(&reference.to_rgb8())
                    .unwrap();
                assert_eq!(render(&image, rect, width, height).unwrap(), expected);
            }
        }
    }
}
