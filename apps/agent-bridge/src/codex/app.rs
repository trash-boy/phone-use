use super::{
    Args, Budget, Client, INVALID, Prompt, Result, TIMEOUT, Thread, exchange,
    rpc::{Connection, Notifications},
};
use crate::plan::json_reply;
use serde_json::{Value, json};
use std::{cell::Cell, rc::Rc, time::Duration};
use tokio::{
    sync::Mutex,
    task::spawn_local,
    time::{Instant, timeout},
};

#[derive(Default)]
pub(super) struct Pool(Mutex<Option<Rc<Server>>>);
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
}
impl Lease<'_> {
    /// An unanswered thread/start may have allocated a thread whose ID we
    /// never learned. Retire this generation rather than leaking it: other
    /// in-flight turns keep their own leases and finish undisturbed.
    pub fn retire(&self) {
        if let Ok(mut slot) = self.pool.0.try_lock()
            && slot.as_ref().is_some_and(|s| Rc::ptr_eq(s, &self.server))
        {
            slot.take();
        }
    }
}
impl Drop for Lease<'_> {
    fn drop(&mut self) {
        self.server.used.set(Instant::now());
    }
}

impl Pool {
    pub fn expire(&self, idle: Duration) {
        if let Ok(mut slot) = self.0.try_lock()
            && slot
                .as_ref()
                .is_some_and(|s| Rc::strong_count(s) == 1 && (s.used.get().elapsed() >= idle || !s.io.running()))
        {
            slot.take();
        }
    }
    pub async fn acquire(&self, args: &Args) -> Result<Lease<'_>> {
        let mut slot = self.0.lock().await;
        if let Some(s) = slot.as_ref()
            && s.io.running()
            && (Rc::strong_count(s) > 1
                || (s.threads.get() < args.app_server_max_threads && s.used.get().elapsed() < args.app_server_idle))
        {
            return Ok(Lease { pool: self, server: s.clone() });
        }
        slot.take();
        // Publish only after the handshake. Cancellation or timeout drops the
        // partially initialized process, allowing the very next plan to retry.
        let io = Connection::spawn(args)?;
        io.rpc.call("initialize", json!({"clientInfo":{"name":"phone-use-bridge","version":"1"}})).await?;
        io.rpc.send(json!({"jsonrpc":"2.0","method":"initialized"})).await?;
        let server = Rc::new(Server { io, threads: Cell::new(0), used: Cell::new(Instant::now()) });
        *slot = Some(server.clone());
        Ok(Lease { pool: self, server })
    }
}

impl Server {
    pub fn unload(&self, id: &str) {
        if !self.io.running() {
            return;
        }
        let rpc = self.io.rpc.clone();
        let id = id.to_owned();
        spawn_local(async move {
            for method in ["thread/unsubscribe", "thread/archive"] {
                let call = rpc.call(method, json!({"threadId":id}));
                if !matches!(timeout(Duration::from_secs(5), call).await, Ok(Ok(_))) {
                    break;
                }
            }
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

    pub async fn turn(
        &self,
        args: &Args,
        thread: &mut Thread,
        prompt: &Prompt<'_>,
        client: &mut Client,
        budget: Budget,
    ) -> Result<Value> {
        // Subscribe before turn/start: notifications can be in the same read as
        // the reply (or arrive first). The guard unregisters on every exit.
        let mut events = self.io.rpc.subscribe(&thread.id)?;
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
        thread.settled = false;
        let started = exchange(client, start, TIMEOUT, self.io.rpc.call("turn/start", params)).await?;
        let id = started["turn"]["id"].as_str().filter(|id| !id.is_empty()).ok_or(INVALID)?;
        let result = match budget.remaining() {
            Ok(limit) => exchange(client, limit, TIMEOUT, completion(&mut events, id)).await,
            Err(error) => Err(error),
        };
        if matches!(result, Err(crate::Error(499 | 504, _))) {
            let interrupt = async {
                let _ = self.io.rpc.call("turn/interrupt", json!({"threadId":thread.id,"turnId":id})).await;
                while let Ok(event) = events.next().await {
                    if event["method"] == "turn/completed" && turn_id(&event["params"]) == Some(id) {
                        return true;
                    }
                }
                false
            };
            // Keep the session lock while interrupting. A timed-out thread
            // without an end notification must never be resumed.
            thread.settled = timeout(args.interrupt_grace, interrupt).await.unwrap_or(false);
            if !thread.settled && self.io.running() {
                let rpc = self.io.rpc.clone();
                let params = json!({"threadId":thread.id,"turnId":id});
                let grace = args.interrupt_grace;
                spawn_local(async move {
                    let _ = timeout(grace, rpc.call("turn/interrupt", params)).await;
                });
            }
        } else {
            thread.settled = true;
        }
        result
    }
}

fn turn_id(params: &Value) -> Option<&str> {
    params["turn"]["id"].as_str().or_else(|| params["turnId"].as_str())
}
async fn completion(events: &mut Notifications<'_>, id: &str) -> Result<Value> {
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
                if params["turn"]["status"] != "completed" {
                    return Err(INVALID);
                }
                return text.as_deref().and_then(json_reply).ok_or(INVALID);
            }
            _ => (),
        }
    }
}
