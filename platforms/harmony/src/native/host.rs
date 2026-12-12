use std::{path::Path, sync::Arc, time::Instant};

use anyhow::{Context, Result, bail};

use crate::{HdcKeypair, Host, Rect};

/// Status is delivered on the actor thread; callbacks must never log private key material.
#[derive(Clone)]
pub struct NativeHost {
    start: Instant,
    status: Arc<dyn Fn(&str) + Send + Sync>,
}

impl NativeHost {
    pub fn new(status: impl Fn(&str) + Send + Sync + 'static) -> Self {
        Self { start: Instant::now(), status: Arc::new(status) }
    }
}

impl Host for NativeHost {
    async fn sleep(&self, ms: u64) {
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    }
    fn now_ms(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }
    async fn render_jpeg(&self, jpeg: Vec<u8>, source: Rect, width: u32, height: u32) -> Result<Vec<u8>> {
        tokio::task::spawn_blocking(move || render(jpeg, source, width, height)).await?
    }
    fn status(&self, message: &str) {
        tracing::info!(%message, "HarmonyOS HDC status");
        (self.status)(message);
    }
    fn trace(&self, message: &str) {
        tracing::debug!(%message, "HarmonyOS HDC");
    }
}

fn render(jpeg: Vec<u8>, s: Rect, width: u32, height: u32) -> Result<Vec<u8>> {
    let img = image::load_from_memory(&jpeg)?;
    let x = (s.x.max(0.0).round() as u32).min(img.width().saturating_sub(1));
    let y = (s.y.max(0.0).round() as u32).min(img.height().saturating_sub(1));
    let w = (s.width.round() as u32).clamp(1, img.width() - x);
    let h = (s.height.round() as u32).clamp(1, img.height() - y);
    let rgb = img
        .crop_imm(x, y, w, h)
        .resize_exact(width.max(1), height.max(1), image::imageops::FilterType::Triangle)
        .to_rgb8();
    for quality in [78, 65, 50, 35] {
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality).encode_image(&rgb)?;
        if out.len() <= 480 * 1024 {
            return Ok(out);
        }
    }
    bail!("HarmonyOS screenshot exceeds relay limit")
}

/// Persist one RSA-3072 identity in `<daemon data dir>/hdc/hdckey.pem`.
/// Locking also serializes key generation between processes using the same data directory.
pub fn load_or_create_key(dir: &Path) -> Result<HdcKeypair> {
    #[cfg(unix)]
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    use std::{
        fs::{self, OpenOptions},
        io::{Read, Write},
    };

    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(dir)?;
    if !fs::symlink_metadata(dir)?.is_dir() {
        bail!("HDC key directory must be a real directory");
    }
    #[cfg(unix)]
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    let options = || {
        let mut o = OpenOptions::new();
        o.read(true).write(true);
        #[cfg(unix)]
        o.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        o
    };
    let lock = options().create(true).truncate(false).open(dir.join("key.lock"))?;
    lock.lock().context("lock HDC key")?;
    let path = dir.join("hdckey.pem");
    match options().open(&path) {
        Ok(mut f) => {
            #[cfg(unix)]
            f.set_permissions(fs::Permissions::from_mode(0o600))?;
            let mut pem = String::new();
            f.read_to_string(&mut pem)?;
            // Never include the PEM in an error or trace.
            return HdcKeypair::from_pkcs8_pem(&pem).context("invalid stored HDC key");
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).context("open HDC key"),
    }
    let key = HdcKeypair::generate(crate::proto::RSA_KEY_BITS)?;
    let temp = dir.join(format!(
        "hdckey.{}.{:x}.tmp",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos()
    ));
    // create_new prevents following a symlink, including one left by a previous process.
    let mut f = options().create_new(true).open(&temp)?;
    let result = (|| -> Result<()> {
        f.write_all(key.to_pkcs8_pem()?.as_bytes())?;
        f.sync_all()?;
        fs::rename(&temp, &path)?;
        std::fs::File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result?;
    Ok(key)
}
