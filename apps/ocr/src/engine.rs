//! CPU-only PaddleOCR v5 mobile: DBNet regions, then CTC recognition.
use crate::{Line, Recognize, assets};
use image::{RgbImage, imageops};
use protobuf::Message;
use rlx_onnx_proto::onnx::{ModelProto, TensorProto, TensorProto_DataType};
use rten::{Model, RunOptions, ThreadPool};
use rten_imageproc::{BoundingRect, PointF, RetrievalMode, RotatedRect, Vec2, find_contours, min_area_rect};
use rten_tensor::{AsView, Layout, NdTensor};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    hash::{BuildHasher, RandomState},
    path::PathBuf,
    sync::Arc,
};

const DET_SIDE: u32 = 1280;
const REC_HEIGHT: usize = 48;
const REC_BATCH: usize = 8;
const REC_MAX_WIDTH: usize = 3200;

// The gateway owns one frame's hints. No raw pixels, old polygons, task
// identifiers or previous predictions live in the long-running worker.
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Batches {
    entries: BTreeMap<String, CachedRow>,
    pub(crate) reused: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    detection: Option<Detection>,
    pub(crate) detection_reused: bool,
}

// Coordinates are image pixels, never device coordinates. Store the exact
// f32 bits so an intervening JSON round trip cannot move a corner.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Detection {
    boxes: Vec<[[u32; 2]; 4]>,
    check: String,
}
impl Detection {
    fn verify(&self, generation: &RandomState, raster: &[u8; 32]) -> Option<Vec<Region>> {
        if self.boxes.len() > 1000 || self.check != generation.hash_one((raster, &self.boxes)).to_string() {
            return None;
        }
        self.boxes.iter().map(|p| Region::new(p.map(|pair| pair.map(f32::from_bits)))).collect()
    }
    fn from_regions(regions: &[Region], generation: &RandomState, raster: &[u8; 32]) -> Self {
        let boxes: Vec<_> = regions.iter().map(|r| r.polygon.map(|pair| pair.map(f32::to_bits))).collect();
        let check = generation.hash_one((raster, &boxes)).to_string();
        Self { boxes, check }
    }
}
fn raster_key(image: &RgbImage) -> [u8; 32] {
    let mut sha = Sha256::new();
    sha.update(image.width().to_le_bytes());
    sha.update(image.height().to_le_bytes());
    sha.update(image.as_raw());
    sha.finalize().into()
}
#[derive(serde::Serialize, serde::Deserialize)]
struct CachedRow {
    // Preserve exact confidence bits, including across JSON round trips.
    prediction: (String, u32),
    // JSON numbers above 2^53 cannot round-trip through every client.
    check: String,
}

fn row_key(data: &[f32], width: usize) -> String {
    // Hash the entire ordered, padded tensor, not just a bounding box or a
    // thumbnail. Even the padding width can change CTC results. Each input
    // float is from one of 256 byte values, or exactly zero for padding.
    let mut sha = Sha256::new();
    sha.update((width as u32).to_le_bytes());
    let mut block = [0u8; 4096];
    for chunk in data.chunks(block.len() / 4) {
        for (bytes, value) in block.as_chunks_mut::<4>().0.iter_mut().zip(chunk) {
            *bytes = value.to_bits().to_le_bytes();
        }
        sha.update(&block[..chunk.len() * 4]);
    }
    hex::encode(sha.finalize())
}

pub struct Paddle {
    // Reject damaged hints and those from a different worker generation.
    generation: RandomState,
    det: Model,
    rec: Model,
    labels: Vec<String>,
    options: RunOptions,
}

