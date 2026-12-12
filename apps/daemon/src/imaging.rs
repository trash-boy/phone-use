//! 截图缩放到点坐标、区域放大。与 toolkit 的 `imaging.py` 行为和说明文字一致。
//! 几何、说明文字和画面指纹的比较在 [`phone_use_perception::imaging`]（浏览器执行器共用）；这里是解码、缩放和 JPEG 编码

use std::io::Cursor;

use image::{DynamicImage, codecs::jpeg::JpegEncoder, imageops::FilterType};
use phone_use_ios_device::ScreenSize;
use phone_use_protocol::ImageGeometry;

pub use phone_use_perception::imaging::fmt_g;
use phone_use_perception::imaging::{Shot, plan_full, plan_region};

/// The picture (PNG or JPEG, read from its header) is portrait when the screen is, landscape when it is; square or
/// unreadable counts as fitting
pub fn shaped_like(image: &[u8], screen: ScreenSize) -> bool {
    let Ok(Ok((w, h))) = image::ImageReader::new(Cursor::new(image)).with_guessed_format().map(|r| r.into_dimensions())
    else {
        return true;
    };
    phone_use_perception::imaging::turned_like(w, h, screen)
}

/// 解码后马上转成 8 位 RGB：设备截图是 16 位 RGBA（1290×2796 解出来约 29MB），后面缩放、编码都按 RGB8 做，
/// 内存峰值和计算量都小得多；JPEG 本来也不要 alpha
fn decode(png: &[u8]) -> Result<DynamicImage, String> {
    let img = image::load_from_memory(png)
        .map_err(|e| phone_use_l10n::trf!("截图解码失败：{e}", "Decoding the screenshot failed: {e}"))?;
    Ok(DynamicImage::ImageRgb8(img.into_rgb8()))
}

fn jpeg(img: &DynamicImage, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Cursor::new(Vec::new());
    JpegEncoder::new_with_quality(&mut out, quality)
        .encode_image(img)
        .map_err(|e| phone_use_l10n::trf!("JPEG 编码失败：{e}", "JPEG encoding failed: {e}"))?;
    Ok(out.into_inner())
}

/// 缩小用三角滤波（3:1 缩小足够清晰，比 Lanczos3 快几倍）；放大小区域用 CatmullRom 保住文字边缘
fn filter_for(from: (u32, u32), to: (u32, u32)) -> FilterType {
    if to.0 > from.0 || to.1 > from.1 { FilterType::CatmullRom } else { FilterType::Triangle }
}

/// 截图工具的回答与结构化几何信息，只解码一次。
pub fn answer(
    png: &[u8],
    screen: ScreenSize,
    rect: Option<(f64, f64, f64, f64)>,
    via: &str,
) -> Result<(Vec<u8>, String, ImageGeometry), String> {
    let img = decode(png)?;
    let (jpeg, caption, geometry) = match rect {
        None => full_screen_of(&img, screen, via)?,
        Some(r) => region_of(&img, screen, r, via)?,
    };
    Ok((jpeg, caption, geometry))
}

/// 整屏缩放到点尺寸：图像像素即点坐标。返回 (jpeg, 说明文字)
pub fn full_screen(png: &[u8], screen: ScreenSize, via: &str) -> Result<(Vec<u8>, String), String> {
    let (jpeg, caption, _) = full_screen_of(&decode(png)?, screen, via)?;
    Ok((jpeg, caption))
}

fn full_screen_of(
    img: &DynamicImage,
    screen: ScreenSize,
    via: &str,
) -> Result<(Vec<u8>, String, ImageGeometry), String> {
    let Shot { out: (w, h), caption, geometry, .. } = plan_full(img.width(), img.height(), screen, via);
    let out = jpeg(&img.resize_exact(w, h, filter_for((img.width(), img.height()), (w, h))), 80)?;
    Ok((out, caption, geometry))
}

/// 从原始高清截图裁出一块并放大。返回 (jpeg, 说明文字，含坐标换算式)
pub fn region(
    png: &[u8],
    screen: ScreenSize,
    rect: (f64, f64, f64, f64),
    via: &str,
) -> Result<(Vec<u8>, String), String> {
    let (jpeg, caption, _) = region_of(&decode(png)?, screen, rect, via)?;
    Ok((jpeg, caption))
}

