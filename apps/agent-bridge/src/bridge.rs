use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    rc::{Rc, Weak},
    time::Duration,
};

use serde_json::Value;
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, BufReader},
    net::UnixStream,
    sync::{Mutex, Semaphore},
    time::timeout,
};

use crate::{Args, Error, Result, claude::Claude, codex::Codex, plan::Plan};

pub type Client = BufReader<UnixStream>;
pub const MAX_OUTPUT: usize = 1024 * 1024;
pub const DISCONNECTED: Error = Error(499, "Client disconnected");

/// A timed exchange also ends if the caller goes away. There is one request
/// per connection; buffered extra bytes count as disconnects just like EOF.
pub async fn exchange<T>(
    client: &mut Client,
    limit: Duration,
    timed_out: Error,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        biased;
        _ = client.read_u8() => Err(DISCONNECTED),
        result = timeout(limit, work) => result.unwrap_or(Err(timed_out)),
    }
}

/// Bound a line before allocation, including a child that never sends a newline.
pub async fn read_line(
    input: &mut (impl AsyncBufRead + Unpin),
    limit: usize,
    overflow: Error,
    failed: Error,
) -> Result<Vec<u8>> {
    let mut line = Vec::new();
    input.take((limit + 1) as u64).read_until(b'\n', &mut line).await.map_err(|_| failed)?;
    if line.len() > limit {
        Err(overflow)
    } else if line.is_empty() {
        Err(failed)
    } else {
        Ok(line)
    }
}

/// Only idle entries live in this queue. Taking ownership for the duration
/// of a turn prevents eviction, expiry and shutdown from double-releasing it.
pub struct Idle<T>(RefCell<VecDeque<(String, T)>>);

impl<T> Default for Idle<T> {
    fn default() -> Self {
        Self(RefCell::default())
    }
}
impl<T> Idle<T> {
    pub fn take(&self, key: &str) -> Option<T> {
        let mut q = self.0.borrow_mut();
        let i = q.iter().position(|(s, _)| s == key)?;
        q.remove(i).map(|(_, v)| v)
    }
    pub fn oldest(&self) -> Option<T> {
        self.0.borrow_mut().pop_front().map(|(_, v)| v)
    }
    pub fn put(&self, key: &str, value: T, max: usize) {
        let mut q = self.0.borrow_mut();
        q.push_back((key.into(), value));
        if q.len() > max {
            q.pop_front();
        }
    }
    pub fn expire(&self, expired: impl Fn(&T) -> bool) {
        self.0.borrow_mut().retain(|(_, v)| !expired(v));
    }
}

type Locks = RefCell<HashMap<String, Weak<Mutex<()>>>>;

/// A session lock exists only while a handler owns or is queued for it.
/// Codex close invalidates the key immediately, even during a running turn.
pub struct Session<'a> {
    key: Option<&'a str>,
    locks: &'a Locks,
    lock: Rc<Mutex<()>>,
}

impl<'a> Session<'a> {
    fn new(key: Option<&'a str>, locks: &'a Locks) -> Self {
        let lock = key.and_then(|k| locks.borrow().get(k)?.upgrade()).unwrap_or_else(|| {
            let lock = Rc::new(Mutex::new(()));
            if let Some(k) = key {
                locks.borrow_mut().insert(k.into(), Rc::downgrade(&lock));
            }
            lock
        });
        Self { key, locks, lock }
    }
    pub fn current(&self) -> Option<&'a str> {
        self.key.filter(|k| self.locks.borrow().get(*k).is_some_and(|w| w.as_ptr() == Rc::as_ptr(&self.lock)))
    }
}
impl Drop for Session<'_> {
    fn drop(&mut self) {
        if Rc::strong_count(&self.lock) == 1
            && let Some(k) = self.current()
        {
            self.locks.borrow_mut().remove(k);
        }
    }
}

enum Backend {
    Claude(Claude),
    Codex(Codex),
}

pub struct Bridge {
    args: Args,
    backend: Backend,
    active: Semaphore,
    locks: Locks,
}

impl Bridge {
    pub fn new(args: Args) -> Self {
        let (backend, limit) = if args.codex_bin.is_some() {
            (Backend::Codex(Codex::new(&args)), 4)
        } else {
            (Backend::Claude(Claude::new(args.max_threads)), 2)
        };
        Self { args, backend, active: Semaphore::new(limit), locks: Locks::default() }
    }
    pub fn expiry_interval(&self) -> Duration {
        let idle = match self.backend {
            Backend::Claude(_) => self.args.session_idle,
            Backend::Codex(_) => self.args.app_server_idle,
        };
        (idle / 4).clamp(Duration::from_millis(10), Duration::from_secs(1))
    }
    pub fn expire(&self) {
        match &self.backend {
            Backend::Claude(c) => c.expire(self.args.session_idle),
            Backend::Codex(c) => c.expire(self.args.app_server_idle),
        }
    }
    pub async fn close(&self, key: &str) {
        match &self.backend {
            Backend::Claude(c) => {
                let session = Session::new(Some(key), &self.locks);
                let _guard = session.lock.lock().await;
                c.close(key).await;
            }
            Backend::Codex(c) => {
                self.locks.borrow_mut().remove(key);
                c.close(key);
            }
        }
    }
    pub async fn plan(&self, body: Vec<u8>, client: &mut Client) -> Result<Value> {
        let plan = Plan::parse(&body)?;
        drop(body);
        let _permit = self.active.try_acquire().map_err(|_| Error(503, "Bridge is busy"))?;
        let budget = plan.budget(self.args.timeout)?;
        let session = Session::new(plan.session.as_deref(), &self.locks);
        let _guard = exchange(client, budget.remaining()?, Error(504, "Planning deadline exceeded"), async {
            Ok(session.lock.lock().await)
        })
        .await?;
        match &self.backend {
            Backend::Claude(c) => c.plan(&self.args, &plan, budget, client).await,
            Backend::Codex(c) => c.plan(&self.args, &plan, budget, client, &session).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn queued_locks_are_released_after_errors_and_close_never_resurrects_them() {
        let locks = Locks::default();
        let a = Session::new(Some("a"), &locks);
        let queued = Session::new(Some("a"), &locks);
        assert!(Rc::ptr_eq(&a.lock, &queued.lock));
        drop(a);
        assert_eq!(locks.borrow().len(), 1);
        locks.borrow_mut().remove("a");
        let b = Session::new(Some("a"), &locks);
        assert_eq!(queued.current(), None);
        drop(queued);
        assert_eq!(b.current(), Some("a"));
        drop(b);
        assert!(locks.borrow().is_empty());
    }
    #[test]
    fn eviction_accounts_for_reuse_order() {
        let cache = Idle::default();
        cache.put("a", 1, 2);
        cache.put("b", 2, 2);
        let a = cache.take("a").unwrap();
        cache.put("a", a, 2);
        cache.put("c", 3, 2);
        assert_eq!(cache.take("b"), None);
        assert_eq!(cache.oldest(), Some(1));
    }
    #[tokio::test]
    async fn limits_unterminated_lines() {
        let too_big = Error(502, "overflow");
        let failed = Error(502, "eof");
        let mut input = &b"123\n12345"[..];
        assert_eq!(read_line(&mut input, 4, too_big, failed).await.unwrap(), b"123\n");
        assert_eq!(read_line(&mut input, 4, too_big, failed).await.unwrap_err(), too_big);
    }
}
