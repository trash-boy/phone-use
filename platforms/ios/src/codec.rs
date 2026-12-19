//! Image work the executor hands to its host: decoding the phone's PNG screenshot, and cropping, scaling and encoding
//! the answer as JPEG. In the browser that is `createImageBitmap` / `OffscreenCanvas` (fast, native code, nothing in
//! the wasm bundle); natively (tests, a host tool) [`NativeCodec`] on the `image` crate.

use std::future::Future;
use std::pin::Pin;

/// A future that need not be `Send`: browser futures (JS promises) aren't
pub type LocalFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// A decoded picture, 8-bit RGBA, row by row with no padding (`rgba.len() == width * height * 4`)
#[derive(Clone, PartialEq, Eq)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for Bitmap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Bitmap({}x{})", self.width, self.height)
    }
}

/// A rectangle of a [`Bitmap`], in its pixels
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Crop {
    pub fn whole(b: &Bitmap) -> Self {
        Self { x: 0, y: 0, width: b.width, height: b.height }
    }
}

/// Immutable capture held in the host's image pipeline. Only settling and
/// pixel comparisons need a full RGBA readback into Rust.
pub trait CaptureSurface {
    fn size(&self) -> (u32, u32);
    fn pixels(&self) -> Result<Bitmap, String>;
    fn jpeg(&self, crop: Crop, out: (u32, u32), quality: u8) -> LocalFuture<'_, Result<Vec<u8>, String>>;
}

pub enum CaptureFrame {
    Pixels(Bitmap),
    Surface(Box<dyn CaptureSurface>),
}
impl CaptureFrame {
    pub fn size(&self) -> (u32, u32) {
        match self {
            Self::Pixels(b) => (b.width, b.height),
            Self::Surface(s) => s.size(),
        }
    }
    pub fn into_pixels(self) -> Result<Bitmap, String> {
        match self {
            Self::Pixels(b) => Ok(b),
            Self::Surface(s) => s.pixels(),
        }
    }
    pub(crate) async fn encode(
        &self,
        codec: &dyn ImageCodec,
        plan: &crate::imaging::ShotPlan,
    ) -> Result<Vec<u8>, String> {
        match self {
            Self::Pixels(b) => codec.encode_jpeg(b, plan.crop, plan.out, plan.quality).await,
            Self::Surface(s) => s.jpeg(plan.crop, plan.out, plan.quality).await,
        }
    }
}

/// The host's image codec. Errors are texts for the caller (an agent): say what failed
pub trait ImageCodec {
    fn decode_capture<'a>(&'a self, bytes: &'a [u8]) -> LocalFuture<'a, Result<CaptureFrame, String>> {
        Box::pin(async move { self.decode_png(bytes).await.map(CaptureFrame::Pixels) })
    }
    fn capture_video<'a>(
        &'a self,
        feed: &'a phone_use_ios_device::ScreenFeed,
    ) -> LocalFuture<'a, Result<Option<CaptureFrame>, String>> {
        Box::pin(async move { Ok(self.video_frame(feed).await?.map(CaptureFrame::Pixels)) })
    }

    /// A PNG (the phone's screenshot, about 1290×2796) decoded to RGBA. A JPEG (WDA's MJPEG frames) must decode
    /// too: tell them apart by their first bytes
    fn decode_png<'a>(&'a self, png: &'a [u8]) -> LocalFuture<'a, Result<Bitmap, String>>;

    /// `crop` of `image` scaled to `out` (width, height) and encoded as JPEG at `quality` (1–100). Scaling down
    /// should smooth (bilinear or better); scaling a small region up should keep text edges (bicubic)
    fn encode_jpeg<'a>(
        &'a self,
        image: &'a Bitmap,
        crop: Crop,
        out: (u32, u32),
        quality: u8,
    ) -> LocalFuture<'a, Result<Vec<u8>, String>>;

    /// Whether [`Self::video_frame`] can decode the phone's live screen video (HEVC). Default: no
    fn decodes_video(&self) -> bool {
        false
    }

    /// The screen now from the HID session's live video: a keyframe asked for after this call, decoded. Much faster
    /// than a PNG through the screenshot service (a fraction of a second instead of seconds over WebUSB).
    /// `Ok(None)`: none came in time (the caller takes a PNG then)
    fn video_frame<'a>(
        &'a self,
        _feed: &'a phone_use_ios_device::ScreenFeed,
    ) -> LocalFuture<'a, Result<Option<Bitmap>, String>> {
        Box::pin(async { Ok(None) })
    }
}

/// [`ImageCodec`] on the `image` crate
#[cfg(any(feature = "native-codec", test))]
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeCodec;

#[cfg(any(feature = "native-codec", test))]
impl ImageCodec for NativeCodec {
    fn decode_png<'a>(&'a self, png: &'a [u8]) -> LocalFuture<'a, Result<Bitmap, String>> {
        Box::pin(async move {
            let img = image::load_from_memory(png)
                .map_err(|e| phone_use_l10n::trf!("截图解码失败：{e}", "Decoding the screenshot failed: {e}"))?
                .into_rgba8();
            Ok(Bitmap { width: img.width(), height: img.height(), rgba: img.into_raw() })
        })
    }

    fn encode_jpeg<'a>(
        &'a self,
        bitmap: &'a Bitmap,
        crop: Crop,
        out: (u32, u32),
        quality: u8,
    ) -> LocalFuture<'a, Result<Vec<u8>, String>> {
        Box::pin(async move {
            use image::{DynamicImage, RgbaImage, codecs::jpeg::JpegEncoder, imageops::FilterType};
            let img = RgbaImage::from_raw(bitmap.width, bitmap.height, bitmap.rgba.clone())
                .ok_or_else(|| "bitmap size mismatch".to_owned())?;
            let img = DynamicImage::ImageRgba8(img).crop_imm(crop.x, crop.y, crop.width, crop.height);
            let filter =
                if out.0 > crop.width || out.1 > crop.height { FilterType::CatmullRom } else { FilterType::Triangle };
            let img =
                if (out.0, out.1) == (crop.width, crop.height) { img } else { img.resize_exact(out.0, out.1, filter) };
            let mut buf = Vec::new();
            JpegEncoder::new_with_quality(&mut buf, quality)
                .encode_image(&DynamicImage::ImageRgb8(img.into_rgb8()))
                .map_err(|e| phone_use_l10n::trf!("JPEG 编码失败：{e}", "JPEG encoding failed: {e}"))?;
            Ok(buf)
        })
    }
}
