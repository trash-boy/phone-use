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

#[test]
fn captured_surface_defers_rgba_until_explicit_pixel_evidence() {
    use std::{cell::Cell, rc::Rc, result::Result};
    struct Surface(Bitmap, Rc<Cell<usize>>);
    impl CaptureSurface for Surface {
        fn size(&self) -> (u32, u32) {
            (self.0.width, self.0.height)
        }
        fn pixels(&self) -> Result<Bitmap, String> {
            self.1.set(self.1.get() + 1);
            Ok(self.0.clone())
        }
        fn jpeg(&self, crop: Crop, out: (u32, u32), quality: u8) -> LocalFuture<'_, Result<Vec<u8>, String>> {
            NativeCodec.encode_jpeg(&self.0, crop, out, quality)
        }
    }
    block_on(async {
        let readbacks = Rc::new(Cell::new(0));
        let bitmap = NativeCodec.decode_png(&png(150, 300)).await.unwrap();
        let frame = CaptureFrame::Surface(Box::new(Surface(bitmap.clone(), readbacks.clone())));
        assert_eq!(frame.size(), (150, 300));
        let screen = ScreenSize { width: 75., height: 150. };
        for plan in [
            imaging::plan_full(150, 300, screen, "WDA"),
            imaging::plan_region(150, 300, screen, (10., 20., 30., 40.), "WDA").unwrap(),
        ] {
            let old = NativeCodec.encode_jpeg(&bitmap, plan.crop, plan.out, plan.quality).await.unwrap();
            assert!(frame.encode(&NativeCodec, &plan).await.unwrap() == old);
            assert_eq!(readbacks.get(), 0);
        }
        assert_eq!(frame.into_pixels().unwrap(), bitmap);
        assert_eq!(readbacks.get(), 1);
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

fn offline_executor() -> IosExecutor {
    use idevice::{Idevice, IdeviceError, pairing_file::PairingFile, provider::IdeviceProvider};
    use std::{future::Future, pin::Pin, sync::Arc};
    #[derive(Debug)]
    struct Offline;
    impl IdeviceProvider for Offline {
        fn connect(&self, _: u16) -> Pin<Box<dyn Future<Output = Result<Idevice, IdeviceError>> + Send>> {
            Box::pin(async { Err(IdeviceError::UnexpectedResponse("offline fixture".into())) })
        }
        fn label(&self) -> &str {
            "offline fixture"
        }
        fn get_pairing_file(&self) -> Pin<Box<dyn Future<Output = Result<PairingFile, IdeviceError>> + Send>> {
            Box::pin(async { Err(IdeviceError::UnexpectedResponse("offline fixture".into())) })
        }
    }
    let tree = phone_use_ui::Tree::of(
        &phone_use_ui::Source::from_xml(r#"<App><Button label="OLD-CACHE" x="1" y="1" width="20" height="20"/></App>"#),
        ScreenSize { width: 430., height: 932. },
    );
    let mut core = execution::CoreState::default();
    core.text_readback = Some((std::time::Instant::now(), tree));
    IosExecutor {
        core,
        input: Default::default(),
        device: Device::with_provider("TEST", Arc::new(Offline)),
        info: DeviceInfo {
            udid: "TEST".into(),
            name: "Test".into(),
            product_type: "iPhone".into(),
            product_version: "27.0".into(),
        },
        tunnel: None,
        images: std::rc::Rc::new(NativeCodec),
        options: Default::default(),
        state: State::Ready,
        screen: None,
        cache: None,
        look: Default::default(),
        apps: Default::default(),
        bundles: Default::default(),
        web_pids: Default::default(),
        touch_rotation: None,
        hid_used: None,
        viewers: 0,
        ax_restarted: None,
        unlocked_at: Some(Instant::now()),
        rotation: None,
        timings: Default::default(),
        video_off_until: None,
    }
}

#[tokio::test]
async fn p1b_ax_failure_does_not_gate_independent_inputs_or_observation() {
    let mut executor = offline_executor();
    for request in [
        Request::PressButton { button: "volume_up".into() },
        Request::Observe { limit: 0, snapshot_timeout_ms: 0 },
        Request::Screenshot { region: None },
    ] {
        executor.state = State::Error("AX unavailable".into());
        executor.screen = Some(ScreenSize { width: 430., height: 932. });
        let r = Box::pin(executor.handle(request)).await;
        let v = serde_json::to_value(r).unwrap();
        let message = v["message"].as_str().unwrap_or("");
        assert!(
            !message.contains("还没准备好") && !message.contains("isn't ready"),
            "independent action attempted AX preparation: {v}"
        );
    }
}

#[tokio::test]
async fn p0a_native_zero_age_read_never_returns_text_readback_cache() {
    let mut executor = offline_executor();
    assert!(executor.list_elements("", 20, std::time::Duration::from_secs(1), false).await.is_ok());
    assert!(
        executor.list_elements("", 20, std::time::Duration::ZERO, false).await.is_err(),
        "fresh read must attempt device I/O rather than return old text"
    );
}
