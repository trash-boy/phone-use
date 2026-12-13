//! Owner-only task receipts, not instructions to resume. A new relay session must
//! never inherit the previous client's conversation, credentials or approvals.
use anyhow::{Context, Result, ensure};
use phone_use_tasks::Receipt;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::sync::{Mutex, Notify, oneshot};

const FLUSH_TIMEOUT: Duration = Duration::from_secs(3);
const RETRY_DELAYS_MS: [u64; 3] = [250, 1000, 4000];
const RETRY_INTERVAL_MS: u64 = 15_000;
const FINISHED: usize = 128;
const MAX_BYTES: usize = 2 * 1024 * 1024;
pub const FILE: &str = "task-history-v1.json";

#[derive(Clone)]
pub struct TaskStore {
    history: Arc<Mutex<History>>,
    // Synchronous read for the session UI, never held over file I/O.
    pending: Pending,
}

type Pending = Arc<std::sync::Mutex<PendingWrites>>;

#[derive(Clone, Default)]
struct PendingWrites {
    // Terminal saves are registered before the detached writer competes for
    // the history lock. A flush already in progress cannot acknowledge them.
    queued: HashMap<String, Receipt>,
    // These receipts have been incorporated into History::rows, but not yet
    // confirmed by a successful file replacement AND directory sync.
    dirty: HashSet<String>,
}

impl PendingWrites {
    fn contains(&self, id: &str) -> bool {
        self.queued.contains_key(id) || self.dirty.contains(id)
    }
}

