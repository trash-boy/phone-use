use super::*;
use image::Rgb;
use serde_json::json;
use std::{cell::Cell, io::BufReader};

fn raster(width: u32, format: ImageFormat) -> Vec<u8> {
    let image = RgbImage::from_pixel(width, 40, Rgb([255, 0, 0]));
    let mut output = Cursor::new(vec![]);
    image.write_to(&mut output, format).unwrap();
    output.into_inner()
}

fn request(id: &str) -> String {
    let encoded = STANDARD.encode(raster(80, ImageFormat::Png));
    format!("{}\n", json!({"id":id, "imageBase64":encoded}))
}

fn line(text: &str, x: f32, y: f32) -> Line {
    Line { text: text.to_owned(), confidence: 0.95, polygon: [[x, y], [x + 10., y], [x + 10., y + 5.], [x, y + 5.]] }
}

struct Fake(Option<Vec<Line>>);
impl Recognize for Fake {
    fn predict(&self, image: &RgbImage, _: Option<&mut engine::Batches>) -> Option<Vec<Line>> {
        assert_eq!(image.dimensions(), (80, 40));
        assert_eq!(image.get_pixel(0, 0).0, [255, 0, 0]);
        self.0.clone()
    }
}

fn exchange(input: impl BufRead, prediction: Option<Vec<Line>>) -> (Vec<Value>, usize) {
    let calls = Cell::new(0);
    let mut output = vec![];
    serve(input, &mut output, || {
        calls.set(calls.get() + 1);
        Some(Fake(prediction.clone()))
    })
    .unwrap();
    let replies = output
        .split_inclusive(|b| *b == b'\n')
        .map(|bytes| {
            assert!(bytes.ends_with(b"\n") && bytes.len() <= MAX_OUTPUT_BYTES);
            serde_json::from_slice(bytes).unwrap()
        })
        .collect();
    (replies, calls.get())
}

#[test]
fn preserves_raster_unicode_ids_and_reuses_engine() {
    let input = request("0") + &request("中文");
    let (replies, loads) = exchange(input.as_bytes(), Some(vec![line("中文 Settings", 5., 4.)]));
    assert_eq!(loads, 1);
    assert_eq!(
        replies[0],
        json!({
            "id":"0", "width":80, "height":40, "truncated":false,
            "lines":[{"text":"中文 Settings", "confidence":0.95, "polygon":[[5.,4.],[15.,4.],[15.,9.],[5.,9.]]}]
        })
    );
    assert_eq!(replies[1]["id"], "中文");
}

#[test]
fn top_rows_preserve_both_edges_and_never_carry_over_to_another_request() {
    let mut pixels = RgbImage::new(81, 40);
    pixels.put_pixel(0, 0, Rgb([1, 2, 3]));
    pixels.put_pixel(80, 16, Rgb([4, 5, 6]));
    pixels.put_pixel(20, 17, Rgb([7, 8, 9]));
    let mut encoded = Cursor::new(Vec::new());
    pixels.write_to(&mut encoded, ImageFormat::Png).unwrap();
    let mut req = json!({"id":"display", "imageBase64":STANDARD.encode(encoded.into_inner()), "topRows":17});
    let band = input_raster(&req).unwrap();
    assert_eq!(band.dimensions(), (81, 17));
    assert_eq!(band.as_raw(), &pixels.as_raw()[..81 * 17 * 3]);
    let mut input = format!("{req}\n");
    req["batches"] = json!({});
    input.push_str(&format!("{req}\n"));
    req.as_object_mut().unwrap().remove("batches");
    for bad in [json!(0), json!(-1), json!(40), json!(41), json!(1.5), json!("17"), json!(u64::MAX), Value::Null] {
        req["topRows"] = bad;
        input.push_str(&format!("{req}\n"));
    }
    req.as_object_mut().unwrap().remove("topRows");
    input.push_str(&format!("{req}\n"));
    struct ReportSize;
    impl Recognize for ReportSize {
        fn predict(&self, image: &RgbImage, hints: Option<&mut engine::Batches>) -> Option<Vec<Line>> {
            assert!(hints.is_none());
            Some(vec![line("6", 70., (image.height() - 6) as f32)])
        }
    }
    let mut output = Vec::new();
    serve(input.as_bytes(), &mut output, || Some(ReportSize)).unwrap();
    let replies: Vec<Value> =
        output.split_inclusive(|b| *b == b'\n').map(|bytes| serde_json::from_slice(bytes).unwrap()).collect();
    assert_eq!(replies[0]["height"], 17);
    assert_eq!(replies[0]["lines"][0]["polygon"][2], json!([80., 16.]));
    assert_eq!(replies.len(), 11);
    assert!(replies[1..10].iter().all(|v| v["error"].is_string()));
    assert_eq!(replies[10]["height"], 40);
}

