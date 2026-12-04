//! Browser-initiated service calls (frame 19, answered with frame 18): things the page
//! cannot do itself because of CORS or secrets. Each call is
//! `{"service": "<name>", ...}`; the reply is `{"ok": true, "result": ...}` or
//! `{"ok": false, "error": "..."}` with the call's request ID.
use crate::{apple::Apple, identity::Platform};
use base64::Engine;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Semaphore;

pub const FRAME_SERVICE_REPLY: u8 = 18;
pub const FRAME_SERVICE_CALL: u8 = 19;
/// Fetch replies travel in one frame; base64 plus JSON must stay under the 1 MiB frame cap.
pub const MAX_FETCH_RESPONSE: usize = 640 * 1024;
const MAX_FETCH_REQUEST: usize = 512 * 1024;
const MAX_PAIR_RECORD: usize = 64 * 1024;
/// How far into a response that ignored a Range header the gateway reads to cut the range out (the DDI files are
/// at most a few tens of MB)
const MAX_RANGE_SKIP: u64 = 64 * 1024 * 1024;

/// `bytes=a-b` (one closed range) as (a, b)
fn request_range(value: &str) -> Option<(u64, u64)> {
    let (a, b) = value.trim().strip_prefix("bytes=")?.split_once('-')?;
    let (a, b) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    (a <= b).then_some((a, b))
}

/// The first byte a `Content-Range: bytes a-b/total` answer starts at
fn content_range_start(value: &str) -> Option<u64> {
    value.trim().strip_prefix("bytes")?.trim().split('-').next()?.trim().parse().ok()
}
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
/// Concurrent service calls per session; extra calls are refused, not queued.
pub const SESSION_CALLS: usize = 4;
/// Upstream layout of the developer disk images (personalized and cryptex trees).
const DEFAULT_DDI_PREFIX: &str = "https://raw.githubusercontent.com/doronz88/DeveloperDiskImage/";

/// An allowed upstream: scheme set, exact host and a path prefix.
#[derive(Clone, Debug)]
struct Allowed {
    schemes: &'static [&'static str],
    host: String,
    port: Option<u16>,
    path: String,
}
impl Allowed {
    fn matches(&self, url: &reqwest::Url) -> bool {
        self.schemes.contains(&url.scheme())
            && url.host_str().is_some_and(|h| h.eq_ignore_ascii_case(&self.host))
            && url.port() == self.port
            && url.username().is_empty()
            && url.password().is_none()
            && url.path().starts_with(&self.path)
    }
    fn prefix(url: &reqwest::Url) -> Option<Self> {
        let host = url.host_str()?.to_owned();
        // The DDI base names one tree; its siblings (personalized vs cryptex) share the parent.
        let path = url.path().trim_end_matches('/');
        let parent = &path[..=path.rfind('/')?];
        Some(Self {
            schemes: if url.scheme() == "https" { &["https"] } else { &["http", "https"] },
            host,
            port: url.port(),
            path: parent.to_owned(),
        })
    }
}

pub struct Services {
    client: reqwest::Client,
    allowed: Arc<Vec<Allowed>>,
    pair_dir: PathBuf,
    apple: Arc<Apple>,
}

/// The session a service call comes from.
pub struct Caller<'a> {
    pub session_id: &'a str,
    pub platform: Platform,
    pub device_id: &'a str,
}

fn ok(result: Value) -> Value {
    json!({"ok":true,"result":result})
}
fn fail(error: impl Into<String>) -> Value {
    json!({"ok":false,"error":error.into()})
}