// The pinned Paddle export uses pre-opset-10 Slice attributes. RTen expects
// tensor inputs in starts/ends/axes order. Spatial batch normalization is now
// implicit. Translate the verified graph in memory without changing weights.
fn upgrade_recognizer(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut model: ModelProto = protobuf::parse_from_bytes(bytes).ok()?;
    let graph = model.mut_graph();
    let mut constants = vec![];
    for node in graph.mut_node().iter_mut() {
        match node.get_op_type() {
            "BatchNormalization" => {
                let index = node.get_attribute().iter().position(|a| a.get_name() == "spatial" && a.get_i() == 1)?;
                node.mut_attribute().remove(index);
            }
            "Slice" => {
                for key in ["starts", "ends", "axes"] {
                    let attr = node.get_attribute().iter().find(|a| a.get_name() == key)?;
                    let mut tensor = TensorProto::new();
                    tensor.set_name(format!("{}.{}", node.get_name(), key));
                    tensor.set_dims(vec![attr.get_ints().len() as i64]);
                    tensor.set_int64_data(attr.get_ints().to_vec());
                    tensor.set_data_type(TensorProto_DataType::INT64);
                    node.mut_input().push(tensor.get_name().to_owned());
                    constants.push(tensor);
                }
                node.clear_attribute();
            }
            _ => (),
        }
    }
    for tensor in constants {
        graph.mut_initializer().push(tensor);
    }
    model.write_to_bytes().ok()
}

impl Paddle {
    pub fn load() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os("OCR_MODEL_DIR").filter(|s| !s.is_empty())?);
        let read = |(name, digest): (&str, &str)| {
            let bytes = std::fs::read(dir.join(name)).ok()?;
            (hex::encode(Sha256::digest(&bytes)) == digest).then_some(bytes)
        };
        let det = Model::load(read(assets::DETECTOR)?).ok()?;
        let rec = Model::load(upgrade_recognizer(&read(assets::RECOGNIZER)?)?).ok()?;
        let dictionary = String::from_utf8(read(assets::DICTIONARY)?).ok()?;
        let mut labels = vec![String::new()]; // CTC blank at index zero
        labels.extend(dictionary.lines().map(str::to_owned));
        labels.push(" ".into());
        // Share one bounded pool across detection and recognition, respecting CPU quotas.
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(4));
        let options = RunOptions::default().with_thread_pool(Some(Arc::new(ThreadPool::with_num_threads(threads))));
        Some(Self { generation: RandomState::new(), det, rec, labels, options })
    }

    fn detect(&self, image: &RgbImage) -> Option<Vec<Region>> {
        let (w, h) = image.dimensions();
        let scale = (DET_SIDE as f32 / w.max(h) as f32).min(1.0);
        let align = |n: u32| ((n as f32 * scale / 32.).round() as u32).max(1) * 32;
        let (width, height) = (align(w), align(h));
        let input = if (width, height) == (w, h) {
            detector_input(image)
        } else {
            detector_input(&imageops::resize(image, width, height, imageops::FilterType::Triangle))
        };
        let result = self.det.run_one(input.into(), Some(self.options.clone())).ok()?;
        let map: NdTensor<f32, 4> = result.try_into().ok()?;
        if map.shape() != [1, 1, height as usize, width as usize] {
            return None;
        }
        let pixels: Vec<_> = map.iter().map(|&p| p > 0.3).collect();
        let mask = NdTensor::from_data([height as usize, width as usize], pixels);
        let contours = find_contours(mask.view(), RetrievalMode::List);
        let mut regions = vec![];
        for contour in contours.iter().take(1000) {
            let points: Vec<_> = contour.iter().map(|p| p.to_f32()).collect();
            let Some(rect) = min_area_rect(&points) else { continue };
            if rect.width().min(rect.height()) < 3. || box_score(&map, rect) < 0.6 {
                continue;
            }
            // DBPostProcess: expand both sides by 1.5 * area / perimeter.
            let growth = 1.5 * rect.area() / (rect.width() + rect.height());
            let rect = rect.expanded(growth, growth).orient_towards(Vec2::from_xy(0., 1.));
            let polygon = rect.corners().map(|p| {
                [
                    (p.x * w as f32 / width as f32).round().clamp(0., (w - 1) as f32),
                    (p.y * h as f32 / height as f32).round().clamp(0., (h - 1) as f32),
                ]
            });
            if let Some(region) = Region::new(polygon) {
                regions.push(region);
            }
        }
        Some(regions)
    }
}