fn region_of(
    img: &DynamicImage,
    screen: ScreenSize,
    rect: (f64, f64, f64, f64),
    via: &str,
) -> Result<(Vec<u8>, String, ImageGeometry), String> {
    let Shot { crop: (cx, cy, cw, ch), out, caption, geometry } =
        plan_region(img.width(), img.height(), screen, rect, via)?;
    let mut crop = img.crop_imm(cx, cy, cw, ch);
    if out != (cw, ch) {
        crop = crop.resize_exact(out.0, out.1, filter_for((cw, ch), out));
    }
    Ok((jpeg(&crop, 90)?, caption, geometry))
}

/// 读取 PNG 尺寸（只读文件头，不解码像素）
pub fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    image::ImageReader::with_format(Cursor::new(png), image::ImageFormat::Png).into_dimensions().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use phone_use_protocol::ImageRegion;

    const SCREEN: ScreenSize = ScreenSize { width: 430.0, height: 932.0 };

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image::RgbImage::from_pixel(w, h, image::Rgb([30, 60, 90]))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn jpeg_size(j: &[u8]) -> (u32, u32) {
        image::load_from_memory(j).unwrap().to_rgb8().dimensions()
    }

    #[test]
    fn full_screen_is_scaled_to_points() {
        let (j, cap) = full_screen(&png(1290, 2796), SCREEN, "WDA").unwrap();
        assert_eq!(jpeg_size(&j), (430, 932));
        assert_eq!(cap, "430x932 点,图像像素即点坐标(经 WDA)");
    }

    #[test]
    fn landscape_screenshot_swaps_dimensions() {
        let (j, _) = full_screen(&png(2796, 1290), SCREEN, "HID").unwrap();
        assert_eq!(jpeg_size(&j), (932, 430));
    }

    /// iPad：屏幕尺寸还是横屏的 1024x768，截图已经是竖的，要按竖屏 768x1024 出图，不能压扁
    #[test]
    fn portrait_screenshot_with_landscape_size_is_not_squashed() {
        let land = ScreenSize { width: 1024.0, height: 768.0 };
        let (j, cap) = full_screen(&png(1536, 2048), land, "WDA").unwrap();
        assert_eq!(jpeg_size(&j), (768, 1024));
        assert_eq!(cap, "768x1024 点,图像像素即点坐标(经 WDA)");
        let (j, _) = full_screen(&png(2048, 1536), land, "WDA").unwrap();
        assert_eq!(jpeg_size(&j), (1024, 768));
    }

    /// 回归用例 #16：倍数保留 3 位有效数字（2 位会让右边缘差约 1.4 点）
    #[test]
    fn zoom_caption_uses_three_significant_digits() {
        let (j, cap) = region(&png(1290, 2796), SCREEN, (0.0, 55.0, 430.0, 40.0), "WDA").unwrap();
        assert_eq!(jpeg_size(&j).0, 1200);
        assert_eq!(
            cap,
            "区域 (0,55) 起 430x40 点,放大 2.79 倍;图中像素 (u,v) 对应屏幕点 (0+u/2.79, 55+v/2.79)(经 WDA)"
        );
    }

    #[test]
    fn png_size_reads_header() {
        assert_eq!(png_size(&png(12, 34)), Some((12, 34)));
    }

    #[test]
    fn answer_returns_structured_geometry_for_full_screen_and_region() {
        let (_, _, full) = answer(&png(1290, 2796), SCREEN, None, "WDA").unwrap();
        assert_eq!((full.width, full.height), (430, 932));
        assert_eq!((full.point_width, full.point_height), (430.0, 932.0));
        assert_eq!(full.region, ImageRegion { x: 0.0, y: 0.0, width: 430.0, height: 932.0 });
        assert_eq!(full.coordinate_scale, 1.0);

        let (_, _, zoomed) = answer(&png(1290, 2796), SCREEN, Some((0.0, 55.0, 430.0, 40.0)), "WDA").unwrap();
        assert_eq!(zoomed.width, 1200);
        assert_eq!((zoomed.point_width, zoomed.point_height), (430.0, 932.0));
        assert_eq!(zoomed.region, ImageRegion { x: 0.0, y: 55.0, width: 430.0, height: 40.0 });
        assert!((zoomed.coordinate_scale - 1200.0 / 430.0).abs() < 1e-9);
    }
}
