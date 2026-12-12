//! Image work done by the browser's own decoders and encoders (hardware-accelerated, no WASM codecs):
//! the phone's 8–11 MB PNG screenshots or decoded video frames become a small JPEG at the size the agent wants.
//! The WAN only ever carries the JPEG.
use crate::js::{call, ctor, error, get, global_call, invoke, number, obj, resolved, truth};
use js_sys::{Array, Uint8Array};
use wasm_bindgen::JsValue;

/// The source rectangle (in the source image's pixels) and the output size
#[derive(Debug, Clone, Copy)]
pub struct Crop {
    pub sx: f64,
    pub sy: f64,
    pub sw: f64,
    pub sh: f64,
    pub width: f64,
    pub height: f64,
}

/// An `ImageBitmap` the browser decoded; closed on drop
pub struct Bitmap(JsValue);

impl Bitmap {
    /// Decodes an encoded image (`mime`: "image/png", …) off the main thread
    pub async fn decode(bytes: &[u8], mime: &str) -> Result<Self, JsValue> {
        let data = Uint8Array::from(bytes);
        let blob = ctor("Blob", &[Array::of1(&data).into(), obj(&[("type", mime.into())])])?;
        Ok(Self(resolved(global_call("createImageBitmap", &[blob])?).await?))
    }

    /// Wraps anything `drawImage` takes (a `VideoFrame`, an `ImageBitmap`, a canvas)
    pub async fn from_source(source: &JsValue) -> Result<Self, JsValue> {
        Ok(Self(resolved(global_call("createImageBitmap", std::slice::from_ref(source))?).await?))
    }

    /// The `ImageBitmap`, for `drawImage`
    pub fn js(&self) -> &JsValue {
        &self.0
    }

    pub fn width(&self) -> f64 {
        number(&self.0, "width")
    }

    pub fn height(&self) -> f64 {
        number(&self.0, "height")
    }

    /// Draws `crop` of the bitmap at its output size and encodes JPEG, lowering the quality until it fits
    /// `max_bytes` (an error if even the lowest doesn't)
    pub async fn jpeg(&self, crop: Crop, max_bytes: usize) -> Result<Vec<u8>, JsValue> {
        let (w, h) = (crop.width.round().max(1.0), crop.height.round().max(1.0));
        let canvas = ctor("OffscreenCanvas", &[w.into(), h.into()])?;
        let context = call(&canvas, "getContext", &["2d".into()])?;
        if !truth(&context) {
            return Err(error("Screenshot canvas unavailable"));
        }
        // smoothing on: downscaling 3× from the phone's pixels to points needs it to keep text legible
        crate::js::set(&context, "imageSmoothingQuality", &"high".into());
        let mut args = vec![self.0.clone()];
        args.extend([crop.sx, crop.sy, crop.sw, crop.sh, 0.0, 0.0, w, h].map(JsValue::from_f64));
        call(&context, "drawImage", &args)?;
        for quality in [0.75, 0.6, 0.45, 0.3] {
            let blob =
                invoke(&canvas, "convertToBlob", &[obj(&[("type", "image/jpeg".into()), ("quality", quality.into())])])
                    .await?;
            if number(&blob, "size") as usize <= max_bytes {
                return Ok(Uint8Array::new(&invoke(&blob, "arrayBuffer", &[]).await?).to_vec());
            }
        }
        Err(error("Screenshot too large even at the lowest JPEG quality"))
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        if truth(&get(&self.0, "close")) {
            let _ = call(&self.0, "close", &[]);
        }
    }
}