#[test]
fn stable_top_then_left_order_and_blank_filter() {
    let lines = vec![
        line("bottom", 2., 20.),
        line("right", 40., 4.),
        line("  \n", 0., 0.),
        line("left", 2., 4.),
        line("tie", 2., 4.),
    ];
    let result = response("order", (80, 40), lines).unwrap();
    let words: Vec<_> = result.lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(words, ["left", "tie", "right", "bottom"]);
}

#[test]
fn rejects_bad_ids_and_non_objects_before_loading() {
    let input = format!("[]\n{{\"id\":42}}\n{{\"id\":\"\\ud800\"}}\n{}{}", request(""), request(&"中".repeat(129)));
    let (replies, loads) = exchange(input.as_bytes(), Some(vec![]));
    assert_eq!(loads, 0);
    assert_eq!(replies, vec![json!({"id":"", "error":"OCR request failed"}); 5]);
}

#[test]
fn generic_failures_recover_and_do_not_leak_contents() {
    let input = format!(
        "{{secret malformed\n{{\"id\":\"bad\",\"imageBase64\":\"#\"}}\n{{\"id\":\"data\",\"imageBase64\":\"{}\"}}\n{}",
        STANDARD.encode("secret"),
        request("ok")
    );
    let (replies, loads) = exchange(input.as_bytes(), Some(vec![]));
    assert_eq!(loads, 1);
    assert_eq!(replies.len(), 4);
    for (reply, id) in replies.iter().zip(["", "bad", "data"]) {
        assert_eq!(*reply, json!({"id":id, "error":"OCR request failed"}));
    }
    assert_eq!(replies[3]["lines"], json!([]));
    let (errors, _) = exchange(request("failure").as_bytes(), None);
    assert_eq!(errors, [json!({"id":"failure", "error":"OCR request failed"})]);
}

#[test]
fn accepts_jpeg_but_rejects_oversized_and_animated_rasters() {
    let jpeg = STANDARD.encode(raster(80, ImageFormat::Jpeg));
    assert_eq!(decode_image(&jpeg).unwrap().dimensions(), (80, 40));
    let wide = STANDARD.encode(raster(MAX_DIMENSION + 1, ImageFormat::Png));
    let mut animated = raster(80, ImageFormat::Png);
    // acTL: two declared frames, loop forever, valid CRC, immediately after IHDR.
    animated.splice(33..33, *b"\0\0\0\x08acTL\0\0\0\x02\0\0\0\0\xf3\x8d\x93\x70");
    for image in [wide, STANDARD.encode(animated)] {
        let input = json!({"id":"raster", "imageBase64":image}).to_string();
        let (replies, loads) = exchange(input.as_bytes(), Some(vec![]));
        assert_eq!(loads, 0);
        assert_eq!(replies, [json!({"id":"raster", "error":"OCR request failed"})]);
    }
}

#[test]
fn drains_one_entire_oversize_message_before_resuming() {
    let input = io::repeat(b'x')
        .take(MAX_INPUT_LINE_BYTES as u64 + 100)
        .chain(Cursor::new(request("fragment") + &request("after")));
    let (replies, loads) = exchange(BufReader::new(input), Some(vec![]));
    assert_eq!(loads, 1);
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0], json!({"id":"", "error":"OCR request failed"}));
    assert_eq!(replies[1]["id"], "after");
}

#[test]
fn invalid_polygons_or_scores_reject_entire_prediction() {
    // Array shape and the text/score/polygon association are enforced by Line.
    for (x, y, score) in [
        (-1., 0., 0.5),
        (75., 0., 0.5),
        (0., 36., 0.5),
        (0., f32::NAN, 0.5),
        (0., 0., -0.1),
        (0., 0., 1.1),
        (0., 0., f32::INFINITY),
        (0., 0., f32::NAN),
    ] {
        let mut bad = line("secret", x, y);
        bad.confidence = score;
        assert!(response("invalid", (80, 40), vec![line("secret", 0., 0.), bad]).is_none());
    }
}

#[test]
fn line_limit_and_unicode_text_limit_are_reported() {
    let item = line(&"中".repeat(MAX_TEXT_CHARS + 1), 0., 0.);
    let result = response("chars", (80, 40), vec![item]).unwrap();
    assert!(result.truncated);
    assert_eq!(result.lines[0].text, "中".repeat(MAX_TEXT_CHARS));
    let result = response("lines", (80, 40), vec![line("x", 0., 0.); MAX_LINES + 1]).unwrap();
    assert!(result.truncated);
    assert_eq!(result.lines.len(), MAX_LINES);
}

