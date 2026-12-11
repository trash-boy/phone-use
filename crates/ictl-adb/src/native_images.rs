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
    let cropped = decoded.crop_imm(x, y, cw, ch);
    let scaled = if (cw, ch) == (width, height) {
        cropped
    } else {
        cropped.resize_exact(width.max(1), height.max(1), image::imageops::FilterType::Triangle)
    };
    let rgb = scaled.to_rgb8();
    for quality in QUALITIES {
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality).encode_image(&rgb)?;
        if out.len() <= MAX_JPEG_BYTES {
            return Ok(out);
        }
    }
    bail!("the Android screenshot is over {} KB even at the lowest quality", MAX_JPEG_BYTES / 1024)
}
