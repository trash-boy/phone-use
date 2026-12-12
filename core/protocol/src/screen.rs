//! The coordinate rule the Android (`phone-use-android`) and HarmonyOS (`phone-use-harmony`) executors share: screenshots are
//! downscaled so the long edge is at most [`MAX_SCREENSHOT_EDGE`] pixels, every coordinate in a request or answer
//! (taps, swipes, element boxes, zoom regions) is in that screenshot's pixels, and the executor maps them to the
//! display's own pixels for input. Pure geometry: what the device says about its screen stays with each executor.

use crate::{ElementData, ImageGeometry, ImageRegion};

/// Longest screenshot edge sent to the gateway
pub const MAX_SCREENSHOT_EDGE: f64 = 1280.0;
/// Longest edge of a zoomed region
pub const MAX_ZOOM_EDGE: f64 = 1600.0;

/// A region of an image in its own pixels
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// The display as it is turned now: its size in pixels and its rotation (0–3, quarter turns) when known
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Display {
    pub width: f64,
    pub height: f64,
    pub orientation: Option<u32>,
}

/// The coordinate space of the latest screenshot and the display's pixels it maps to
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub width: f64,
    pub height: f64,
    pub native_width: f64,
    pub native_height: f64,
    /// The display's rotation when the screenshot was taken, when known: a phone turned upside down keeps its size
    pub orientation: Option<u32>,
}

/// A zoomed region of the screenshot: what to crop from a bitmap and how big to render it
#[derive(Debug, Clone, PartialEq)]
pub struct Zoom {
    /// The region in the bitmap's pixels
    pub source: Rect,
    pub width: f64,
    pub height: f64,
    pub geometry: ImageGeometry,
}

impl View {
    pub fn for_native(native_width: f64, native_height: f64) -> Self {
        Self::for_display(Display { width: native_width, height: native_height, orientation: None })
    }

    pub fn for_display(d: Display) -> Self {
        let scale = (MAX_SCREENSHOT_EDGE / d.width.max(d.height)).min(1.0);
        Self {
            width: (d.width * scale).round().max(1.0),
            height: (d.height * scale).round().max(1.0),
            native_width: d.width,
            native_height: d.height,
            orientation: d.orientation,
        }
    }

    /// The display is still as it was: same size, and the same rotation when both are known
    pub fn shows(&self, d: &Display) -> bool {
        (self.native_width, self.native_height) == (d.width, d.height)
            && (self.orientation.is_none() || d.orientation.is_none() || self.orientation == d.orientation)
    }

    /// The display the screenshot was taken of
    pub fn display(&self) -> Display {
        Display { width: self.native_width, height: self.native_height, orientation: self.orientation }
    }

    pub fn sx(&self) -> f64 {
        self.native_width / self.width
    }

    pub fn sy(&self) -> f64 {
        self.native_height / self.height
    }

    /// A screenshot point → a display pixel; `None` outside the screenshot (each executor words its own error)
    pub fn to_native(&self, x: f64, y: f64) -> Option<(i64, i64)> {
        if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 || x >= self.width || y >= self.height {
            return None;
        }
        Some((
            (x * self.sx()).round().min(self.native_width - 1.0) as i64,
            (y * self.sy()).round().min(self.native_height - 1.0) as i64,
        ))
    }

    /// An element whose box is in display pixels → the element in screenshot coordinates
    pub fn element(&self, kind: impl Into<String>, label: impl Into<String>, native: Rect) -> ElementData {
        ElementData {
            kind: kind.into(),
            label: label.into(),
            x: (native.x / self.sx()).round(),
            y: (native.y / self.sy()).round(),
            width: (native.width / self.sx()).round(),
            height: (native.height / self.sy()).round(),
        }
    }

    /// The whole screenshot's geometry
    pub fn geometry(&self) -> ImageGeometry {
        ImageGeometry {
            width: self.width as u32,
            height: self.height as u32,
            point_width: self.width,
            point_height: self.height,
            region: ImageRegion { x: 0.0, y: 0.0, width: self.width, height: self.height },
            coordinate_scale: 1.0,
        }
    }

    /// A region to zoom into lies within the screenshot and is at least a pixel either way
    pub fn holds_region(&self, (x, y, w, h): (f64, f64, f64, f64)) -> bool {
        [x, y, w, h].iter().all(|v| v.is_finite())
            && x >= 0.0
            && y >= 0.0
            && w >= 1.0
            && h >= 1.0
            && x + w <= self.width
            && y + h <= self.height
    }

