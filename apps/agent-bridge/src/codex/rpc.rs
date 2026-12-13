//! One reader routes stdout by request ID and thread ID. Only the writer
//! task touches stdin, so cancelling a caller cannot leave half a JSON frame.
use super::{Args, EXITED, Error, OUTPUT, Result, START, command};
use crate::bridge::{MAX_OUTPUT, read_line};
use phone_use_agent_runtime::ProcessGroup;
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    time::Duration,
};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot},
    task::{JoinHandle, spawn_local},
    time::timeout,
};

pub(super) struct Connection {
    pub rpc: Rpc,
    reader: JoinHandle<()>,
    writer: JoinHandle<()>,
}

#[derive(Clone)]
pub(super) struct Rpc {
    routes: Rc<Routes>,
    tx: mpsc::Sender<Value>,
}
struct Routes {
    process: RefCell<Option<ProcessGroup>>,
    next_id: Cell<u64>,
    pending: RefCell<HashMap<u64, oneshot::Sender<Value>>>,
    turns: RefCell<HashMap<String, Route>>,
}
struct Route {
    tx: mpsc::Sender<Value>,
    bytes: usize,
}
impl Routes {
    fn fail(&self) {
        self.process.borrow_mut().take();
        self.pending.borrow_mut().clear();
        self.turns.borrow_mut().clear();
    }
    fn route(&self, message: Value, size: usize) -> Result<()> {
        if let Some(id) = message.get("id") {
            if let Some(n) = id.as_u64()
                && let Some(tx) = self.pending.borrow_mut().remove(&n)
            {
                let _ = tx.send(message);
            }
        } else if matches!(message["method"].as_str(), Some("turn/completed" | "item/completed"))
            && let Some(thread) = message["params"]["threadId"].as_str()
            && let Some(route) = self.turns.borrow_mut().get_mut(thread)
        {
            route.bytes += size;
            if route.bytes > MAX_OUTPUT {
                return Err(OUTPUT);
            }
            route.tx.try_send(message).map_err(|_| OUTPUT)?;
        }
        Ok(())
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.reader.abort();
        self.writer.abort();
        self.rpc.routes.fail();
    }
}
impl Connection {
    pub fn spawn(args: &Args) -> Result<Self> {
        let mut process = ProcessGroup::spawn(&mut command(args, None)).map_err(|_| START)?;
        let mut stdin = process.child_mut().stdin.take().ok_or(START)?;
        let mut stdout = BufReader::new(process.child_mut().stdout.take().ok_or(START)?);
        let routes = Rc::new(Routes {
            process: RefCell::new(Some(process)),
            next_id: Cell::new(0),
            pending: RefCell::default(),
            turns: RefCell::default(),
        });
        let (tx, mut rx) = mpsc::channel::<Value>(16);
        let rpc = Rpc { routes: routes.clone(), tx };
        let writer = spawn_local(async move {
            while let Some(message) = rx.recv().await {
                let mut line = message.to_string();
                line.push('\n');
                if !matches!(timeout(Duration::from_secs(30), stdin.write_all(line.as_bytes())).await, Ok(Ok(()))) {
                    break;
                }
            }
            routes.fail();
        });
        let dispatcher = rpc.clone();
        let reader = spawn_local(async move {
            while let Ok(line) = read_line(&mut stdout, MAX_OUTPUT, OUTPUT, EXITED).await {
                let Ok(message) = serde_json::from_slice::<Value>(&line) else {
                    continue;
                };
                if message.get("id").is_some() && message.get("method").is_some() {
                    // No server-initiated tool, approval or other request is supported.
                    let refusal = json!({"jsonrpc":"2.0","id":message["id"],"error":{"code":-32601,"message":"Not supported by the phone-use bridge"}});
                    if dispatcher.tx.try_send(refusal).is_err() {
                        break;
                    }
                } else if dispatcher.routes.route(message, line.len()).is_err() {
                    break;
                }
            }
            dispatcher.routes.fail();
        });
        Ok(Self { rpc, reader, writer })
    }
    pub fn running(&self) -> bool {
        let mut process = self.rpc.routes.process.borrow_mut();
        process.as_mut().is_some_and(|p| matches!(p.try_wait(), Ok(None)))
            && !self.reader.is_finished()
            && !self.writer.is_finished()
    }
}

