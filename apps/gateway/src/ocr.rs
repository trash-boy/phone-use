//! Serialized, persistent PaddleOCR subprocess. Images remain inside the OCR boundary.
use crate::error::{ApiError, Result};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    io::Cursor,
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
};
use tokio_util::sync::CancellationToken;

const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_REPLY_BYTES: usize = 1024 * 1024;
const MAX_LINES: usize = 512;
const MAX_CACHED_REFERENCES: usize = 6;
const MAX_REFERENCE_CACHE_BYTES: usize = 512 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const READY_TTL: Duration = Duration::from_secs(30);
const RETRY_AFTER: Duration = Duration::from_secs(2);

pub struct Ocr {
    worker: std::path::PathBuf,
    model_dir: Option<std::path::PathBuf>,
    // Owned by a spawned exchange while a request is in flight, so a caller's
    // cancellation never kills a worker that is mid-recognition.
    process: Arc<Mutex<Option<Worker>>>,
    // Held by the probe itself, not the HTTP caller. Short waits and cancelled
    // requests never start duplicate inference or leave an abandoned probe.
    readiness: Arc<Mutex<Option<(Instant, bool)>>>,
    references: Mutex<ReferenceCache>,
    timeout: Duration,
}
#[derive(Default)]
struct ReferenceCache {
    entries: VecDeque<CachedReference>,
    bytes: usize,
}
struct CachedReference {
    hash: [u8; 32],
    evidence: Value,
    bytes: usize,
}
impl ReferenceCache {
    fn get(&mut self, hash: &[u8; 32]) -> Option<Value> {
        let index = self.entries.iter().position(|entry| &entry.hash == hash)?;
        let entry = self.entries.remove(index)?;
        let evidence = entry.evidence.clone();
        self.entries.push_back(entry);
        Some(evidence)
    }
    fn insert(&mut self, hash: [u8; 32], evidence: Value) {
        let bytes = evidence.to_string().len();
        if bytes > MAX_REFERENCE_CACHE_BYTES {
            return;
        }
        while self.entries.len() >= MAX_CACHED_REFERENCES || self.bytes + bytes > MAX_REFERENCE_CACHE_BYTES {
            if let Some(oldest) = self.entries.pop_front() {
                self.bytes -= oldest.bytes;
            }
        }
        self.bytes += bytes;
        self.entries.push_back(CachedReference { hash, evidence, bytes });
    }
}
/// One task's last recognizer batches, never a screenshot or coordinate map.
/// Taken before awaiting the worker, so cancellation cannot publish late hints.
#[derive(Default)]
pub(crate) struct LiveBatches {
    previous: Option<(Instant, (u32, u32), Value)>,
    pub(crate) reused: u64,
    // One-shot hint for the local result check. Never cache a cropped batch.
    calculator_rows: Option<u32>,
}
impl LiveBatches {
    pub(crate) fn calculator_result(rows: u32) -> Self {
        Self { calculator_rows: Some(rows), ..Self::default() }
    }

    fn take(&mut self, dimensions: (u32, u32)) -> Value {
        self.reused = 0;
        self.previous
            .take()
            .filter(|(at, size, _)| *size == dimensions && at.elapsed() < Duration::from_secs(30))
            .map_or_else(|| json!({}), |(_, _, batches)| batches)
    }
    fn store(&mut self, dimensions: (u32, u32), batches: Value) {
        if batches.is_object() && batches.to_string().len() <= 64 * 1024 {
            self.reused = batches["reused"].as_u64().unwrap_or(0);
            self.previous = Some((Instant::now(), dimensions, batches));
        }
    }
}
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
enum WorkerHint {
    Batches(Value),
    TopRows(u32),
}

struct Worker {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    id: String,
    width: u32,
    height: u32,
    lines: Vec<Line>,
    truncated: bool,
    #[serde(default)]
    batches: Value,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    text: String,
    confidence: f64,
    polygon: Vec<[f64; 2]>,
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Mapping {
    offset_x: f64,
    offset_y: f64,
    scale_x: f64,
    scale_y: f64,
}

fn default_worker(executable: Option<&std::path::Path>) -> std::path::PathBuf {
    const NAME: &str = "phone-use-ocr";
    executable.map(|exe| exe.with_file_name(NAME)).filter(|file| file.is_file()).unwrap_or_else(|| NAME.into())
}

impl Ocr {
    pub fn new(env: &HashMap<String, String>) -> Self {
        let path = |key: &str| env.get(key).filter(|s| !s.trim().is_empty()).map(std::path::PathBuf::from);
        Self {
            worker: path("OCR_WORKER").unwrap_or_else(|| default_worker(std::env::current_exe().ok().as_deref())),
            model_dir: path("OCR_MODEL_DIR"),
            process: Arc::new(Mutex::new(None)),
            readiness: Arc::default(),
            references: Mutex::new(ReferenceCache::default()),
            // Includes queueing and cold model loading. Model HTTP retains its own deadline.
            timeout: Duration::from_secs(90),
        }
    }

