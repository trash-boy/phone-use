//! WDA MJPEG orientation can differ from its device-point coordinate space on iPhones.
pub fn wda_frame_turned(points: Option<(f64, f64)>, pixels: (u32, u32)) -> bool {
    points.is_some_and(|(pw, ph)| (pw > ph) != (pixels.0 > pixels.1))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn p0b_wda_landscape_points_with_portrait_mjpeg_require_screenshot_fallback() {
        let points = Some((844., 390.));
        assert!(wda_frame_turned(points, (1170, 2532)));
        assert!(!wda_frame_turned(points, (2532, 1170)));
        assert!(!wda_frame_turned(Some((390., 844.)), (1170, 2532)));
        assert!(wda_frame_turned(Some((390., 844.)), (2532, 1170)));
        assert!(!wda_frame_turned(None, (1170, 2532)));
        assert_eq!(points, Some((844., 390.)), "pixel orientation never rewrites calibrated points");
    }
}