pub(super) const REJECTED: Error = Error(502, "Codex request failed");

/// Once queued, the writer owns the frame. A caller can keep the reply route
/// alive across a cancelled wait without ever sending the request twice.
pub(super) struct Pending<'a> {
    routes: &'a Routes,
    id: u64,
    rx: oneshot::Receiver<Value>,
}
impl Pending<'_> {
    pub async fn response(&mut self) -> Result<Value> {
        let mut message = (&mut self.rx).await.map_err(|_| EXITED)?;
        if message["error"].is_object() && message.get("result").is_none() {
            return Err(REJECTED);
        }
        if !message["error"].is_null() || !message["result"].is_object() {
            return Err(super::INVALID);
        }
        Ok(message["result"].take())
    }
}
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.routes.pending.borrow_mut().remove(&self.id);
    }
}

pub(super) struct Notifications<'a> {
    routes: &'a Routes,
    thread: String,
    rx: mpsc::Receiver<Value>,
}
impl Drop for Notifications<'_> {
    fn drop(&mut self) {
        self.routes.turns.borrow_mut().remove(&self.thread);
    }
}
impl Notifications<'_> {
    pub async fn next(&mut self) -> Result<Value> {
        self.rx.recv().await.ok_or(EXITED)
    }
}

impl Rpc {
    pub async fn send(&self, message: Value) -> Result<()> {
        if self.routes.process.borrow().is_none() {
            return Err(EXITED);
        }
        self.tx.send(message).await.map_err(|_| EXITED)
    }
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.request(method, params).await?.response().await
    }
    pub async fn request(&self, method: &str, params: Value) -> Result<Pending<'_>> {
        let id = self.routes.next_id.get() + 1;
        self.routes.next_id.set(id);
        let (tx, rx) = oneshot::channel();
        self.routes.pending.borrow_mut().insert(id, tx);
        let pending = Pending { routes: &self.routes, id, rx };
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).await?;
        Ok(pending)
    }
    pub fn subscribe(&self, thread: &str) -> Result<Notifications<'_>> {
        let (tx, rx) = mpsc::channel(128);
        let mut turns = self.routes.turns.borrow_mut();
        if turns.contains_key(thread) {
            return Err(Error(502, "Codex request failed"));
        }
        turns.insert(thread.into(), Route { tx, bytes: 0 });
        Ok(Notifications { routes: &self.routes, thread: thread.into(), rx })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancellation_and_exit_release_routing_entries() {
        let routes = Rc::new(Routes {
            process: RefCell::new(None),
            next_id: Cell::new(0),
            pending: RefCell::default(),
            turns: RefCell::default(),
        });
        let (tx, _rx) = mpsc::channel(1);
        let rpc = Rpc { routes: routes.clone(), tx };
        assert_eq!(rpc.call("initialize", json!({})).await, Err(EXITED));
        assert!(routes.pending.borrow().is_empty());
        let a = rpc.subscribe("a").unwrap();
        assert!(rpc.subscribe("a").is_err());
        let mut b = rpc.subscribe("b").unwrap();
        drop(a);
        let event = json!({"method":"item/completed","params":{"threadId":"b"}});
        routes.route(event.clone(), MAX_OUTPUT).unwrap();
        assert_eq!(b.next().await.unwrap(), event);
        assert_eq!(routes.route(event, 1), Err(OUTPUT));
        routes.fail();
        assert_eq!(b.next().await, Err(EXITED));
        assert!(routes.turns.borrow().is_empty());
    }
}
