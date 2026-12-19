//! Persistent single-raster JSONL worker. Never include image or model data in errors.
mod assets;
mod engine;
#[cfg(test)]
mod tests;

use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    DynamicImage, ImageDecoder, ImageFormat, RgbImage,
    codecs::{jpeg::JpegDecoder, png::PngDecoder},
};
use serde::Serialize;
use serde_json::Value;
use std::{
    io::{self, BufRead, Cursor, Read, Write},
    panic::{AssertUnwindSafe, catch_unwind},
    process::ExitCode,
};

const MAX_INPUT_LINE_BYTES: usize = 24 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_IMAGE_PIXELS: u32 = 24_000_000;
const MAX_DIMENSION: u32 = 8192;
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_LINES: usize = 512;
const MAX_BATCH_BYTES: usize = 64 * 1024;
const MAX_TEXT_CHARS: usize = 2048;

#[derive(Clone, Serialize)]
struct Line {
    text: String,
    confidence: f32,
    polygon: [[f32; 2]; 4],
}

impl Line {
    fn min_coord(&self, axis: usize) -> f32 {
        self.polygon.iter().map(|p| p[axis]).fold(f32::INFINITY, f32::min)
    }
}

#[derive(Serialize)]
struct Response<'a> {
    id: &'a str,
    width: u32,
    height: u32,
    lines: Vec<Line>,
    truncated: bool,
    // Internal gateway/worker sidecar, never part of model evidence.
    #[serde(skip_serializing_if = "Option::is_none")]
    batches: Option<engine::Batches>,
}

fn decode_image(encoded: &str) -> Option<RgbImage> {
    if encoded.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 {
        return None;
    }
    let bytes = STANDARD.decode(encoded).ok()?;
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let format = image::guess_format(&bytes).ok()?;
    let reader = Cursor::new(bytes);
    let decoder: Box<dyn ImageDecoder> = match format {
        ImageFormat::Jpeg => Box::new(JpegDecoder::new(reader).ok()?),
        ImageFormat::Png => {
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(MAX_DIMENSION);
            limits.max_image_height = Some(MAX_DIMENSION);
            limits.max_alloc = Some(u64::from(MAX_IMAGE_PIXELS) * 8);
            let png = PngDecoder::with_limits(reader, limits).ok()?;
            if png.is_apng().ok()? {
                return None;
            }
            Box::new(png)
        }
        _ => return None,
    };
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 || w.max(h) > MAX_DIMENSION || w * h > MAX_IMAGE_PIXELS {
        return None;
    }
    // Do not apply EXIF orientation: coordinates refer to the encoded raster.
    Some(DynamicImage::from_decoder(decoder).ok()?.into_rgb8())
}

/// A full-width prefix keeps the origin and scale of the original raster.
/// Validate the complete image first, then reuse its contiguous RGB storage.
fn input_raster(request: &Value) -> Option<RgbImage> {
    let image = decode_image(request.get("imageBase64")?.as_str()?)?;
    let Some(rows) = request.get("topRows") else { return Some(image) };
    let rows = u32::try_from(rows.as_u64()?).ok()?;
    let (width, height) = image.dimensions();
    if rows == 0 || rows >= height || request.get("batches").is_some() {
        return None;
    }
    let mut pixels = image.into_raw();
    pixels.truncate((width * rows * 3) as usize);
    RgbImage::from_raw(width, rows, pixels)
}

fn response<'a>(id: &'a str, (width, height): (u32, u32), mut lines: Vec<Line>) -> Option<Response<'a>> {
    let mut result = Response { id, width, height, lines: vec![], truncated: false, batches: None };
    for line in &lines {
        if !(0.0..=1.0).contains(&line.confidence)
            || line.polygon.iter().any(|[x, y]| !(0.0..=width as f32).contains(x) || !(0.0..=height as f32).contains(y))
        {
            return None;
        }
    }
    lines.retain(|line| !line.text.trim().is_empty());
    for line in &mut lines {
        if let Some((index, _)) = line.text.char_indices().nth(MAX_TEXT_CHARS) {
            line.text.truncate(index);
            result.truncated = true;
        }
    }
    lines.sort_by(|a, b| {
        a.min_coord(1).total_cmp(&b.min_coord(1)).then_with(|| a.min_coord(0).total_cmp(&b.min_coord(0)))
    });
    // Include the newline, commas and the longer of the two possible bools.
    let mut size = serde_json::to_vec(&result).ok()?.len() + 1;
    for line in lines {
        size += serde_json::to_vec(&line).ok()?.len() + usize::from(!result.lines.is_empty());
        if result.lines.len() == MAX_LINES || size > MAX_OUTPUT_BYTES {
            result.truncated = true;
            break;
        }
        result.lines.push(line);
    }
    Some(result)
}

