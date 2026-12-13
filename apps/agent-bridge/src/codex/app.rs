use super::{
    Args, Budget, Client, INVALID, Prompt, Result, TIMEOUT, Thread, exchange,
    rpc::{Connection, Notifications, Pending, REJECTED, Rpc},
};
use crate::plan::json_reply;
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
use tokio::{
    sync::Mutex,
    task::spawn_local,
    time::{Instant, timeout},
};

#[derive(Default)]
pub(super) struct Pool {
    startup: Mutex<()>,
    // Retirement must be synchronous even if an acquire is queued for startup.
    current: RefCell<Option<Rc<Server>>>,
}
pub(super) struct Server {
    io: Connection,
    threads: Cell<usize>,
    used: Cell<Instant>,
}
/// The pool owns one reference. Only running plans hold leases; cached threads
/// have weak references and background unloads own only a transport handle.
pub(super) struct Lease<'a> {
    pool: &'a Pool,
    pub server: Rc<Server>,
    pub settled: bool,
}
impl Lease<'_> {
    /// Other in-flight plans keep this generation alive until they finish.
    pub fn retire(&self) {
        let mut slot = self.pool.current.borrow_mut();
        if slot.as_ref().is_some_and(|s| Rc::ptr_eq(s, &self.server)) {
            slot.take();
        }
    }
}
impl Drop for Lease<'_> {
    fn drop(&mut self) {
        // Also covers task cancellation during the start or interrupt wait.
        if !self.settled {
            self.retire();
        }
        self.server.used.set(Instant::now());
    }
}

impl Pool {
    pub fn expire(&self, idle: Duration) {
        let mut slot = self.current.borrow_mut();
        if slot
            .as_ref()
            .is_some_and(|s| Rc::strong_count(s) == 1 && (s.used.get().elapsed() >= idle || !s.io.running()))
        {
            slot.take();
        }
    }
    pub async fn acquire(&self, args: &Args) -> Result<Lease<'_>> {
        let _guard = self.startup.lock().await;
        if let Some(s) = self.current.borrow().as_ref()
            && s.io.running()
            && (Rc::strong_count(s) > 1
                || (s.threads.get() < args.app_server_max_threads && s.used.get().elapsed() < args.app_server_idle))
        {
            return Ok(Lease { pool: self, server: s.clone(), settled: true });
        }
        self.current.borrow_mut().take();
        // Publish only after the handshake. Cancellation or timeout drops the
        // partially initialized process, allowing the very next plan to retry.
        let io = Connection::spawn(args)?;
        io.rpc.call("initialize", json!({"clientInfo":{"name":"phone-use-bridge","version":"1"}})).await?;
        io.rpc.send(json!({"jsonrpc":"2.0","method":"initialized"})).await?;
        let server = Rc::new(Server { io, threads: Cell::new(0), used: Cell::new(Instant::now()) });
        *self.current.borrow_mut() = Some(server.clone());
        Ok(Lease { pool: self, server, settled: true })
    }
}

async fn unload(rpc: &Rpc, id: &str) -> Result<()> {
    for method in ["thread/unsubscribe", "thread/archive"] {
        rpc.call(method, json!({"threadId":id})).await?;
    }
    Ok(())
}

impl Server {
    pub fn unload(&self, id: &str) {
        if !self.io.running() {
            return;
        }
        let rpc = self.io.rpc.clone();
        let id = id.to_owned();
        spawn_local(async move {
            let _ = timeout(Duration::from_secs(5), unload(&rpc, &id)).await;
        });
    }
    pub async fn start_thread(self: &Rc<Self>, args: &Args, prompt: &Prompt<'_>) -> Result<Thread> {
        let mut params = json!({"cwd":args.work(),"sandbox":"read-only","approvalPolicy":"never","developerInstructions":prompt.instructions});
        if let Some(model) = prompt.model {
            params["model"] = json!(model);
        }
        let started = self.io.rpc.call("thread/start", params).await?;
        let id = started["thread"]["id"].as_str().filter(|id| !id.is_empty()).ok_or(INVALID)?;
        self.threads.set(self.threads.get() + 1);
        Ok(Thread::new(id.into(), Some(self)))
    }
}

