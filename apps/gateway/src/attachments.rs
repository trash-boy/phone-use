//! Session-owned, bounded temporary images. Public capabilities only read one image.
use crate::error::{ApiError, Result};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use phone_use_protocol::planner::{MAX_REFERENCE_BYTES, MAX_REFERENCES, MAX_TOTAL_REFERENCE_BYTES, base64_bytes};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Cursor,
    os::unix::fs::FileExt,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use uuid::Uuid;

const LIFETIME: Duration = Duration::from_secs(1800);
pub const MAX_UPLOAD_BODY: usize = 7 * 1024 * 1024;
/// Shared image bounds for attachments and recovery evidence. Decode on a
/// blocking worker, outside the device and control locks.
pub(crate) fn valid_image(bytes: &[u8], format: image::ImageFormat) -> bool {
    if !matches!(format, image::ImageFormat::Jpeg | image::ImageFormat::Png) {
        return false;
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().is_ok()
}

#[derive(Clone)]
struct Entry {
    file: Arc<File>,
    id: String,
    key: String,
    name: String,
    mime: String,
    size: usize,
    created: Instant,
}
impl Entry {
    fn expired(&self) -> bool {
        self.created.elapsed() >= LIFETIME
    }
    fn metadata(&self) -> Value {
        json!({"id":self.id,"name":self.name,"mimeType":self.mime,"size":self.size})
    }
    async fn read(&self) -> std::io::Result<Vec<u8>> {
        let file = self.file.clone();
        let size = self.size;
        tokio::task::spawn_blocking(move || {
            // Media requests and planner reads share a descriptor, not a cursor.
            let mut bytes = vec![0; size];
            file.read_exact_at(&mut bytes, 0)?;
            Ok(bytes)
        })
        .await?
    }
}
#[derive(Default)]
struct Store {
    entries: Vec<Entry>,
    closed: bool,
}
#[derive(Default)]
pub struct Attachments {
    store: Mutex<Store>,
}
#[derive(Clone)]
pub struct ReferenceImage {
    pub name: String,
    pub url: String,
    pub content: Value,
}
impl Attachments {
    /// Compatibility constructor. The previous session directory is never opened or cleaned.
    pub fn new(_directory: PathBuf) -> Self {
        Self::default()
    }

    pub(crate) async fn close(&self) {
        let mut store = self.store.lock().await;
        store.closed = true;
        store.entries.clear();
    }

    // Tasks own their encoded references. Retiring a capability only drops the
    // store's descriptor; an already admitted read can still finish.
    pub(crate) async fn expire_idle(&self) {
        if let Ok(mut store) = self.store.try_lock() {
            store.entries.retain(|entry| !entry.expired());
        }
    }

    pub async fn add(&self, input: Value) -> Result<Value> {
        if input.as_object().is_none_or(|o| o.keys().any(|k| !["name", "mimeType", "dataBase64"].contains(&k.as_str())))
        {
            return Err(ApiError::new(400, "无效的图片附件"));
        }
        let name = input["name"]
            .as_str()
            .filter(|n| !n.trim().is_empty() && n.chars().count() <= 120 && !n.contains(['\r', '\n', '\0']))
            .ok_or_else(|| ApiError::new(400, "图片名称无效"))?
            .to_owned();
        let mime = input["mimeType"]
            .as_str()
            .filter(|m| ["image/jpeg", "image/png"].contains(m))
            .ok_or_else(|| ApiError::new(400, "仅支持 JPEG、PNG 图片"))?
            .to_owned();
        let data = input["dataBase64"]
            .as_str()
            .filter(|s| s.len() <= base64_bytes(MAX_REFERENCE_BYTES))
            .ok_or_else(|| ApiError::new(413, "单张图片不能超过 5 MiB"))?;
        let bytes =
            base64::engine::general_purpose::STANDARD.decode(data).map_err(|_| ApiError::new(400, "图片编码无效"))?;
        if bytes.is_empty() || bytes.len() > MAX_REFERENCE_BYTES {
            return Err(ApiError::new(413, "单张图片不能超过 5 MiB"));
        }
        let expected = if mime == "image/jpeg" { image::ImageFormat::Jpeg } else { image::ImageFormat::Png };
        let bytes = tokio::task::spawn_blocking(move || {
            if image::guess_format(&bytes).ok() != Some(expected) {
                return Err(ApiError::new(400, "图片格式与文件类型不一致"));
            }
            if !valid_image(&bytes, expected) {
                return Err(ApiError::new(400, "图片损坏或尺寸超过限制"));
            }
            Ok(bytes)
        })
        .await
        .map_err(|_| ApiError::unavailable("图片处理失败"))??;
        let mut store = self.store.lock().await;
        // Validation can finish after session shutdown has already cleared the store.
        if store.closed {
            return Err(ApiError::new(410, "Session closed"));
        }
        let entries = &mut store.entries;
        entries.retain(|entry| !entry.expired());
        let size = bytes.len();
        if entries.len() >= MAX_REFERENCES
            || entries.iter().map(|e| e.size).sum::<usize>() + size > MAX_TOTAL_REFERENCE_BYTES
        {
            return Err(ApiError::new(413, "每个会话最多 6 张图片，总计不能超过 20 MiB"));
        }
        let file = crate::gateway::anonymous_file(bytes).await.map_err(|_| ApiError::unavailable("图片保存失败"))?;
        let entry = Entry {
            file: Arc::new(file),
            id: Uuid::new_v4().to_string(),
            key: format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()),
            name,
            mime,
            size,
            created: Instant::now(),
        };
        let metadata = entry.metadata();
        entries.push(entry);
        Ok(metadata)
    }
    pub async fn delete(&self, id: &str) -> Result<()> {
        let mut store = self.store.lock().await;
        let index = store.entries.iter().position(|e| e.id == id).ok_or_else(|| ApiError::new(404, "图片不存在"))?;
        store.entries.remove(index);
        Ok(())
    }
    pub async fn references(&self, ids: Option<&Value>, base: &str, session: &str) -> Result<Vec<ReferenceImage>> {
        let ids = match ids {
            None => return Ok(vec![]),
            Some(Value::Array(ids)) if ids.len() <= MAX_REFERENCES => ids,
            _ => return Err(ApiError::new(400, "无效的任务图片列表")),
        };
        let store = self.store.lock().await;
        let mut seen = std::collections::HashSet::new();
        let mut selected = Vec::with_capacity(ids.len());
        for id in ids {
            let id = id
                .as_str()
                .filter(|id| seen.insert(id.to_string()))
                .ok_or_else(|| ApiError::new(400, "无效或重复的图片编号"))?;
            let entry = store
                .entries
                .iter()
                .find(|e| e.id == id)
                .ok_or_else(|| ApiError::new(404, "图片不属于当前会话或已删除"))?;
            if entry.expired() {
                return Err(ApiError::new(410, "图片已过期，请重新添加"));
            }
            selected.push(entry.clone());
        }
        drop(store);
        let mut images = Vec::with_capacity(selected.len());
        for entry in selected {
            let bytes = entry.read().await.map_err(|_| ApiError::unavailable("图片读取失败"))?;
            let data = base64::engine::general_purpose::STANDARD.encode(bytes);
            images.push(ReferenceImage {
                name: entry.name.clone(),
                url: format!("{}/api/sessions/{session}/media/{}", base.trim_end_matches('/'), entry.key),
                content: json!({"type":"image_url","image_url":{"url":format!("data:{};base64,{data}",entry.mime)}}),
            });
        }
        Ok(images)
    }
    pub async fn serve(&self, key: &str) -> Result<Response> {
        let entry = self
            .store
            .lock()
            .await
            .entries
            .iter()
            .find(|e| e.key == key && !e.expired())
            .cloned()
            .ok_or_else(|| ApiError::new(404, "图片链接已失效"))?;
        let bytes = entry.read().await.map_err(|_| ApiError::new(404, "图片不存在"))?;
        let mut response = bytes.into_response();
        let headers = response.headers_mut();
        headers.insert("content-type", entry.mime.parse().unwrap());
        headers.insert("cache-control", "no-store, private".parse().unwrap());
        headers.insert("referrer-policy", "no-referrer".parse().unwrap());
        headers.insert("x-content-type-options", "nosniff".parse().unwrap());
        Ok(response)
    }
}