    pub async fn recognize_reference(&self, image: &str, cancel: CancellationToken) -> Result<Value> {
        if image.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 {
            return Err(ApiError::unavailable("OCR image exceeds limit"));
        }
        if cancel.is_cancelled() {
            return Err(ApiError::unavailable("OCR request cancelled"));
        }
        let hash: [u8; 32] = Sha256::digest(image.as_bytes()).into();
        let operation = async {
            // Keep this lock across a miss so concurrent identical references share
            // one OCR result. Phone observations always bypass this cache.
            let mut cache = self.references.lock().await;
            if let Some(evidence) = cache.get(&hash) {
                eprintln!("event=ocr_reference_cache status=hit entries={} bytes={}", cache.entries.len(), cache.bytes);
                return Ok(evidence);
            }
            let evidence = self.recognize(image, None, None, cancel.clone()).await?;
            cache.insert(hash, evidence.clone());
            eprintln!("event=ocr_reference_cache status=miss entries={} bytes={}", cache.entries.len(), cache.bytes);
            Ok(evidence)
        };
        // `recognize` bounds the worker exchange; the cache lock is only held by
        // requests that are themselves bounded, so no second deadline is needed.
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(ApiError::unavailable("OCR request cancelled")),
            result = operation => result,
        }
    }

    /// A running process is insufficient: the worker loads its models lazily on
    /// the first prediction. Exercise the normal protocol with synthetic pixels.
    pub async fn ready(self: &Arc<Self>) -> bool {
        let mut cached = self.readiness.clone().lock_owned().await;
        if let Some((at, ready)) = *cached {
            if !ready && at.elapsed() < RETRY_AFTER {
                return false;
            }
            if ready && at.elapsed() < READY_TTL {
                // Don't queue behind a live recognition just to check liveness.
                let Ok(mut slot) = self.process.try_lock() else { return true };
                if slot.as_mut().is_some_and(|w| matches!(w.child.try_wait(), Ok(None))) {
                    return true;
                }
                *slot = None;
            }
        }
        let ocr = self.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            let ready = ocr.probe().await.is_ok();
            *cached = Some((Instant::now(), ready));
            eprintln!(
                "event=ocr_warmup elapsed_ms={} status={}",
                started.elapsed().as_millis(),
                if ready { "ok" } else { "error" }
            );
            ready
        })
        .await
        .unwrap_or(false)
    }

    async fn probe(&self) -> Result<()> {
        let image = image::RgbImage::new(20, 10);
        let mut bytes = Cursor::new(Vec::new());
        image
            .write_to(&mut bytes, image::ImageFormat::Png)
            .map_err(|_| ApiError::unavailable("OCR probe image unavailable"))?;
        let data = base64::engine::general_purpose::STANDARD.encode(bytes.into_inner());
        self.exchange(data, image.dimensions(), CancellationToken::new(), self.timeout.min(PROBE_TIMEOUT), None)
            .await?;
        Ok(())
    }

    /// `decoded` is the already decoded `image`, so a phone frame is not decoded again here.
    pub async fn recognize(
        &self,
        image: &str,
        decoded: Option<&[u8]>,
        observation: Option<&Value>,
        cancel: CancellationToken,
    ) -> Result<Value> {
        self.recognize_live(image, decoded, observation, cancel, None).await
    }

    pub(crate) async fn recognize_live(
        &self,
        image: &str,
        decoded: Option<&[u8]>,
        observation: Option<&Value>,
        cancel: CancellationToken,
        live: Option<&mut LiveBatches>,
    ) -> Result<Value> {
        let started = Instant::now();
        let dimensions = image_dimensions(image, decoded)?;
        if cancel.is_cancelled() {
            return Err(ApiError::unavailable("OCR request cancelled"));
        }
        // Keep the legacy JSONL contract for custom executables, probes and
        // reference images. Previous bundled workers ignore optional fields.
        let mut live =
            live.filter(|_| observation.is_some() && self.worker.file_name().is_some_and(|n| n == "phone-use-ocr"));
        let hint = live.as_deref_mut().map(|b| match b.calculator_rows.take() {
            Some(rows) if rows > 0 && rows < dimensions.1 => WorkerHint::TopRows(rows),
            _ => WorkerHint::Batches(b.take(dimensions)),
        });
        let result = self.exchange(image.to_owned(), dimensions, cancel, self.timeout, hint).await;
        let partial = result.as_ref().is_ok_and(|reply| reply.height < dimensions.1);
        eprintln!(
            "event=ocr_recognition elapsed_ms={} status={} partial={partial}",
            started.elapsed().as_millis(),
            if result.is_ok() { "ok" } else { "error" }
        );
        let mut response = result?;
        let hints = response.batches.take();
        let evidence = observation_text(response, observation)?;
        if let Some(live) = live
            && !partial
            && evidence["truncated"] == false
        {
            live.store(dimensions, hints);
        }
        Ok(evidence)
    }

    async fn exchange(
        &self,
        image: String,
        dimensions: (u32, u32),
        cancel: CancellationToken,
        timeout: Duration,
        hint: Option<WorkerHint>,
    ) -> Result<Response> {
        let (process, spawner, readiness) = (self.process.clone(), self.spawner(), self.readiness.clone());
        let queued = cancel.clone();
        // The exchange runs detached from the caller. A cancelled caller stops
        // waiting immediately; the worker finishes its current reply, which is
        // matched by id and discarded, and stays warm for the next request.
        // Only a timeout or protocol failure drops (and so kills) the worker.
        let exchange = tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + timeout;
            let timed_out = |_| ApiError::unavailable("OCR request timed out");
            let mut slot = tokio::time::timeout_at(deadline, process.lock()).await.map_err(timed_out)?;
            if queued.is_cancelled() {
                return Err(ApiError::unavailable("OCR request cancelled"));
            }
            let operation = async {
                let mut worker = match slot.take() {
                    Some(worker) => worker,
                    None => spawner.spawn()?,
                };
                let id = uuid::Uuid::new_v4().to_string();
                let top_rows = match &hint {
                    Some(WorkerHint::TopRows(rows)) => Some(*rows),
                    _ => None,
                };
                let reply = worker.exchange(&id, &image, hint).await;
                match reply {
                    Ok(reply) => {
                        let parsed = parse_response(&reply, &id, dimensions, top_rows);
                        if parsed.is_ok() {
                            *slot = Some(worker);
                        } else {
                            let _ = worker.child.kill().await;
                        }
                        parsed
                    }
                    Err(error) => {
                        let _ = worker.child.kill().await;
                        Err(error)
                    }
                }
            };
            let result = tokio::time::timeout_at(deadline, operation).await.map_err(timed_out).and_then(|r| r);
            // Real predictions refresh health and invalidate a positive probe on
            // failure. Never wait for a probe that is queued behind this worker.
            if let Ok(mut cached) = readiness.try_lock() {
                *cached = Some((Instant::now(), result.is_ok()));
            }
            result
        });
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(ApiError::unavailable("OCR request cancelled")),
            result = exchange => result.unwrap_or_else(|_| Err(ApiError::unavailable("OCR worker task failed"))),
        }
    }

    fn spawner(&self) -> Spawner {
        Spawner { worker: self.worker.clone(), model_dir: self.model_dir.clone() }
    }
}
struct Spawner {
    worker: std::path::PathBuf,
    model_dir: Option<std::path::PathBuf>,
}
impl Spawner {
    fn spawn(&self) -> Result<Worker> {
        let mut command = Command::new(&self.worker);
        if let Some(dir) = &self.model_dir {
            command.env("OCR_MODEL_DIR", dir);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Worker stderr can contain library diagnostics and user text. Keep it
            // outside both the API and gateway logs.
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| ApiError::unavailable("OCR worker could not start"))?;
        Ok(Worker {
            stdin: child.stdin.take().ok_or_else(|| ApiError::unavailable("OCR worker input unavailable"))?,
            stdout: BufReader::new(
                child.stdout.take().ok_or_else(|| ApiError::unavailable("OCR worker output unavailable"))?,
            ),
            child,
        })
    }
}
impl Worker {
    async fn exchange(&mut self, id: &str, image: &str, hint: Option<WorkerHint>) -> Result<Vec<u8>> {
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Input<'a> {
            id: &'a str,
            image_base64: &'a str,
            #[serde(flatten)]
            hint: Option<WorkerHint>,
        }
        let mut input = serde_json::to_vec(&Input { id, image_base64: image, hint })
            .map_err(|_| ApiError::unavailable("OCR input invalid"))?;
        input.push(b'\n');
        self.stdin.write_all(&input).await.map_err(|_| ApiError::unavailable("OCR worker input failed"))?;
        self.stdin.flush().await.map_err(|_| ApiError::unavailable("OCR worker input failed"))?;
        let mut reply = Vec::new();
        loop {
            let available =
                self.stdout.fill_buf().await.map_err(|_| ApiError::unavailable("OCR worker output failed"))?;
            if available.is_empty() {
                return Err(ApiError::unavailable("OCR worker stopped before replying"));
            }
            let end = available.iter().position(|b| *b == b'\n').map(|i| i + 1);
            let count = end.unwrap_or(available.len());
            if reply.len() + count > MAX_REPLY_BYTES {
                return Err(ApiError::unavailable("OCR worker response exceeds limit"));
            }
            reply.extend_from_slice(&available[..count]);
            self.stdout.consume(count);
            if end.is_some() {
                return Ok(reply);
            }
        }
    }
}
pub(crate) fn image_dimensions(image: &str, decoded: Option<&[u8]>) -> Result<(u32, u32)> {
    if image.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 {
        return Err(ApiError::unavailable("OCR image exceeds limit"));
    }
    let owned;
    let bytes = match decoded {
        Some(bytes) => bytes,
        None => {
            owned = base64::engine::general_purpose::STANDARD
                .decode(image)
                .map_err(|_| ApiError::unavailable("OCR image encoding invalid"))?;
            &owned
        }
    };
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return Err(ApiError::unavailable("OCR image exceeds limit"));
    }
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| ApiError::unavailable("OCR image format invalid"))?;
    if !matches!(reader.format(), Some(image::ImageFormat::Png | image::ImageFormat::Jpeg)) {
        return Err(ApiError::unavailable("OCR image format invalid"));
    }
    let (width, height) =
        reader.into_dimensions().map_err(|_| ApiError::unavailable("OCR image dimensions invalid"))?;
    if width == 0 || height == 0 || width > 8192 || height > 8192 || u64::from(width) * u64::from(height) > 24_000_000 {
        return Err(ApiError::unavailable("OCR image dimensions exceed limit"));
    }
    Ok((width, height))
}
fn parse_response(bytes: &[u8], id: &str, dimensions: (u32, u32), top_rows: Option<u32>) -> Result<Response> {
    let invalid = || ApiError::unavailable("OCR worker response invalid");
    // Error details are intentionally generic, regardless of subprocess output.
    let value: Value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if value.get("error").is_some() {
        return Err(ApiError::unavailable("OCR recognition failed"));
    }
    let response: Response = serde_json::from_value(value).map_err(|_| invalid())?;
    // Old workers ignore topRows. Only a full image or the exact prefix
    // requested for this exchange can pass. Polygons use the returned bounds.
    let prefix = top_rows.is_some_and(|rows| rows > 0 && rows < dimensions.1 && rows == response.height);
    if response.id != id
        || response.width != dimensions.0
        || (response.height != dimensions.1 && !prefix)
        || response.lines.len() > MAX_LINES
    {
        return Err(invalid());
    }
    for line in &response.lines {
        if line.text.trim().is_empty()
            || line.text.chars().count() > 2048
            || line.text.chars().any(|c| c.is_control() && !['\n', '\r', '\t'].contains(&c))
            || !line.confidence.is_finite()
            || !(0.0..=1.0).contains(&line.confidence)
            || line.polygon.len() != 4
            || line.polygon.iter().any(|[x, y]| {
                !x.is_finite()
                    || !y.is_finite()
                    || *x < 0.0
                    || *y < 0.0
                    || *x > f64::from(response.width)
                    || *y > f64::from(response.height)
            })
        {
            return Err(invalid());
        }
    }
    Ok(response)
}
fn observation_text(response: Response, observation: Option<&Value>) -> Result<Value> {
    let mapping = if let Some(observation) = observation {
        match observation.get("coordinateMapping").filter(|v| !v.is_null()) {
            Some(value) => serde_json::from_value::<Mapping>(value.clone())
                .map_err(|_| ApiError::unavailable("OCR coordinate mapping invalid"))?,
            None => {
                let caption = observation["caption"].as_str().unwrap_or("");
                if caption.contains("Region from")
                    || caption.contains("区域 (")
                    || caption.contains("image pixel (u,v)")
                    || caption.contains("Android crop at")
                {
                    return Err(ApiError::unavailable("OCR crop coordinate mapping unavailable"));
                }
                Mapping { offset_x: 0.0, offset_y: 0.0, scale_x: 1.0, scale_y: 1.0 }
            }
        }
    } else {
        Mapping { offset_x: 0.0, offset_y: 0.0, scale_x: 1.0, scale_y: 1.0 }
    };
    if ![mapping.offset_x, mapping.offset_y, mapping.scale_x, mapping.scale_y].iter().all(|n| n.is_finite())
        || mapping.offset_x < 0.0
        || mapping.offset_y < 0.0
        || mapping.scale_x <= 0.0
        || mapping.scale_y <= 0.0
        || mapping.offset_x + f64::from(response.width) * mapping.scale_x > 65536.0
        || mapping.offset_y + f64::from(response.height) * mapping.scale_y > 65536.0
    {
        return Err(ApiError::unavailable("OCR coordinate mapping invalid"));
    }
    let mut text_bytes = 0;
    let mut truncated = response.truncated;
    let mut lines = Vec::new();
    for line in response.lines {
        let value = if observation.is_some() {
            let points: Vec<_> = line
                .polygon
                .iter()
                .map(|[x, y]| [mapping.offset_x + x * mapping.scale_x, mapping.offset_y + y * mapping.scale_y])
                .collect();
            json!({"text":line.text,"confidence":line.confidence,"imagePolygon":line.polygon,"phonePolygon":points})
        } else {
            json!({"text":line.text,"confidence":line.confidence,"imagePolygon":line.polygon})
        };
        let size = value.to_string().len();
        if text_bytes + size > 96 * 1024 {
            truncated = true;
            break;
        }
        text_bytes += size;
        lines.push(value);
    }
    Ok(json!({"width":response.width,"height":response.height,
        "coordinateSpace":if observation.is_some() {"phonePoints"} else {"referenceImagePixels"},
        "lines":lines,"truncated":truncated}))
}