struct History {
    path: PathBuf,
    // Exclusive for the gateway lifetime. Never interpret a live writer as a crash.
    _lock: File,
    // Newest change first. Only terminal receipts can be evicted.
    rows: Vec<Receipt>,
    pending: Pending,
    dequeued: Arc<Notify>,
    // Dropping the sender wakes the single sleeping worker on success or shutdown.
    retrying: Option<oneshot::Sender<()>>,
    #[cfg(test)]
    retry_attempts: usize,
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
        let mut history = Self {
            path,
            _lock: lock,
            rows: Vec::new(),
            pending: Pending::default(),
            dequeued: Arc::default(),
            retrying: None,
            #[cfg(test)]
            retry_attempts: 0,
        };
        // An interrupted atomic replacement never supersedes the committed file.
        match fs::remove_file(history.path.with_extension("tmp")) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        if rows.iter().any(|r| !r.state.terminal()) {
            // Interrupted tasks finish at recovery time. Keep them ahead of
            // older completions, preserving the original order within each group.
            rows.sort_by_key(|row| row.state.terminal());
            for row in rows.iter_mut().filter(|r| !r.state.terminal()) {
                row.interrupt();
                history.pending.lock().unwrap().dirty.insert(row.id.clone());
            }
            history.commit(rows)?;
        } else {
            history.rows = rows;
        }
        Ok(history)
    }

    fn commit(&mut self, rows: Vec<Receipt>) -> Result<()> {
        self.commit_with(rows, |dir| File::open(dir)?.sync_all())
    }

    fn commit_with(
        &mut self,
        mut rows: Vec<Receipt>,
        sync_dir: impl FnOnce(&Path) -> std::io::Result<()>,
    ) -> Result<()> {
        // Retention is not a delivery policy. The recovery snapshot may contain
        // extra terminal receipts once, until their first durable write. The
        // next checkpoint returns to the normal 128-record window.
        {
            let pending = self.pending.lock().unwrap();
            let mut finished = 0;
            rows.retain(|r| {
                if !r.state.terminal() {
                    return true;
                }
                finished += 1;
                finished <= FINISHED || pending.contains(&r.id)
            });
        }
        let data = serde_json::to_vec(&rows)?;
        ensure!(data.len() <= MAX_BYTES, "Task history at capacity");
        let tmp = self.path.with_extension("tmp");
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        if let Err(e) = file.write_all(&data).and_then(|_| file.sync_all()).and_then(|_| fs::rename(&tmp, &self.path)) {
            let _ = fs::remove_file(tmp);
            return Err(e.into());
        }
        // rename has already made the new file visible. Even if syncing its
        // directory fails, startup cancellation must find the new receipt and
        // later checkpoints must not revert it. A failed sync still fails save.
        self.rows = rows;
        if let Err(error) = sync_dir(self.path.parent().unwrap()) {
            if let Some(latest) = self.rows.first() {
                self.pending.lock().unwrap().dirty.insert(latest.id.clone());
            }
            return Err(error.into());
        }
        let mut pending = self.pending.lock().unwrap();
        for row in &self.rows {
            pending.dirty.remove(&row.id);
        }
        self.retrying = None;
        Ok(())
    }

    fn record(&mut self, row: Receipt, owner: Weak<Mutex<Self>>) -> Result<()> {
        let result = self.record_inner(row);
        if result.is_err()
            && self.retrying.as_ref().is_none_or(oneshot::Sender::is_closed)
            && !self.pending.lock().unwrap().dirty.is_empty()
        {
            let (cancel, cancelled) = oneshot::channel();
            self.retrying = Some(cancel);
            tokio::spawn(Self::retry(owner, cancelled));
        }
        result
    }

    fn record_inner(&mut self, mut row: Receipt) -> Result<()> {
        let mut rows = self.rows.clone();
        let existing = rows.iter().position(|r| r.id == row.id);
        let terminal = row.state.terminal();
        {
            let mut pending = self.pending.lock().unwrap();
            if terminal {
                // If cancellation cleanup races a registered finish, commit the
                // owner's original receipt, never a synthetic replacement.
                if let Some(first) = pending.queued.remove(&row.id) {
                    row = first;
                    self.dequeued.notify_waiters();
                }
                if !existing.is_some_and(|i| rows[i].state.terminal()) {
                    pending.dirty.insert(row.id.clone());
                }
            } else {
                ensure!(!pending.queued.contains_key(&row.id), "Task already finishing");
            }
        }
        if let Some(index) = existing {
            // A late write (including a cancelled startup) must not revive or
            // overwrite a finished task. IDs are unique across sessions.
            if rows[index].state.terminal() {
                ensure!(row.state == rows[index].state, "Task already finished");
                return self.commit(rows);
            }
            row.last_uncertain_step = row.last_uncertain_step.or(rows.remove(index).last_uncertain_step);
        }
        rows.insert(0, row);
        if !terminal {
            // No pending input may be dispatched if its checkpoint fails.
            return self.commit(rows);
        }
        // A stop is irreversible even when storage is full. Keep it in the
        // live projection so the next successful write includes it as well.
        self.rows = rows;
        self.checkpoint()
    }

    fn checkpoint(&mut self) -> Result<()> {
        self.commit(self.rows.clone())
    }

    /// Always retry the latest rows under the writer lock. A successful checkpoint
    /// cancels this worker, so a later outage starts with the short delays again.
    async fn retry(owner: Weak<Mutex<Self>>, mut cancelled: oneshot::Receiver<()>) {
        let delays = RETRY_DELAYS_MS.into_iter().chain(std::iter::repeat(RETRY_INTERVAL_MS));
        for (attempt, delay) in delays.enumerate() {
            let wait = Duration::from_millis(delay);
            // Exercise multiple long intervals without requiring Tokio's test clock.
            #[cfg(test)]
            let wait = wait / 50;
            tokio::select! {
                _ = &mut cancelled => return,
                _ = tokio::time::sleep(wait) => {}
            }
            let Some(store) = owner.upgrade() else { return };
            let mut history = store.lock_owned().await;
            // A different writer may have settled this outage while we waited.
            if !matches!(cancelled.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
                return;
            }
            let flush = tokio::task::spawn_blocking(move || {
                #[cfg(test)]
                {
                    history.retry_attempts += 1;
                }
                history.checkpoint()
            });
            if matches!(flush.await, Ok(Ok(()))) {
                return;
            }
            if attempt + 1 == RETRY_DELAYS_MS.len() {
                eprintln!("event=task_receipt_retry_deferred delay_ms={RETRY_INTERVAL_MS}");
            }
        }
    }
}

impl TaskStore {
    pub async fn open(runtime: &Path) -> Result<Self> {
        let dir = runtime.to_owned();
        let history = tokio::task::spawn_blocking(move || History::open(&dir)).await??;
        Ok(Self { pending: history.pending.clone(), history: Arc::new(Mutex::new(history)) })
    }