#[tokio::test]
async fn expired_images_free_their_slots_and_files() {
    let dir = tempfile::tempdir().unwrap();
    let a = Attachments::new(dir.path().to_owned());
    let mut buf = Cursor::new(Vec::new());
    image::RgbImage::new(1, 1).write_to(&mut buf, image::ImageFormat::Png).unwrap();
    let image = json!({"name":"test.png","mimeType":"image/png","dataBase64":base64::engine::general_purpose::STANDARD.encode(buf.into_inner())});
    let mut ids = vec![];
    for _ in 0..6 {
        ids.push(a.add(image.clone()).await.unwrap()["id"].clone());
    }
    assert_eq!(a.add(image.clone()).await.unwrap_err().status, 413);
    let active = a.references(Some(&json!([ids[0]])), "http://localhost", "fixture").await.unwrap();
    let active_key = active[0].url.rsplit('/').next().unwrap();
    assert!(a.serve(active_key).await.is_ok());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    let mut files = Vec::new();
    for entry in &mut a.store.lock().await.entries {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(entry.file.metadata().unwrap().nlink(), 0);
        files.push(Arc::downgrade(&entry.file));
        entry.created = Instant::now() - LIFETIME;
    }
    let error = a.references(Some(&json!(ids)), "http://localhost", "fixture").await.err().unwrap();
    assert_eq!(error.status, 410);
    assert_eq!(a.serve(active_key).await.unwrap_err().status, 404);
    let fresh = a.add(image.clone()).await.unwrap();
    assert!(files.iter().all(|file| file.upgrade().is_none()));
    assert!(active[0].content["image_url"]["url"].as_str().unwrap().ends_with(image["dataBase64"].as_str().unwrap()));
    a.add(image).await.unwrap();
    a.store.lock().await.entries[1].created = Instant::now() - LIFETIME;
    a.expire_idle().await;
    let store = a.store.lock().await;
    assert_eq!(store.entries.len(), 1);
    assert_eq!(store.entries[0].id, fresh["id"]);
}

