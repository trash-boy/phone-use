//! [`Images`] on the `image` crate, for native hosts

use crate::{Images, Rect};

/// JPEG quality of screenshots (as the browser's `OffscreenCanvas`)
const QUALITY: u8 = 80;

#[derive(Debug, Clone, Copy, Default)]
pub struct NativeImages;

impl Images for NativeImages {
    /// On tokio's blocking pool: decoding a full-resolution PNG takes a while
    async fn render_jpeg(&self, image: Vec<u8>, crop: Rect, width: u32, height: u32) -> anyhow::Result<Vec<u8>> {
        tokio::task::spawn_blocking(move || render(&image, crop, width, height)).await?
    }
}

fn render(image: &[u8], crop: Rect, width: u32, height: u32) -> anyhow::Result<Vec<u8>> {
    let decoded = image::load_from_memory(image)?;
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
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, QUALITY).encode_image(&scaled.to_rgb8())?;
    Ok(out)
}