impl Lease<'_> {
    pub async fn turn(
        &mut self,
        args: &Args,
        thread: &mut Thread,
        prompt: &Prompt<'_>,
        client: &mut Client,
        budget: Budget,
    ) -> Result<Value> {
        let rpc = &self.server.io.rpc;
        // Subscribe before turn/start: notifications can be in the same read as
        // the reply (or arrive first). The guard unregisters on every exit.
        let mut events = rpc.subscribe(&thread.id)?;
        let mut input = vec![json!({"type":"text","text":prompt.text})];
        input.extend(prompt.images.iter().map(|p| json!({"type":"localImage","path":p})));
        let mut params = json!({"threadId":thread.id,"input":input});
        if let Some(model) = prompt.model {
            params["model"] = json!(model);
        }
        if !args.reasoning_effort.is_empty() {
            params["effort"] = json!(args.reasoning_effort);
        }
        let start = budget.remaining()?.min(Duration::from_secs(30));
        let before_send = Instant::now();
        let mut pending = exchange(client, start, TIMEOUT, rpc.request("turn/start", params)).await?;
        // Only a queued frame can have started a turn. Keep its reply route
        // across cancellation without extending the original start deadline.
        self.settled = false;
        let remaining = start.saturating_sub(before_send.elapsed());
        let started = exchange(client, remaining, TIMEOUT, start_id(&mut pending)).await;
        let result = match &started {
            Ok(id) => match budget.remaining() {
                Ok(limit) => exchange(client, limit, TIMEOUT, completion(&mut events, id, &mut self.settled)).await,
                Err(error) => Err(error),
            },
            Err(error) => {
                self.settled = *error == REJECTED;
                Err(*error)
            }
        };
        if matches!(result, Err(crate::Error(499 | 504, _))) {
            // Keep the session lock. A late start and its interrupt share one
            // grace period, independent of the disconnected or timed-out client.
            let cleanup = interrupt(rpc, &thread.id, started.ok(), &mut pending, &mut events);
            self.settled = matches!(timeout(args.interrupt_grace, cleanup).await, Ok(Ok(())));
        }
        if !self.settled {
            // Stop admitting leases before attempting best-effort cleanup. An
            // archive response cannot prove the turn stopped. The final lease
            // drops the connection and terminates the entire process group.
            self.retire();
            thread.server.take();
            let _ = timeout(args.interrupt_grace.min(Duration::from_millis(250)), unload(rpc, &thread.id)).await;
        }
        result
    }
}

async fn start_id(pending: &mut Pending<'_>) -> Result<String> {
    let reply = pending.response().await?;
    reply["turn"]["id"].as_str().filter(|id| !id.is_empty()).map(str::to_owned).ok_or(INVALID)
}

async fn interrupt(
    rpc: &Rpc,
    thread: &str,
    id: Option<String>,
    pending: &mut Pending<'_>,
    events: &mut Notifications<'_>,
) -> Result<()> {
    let id = match id {
        Some(id) => id,
        None => match start_id(pending).await {
            Err(REJECTED) => return Ok(()), // The server never started this turn.
            reply => reply?,
        },
    };
    // The matching end notification confirms termination even when the
    // interrupt's own response hangs. Its response alone is insufficient.
    rpc.request("turn/interrupt", json!({"threadId":thread,"turnId":id})).await?;
    loop {
        let event = events.next().await?;
        if event["method"] == "turn/completed" && turn_id(&event["params"]) == Some(&id) {
            return Ok(());
        }
    }
}

fn turn_id(params: &Value) -> Option<&str> {
    params["turn"]["id"].as_str().or_else(|| params["turnId"].as_str())
}
async fn completion(events: &mut Notifications<'_>, id: &str, settled: &mut bool) -> Result<Value> {
    let mut text = None;
    loop {
        let event = events.next().await?;
        let params = &event["params"];
        if turn_id(params) != Some(id) {
            continue;
        }
        match event["method"].as_str() {
            Some("item/completed") if params["item"]["type"] == "agentMessage" => {
                if let Some(s) = params["item"]["text"].as_str() {
                    text = Some(s.to_owned());
                }
            }
            Some("turn/completed") => {
                *settled = true;
                if params["turn"]["status"] != "completed" {
                    return Err(INVALID);
                }
                return text.as_deref().and_then(json_reply).ok_or(INVALID);
            }
            _ => (),
        }
    }
}
