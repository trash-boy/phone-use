//! CPU-only PaddleOCR v5 mobile: DBNet regions, then CTC recognition.
use crate::{Line, Recognize, assets};
use image::{RgbImage, imageops};
use protobuf::Message;
use rlx_onnx_proto::onnx::{ModelProto, TensorProto, TensorProto_DataType};
use rten::{Model, RunOptions, ThreadPool};
use rten_imageproc::{BoundingRect, PointF, RetrievalMode, RotatedRect, Vec2, find_contours, min_area_rect};
use rten_tensor::{AsView, Layout, NdTensor};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, sync::Arc};

const DET_SIDE: u32 = 1280;
const REC_HEIGHT: usize = 48;
const REC_BATCH: usize = 8;
const REC_MAX_WIDTH: usize = 3200;

pub struct Paddle {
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
        let options = RunOptions::default().with_thread_pool(Some(Arc::new(ThreadPool::with_num_threads(2))));
        Some(Self { det, rec, labels, options })
    }

    fn detect(&self, image: &RgbImage) -> Option<Vec<Region>> {
        let (w, h) = image.dimensions();
        let scale = (DET_SIDE as f32 / w.max(h) as f32).min(1.0);
        let align = |n: u32| ((n as f32 * scale / 32.).round() as u32).max(1) * 32;
        let (width, height) = (align(w), align(h));
        let resized = imageops::resize(image, width, height, imageops::FilterType::Triangle);
        let shape = [1, 3, height as usize, width as usize];
        let input = NdTensor::from_fn(shape, |[_, c, y, x]| {
            let bgr = resized.get_pixel(x as u32, y as u32)[2 - c];
            (bgr as f32 / 255. - [0.485, 0.456, 0.406][c]) / [0.229, 0.224, 0.225][c]
        });
        let result = self.det.run_one(input.into(), Some(self.options.clone())).ok()?;
        let map: NdTensor<f32, 4> = result.try_into().ok()?;
        if map.shape() != [1, 1, height as usize, width as usize] {
            return None;
        }
        let mask = NdTensor::from_fn([height as usize, width as usize], |[y, x]| map[[0, 0, y, x]] > 0.3);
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

impl Recognize for Paddle {
    fn predict(&self, image: &RgbImage) -> Option<Vec<Line>> {
        let mut regions = self.detect(image)?;
        regions.sort_by_key(|r| std::cmp::Reverse(r.width));
        let mut lines = vec![];
        let mut remaining = regions.as_slice();
        while let Some(first) = remaining.first() {
            // Keep the 18,385-class output bounded even for very long lines.
            // The widest crop determines padding for every item in this batch.
            let width = first.width.max(320);
            let count = REC_BATCH.min(remaining.len()).min(REC_MAX_WIDTH / width);
            let (batch, tail) = remaining.split_at(count);
            remaining = tail;
            let stride = 3 * REC_HEIGHT * width;
            let mut data = vec![0.; stride * batch.len()];
            for (region, dst) in batch.iter().zip(data.chunks_exact_mut(stride)) {
                region.sample(image, dst, width)?;
            }
            let input = NdTensor::from_data([batch.len(), 3, REC_HEIGHT, width], data);
            let result = self.rec.run_one(input.into(), Some(self.options.clone())).ok()?;
            let output: NdTensor<f32, 3> = result.try_into().ok()?;
            let [count, steps, classes] = output.shape();
            if count != batch.len() || steps == 0 || classes != self.labels.len() {
                return None;
            }
            for (scores, region) in output.into_data().chunks_exact(steps * classes).zip(batch) {
                let (text, confidence) = decode_ctc(scores, &self.labels)?;
                lines.push(Line { text, confidence, polygon: region.polygon });
            }
        }
        Some(lines)
    }
}

fn decode_ctc(scores: &[f32], labels: &[String]) -> Option<(String, f32)> {
    let mut text = String::new();
    let (mut previous, mut total, mut count) = (0, 0., 0);
    for step in scores.chunks_exact(labels.len()) {
        let (index, &score) = step.iter().enumerate().max_by(|(_, a), (_, b)| a.total_cmp(b))?;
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