#[test]
fn byte_limit_includes_json_escaping_final_boolean_and_newline() {
    let item = line(&"\"中".repeat(900), 0., 0.);
    let mut result = response("bytes", (80, 40), vec![item.clone(); MAX_LINES]).unwrap();
    assert!(result.truncated && result.lines.len() < MAX_LINES);
    let size = serde_json::to_vec(&result).unwrap().len() + 1;
    assert!(size <= MAX_OUTPUT_BYTES);
    result.truncated = false;
    result.lines.push(item);
    assert!(serde_json::to_vec(&result).unwrap().len() + 1 > MAX_OUTPUT_BYTES);
}

#[cfg(unix)]
#[test]
fn isolates_stdout_and_stderr_from_protocol() {
    const CHILD: &str = "OCR_TEST_DESCRIPTOR_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let mut protocol = protocol_output().unwrap();
        io::stdout().write_all(b"secret stdout\n").unwrap();
        io::stderr().write_all(b"secret stderr\n").unwrap();
        protocol.write_all(b"protocol\n").unwrap();
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::isolates_stdout_and_stderr_from_protocol", "--nocapture"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.ends_with("protocol\n") && !stdout.contains("secret"));
    assert!(output.stderr.is_empty());
}

#[test]
#[ignore = "requires OCR_MODEL_DIR with pinned PP-OCRv5 assets"]
fn mobile_models_read_chinese_and_english() {
    let bytes = include_bytes!("../../gateway/tests/fixtures/ocr-bilingual.png");
    let image = decode_image(&STANDARD.encode(bytes)).unwrap();
    let paddle = engine::Paddle::load().unwrap();
    let lines = paddle.predict(&image, None).unwrap();
    let result = response("fixture", image.dimensions(), lines).unwrap();
    let text: String = result.lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(text.replace(' ', ""), "设置中心Phone123");
    assert!(result.lines.iter().all(|l| l.confidence > 0.5));
    let expected = serde_json::to_value(result).unwrap();
    let predict = |hints: &mut engine::Batches| {
        let lines = paddle.predict(&image, Some(hints)).unwrap();
        let actual = response("fixture", image.dimensions(), lines).unwrap();
        assert_eq!(serde_json::to_value(actual).unwrap(), expected);
    };
    let mut hints = engine::Batches::default();
    predict(&mut hints);
    assert_eq!(hints.reused, 0);
    let mut json = serde_json::to_value(&hints).unwrap();
    let mut warm = serde_json::from_value(json.clone()).unwrap();
    predict(&mut warm);
    assert!(warm.reused > 0 && warm.detection_reused);
    let mut forged = json.clone();
    forged["detection"]["boxes"][0][0][0] = json!(u32::MAX);
    let mut forged = serde_json::from_value(forged).unwrap();
    predict(&mut forged);
    assert!(!forged.detection_reused);
    let mut changed = image.clone();
    changed.get_pixel_mut(0, 0).0[0] ^= 1;
    let _ = paddle.predict(&changed, Some(&mut warm)).unwrap();
    assert!(!warm.detection_reused);
    for batch in json["entries"].as_object_mut().unwrap().values_mut() {
        batch["prediction"][0] = json!("incorrect text");
    }
    let mut corrupt = serde_json::from_value(json).unwrap();
    predict(&mut corrupt);
    assert_eq!(corrupt.reused, 0);

    // Make a list taller than one recognition batch. Change the first row of
    // digits but not the repeated rows: this exercises both compaction and
    // restoring the latest polygons for identical text at different positions.
    let mut list = RgbImage::new(image.width(), image.height() * 6);
    for row in 0..6 {
        image::imageops::replace(&mut list, &image, 0, i64::from(row * image.height()));
    }
    let mut rows = engine::Batches::default();
    let before = paddle.predict(&list, Some(&mut rows)).unwrap();
    for y in 80..160 {
        for x in 216..image.width() {
            list.put_pixel(x, y, image::Rgb([255; 3]));
        }
    }
    let full = paddle.predict(&list, None).unwrap();
    let partial = paddle.predict(&list, Some(&mut rows)).unwrap();
    assert!(rows.reused > 0 && rows.reused < full.len(), "{} of {} rows", rows.reused, full.len());
    assert_ne!(serde_json::to_vec(&before).unwrap(), serde_json::to_vec(&full).unwrap());
    assert_eq!(serde_json::to_vec(&partial).unwrap(), serde_json::to_vec(&full).unwrap());
}
