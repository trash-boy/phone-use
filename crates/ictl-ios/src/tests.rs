//! The executor's parts that run without a phone: the native codec through a screenshot plan

use super::*;

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn jpeg_size(j: &[u8]) -> (u32, u32) {
    let img = image::load_from_memory_with_format(j, image::ImageFormat::Jpeg).unwrap();
    (img.width(), img.height())
}

/// A phone's screenshot (3 pixels a point) comes back scaled to points, and a region zoomed, with its geometry
#[test]
fn screenshots_are_scaled_to_points_through_the_codec() {
    let screen = ScreenSize { width: 130.0, height: 280.0 };
    let codec = NativeCodec;
    block_on(async {
        let bitmap = codec.decode_png(&png(390, 840)).await.unwrap();
        assert_eq!((bitmap.width, bitmap.height, bitmap.rgba.len()), (390, 840, 390 * 840 * 4));
        let full = imaging::plan_full(bitmap.width, bitmap.height, screen, "CoreDevice");
        let jpeg = codec.encode_jpeg(&bitmap, full.crop, full.out, full.quality).await.unwrap();
        assert_eq!(jpeg_size(&jpeg), (130, 280));
        let zoom = imaging::plan_region(bitmap.width, bitmap.height, screen, (10.0, 10.0, 50.0, 25.0), "x").unwrap();
        let jpeg = codec.encode_jpeg(&bitmap, zoom.crop, zoom.out, zoom.quality).await.unwrap();
        assert_eq!(jpeg_size(&jpeg), zoom.out);
        assert_eq!(zoom.out, (600, 300));
        assert!(codec.decode_png(b"not a png").await.is_err());
    });
}

/// What the gateway reads from a [`Response::Image`] is the daemon's shape
#[test]
fn image_geometry_serialises_like_the_daemon() {
    let p = imaging::plan_full(1290, 2796, ScreenSize { width: 430.0, height: 932.0 }, "CoreDevice");
    let v = serde_json::to_value(Response::Image {
        jpeg_base64: String::new(),
        caption: p.caption,
        geometry: Some(p.geometry),
    })
    .unwrap();
    assert_eq!(v["kind"], "image");
    assert_eq!(v["geometry"]["coordinate_scale"], 1.0);
    assert_eq!(v["geometry"]["region"]["width"], 430.0);
}