fn detector_input(image: &RgbImage) -> NdTensor<f32, 4> {
    let (width, height) = image.dimensions();
    let mut data = Vec::with_capacity(3 * height as usize * width as usize);
    // Write contiguous BGR planes, normalizing each possible byte just once.
    for (channel, mean, std) in [(2, 0.485, 0.229), (1, 0.456, 0.224), (0, 0.406, 0.225)] {
        let normalized: [f32; 256] = std::array::from_fn(|v| (v as f32 / 255. - mean) / std);
        data.extend(image.pixels().map(|pixel| normalized[pixel[channel] as usize]));
    }
    NdTensor::from_data([1, 3, height as usize, width as usize], data)
}

fn box_score(map: &NdTensor<f32, 4>, rect: RotatedRect) -> f32 {
    let [_, _, height, width] = map.shape();
    let bounds = rect.bounding_rect().integral_bounding_rect();
    let (mut count, mut score) = (0, 0.0);
    for y in bounds.top().max(0)..=bounds.bottom().min(height as i32 - 1) {
        for x in bounds.left().max(0)..=bounds.right().min(width as i32 - 1) {
            if rect.contains(PointF::from_yx(y as f32, x as f32)) {
                score += map[[0, 0, y as usize, x as usize]];
                count += 1;
            }
        }
    }
    score / count.max(1) as f32
}

struct Region {
    polygon: [[f32; 2]; 4],
    width: usize,
    vertical: bool,
}

impl Region {
    fn new(polygon: [[f32; 2]; 4]) -> Option<Self> {
        let [a, b, c, d] = polygon;
        let distance = |p: [f32; 2], q: [f32; 2]| (p[0] - q[0]).hypot(p[1] - q[1]);
        let w = distance(a, b).max(distance(d, c));
        let h = distance(a, d).max(distance(b, c));
        if w.min(h) <= 3. {
            return None;
        }
        let vertical = h >= 1.5 * w;
        let ratio = if vertical { h / w } else { w / h };
        let width = (REC_HEIGHT as f32 * ratio).ceil().clamp(1., REC_MAX_WIDTH as f32) as usize;
        Some(Self { polygon, width, vertical })
    }

    // Resample directly from the unmodified source raster, leaving the right
    // padding at zero in the normalized BGR tensor. Keep the original polygon.
    fn sample(&self, image: &RgbImage, dst: &mut [f32], stride: usize) -> Option<()> {
        let mut corners = self.polygon;
        if self.vertical {
            corners.rotate_left(1);
        }
        let [a, b, c, d] = corners;
        let lerp = |p: [f32; 2], q: [f32; 2], t: f32| [p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t];
        for y in 0..REC_HEIGHT {
            let t = (y as f32 + 0.5) / REC_HEIGHT as f32;
            let (left, right) = (lerp(a, d, t), lerp(b, c, t));
            for x in 0..self.width {
                let [px, py] = lerp(left, right, (x as f32 + 0.5) / self.width as f32);
                let rgb = imageops::interpolate_bilinear(image, px, py)?;
                for ch in 0..3 {
                    dst[(ch * REC_HEIGHT + y) * stride + x] = rgb[2 - ch] as f32 / 127.5 - 1.;
                }
            }
        }
        Some(())
    }
}

impl Paddle {
    fn recognize_batch(&self, data: Vec<f32>, count: usize, width: usize) -> Option<Vec<(String, u32)>> {
        let input = NdTensor::from_data([count, 3, REC_HEIGHT, width], data);
        let result = self.rec.run_one(input.into(), Some(self.options.clone())).ok()?;
        let output: NdTensor<f32, 3> = result.try_into().ok()?;
        let [rows, steps, classes] = output.shape();
        if rows != count || steps == 0 || classes != self.labels.len() {
            return None;
        }
        output
            .into_data()
            .chunks_exact(steps * classes)
            .map(|scores| {
                let (text, confidence) = decode_ctc(scores, &self.labels)?;
                Some((text, confidence.to_bits()))
            })
            .collect()
    }
}