    /// Wait for registered terminal writers and immediately checkpoint any dirty
    /// receipts. The deadline includes lock contention and disk I/O. A timed-out
    /// blocking write retains the writer lock until it finishes.
    pub async fn flush(&self) -> Result<()> {
        tokio::time::timeout(FLUSH_TIMEOUT, self.flush_pending()).await.context("Task history flush timed out")?
    }

    async fn flush_pending(&self) -> Result<()> {
        loop {
            let mut history = self.history.clone().lock_owned().await;
            let queued = {
                let pending = self.pending.lock().unwrap();
                if pending.queued.is_empty() && pending.dirty.is_empty() {
                    return Ok(());
                }
                !pending.queued.is_empty()
            };
            if queued {
                // Only a writer holding this lock can dequeue a receipt. Subscribe
                // before releasing it, including when the writer hasn't run yet.
                let changed = history.dequeued.clone().notified_owned();
                drop(history);
                changed.await;
                continue;
            }
            tokio::task::spawn_blocking(move || history.checkpoint()).await??;
            // A terminal save may have registered during the file replacement.
        }
    }

    /// Volatile status goes on API responses only, never in the disk schema.
    pub fn annotate_persistence(&self, task: &mut Value) {
        if let Some(id) = task["id"].as_str()
            && self.pending.lock().unwrap().contains(id)
        {
            Self::mark_pending(task);
        }
    }

    fn mark_pending(task: &mut Value) {
        task["persisted"] = json!(false);
        task["recoveryPending"] = json!(true);
    }

    pub async fn history(&self) -> Value {
        let history = self.history.lock().await;
        // A cancelled caller can leave its detached writer waiting behind this
        // reader. Project queued stops over active rows, but never replace an
        // already published terminal result with a late, conflicting write.
        let PendingWrites { mut queued, dirty } = self.pending.lock().unwrap().clone();
        let mut rows = Vec::new();
        let mut finished = 0;
        for row in &history.rows {
            let stop = queued.remove(&row.id);
            let pending = stop.is_some() || dirty.contains(&row.id);
            let mut value = if row.state.terminal() {
                finished += 1;
                if finished > FINISHED && !pending {
                    continue;
                }
                json!(row)
            } else if let Some(mut stop) = stop {
                stop.last_uncertain_step = stop.last_uncertain_step.or(row.last_uncertain_step);
                json!(stop)
            } else {
                json!(row)
            };
            if pending {
                Self::mark_pending(&mut value);
            }
            rows.push(value);
        }
        for stop in queued.values() {
            let mut value = json!(stop);
            Self::mark_pending(&mut value);
            rows.push(value);
        }
        json!({"tasks":rows})
    }

    /// Arm this *before* the first checkpoint: its blocking write can outlive a
    /// cancelled request. The watcher only repairs receipts; it never starts work.
    pub fn watch_start(&self, id: &str) -> tokio::sync::oneshot::Sender<()> {
        let (publish, published) = tokio::sync::oneshot::channel();
        let owner = Arc::downgrade(&self.history);
        let id = id.to_owned();
        tokio::spawn(async move {
            if published.await.is_ok() {
                return;
            }
            // If the gateway itself ended, History::open performs the same repair.
            let Some(store) = owner.upgrade() else { return };
            let mut history = store.lock_owned().await;
            let result = tokio::task::spawn_blocking(move || {
                let Some(mut row) = history.rows.iter().find(|r| r.id == id && !r.state.terminal()).cloned() else {
                    return Ok(());
                };
                row.interrupt();
                history.record(row, owner)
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
            // No await between registering the pending terminal and handing it
            // to the detached writer. A disconnected caller must not make the
            // stop look durable while a different session is syncing its file.
            {
                let mut pending = self.pending.lock().unwrap();
                ensure!(!pending.queued.contains_key(&row.id), "Task already finishing");
                pending.queued.insert(row.id.clone(), row.clone());
            }
            let store = self.clone();
            return tokio::spawn(async move { store.save_receipt(row).await }).await?;
        }
        self.save_receipt(row).await
    }

    async fn save_receipt(&self, row: Receipt) -> Result<()> {
        // Keep the guard in the blocking job: dropping a cancelled caller must not
        // let a late write overtake its terminal receipt.
        let owner = Arc::downgrade(&self.history);
        let mut history = self.history.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || history.record(row, owner)).await?
    }
}

#[cfg(test)]
mod tests;
