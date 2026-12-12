//! The result cache can evict replies, but forgetting an ID would allow an old tap
//! to run twice. Keep only a small hot page per hash bucket, spilling immutable
//! pages to the private session directory. No command arguments or IDs on disk.
use super::*;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

const PAGE: usize = 64;
const DIGEST: usize = 16;
type Key = [u8; DIGEST];

struct Page {
    offset: u64,
    // Negative matches avoid a disk read; positive matches always check the full digest.
    prefixes: [u16; PAGE],
}
fn prefix(key: &Key) -> u16 {
    u16::from_be_bytes([key[1], key[2]])
}
#[derive(Default)]
struct Bucket {
    hot: Vec<Key>,
    pages: Vec<Page>,
}
#[derive(Default)]
pub(super) struct Ledger {
    buckets: HashMap<u8, Bucket>,
    file: Option<tokio::fs::File>,
    count: usize,
}

impl Ledger {
    // Called under the session's commands lock. Check and make room before enqueue;
    // only record the new ID synchronously once the job has actually been accepted.
    pub(super) async fn prepare(&mut self, id: &str, dir: &std::path::Path, limit: usize) -> Result<Key> {
        let key: Key = Sha256::digest(id.as_bytes())[..DIGEST].try_into().unwrap();
        let bucket = self.buckets.entry(key[0]).or_default();
        let expired = || ApiError::new(409, "requestId result expired; command cannot be replayed");
        let storage = |_| ApiError::unavailable("Command history unavailable; command not sent");
        if bucket.hot.contains(&key) {
            return Err(expired());
        }
        if bucket.hot.len() == PAGE || !bucket.pages.is_empty() {
            if self.file.is_none() {
                self.file = Some(
                    tokio::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(dir.join("command-ids"))
                        .await
                        .map_err(storage)?,
                );
            }
            let file = self.file.as_mut().unwrap();
            let mut buf = [0; PAGE * DIGEST];
            for page in &bucket.pages {
                if !page.prefixes.contains(&prefix(&key)) {
                    continue;
                }
                file.seek(std::io::SeekFrom::Start(page.offset)).await.map_err(storage)?;
                file.read_exact(&mut buf).await.map_err(storage)?;
                if buf.as_chunks::<DIGEST>().0.contains(&key) {
                    return Err(expired());
                }
            }
            if bucket.hot.len() == PAGE {
                let offset = file.seek(std::io::SeekFrom::End(0)).await.map_err(storage)?;
                file.write_all(bucket.hot.as_flattened()).await.map_err(storage)?;
                file.flush().await.map_err(storage)?;
                let prefixes = std::array::from_fn(|i| prefix(&bucket.hot[i]));
                bucket.pages.push(Page { offset, prefixes });
                bucket.hot.clear();
            }
        }
        if self.count >= limit {
            return Err(ApiError::new(429, "Session command history full; start a new session"));
        }
        Ok(key)
    }
    pub(super) fn record(&mut self, key: Key) {
        self.buckets.get_mut(&key[0]).unwrap().hot.push(key);
        self.count += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn cold_ids_cannot_replay_even_after_ten_thousand_commands() {
        let mut ids = Ledger::default();
        let dir = tempfile::tempdir().unwrap();
        let limit = 20_000;
        for n in 0..limit {
            let key = ids.prepare(&format!("id-{n}"), dir.path(), limit).await.unwrap();
            ids.record(key);
        }
        assert!(ids.file.is_some());
        for n in [0, 100, 1_000, 19_999] {
            assert_eq!(ids.prepare(&format!("id-{n}"), dir.path(), limit).await.unwrap_err().status, 409);
        }
        assert_eq!(ids.prepare("new", dir.path(), limit).await.unwrap_err().status, 429);
    }
}