#[cfg(test)]
pub(crate) fn fixture_worker(dir: &std::path::Path, text: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    // Build once outside the request deadlines. Each test owns its executable
    // and its fault markers, including when the suite runs in parallel.
    static BINARY: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| {
        let tmp = tempfile::tempdir().unwrap();
        let output = tmp.path().join("worker");
        let status = std::process::Command::new("rustc")
            .arg("--edition=2024")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr.rs"))
            .arg("-o")
            .arg(&output)
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::read(output).unwrap()
    });
    let path = dir.join("worker");
    std::fs::write(&path, &*BINARY).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(dir.join("text"), text).unwrap();
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png() -> String {
        let mut bytes = Cursor::new(Vec::new());
        image::RgbImage::new(20, 10).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        base64::engine::general_purpose::STANDARD.encode(bytes.into_inner())
    }
    fn response() -> Value {
        json!({"id":"request","width":20,"height":10,"lines":[{"text":"Settings","confidence":0.9,"polygon":[[1,2],[10,2],[10,8],[1,8]]}],"truncated":false})
    }
    fn parse(value: Value) -> Result<Response> {
        parse_response(&serde_json::to_vec(&value).unwrap(), "request", (20, 10), None)
    }
    fn fixture(timeout: Duration) -> (tempfile::TempDir, Ocr) {
        let dir = tempfile::tempdir().unwrap();
        let script = fixture_worker(dir.path(), "Settings");
        let mut ocr = Ocr::new(&HashMap::from([("OCR_WORKER".into(), script.to_string_lossy().into_owned())]));
        ocr.timeout = timeout;
        (dir, ocr)
    }
    async fn wait_for_requests(dir: &std::path::Path, count: usize) {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let events = std::fs::read_to_string(dir.join("events")).unwrap_or_default();
                if events.lines().filter(|line| line.ends_with(" request")).count() >= count {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }

    #[test]
    fn live_batches_are_bounded_single_use_and_never_model_evidence() {
        let hints = json!({"entries":{"private-key":{}},"reused":3});
        let mut task = LiveBatches::default();
        let size = (20, 10);
        task.store(size, hints.clone());
        assert_eq!(task.reused, 3);
        assert_eq!(task.take(size), hints);
        assert_eq!(task.take(size), json!({}));
        task.store(size, hints.clone());
        assert_eq!(task.take((10, 20)), json!({}));
        task.store(size, hints.clone());
        task.previous.as_mut().unwrap().0 -= Duration::from_secs(31);
        assert_eq!(task.take(size), json!({}));
        task.store(size, json!({"large":"x".repeat(65536)}));
        assert!(task.previous.is_none());
        let mut raw = response();
        raw["batches"] = hints;
        let evidence = observation_text(parse(raw).unwrap(), Some(&json!({}))).unwrap();
        assert!(!evidence.to_string().contains("private-key"));
    }

    #[tokio::test]
    #[ignore = "requires OCR_WORKER and OCR_MODEL_DIR with the pinned PP-OCRv5 assets"]
    async fn live_worker_reuses_text_but_remaps_the_current_crop_and_isolates_tasks() {
        let worker = Ocr::new(&HashMap::from([
            ("OCR_WORKER".into(), std::env::var("OCR_WORKER").unwrap()),
            ("OCR_MODEL_DIR".into(), std::env::var("OCR_MODEL_DIR").unwrap()),
        ]));
        let bytes = include_bytes!("../tests/fixtures/ocr-bilingual.png");
        let image = base64::engine::general_purpose::STANDARD.encode(bytes);
        let mut a = LiveBatches::default();
        let mut b = LiveBatches::default();
        let mut first = None;
        for (task, x, reused) in [(&mut a, 0, 0), (&mut b, 10, 0)] {
            let obs = json!({"coordinateMapping":{"offsetX":x,"offsetY":0,"scaleX":1.0,"scaleY":1.0}});
            let result = worker
                .recognize_live(&image, Some(bytes), Some(&obs), CancellationToken::new(), Some(task))
                .await
                .unwrap();
            assert_eq!(task.reused, reused);
            assert!(task.previous.is_some());
            first.get_or_insert(result);
        }
        let obs = json!({"coordinateMapping":{"offsetX":100,"offsetY":0,"scaleX":1.0,"scaleY":1.0}});
        let current = worker
            .recognize_live(&image, Some(bytes), Some(&obs), CancellationToken::new(), Some(&mut a))
            .await
            .unwrap();
        assert!(a.reused > 0);
        let first = first.unwrap();
        assert_eq!(current["lines"][0]["text"], first["lines"][0]["text"]);
        assert_eq!(
            current["lines"][0]["phonePolygon"][0][0].as_f64().unwrap(),
            100. + first["lines"][0]["phonePolygon"][0][0].as_f64().unwrap()
        );
        assert!(current.get("batches").is_none());
        let plain = worker.recognize(&image, Some(bytes), Some(&obs), CancellationToken::new()).await.unwrap();
        assert_eq!(current, plain);

        let rows = image_dimensions(&image, Some(bytes)).unwrap().1 / 2;
        let mut region = LiveBatches::calculator_result(rows);
        let partial = worker
            .recognize_live(&image, Some(bytes), Some(&obs), CancellationToken::new(), Some(&mut region))
            .await
            .unwrap();
        assert_eq!(partial["height"], rows);
        assert_eq!(partial["width"], plain["width"]);
        assert!(region.previous.is_none() && region.calculator_rows.is_none());
        let full = worker
            .recognize_live(&image, Some(bytes), Some(&obs), CancellationToken::new(), Some(&mut region))
            .await
            .unwrap();
        assert_eq!(full, plain);
    }

    #[test]
    fn result_band_only_accepts_the_requested_height_or_an_original_full_reply() {
        let mut row = response();
        let parse_band = |r: &Value, rows| parse_response(&serde_json::to_vec(r).unwrap(), "request", (20, 40), rows);
        assert!(parse_band(&row, None).is_err());
        assert!(parse_band(&row, Some(11)).is_err());
        assert!(parse_band(&row, Some(10)).is_ok());
        row["height"] = json!(7);
        assert!(parse_band(&row, Some(7)).is_err(), "polygon exceeds band");
        row["height"] = json!(40);
        assert!(parse_band(&row, Some(10)).is_ok(), "older worker ignored the hint");
        row["width"] = json!(19);
        assert!(parse_band(&row, Some(10)).is_err());
    }

    #[test]
    fn validates_worker_shape_dimensions_and_coordinate_ranges() {
        assert!(parse(response()).is_ok());
        let mut invalid = Vec::new();
        for (key, value) in
            [("id", json!("wrong")), ("width", json!(21)), ("height", json!(0)), ("truncated", json!("false"))]
        {
            let mut v = response();
            v[key] = value;
            invalid.push(v);
        }
        for (key, value) in [
            ("text", json!("")),
            ("text", json!("x".repeat(2049))),
            ("confidence", json!(1.1)),
            ("polygon", json!([[1, 2], [21, 2], [10, 8], [1, 8]])),
            ("polygon", json!([[1, 2], [10, 2]])),
        ] {
            let mut v = response();
            v["lines"][0][key] = value;
            invalid.push(v);
        }
        let mut many = response();
        many["lines"] = json!(vec![many["lines"][0].clone(); 513]);
        invalid.push(many);
        for v in invalid {
            assert!(parse(v).is_err());
        }
        assert_eq!(parse(json!({"id":"request","error":"SECRET"})).unwrap_err().message, "OCR recognition failed");
        assert!(parse_response(b"not JSON", "request", (20, 10), None).is_err());
    }

    #[test]
    fn crops_use_exact_affine_mapping_and_reference_coordinates_remain_separate() {
        let observation = json!({"caption":"Region from (10,20), 10x5 points, zoomed 2x", "coordinateMapping":{"offsetX":10.125,"offsetY":20.25,"scaleX":0.5,"scaleY":0.625}});
        let evidence = observation_text(parse(response()).unwrap(), Some(&observation)).unwrap();
        assert_eq!(evidence["lines"][0]["phonePolygon"][0], json!([10.625, 21.5]));
        assert_eq!(evidence["lines"][0]["imagePolygon"][0], json!([1.0, 2.0]));
        let reference = observation_text(parse(response()).unwrap(), None).unwrap();
        assert_eq!(reference["coordinateSpace"], "referenceImagePixels");
        assert!(reference["lines"][0].get("phonePolygon").is_none());
        assert!(observation_text(parse(response()).unwrap(), Some(&json!({"caption":"Region from (10,20)"}))).is_err());
    }

    #[test]
    fn empty_ocr_succeeds_and_model_evidence_is_bounded() {
        let mut empty = response();
        empty["lines"] = json!([]);
        assert_eq!(observation_text(parse(empty).unwrap(), None).unwrap()["lines"], json!([]));
        let mut large = response();
        let mut line = large["lines"][0].clone();
        line["text"] = json!("字".repeat(2048));
        large["lines"] = json!(vec![line; 128]);
        let bounded = observation_text(parse(large).unwrap(), None).unwrap();
        assert_eq!(bounded["truncated"], true);
        assert!(bounded.to_string().len() < 100 * 1024);
    }

    #[tokio::test]
    async fn readiness_shares_a_bounded_probe_even_if_the_first_caller_leaves() {
        let (dir, ocr) = fixture(Duration::from_secs(1));
        let ocr = Arc::new(ocr);
        std::fs::write(dir.path().join("delay"), "").unwrap();
        let caller = {
            let ocr = ocr.clone();
            tokio::spawn(async move { ocr.ready().await })
        };
        wait_for_requests(dir.path(), 1).await;
        caller.abort();
        let (a, b) = tokio::join!(ocr.ready(), ocr.ready());
        assert!(!a && !b, "a timeout is not readiness");
        std::fs::remove_file(dir.path().join("delay")).unwrap();
        assert!(!ocr.ready().await, "cache failures until the retry interval");
        ocr.readiness.lock().await.as_mut().unwrap().0 -= RETRY_AFTER;
        let (a, b) = tokio::join!(ocr.ready(), ocr.ready());
        assert!(a && b && ocr.ready().await);
        assert_eq!(std::fs::read_to_string(ocr.worker.with_extension("calls")).unwrap().lines().count(), 2);
    }

    #[tokio::test]
    async fn readiness_checks_cached_worker_liveness_and_invalidates_on_inference_failure() {
        let (dir, ocr) = fixture(Duration::from_secs(3));
        let ocr = Arc::new(ocr);
        assert!(ocr.ready().await);
        ocr.process.lock().await.as_mut().unwrap().child.kill().await.unwrap();
        assert!(ocr.ready().await, "replace the dead worker before admitting another task");
        std::fs::write(dir.path().join("error"), "").unwrap();
        assert!(ocr.recognize(&png(), None, None, CancellationToken::new()).await.is_err());
        assert!(!ocr.ready().await, "do not retain a cached success after a real worker error");
        let events = std::fs::read_to_string(dir.path().join("events")).unwrap();
        assert_eq!(events.lines().filter(|line| line.ends_with(" start")).count(), 2);
        assert_eq!(events.lines().filter(|line| line.ends_with(" request")).count(), 3);
    }

    #[tokio::test]
    async fn persistent_worker_reuses_process_and_restarts_after_invalid_output() {
        let (dir, ocr) = fixture(Duration::from_secs(3));
        let image = png();
        for _ in 0..2 {
            ocr.recognize(&image, None, None, CancellationToken::new()).await.unwrap();
        }
        let events = std::fs::read_to_string(dir.path().join("events")).unwrap();
        assert_eq!(events.lines().filter(|line| line.ends_with(" start")).count(), 1);
        std::fs::write(dir.path().join("invalid"), "").unwrap();
        assert!(ocr.recognize(&image, None, None, CancellationToken::new()).await.is_err());
        std::fs::remove_file(dir.path().join("invalid")).unwrap();
        ocr.recognize(&image, None, None, CancellationToken::new()).await.unwrap();
        let events = std::fs::read_to_string(dir.path().join("events")).unwrap();
        assert_eq!(events.lines().filter(|line| line.ends_with(" start")).count(), 2);
    }

    #[tokio::test]
    async fn timeout_kills_worker_and_next_request_recovers() {
        // Leave process start-up well inside the deadline under parallel test load;
        // the fixture's delayed reply (2 s) still exceeds it.
        let (dir, ocr) = fixture(Duration::from_millis(1000));
        std::fs::write(dir.path().join("delay"), "").unwrap();
        assert_eq!(
            ocr.recognize(&png(), None, None, CancellationToken::new()).await.unwrap_err().message,
            "OCR request timed out"
        );
        std::fs::remove_file(dir.path().join("delay")).unwrap();
        ocr.recognize(&png(), None, None, CancellationToken::new()).await.unwrap();
        let events = std::fs::read_to_string(dir.path().join("events")).unwrap();
        assert_eq!(events.lines().filter(|line| line.ends_with(" start")).count(), 2);
    }

    #[tokio::test]
    async fn cancellation_keeps_the_active_worker_without_a_stale_reply() {
        let (dir, ocr) = fixture(Duration::from_secs(3));
        let ocr = std::sync::Arc::new(ocr);
        std::fs::write(dir.path().join("delay"), "").unwrap();
        let cancel = CancellationToken::new();
        let request = {
            let ocr = ocr.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move { ocr.recognize(&png(), None, None, cancel).await })
        };
        wait_for_requests(dir.path(), 1).await;
        cancel.cancel();
        assert_eq!(request.await.unwrap().unwrap_err().message, "OCR request cancelled");
        std::fs::remove_file(dir.path().join("delay")).unwrap();
        // The cancelled exchange completes in the background; its reply is
        // consumed there, and the same warm worker serves the next request.
        ocr.recognize(&png(), None, None, CancellationToken::new()).await.unwrap();
        let events = std::fs::read_to_string(dir.path().join("events")).unwrap();
        assert_eq!(events.lines().filter(|line| line.ends_with(" start")).count(), 1);
        assert_eq!(events.lines().filter(|line| line.ends_with(" request")).count(), 2);
    }

    #[tokio::test]
    async fn queued_cancellation_preserves_the_inflight_worker() {
        let (dir, ocr) = fixture(Duration::from_secs(3));
        let ocr = std::sync::Arc::new(ocr);
        std::fs::write(dir.path().join("delay"), "").unwrap();
        let active = {
            let ocr = ocr.clone();
            tokio::spawn(async move { ocr.recognize(&png(), None, None, CancellationToken::new()).await })
        };
        wait_for_requests(dir.path(), 1).await;
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(ocr.recognize(&png(), None, None, cancel).await.unwrap_err().message, "OCR request cancelled");
        std::fs::remove_file(dir.path().join("delay")).unwrap();
        active.await.unwrap().unwrap();
        ocr.recognize(&png(), None, None, CancellationToken::new()).await.unwrap();
        let events = std::fs::read_to_string(dir.path().join("events")).unwrap();
        assert_eq!(events.lines().filter(|line| line.ends_with(" start")).count(), 1);
    }

    #[tokio::test]
    async fn oversized_worker_output_stops_at_the_bound_and_recovers() {
        let (dir, ocr) = fixture(Duration::from_secs(3));
        std::fs::write(dir.path().join("oversized"), "").unwrap();
        assert_eq!(
            ocr.recognize(&png(), None, None, CancellationToken::new()).await.unwrap_err().message,
            "OCR worker response exceeds limit"
        );
        std::fs::remove_file(dir.path().join("oversized")).unwrap();
        ocr.recognize(&png(), None, None, CancellationToken::new()).await.unwrap();
    }
    #[test]
    fn worker_uses_explicit_executable_then_sibling_then_path() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = dir.path().join("phone-use-gateway");
        let sibling = dir.path().join("phone-use-ocr");
        assert_eq!(default_worker(Some(&gateway)), std::path::Path::new("phone-use-ocr"));
        std::fs::write(&sibling, "").unwrap();
        assert_eq!(default_worker(Some(&gateway)), sibling);
        let ocr = Ocr::new(&HashMap::from([
            ("OCR_WORKER".into(), "/opt/custom-ocr".into()),
            ("OCR_MODEL_DIR".into(), "/opt/models".into()),
        ]));
        assert_eq!(ocr.worker, std::path::Path::new("/opt/custom-ocr"));
        assert_eq!(ocr.model_dir.as_deref(), Some(std::path::Path::new("/opt/models")));
    }

    #[test]
    fn reference_cache_evicts_by_lru_count_and_serialized_bytes() {
        let mut cache = ReferenceCache::default();
        for index in 0..6 {
            cache.insert([index; 32], json!({"text":"cached"}));
        }
        assert!(cache.get(&[0; 32]).is_some());
        cache.insert([6; 32], json!({"text":"new"}));
        assert_eq!(cache.entries.len(), 6);
        assert!(cache.get(&[1; 32]).is_none());
        assert!(cache.get(&[0; 32]).is_some());
        for index in 7..10 {
            cache.insert([index; 32], json!({"text":"x".repeat(200*1024)}));
        }
        assert!(cache.bytes <= MAX_REFERENCE_CACHE_BYTES);
        assert_eq!(cache.entries.len(), 2);
        assert!(cache.get(&[7; 32]).is_none());
        cache.insert([99; 32], json!({"text":"x".repeat(MAX_REFERENCE_CACHE_BYTES)}));
        assert!(cache.get(&[99; 32]).is_none());
    }

    #[tokio::test]
    async fn cached_reference_cancellation_and_queue_cancellation_leave_cache_usable() {
        let (dir, ocr) = fixture(Duration::from_secs(3));
        let ocr = std::sync::Arc::new(ocr);
        let image = png();
        ocr.recognize_reference(&image, CancellationToken::new()).await.unwrap();
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert_eq!(ocr.recognize_reference(&image, cancelled).await.unwrap_err().message, "OCR request cancelled");
        let cache_guard = ocr.references.lock().await;
        let cancel = CancellationToken::new();
        let queued = {
            let ocr = ocr.clone();
            let image = image.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move { ocr.recognize_reference(&image, cancel).await })
        };
        tokio::task::yield_now().await;
        cancel.cancel();
        assert_eq!(queued.await.unwrap().unwrap_err().message, "OCR request cancelled");
        drop(cache_guard);
        ocr.recognize_reference(&image, CancellationToken::new()).await.unwrap();
        let events = std::fs::read_to_string(dir.path().join("events")).unwrap();
        assert_eq!(events.lines().filter(|line| line.ends_with(" request")).count(), 1);
    }

    #[tokio::test]
    async fn concurrent_reference_requests_share_one_worker_result() {
        let (dir, ocr) = fixture(Duration::from_secs(3));
        let ocr = std::sync::Arc::new(ocr);
        let first = {
            let ocr = ocr.clone();
            tokio::spawn(async move { ocr.recognize_reference(&png(), CancellationToken::new()).await })
        };
        let second = {
            let ocr = ocr.clone();
            tokio::spawn(async move { ocr.recognize_reference(&png(), CancellationToken::new()).await })
        };
        assert_eq!(first.await.unwrap().unwrap(), second.await.unwrap().unwrap());
        let events = std::fs::read_to_string(dir.path().join("events")).unwrap();
        assert_eq!(events.lines().filter(|line| line.ends_with(" request")).count(), 1);
    }
    #[test]
    fn legacy_android_crop_requires_explicit_coordinate_mapping() {
        let response = Response {
            id: "fixture".into(),
            width: 20,
            height: 10,
            lines: vec![],
            truncated: false,
            batches: Value::Null,
        };
        let observation = json!({"caption":"Android crop at x=100, y=200, width=20, height=10 in full screenshot 390x844. Add this origin to crop pixel coordinates."});
        assert!(observation_text(response, Some(&observation)).is_err());
    }
}