impl Recognize for Paddle {
    fn predict(&self, image: &RgbImage, mut batches: Option<&mut Batches>) -> Option<Vec<Line>> {
        let previous = batches.as_deref_mut().map(std::mem::take);
        let mut regions = if let (Some(prev), Some(out)) = (&previous, batches.as_deref_mut()) {
            // Reuse DBNet output only for byte-identical decoded rasters and
            // this exact worker. One changed pixel requires full detection.
            let key = raster_key(image);
            let hit = prev.detection.as_ref().and_then(|d| d.verify(&self.generation, &key));
            out.detection_reused = hit.is_some();
            let regions = match hit {
                Some(regions) => regions,
                None => self.detect(image)?,
            };
            out.detection = Some(Detection::from_regions(&regions, &self.generation, &key));
            regions
        } else {
            self.detect(image)?
        };
        regions.sort_by_key(|r| std::cmp::Reverse(r.width));
        let mut lines = vec![];
        let mut remaining = regions.as_slice();
        while let Some(first) = remaining.first() {
            // Keep the 18,385-class output bounded even for very long lines.
            // Reducing the 320-pixel padding floor changes predictions for short symbols.
            let width = first.width.max(320);
            let count = REC_BATCH.min(remaining.len()).min(REC_MAX_WIDTH / width);
            let (batch, tail) = remaining.split_at(count);
            remaining = tail;
            let stride = 3 * REC_HEIGHT * width;
            let mut data = vec![0.; stride * batch.len()];
            for (region, dst) in batch.iter().zip(data.chunks_exact_mut(stride)) {
                region.sample(image, dst, width)?;
            }
            // The pinned recognizer runs independent lines. Keep the original
            // padded width, compact misses in place, then restore detection order.
            let mut rows = Vec::with_capacity(count);
            let mut misses = 0;
            for i in 0..count {
                let range = i * stride..(i + 1) * stride;
                let key = previous.as_ref().map(|_| row_key(&data[range.clone()], width));
                let hit = previous.as_ref().zip(key.as_ref()).and_then(|(prev, key)| {
                    prev.entries
                        .get(key)
                        .filter(|entry| entry.check == self.generation.hash_one((key, &entry.prediction)).to_string())
                });
                if hit.is_none() {
                    if i != misses {
                        data.copy_within(range, misses * stride);
                    }
                    misses += 1;
                }
                rows.push((key, hit));
            }
            data.truncate(misses * stride);
            let mut fresh = if misses == 0 { vec![] } else { self.recognize_batch(data, misses, width)? }.into_iter();
            for (region, (key, hit)) in batch.iter().zip(rows) {
                let prediction = if let Some(entry) = hit {
                    batches.as_deref_mut()?.reused += 1;
                    entry.prediction.clone()
                } else {
                    fresh.next()?
                };
                let confidence = f32::from_bits(prediction.1);
                let text = if let (Some(out), Some(key)) = (batches.as_deref_mut(), key) {
                    let check = self.generation.hash_one((&key, &prediction)).to_string();
                    let text = prediction.0.clone();
                    out.entries.insert(key, CachedRow { prediction, check });
                    text
                } else {
                    prediction.0
                };
                lines.push(Line { text, confidence, polygon: region.polygon });
            }
        }
        // On dense pages retain the smaller row hints in preference to
        // detection metadata. The normal JSONL caps still apply to both.
        if let Some(out) = batches
            && serde_json::to_vec(&out).ok()?.len() > crate::MAX_BATCH_BYTES
        {
            out.detection = None;
        }
        Some(lines)
    }
}

fn best_class(step: &[f32]) -> Option<(usize, f32)> {
    // Reduce each block to a single integer maximum so LLVM can vectorize
    // the scan over 18,385 classes. Use the same signed key as f32::total_cmp
    // (reverse the magnitude bits for negatives), including NaNs and -0.
    const BLOCK: usize = 128;
    let key = |value: &f32| {
        let bits = value.to_bits() as i32;
        bits ^ ((bits >> 31) & i32::MAX)
    };
    let (block, scores) = step.chunks(BLOCK).enumerate().max_by_key(|(_, scores)| scores.iter().map(key).max())?;
    // Both maxima choose the last equal element, as in a single max_by.
    let (offset, &score) = scores.iter().enumerate().max_by(|(_, a), (_, b)| a.total_cmp(b))?;
    Some((block * BLOCK + offset, score))
}