    /// The region (screenshot coordinates) cropped from a `bitmap_width` x `bitmap_height` picture of the display, at
    /// the bitmap's own density (a full-resolution capture shows more detail when zoomed, a smaller frame doesn't),
    /// the long edge at most [`MAX_ZOOM_EDGE`]
    pub fn zoom(&self, (x, y, w, h): (f64, f64, f64, f64), bitmap_width: f64, bitmap_height: f64) -> Zoom {
        let (bx, by) = (bitmap_width / self.width, bitmap_height / self.height);
        // (a region is at most the 1280-pixel screenshot, so the cap leaves the scale at 1 or more)
        let scale = bx.max(1.0).min(MAX_ZOOM_EDGE / w.max(h));
        let (width, height) = ((w * scale).round().max(1.0), (h * scale).round().max(1.0));
        Zoom {
            source: Rect { x: x * bx, y: y * by, width: w * bx, height: h * by },
            width,
            height,
            geometry: ImageGeometry {
                width: width as u32,
                height: height as u32,
                point_width: self.width,
                point_height: self.height,
                region: ImageRegion { x, y, width: w, height: h },
                coordinate_scale: width / w,
            },
        }
    }
}

impl ElementData {
    /// The middle of its box
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_points_map_to_display_pixels() {
        let v = View::for_native(1260.0, 2720.0);
        assert_eq!((v.width, v.height), (593.0, 1280.0));
        assert_eq!(v.to_native(0.0, 0.0), Some((0, 0)));
        assert_eq!(v.to_native(592.9, 1279.9), Some((1259, 2719)));
        assert_eq!(v.to_native(593.0, 0.0), None);
        assert_eq!(v.to_native(-1.0, 0.0), None);
        assert_eq!(v.to_native(f64::NAN, 0.0), None);
        let small = View::for_native(720.0, 1280.0);
        assert_eq!((small.width, small.height), (720.0, 1280.0));
        assert_eq!(small.to_native(10.0, 20.0), Some((10, 20)));
    }

    #[test]
    fn a_turned_display_is_not_shown() {
        let v = View::for_display(Display { width: 1080.0, height: 2400.0, orientation: Some(0) });
        assert!(v.shows(&Display { width: 1080.0, height: 2400.0, orientation: None }));
        assert!(v.shows(&v.display()));
        assert!(!v.shows(&Display { width: 1080.0, height: 2400.0, orientation: Some(2) }));
        assert!(!v.shows(&Display { width: 2400.0, height: 1080.0, orientation: Some(1) }));
        assert!(View::for_native(1080.0, 2400.0).shows(&Display {
            width: 1080.0,
            height: 2400.0,
            orientation: Some(2)
        }));
    }

    #[test]
    fn elements_map_back_to_screenshot_coordinates() {
        let v = View::for_native(1080.0, 2400.0);
        let e = v.element("Button", "OK", Rect { x: 100.0, y: 400.0, width: 880.0, height: 120.0 });
        assert_eq!((e.x, e.y, e.width, e.height), (53.0, 213.0, 469.0, 64.0));
        assert_eq!(e.center(), (287.5, 245.0));
    }

    #[test]
    fn zoom_uses_the_bitmaps_density_up_to_the_cap() {
        let v = View::for_native(1260.0, 2720.0);
        assert!(v.holds_region((0.0, 0.0, 593.0, 1280.0)));
        for bad in [(0.0, 0.0, 0.5, 10.0), (-1.0, 0.0, 10.0, 10.0), (590.0, 0.0, 10.0, 10.0), (f64::NAN, 0.0, 1.0, 1.0)]
        {
            assert!(!v.holds_region(bad), "{bad:?}");
        }
        let z = v.zoom((10.0, 20.0, 100.0, 50.0), 1260.0, 2720.0);
        assert_eq!((z.width, z.height), ((100.0 * v.sx()).round(), (50.0 * v.sx()).round()));
        assert_eq!(z.source, Rect { x: 10.0 * v.sx(), y: 20.0 * v.sy(), width: 100.0 * v.sx(), height: 50.0 * v.sy() });
        assert_eq!(z.geometry.coordinate_scale, z.width / 100.0);
        assert_eq!((z.geometry.point_width, z.geometry.point_height), (593.0, 1280.0));
        // a video frame no bigger than the screenshot: no more detail to show
        let z = v.zoom((0.0, 0.0, 100.0, 50.0), 593.0, 1280.0);
        assert_eq!((z.width, z.height), (100.0, 50.0));
        // the whole screenshot at native density would pass 1600 pixels
        let z = v.zoom((0.0, 0.0, 593.0, 1280.0), 1260.0, 2720.0);
        assert_eq!(z.height, MAX_ZOOM_EDGE);
    }
}