trait Recognize {
    fn predict(&self, image: &RgbImage, batches: Option<&mut engine::Batches>) -> Option<Vec<Line>>;
}

fn serve<E: Recognize>(
    mut source: impl BufRead,
    mut output: impl Write,
    factory: impl Fn() -> Option<E>,
) -> io::Result<()> {
    let mut engine = None;
    let mut input = Vec::new();
    loop {
        input.clear();
        let size = source.by_ref().take(MAX_INPUT_LINE_BYTES as u64 + 1).read_until(b'\n', &mut input)?;
        if size == 0 {
            return Ok(());
        }
        let request = if size > MAX_INPUT_LINE_BYTES {
            if !input.ends_with(b"\n") {
                source.skip_until(b'\n')?;
            }
            None
        } else {
            serde_json::from_slice::<Value>(&input).ok()
        };
        let id = request
            .as_ref()
            .and_then(|r| r.get("id"))
            .and_then(Value::as_str)
            .filter(|id| (1..=128).contains(&id.chars().count()))
            .unwrap_or_default();
        let result = catch_unwind(AssertUnwindSafe(|| {
            if id.is_empty() {
                return None;
            }
            let image = input_raster(request.as_ref()?)?;
            if engine.is_none() {
                engine = factory();
            }
            let mut batches = request
                .as_ref()?
                .get("batches")
                .filter(|b| b.is_object())
                .filter(|b| b.to_string().len() <= MAX_BATCH_BYTES)
                .and_then(|b| serde_json::from_value(b.clone()).ok());
            let predictions = engine.as_ref()?.predict(&image, batches.as_mut())?;
            let mut reply = response(id, image.dimensions(), predictions)?;
            // Never truncate ordinary evidence or bypass the text/output caps
            // to make room for an optional optimization.
            if !reply.truncated
                && let Some(batches) = batches
                && serde_json::to_vec(&batches).ok()?.len() <= MAX_BATCH_BYTES
            {
                reply.batches = Some(batches);
                if serde_json::to_vec(&reply).ok()?.len() >= MAX_OUTPUT_BYTES {
                    reply.batches = None;
                }
            }
            Some(reply)
        }));
        if result.is_err() {
            engine = None;
        }
        match result {
            Ok(Some(value)) => serde_json::to_writer(&mut output, &value)?,
            _ => serde_json::to_writer(&mut output, &serde_json::json!({"id": id, "error": "OCR request failed"}))?,
        }
        output.write_all(b"\n")?;
        output.flush()?;
    }
}

// Retain a dedicated protocol descriptor. No diagnostics, including those from
// dependencies or panic hooks, may reach the parent or corrupt the stream.
#[cfg(unix)]
fn protocol_output() -> io::Result<std::fs::File> {
    use std::{fs::File, os::fd::AsFd};
    let protocol = io::stdout().as_fd().try_clone_to_owned()?;
    let sink = File::options().write(true).open("/dev/null")?;
    rustix::stdio::dup2_stdout(&sink)?;
    rustix::stdio::dup2_stderr(&sink)?;
    Ok(File::from(protocol))
}

fn main() -> ExitCode {
    #[cfg(unix)]
    let Ok(output) = protocol_output() else { return ExitCode::FAILURE };
    #[cfg(not(unix))]
    let output = io::stdout().lock();
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next()) {
        (None, None) if serve(io::stdin().lock(), io::BufWriter::new(output), engine::Paddle::load).is_ok() => {
            ExitCode::SUCCESS
        }
        (Some(arg), None) if arg == "--prepare" && engine::Paddle::load().is_some() => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    }
}