fn decode_ctc(scores: &[f32], labels: &[String]) -> Option<(String, f32)> {
    let mut text = String::new();
    let (mut previous, mut total, mut count) = (0, 0., 0);
    for step in scores.chunks_exact(labels.len()) {
        let (index, score) = best_class(step)?;
        if !(0.0..=1.0).contains(&score) {
            return None;
        }
        if index != 0 && index != previous {
            text.push_str(&labels[index]);
            total += score;
            count += 1;
        }
        previous = index;
    }
    Some((text, total / count.max(1) as f32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizer_hint_binds_shape_order_padding_and_every_sample() {
        let mut data = vec![0.0; 3 * REC_HEIGHT * 320 * 2];
        data[0] = 1.0;
        let key = row_key(&data, 320);
        assert_ne!(key, row_key(&data, 640));
        assert_ne!(key, row_key(&data[..data.len() / 2], 320));
        let half = data.len() / 2;
        data.swap(0, half);
        assert_ne!(key, row_key(&data, 320));
        data.swap(0, half);
        *data.last_mut().unwrap() = -1.;
        assert_ne!(key, row_key(&data, 320));
    }

    #[test]
    fn detector_planes_match_pixel_normalization_for_every_byte() {
        let image = RgbImage::from_fn(32, 8, |x, y| {
            let value = (y * 32 + x) as u8;
            image::Rgb([value, value.reverse_bits(), !value])
        });
        let input = detector_input(&image);
        assert_eq!(input.shape(), [1, 3, 8, 32]);
        for (x, y, pixel) in image.enumerate_pixels() {
            for c in 0..3 {
                let expected = (pixel[2 - c] as f32 / 255. - [0.485, 0.456, 0.406][c]) / [0.229, 0.224, 0.225][c];
                assert_eq!(input[[0, c, y as usize, x as usize]].to_bits(), expected.to_bits());
            }
        }
    }

    #[test]
    fn ctc_argmax_matches_total_order_and_last_tie_across_blocks() {
        let check = |scores: &[f32]| {
            let reference = scores.iter().enumerate().max_by(|(_, a), (_, b)| a.total_cmp(b));
            assert_eq!(best_class(scores).map(|(i, v)| (i, v.to_bits())), reference.map(|(i, v)| (i, v.to_bits())));
        };
        check(&[]);
        check(&[-0., 0., -0.]);
        check(&[-f32::NAN, -2., -1., f32::NEG_INFINITY]);
        let mut step = vec![0.; 18_385];
        check(&step);
        for i in [0, 1, 127, 128, 255, 256, 18_383, 18_384] {
            step[i] = 0.75;
            check(&step);
        }
        step[128] = f32::INFINITY;
        check(&step);
        step[127] = f32::NAN;
        step[256] = f32::from_bits(0x7fc0_0001);
        check(&step);
    }

    #[test]
    fn ctc_collapses_repeats_except_across_blank_and_averages_kept_scores() {
        let labels = [String::new(), "中".to_owned(), " ".to_owned()];
        let scores = [
            [0.0, 1.0, 0.0],
            [0.1, 0.8, 0.1], // repeat
            [1.0, 0.0, 0.0], // blank
            [0.1, 0.75, 0.15],
            [0.25, 0.25, 0.5],
        ];
        assert_eq!(decode_ctc(scores.as_flattened(), &labels), Some(("中中 ".into(), 0.75)));
        assert_eq!(decode_ctc(&[1., 0., 0.], &labels), Some((String::new(), 0.)));
        assert!(decode_ctc(&[0., f32::NAN, 0.], &labels).is_none());
    }

    #[test]
    fn samples_source_as_normalized_bgr_and_pads_on_the_right() {
        let image = RgbImage::from_pixel(10, 10, image::Rgb([255, 0, 0]));
        let region = Region::new([[0., 0.], [9., 0.], [9., 9.], [0., 9.]]).unwrap();
        let stride = region.width + 1;
        let plane = stride * REC_HEIGHT;
        let mut data = vec![0.; 3 * plane];
        region.sample(&image, &mut data, stride).unwrap();
        assert_eq!([data[0], data[plane], data[2 * plane]], [-1., -1., 1.]);
        assert!(data.chunks_exact(stride).all(|row| row[region.width] == 0.));
    }
}