#[tokio::test]
async fn concurrent_reads_are_session_owned_and_ignore_legacy_paths() {
    use crate::gateway::boundary_tests::test_jpeg;
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("ictl-old");
    let target = dir.path().join("foreign");
    std::fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target, &old).unwrap();
    let a = Attachments::new(old.clone());
    let other = Attachments::new(old.clone());
    let upload = json!({"name":"test.jpg","mimeType":"image/jpeg","dataBase64":test_jpeg()});
    let metadata = a.add(upload).await.unwrap();
    let id = metadata["id"].as_str().unwrap();
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    std::fs::write(target.join(id), b"foreign").unwrap();
    let ids = json!([id]);
    let images = a.references(Some(&ids), "http://localhost", "fixture").await.unwrap();
    let key = images[0].url.rsplit('/').next().unwrap();
    assert_eq!(other.serve(key).await.unwrap_err().status, 404);
    assert_eq!(other.references(Some(&ids), "http://localhost", "fixture").await.err().unwrap().status, 404);
    let (media, refs) = tokio::join!(a.serve(key), a.references(Some(&ids), "http://localhost", "fixture"));
    let bytes = axum::body::to_bytes(media.unwrap().into_body(), MAX_REFERENCE_BYTES).await.unwrap();
    assert_eq!(base64::engine::general_purpose::STANDARD.encode(bytes), test_jpeg());
    assert_eq!(refs.unwrap()[0].content, images[0].content);
    a.delete(id).await.unwrap();
    assert_eq!(a.serve(key).await.unwrap_err().status, 404);
    a.close().await;
    assert!(old.is_symlink());
    assert_eq!(std::fs::read(target.join(id)).unwrap(), b"foreign");
}