impl Services {
    /// The directory name an access account's files are kept under (pair records, Apple ID).
    pub fn scope(account: &str) -> String {
        hex::encode(&Sha256::digest(account.as_bytes())[..16])
    }
    /// `ddi_url` is `ICTL_DDI_URL` (a mirror of the upstream DDI layout), if set.
    pub fn new(
        runtime: &std::path::Path,
        account: &str,
        ddi_url: Option<&reqwest::Url>,
        apple: Arc<Apple>,
    ) -> anyhow::Result<Self> {
        let mut allowed = vec![
            // TSS personalization; Apple's endpoint is plain HTTP.
            Allowed { schemes: &["http", "https"], host: "gs.apple.com".into(), port: None, path: "/".into() },
            Allowed::prefix(&reqwest::Url::parse(&format!("{DEFAULT_DDI_PREFIX}x"))?).expect("default DDI prefix"),
        ];
        if let Some(url) = ddi_url {
            allowed.push(Allowed::prefix(url).ok_or_else(|| anyhow::anyhow!("Invalid ICTL_DDI_URL"))?);
        }
        let allowed = Arc::new(allowed);
        let redirects = allowed.clone();
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                if attempt.previous().len() >= 5 || !redirects.iter().any(|a| a.matches(attempt.url())) {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            }))
            .connect_timeout(Duration::from_secs(10))
            .timeout(FETCH_TIMEOUT)
            // Apple's TSS controller answers 401 to a request without a User-Agent; this is what Apple's own
            // client (and idevice) sends
            .user_agent("InetURL/1.0")
            .build()?;
        // Pair records are scoped to the access account that stored them.
        Ok(Self { client, allowed, pair_dir: runtime.join("pair-records").join(Self::scope(account)), apple })
    }
    pub fn limiter() -> Arc<Semaphore> {
        Arc::new(Semaphore::new(SESSION_CALLS))
    }
    pub async fn call(&self, caller: Caller<'_>, input: &Value) -> Value {
        let Caller { session_id, platform, device_id } = caller;
        let Some(call) = input.as_object() else {
            return fail("Invalid service call");
        };
        match call.get("service").and_then(Value::as_str) {
            Some("fetch") => self.fetch(call).await.map_or_else(fail, ok),
            Some("pairRecord.get") if platform == Platform::Ios => self.pair_get(device_id).await.map_or_else(fail, ok),
            Some("pairRecord.put") if platform == Platform::Ios => {
                self.pair_put(device_id, call).await.map_or_else(fail, ok)
            }
            Some("pairRecord.delete") if platform == Platform::Ios => {
                self.pair_delete(device_id).await.map_or_else(fail, ok)
            }
            Some("pairRecord.get" | "pairRecord.put" | "pairRecord.delete") => {
                fail("Pair records are stored for iOS devices only")
            }
            Some("wdaSign") if platform == Platform::Ios => {
                if call.keys().any(|k| !["service", "force"].contains(&k.as_str()))
                    || call.get("force").is_some_and(|f| !f.is_boolean() && !f.is_null())
                {
                    return fail("Invalid wdaSign call");
                }
                let force = call.get("force").and_then(Value::as_bool).unwrap_or(false);
                self.apple.wda_sign(session_id, device_id, force).await.map_or_else(fail, ok)
            }
            Some("wdaSign") => fail("WDA signing is for iOS devices only"),
            _ => fail("Unknown service"),
        }
    }

    async fn fetch(&self, call: &Map<String, Value>) -> Result<Value, String> {
        if call.keys().any(|k| !["service", "url", "method", "headers", "bodyBase64"].contains(&k.as_str())) {
            return Err("Invalid fetch call".into());
        }
        let url = call
            .get("url")
            .and_then(Value::as_str)
            .filter(|u| u.len() <= 2048)
            .and_then(|u| reqwest::Url::parse(u).ok())
            .ok_or("Invalid fetch URL")?;
        if !self.allowed.iter().any(|a| a.matches(&url)) {
            return Err("Fetch destination is not allowed".into());
        }
        let method = match call.get("method").and_then(Value::as_str).unwrap_or("GET") {
            "GET" => reqwest::Method::GET,
            "HEAD" => reqwest::Method::HEAD,
            "POST" => reqwest::Method::POST,
            _ => return Err("Unsupported fetch method".into()),
        };
        let mut request = self.client.request(method, url);
        let mut range = None;
        if let Some(headers) = call.get("headers").filter(|h| !h.is_null()) {
            let headers = headers.as_object().ok_or("Invalid fetch headers")?;
            for (name, value) in headers {
                let lower = name.to_ascii_lowercase();
                if !["content-type", "accept", "range", "if-none-match", "if-modified-since"].contains(&lower.as_str())
                {
                    return Err(format!("Fetch header {lower} is not allowed"));
                }
                let value = value.as_str().filter(|v| v.len() <= 512).ok_or("Invalid fetch headers")?;
                if lower == "range" {
                    range = request_range(value);
                }
                request = request.header(lower, value);
            }
        }
        if let Some(body) = call.get("bodyBase64").filter(|b| !b.is_null()) {
            let body = body
                .as_str()
                .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
                .filter(|b| b.len() <= MAX_FETCH_REQUEST)
                .ok_or("Invalid or oversized fetch body")?;
            request = request.body(body);
        }
        let mut response = request
            .send()
            .await
            .map_err(|e| if e.is_timeout() { "Fetch timed out".to_owned() } else { "Fetch failed".to_owned() })?;
        let status = response.status().as_u16();
        let mut headers = Map::new();
        for name in ["content-type", "content-length", "content-range", "accept-ranges", "etag", "last-modified"] {
            if let Some(value) = response.headers().get(name).and_then(|v| v.to_str().ok()) {
                headers.insert(name.into(), json!(value));
            }
        }
        // A ranged request gets exactly its range: some upstreams (GitHub's raw host on some paths) answer 206 with
        // the right Content-Range but send the whole file after it, or 200 with the whole file
        let total = headers.get("content-length").and_then(Value::as_str).and_then(|v| v.parse::<u64>().ok());
        let wanted = range.and_then(|(start, end)| {
            let served_from = match status {
                206 => headers.get("content-range").and_then(Value::as_str).and_then(content_range_start),
                // the whole file: cut the range out of it (its total size makes the Content-Range)
                200 if total.is_some() => Some(0),
                _ => None,
            };
            served_from.filter(|from| *from <= start).map(|from| (start - from, end.saturating_sub(start) + 1))
        });
        let (skip, keep) = wanted.unwrap_or((0, MAX_FETCH_RESPONSE as u64 + 1));
        if skip > MAX_RANGE_SKIP {
            return Err("Fetch range starts too far into a response that ignored it".into());
        }
        let mut body = Vec::new();
        let mut skipped = 0u64;
        while (body.len() as u64) < keep
            && let Some(chunk) = response.chunk().await.map_err(|_| "Fetch interrupted")?
        {
            let mut chunk = &chunk[..];
            if skipped < skip {
                let n = (skip - skipped).min(chunk.len() as u64) as usize;
                skipped += n as u64;
                chunk = &chunk[n..];
            }
            let room = (keep - body.len() as u64).min(chunk.len() as u64) as usize;
            body.extend_from_slice(&chunk[..room]);
            if body.len() > MAX_FETCH_RESPONSE {
                return Err(format!(
                    "Fetch response exceeds {} KiB; request it in parts with a Range header",
                    MAX_FETCH_RESPONSE / 1024
                ));
            }
        }
        let status = match (status, range, total) {
            (200, Some((start, _)), Some(total)) if wanted.is_some() => {
                let end = start + (body.len() as u64).max(1) - 1;
                headers.insert("content-range".into(), json!(format!("bytes {start}-{end}/{total}")));
                206
            }
            _ => status,
        };
        Ok(
            json!({"status":status,"headers":headers,"bodyBase64":base64::engine::general_purpose::STANDARD.encode(body)}),
        )
    }

    fn pair_path(&self, device_id: &str) -> PathBuf {
        self.pair_dir.join(format!("{}.json", hex::encode(Sha256::digest(device_id.as_bytes()))))
    }
    async fn pair_get(&self, device_id: &str) -> Result<Value, String> {
        match tokio::fs::read(self.pair_path(device_id)).await {
            Ok(bytes) => {
                let record: Value = serde_json::from_slice(&bytes).map_err(|_| "Stored pair record is unreadable")?;
                Ok(json!({"record":record}))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({"record":null})),
            Err(_) => Err("Could not read the pair record".into()),
        }
    }
    async fn pair_put(&self, device_id: &str, call: &Map<String, Value>) -> Result<Value, String> {
        if call.keys().any(|k| !["service", "record"].contains(&k.as_str())) {
            return Err("Invalid pair record call".into());
        }
        let record = call.get("record").filter(|r| r.is_object()).ok_or("Invalid pair record")?;
        if let Some(udid) = record.get("udid").or_else(|| record.get("UDID")) {
            let matches =
                udid.as_str().and_then(|u| crate::identity::canonical_uid(u).ok()).as_deref() == Some(device_id);
            if !matches {
                return Err("Pair record belongs to another device".into());
            }
        }
        let bytes = serde_json::to_vec(record).map_err(|_| "Invalid pair record")?;
        if bytes.len() > MAX_PAIR_RECORD {
            return Err("Pair record too large".into());
        }
        let target = self.pair_path(device_id);
        let write = async {
            use std::os::unix::fs::PermissionsExt;
            use tokio::io::AsyncWriteExt;
            tokio::fs::create_dir_all(&self.pair_dir).await?;
            tokio::fs::set_permissions(&self.pair_dir, std::fs::Permissions::from_mode(0o700)).await?;
            let temporary = target.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
            let result = async {
                let mut file =
                    tokio::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary).await?;
                file.write_all(&bytes).await?;
                file.sync_all().await?;
                drop(file);
                tokio::fs::rename(&temporary, &target).await
            }
            .await;
            if result.is_err() {
                let _ = tokio::fs::remove_file(&temporary).await;
            }
            result
        }
        .await;
        write.map(|_| json!({"stored":true})).map_err(|_| "Could not save the pair record".into())
    }
    async fn pair_delete(&self, device_id: &str) -> Result<Value, String> {
        match tokio::fs::remove_file(self.pair_path(device_id)).await {
            Ok(()) => Ok(json!({"deleted":true})),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({"deleted":false})),
            Err(_) => Err("Could not delete the pair record".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const IOS: &str = "00008110-001234567890001E";

    fn apple(dir: &std::path::Path) -> Arc<Apple> {
        let config = crate::apple::AppleConfig { fixture: true, ..Default::default() };
        Arc::new(Apple::new(dir, "scope", config))
    }
    fn services(dir: &std::path::Path, ddi: Option<&str>) -> Services {
        let _ = rustls::crypto::ring::default_provider().install_default();
        Services::new(dir, "account", ddi.map(|u| reqwest::Url::parse(u).unwrap()).as_ref(), apple(dir)).unwrap()
    }
    fn ios() -> Caller<'static> {
        Caller { session_id: "s", platform: Platform::Ios, device_id: IOS }
    }

    #[test]
    fn fetch_allowlist_covers_tss_and_ddi_trees_only() {
        let dir = tempfile::tempdir().unwrap();
        let s = services(dir.path(), Some("https://mirror.example/ddi/Xcode_iOS_DDI_Cryptex"));
        let allowed = |u: &str| s.allowed.iter().any(|a| a.matches(&reqwest::Url::parse(u).unwrap()));
        assert!(allowed("http://gs.apple.com/TSS/controller?action=2"));
        assert!(allowed("https://gs.apple.com/TSS/controller?action=2"));
        assert!(allowed(
            "https://raw.githubusercontent.com/doronz88/DeveloperDiskImage/main/PersonalizedImages/Xcode_iOS_DDI_Personalized/Image.dmg"
        ));
        assert!(allowed("https://mirror.example/ddi/Xcode_iOS_DDI_Personalized/BuildManifest.plist"));
        assert!(!allowed("https://raw.githubusercontent.com/someone/else/main/x"));
        assert!(!allowed("https://gs.apple.com.evil.example/"));
        assert!(!allowed("https://gs.apple.com:8443/"));
        assert!(!allowed("https://user:pw@gs.apple.com/"));
        assert!(!allowed("http://raw.githubusercontent.com/doronz88/DeveloperDiskImage/main/x"));
        assert!(!allowed("https://mirror.example/other/x"));
        assert!(!allowed("http://127.0.0.1/"));
    }

    #[tokio::test]
    async fn fetch_rejects_disallowed_calls_without_network() {
        let dir = tempfile::tempdir().unwrap();
        let s = services(dir.path(), None);
        for (call, error) in [
            (json!({"service":"fetch","url":"http://169.254.169.254/latest"}), "not allowed"),
            (json!({"service":"fetch","url":"http://gs.apple.com/","method":"PUT"}), "Unsupported"),
            (json!({"service":"fetch","url":"http://gs.apple.com/","headers":{"Cookie":"x"}}), "cookie is not allowed"),
            (json!({"service":"fetch","url":"http://gs.apple.com/","extra":1}), "Invalid fetch call"),
            (json!({"service":"fetch","url":"http://gs.apple.com/","bodyBase64":"!!"}), "Invalid or oversized"),
            (json!({"service":"nope"}), "Unknown service"),
            (json!("fetch"), "Invalid service call"),
        ] {
            let reply = s.call(ios(), &call).await;
            assert_eq!(reply["ok"], false, "{call}");
            assert!(reply["error"].as_str().unwrap().contains(error), "{call} -> {reply}");
        }
        let sign = s.call(ios(), &json!({"service":"wdaSign"})).await;
        assert!(sign["error"].as_str().unwrap().starts_with(crate::apple::SIGNIN_REQUIRED), "{sign}");
        let android = Caller { session_id: "s", platform: Platform::Android, device_id: "android:X" };
        assert_eq!(
            s.call(android, &json!({"service":"wdaSign"})).await["error"],
            "WDA signing is for iOS devices only"
        );
        assert_eq!(s.call(ios(), &json!({"service":"wdaSign","force":"yes"})).await["error"], "Invalid wdaSign call");
    }

    #[tokio::test]
    async fn pair_records_round_trip_per_device_and_account() {
        let dir = tempfile::tempdir().unwrap();
        let s = services(dir.path(), None);
        let get = json!({"service":"pairRecord.get"});
        assert_eq!(s.call(ios(), &get).await, json!({"ok":true,"result":{"record":null}}));
        let record = json!({"udid":IOS.to_lowercase(),"hostId":"H","pairRecordBase64":"cGxpc3Q="});
        let put = json!({"service":"pairRecord.put","record":record});
        assert_eq!(s.call(ios(), &put).await["ok"], true);
        // Another browser of the same account reads it back.
        let other = services(dir.path(), None);
        assert_eq!(other.call(ios(), &get).await["result"]["record"], record);
        // Another account cannot.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let foreign = Services::new(dir.path(), "other-account", None, apple(dir.path())).unwrap();
        assert!(foreign.call(ios(), &get).await["result"]["record"].is_null());
        let wrong = json!({"service":"pairRecord.put","record":{"udid":"00008110-00123456789000FF"}});
        assert!(s.call(ios(), &wrong).await["error"].as_str().unwrap().contains("another device"));
        let big = json!({"service":"pairRecord.put","record":{"blob":"x".repeat(MAX_PAIR_RECORD)}});
        assert!(s.call(ios(), &big).await["error"].as_str().unwrap().contains("too large"));
        assert_eq!(
            s.call(Caller { session_id: "s", platform: Platform::Android, device_id: "android:X" }, &get).await["ok"],
            false
        );
        assert_eq!(s.call(ios(), &json!({"service":"pairRecord.delete"})).await["result"]["deleted"], true);
        assert!(s.call(ios(), &get).await["result"]["record"].is_null());
    }

    #[test]
    fn ranges_parse() {
        assert_eq!(request_range("bytes=0-655359"), Some((0, 655359)));
        assert_eq!(request_range("bytes=10-"), None);
        assert_eq!(request_range("bytes=5-1"), None);
        assert_eq!(content_range_start("bytes 655360-1310719/804097"), Some(655360));
        assert_eq!(content_range_start("bytes */804097"), None);
    }

    /// GitHub's raw host answers some ranged requests with the whole file: the caller still gets its range
    #[tokio::test]
    #[ignore = "network"]
    async fn ranged_fetch_from_github_is_cut_to_the_range() {
        let dir = tempfile::tempdir().unwrap();
        let s = services(dir.path(), None);
        let url = "https://raw.githubusercontent.com/doronz88/DeveloperDiskImage/main/PersonalizedImages/Xcode_iOS_DDI_Cryptex/BuildManifest.plist";
        for (range, len) in [("bytes=0-655359", 655360), ("bytes=655360-1310719", 804097 - 655360)] {
            let call = json!({"service":"fetch","url":url,"headers":{"range":range}});
            let v = s.fetch(call.as_object().unwrap()).await.unwrap();
            assert_eq!(v["status"], 206, "{range}");
            let body = base64::engine::general_purpose::STANDARD.decode(v["bodyBase64"].as_str().unwrap()).unwrap();
            assert_eq!(body.len(), len, "{range}");
        }
    }
}
