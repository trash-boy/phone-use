//! Owner-only task receipts, not instructions to resume. A new relay session must
//! never inherit the previous client's conversation, credentials or approvals.
use anyhow::{Context, Result, ensure};
use phone_use_tasks::Receipt;
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::Mutex;

const FINISHED: usize = 128;
const MAX_BYTES: usize = 2 * 1024 * 1024;
pub const FILE: &str = "task-history-v1.json";

#[derive(Clone)]
pub struct TaskStore(Arc<Mutex<History>>);
struct History {
    path: PathBuf,
    // Exclusive for the gateway lifetime. Never interpret a live writer as a crash.
    _lock: File,
    // Newest change first. Only terminal receipts can be evicted.
    rows: Vec<Receipt>,
}

impl History {
    fn open(dir: &Path) -> Result<Self> {
        let path = dir.join(FILE);
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o600)
            .open(path.with_extension("lock"))?;
        lock.try_lock().context("Task history already in use; use a separate gateway runtime directory")?;
        let mut rows: Vec<Receipt> = match File::options().read(true).custom_flags(libc::O_NOFOLLOW).open(&path) {
            Ok(file) => {
                let mut data = Vec::new();
                file.take((MAX_BYTES + 1) as u64).read_to_end(&mut data)?;
                ensure!(data.len() <= MAX_BYTES, "Task history too large");
                serde_json::from_slice(&data).context("Invalid task history")?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        let mut history = Self { path, _lock: lock, rows: Vec::new() };
        // An interrupted atomic replacement never supersedes the committed file.
        match fs::remove_file(history.path.with_extension("tmp")) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        if rows.iter().any(|r| !r.state.terminal()) {
            for row in rows.iter_mut().filter(|r| !r.state.terminal()) {
                row.interrupt();
            }
            history.commit(rows)?;
        } else {
            history.rows = rows;
        }
        Ok(history)
    }

    fn commit(&mut self, mut rows: Vec<Receipt>) -> Result<()> {
        let mut finished = 0;
        rows.retain(|r| {
            if !r.state.terminal() {
                return true;
            }
            finished += 1;
            finished <= FINISHED
        });
        let data = serde_json::to_vec(&rows)?;
        ensure!(data.len() <= MAX_BYTES, "Task history at capacity");
        let tmp = self.path.with_extension("tmp");
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        if let Err(e) = file.write_all(&data).and_then(|_| file.sync_all()).and_then(|_| fs::rename(&tmp, &self.path)) {
            let _ = fs::remove_file(tmp);
            return Err(e.into());
        }
        self.rows = rows;
        File::open(self.path.parent().unwrap())?.sync_all()?;
        Ok(())
    }
}

impl TaskStore {
    pub async fn open(runtime: &Path) -> Result<Self> {
        let dir = runtime.to_owned();
        let history = tokio::task::spawn_blocking(move || History::open(&dir)).await??;
        Ok(Self(Arc::new(Mutex::new(history))))
    }

    pub async fn history(&self) -> Value {
        json!({"tasks": self.0.lock().await.rows})
    }

    /// Arm this *before* the first checkpoint: its blocking write can outlive a
    /// cancelled request. The watcher only repairs receipts; it never starts work.
    pub fn watch_start(&self, id: &str) -> tokio::sync::oneshot::Sender<()> {
        let (publish, published) = tokio::sync::oneshot::channel();
        let store = Arc::downgrade(&self.0);
        let id = id.to_owned();
        tokio::spawn(async move {
            if published.await.is_ok() {
                return;
            }
            // If the gateway itself ended, History::open performs the same repair.
            let Some(store) = store.upgrade() else { return };
            let mut history = store.lock_owned().await;
            let result = tokio::task::spawn_blocking(move || {
                let mut rows = history.rows.clone();
                let Some(row) = rows.iter_mut().find(|r| r.id == id && !r.state.terminal()) else {
                    return Ok(());
                };
                row.interrupt();
                history.commit(rows)
            })
            .await;
            if !matches!(result, Ok(Ok(()))) {
                eprintln!("event=task_start_cleanup_failed");
            }
        });
        publish
    }

    pub async fn save(&self, row: Receipt) -> Result<()> {
        if row.state.terminal() {
            // A stop request can disconnect while waiting for another session's
            // file write. Persist the terminal receipt even if that waiter goes away.
            let store = self.clone();
            return tokio::spawn(async move { store.save_receipt(row).await }).await?;
        }
        self.save_receipt(row).await
    }

    async fn save_receipt(&self, mut row: Receipt) -> Result<()> {
        // Keep the guard in the blocking job: dropping a cancelled caller must not
        // let a late write overtake its terminal receipt.
        let mut history = self.0.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || {
            let mut rows = history.rows.clone();
            if let Some(index) = rows.iter().position(|r| r.id == row.id) {
                row.last_uncertain_step = row.last_uncertain_step.or(rows.remove(index).last_uncertain_step);
            }
            rows.insert(0, row);
            history.commit(rows)
        })
        .await?
    }
}

#[cfg(test)]
mod tests;
