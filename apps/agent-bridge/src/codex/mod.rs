//! Shared Codex conversation policy; only the transport differs between engines.
mod app;
mod exec;
mod rpc;

use crate::{
    Args, CodexMode, Error, Result,
    bridge::{Client, Idle, Session, exchange},
    plan::{Block, Budget, FOLLOW_UP, Plan},
};
use app::{Pool, Server};
use serde_json::Value;
use std::{
    fs::OpenOptions,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    process::Stdio,
    rc::{Rc, Weak},
    time::Duration,
};
use tempfile::TempDir;
use tokio::process::Command;

const ROLE: &str = "ROLE: You are the planning brain of an external phone controller. You have NO tools: never call any tool, function, shell, exec, search or sub-agent. Read the attached phone screenshot and the text, then reply with exactly one JSON object describing the next step. The phone tools named in the rules below (phone_*) are executed by the controller, not by you, so they are always available.";
const DISABLED: &[&str] = &[
    "code_mode_host",
    "shell_tool",
    "unified_exec",
    "browser_use",
    "browser_use_external",
    "computer_use",
    "apps",
    "multi_agent",
    "plugins",
    "skill_search",
    "image_generation",
    "sleep_tool",
    "tool_suggest",
    "goals",
    "hooks",
    "view_image",
];
const START: Error = Error(502, "Could not start Codex");
const INVALID: Error = Error(502, "Invalid Codex response");
const TIMEOUT: Error = Error(504, "Codex request timed out");
const EXITED: Error = Error(502, "Codex app-server exited");
const OUTPUT: Error = Error(502, "Codex output exceeded limit");

fn command(args: &Args, resume: Option<&str>) -> Command {
    let mut cmd = Command::new(args.codex_bin.as_ref().expect("selected Codex"));
    cmd.current_dir(args.work()).stdin(Stdio::piped()).stdout(Stdio::piped());
    match args.codex_mode {
        CodexMode::AppServer => {
            cmd.arg("app-server").stderr(Stdio::null());
        }
        CodexMode::Exec => {
            cmd.arg("exec").stderr(Stdio::piped());
            if let Some(id) = resume {
                cmd.arg("resume").arg(id);
            }
            cmd.args(["--skip-git-repo-check", "--json"]);
        }
    }
    cmd.args(["-c", r#"sandbox_mode="read-only""#, "-c", r#"approval_policy="never""#]);
    if args.codex_mode == CodexMode::Exec && !args.reasoning_effort.is_empty() {
        cmd.arg("-c").arg(format!("model_reasoning_effort=\"{}\"", args.reasoning_effort));
    }
    for feature in DISABLED {
        cmd.arg("--disable").arg(feature);
    }
    cmd
}

struct Prompt<'a> {
    text: String,
    model: Option<&'a str>,
    instructions: String,
    images: Vec<PathBuf>,
    _dir: TempDir,
}
impl<'a> Prompt<'a> {
    fn new(args: &'a Args, plan: &'a Plan, resumed: bool) -> Result<Self> {
        let dir = tempfile::Builder::new().prefix(".request-").tempdir_in(args.work()).map_err(|_| START)?;
        let mut texts = Vec::new();
        let mut images = Vec::new();
        for (i, block) in plan.blocks(resumed).iter().enumerate() {
            match block {
                Block::Text(text) => texts.push(text.as_str()),
                Block::Image { data, suffix, .. } => {
                    let prefix = if resumed { "f" } else { "c" };
                    let path = dir.path().join(format!("{prefix}{i}.{suffix}"));
                    let mut file =
                        OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).map_err(|_| START)?;
                    file.write_all(data).map_err(|_| START)?;
                    images.push(path);
                }
            }
        }
        let text = texts.join("\n\n");
        let model = if plan.model == "default" {
            args.codex_model.as_deref().filter(|m| !m.is_empty() && *m != "default")
        } else {
            Some(plan.model.as_str())
        };
        Ok(Self {
            text: if resumed { format!("{FOLLOW_UP}\n\n{text}") } else { text },
            instructions: if resumed { String::new() } else { format!("{ROLE}\n\n{}", plan.system) },
            images,
            model,
            _dir: dir,
        })
    }
}

struct Thread {
    id: String,
    turns: usize,
    // Pointer identity is the server generation. Never send a stale thread ID
    // to a replacement process, even if it happens to reuse the same string.
    server: Option<Weak<Server>>,
    settled: bool,
}
impl Thread {
    fn new(id: String, server: Option<&Rc<Server>>) -> Self {
        Self { id, turns: 0, server: server.map(Rc::downgrade), settled: true }
    }
    fn current(&self, server: Option<&Rc<Server>>) -> bool {
        match (&self.server, server) {
            (None, None) => true,
            (Some(old), Some(now)) => old.as_ptr() == Rc::as_ptr(now),
            _ => false,
        }
    }
}
impl Drop for Thread {
    fn drop(&mut self) {
        if let Some(server) = self.server.as_ref().and_then(Weak::upgrade) {
            server.unload(&self.id);
        }
    }
}

pub struct Codex {
    idle: Idle<Thread>,
    app: Option<Pool>,
}
impl Codex {
    pub fn new(args: &Args) -> Self {
        Self { idle: Idle::default(), app: (args.codex_mode == CodexMode::AppServer).then(Pool::default) }
    }
    pub fn expire(&self, idle: Duration) {
        if let Some(pool) = &self.app {
            pool.expire(idle);
        }
    }
    pub fn close(&self, key: &str) {
        self.idle.take(key);
    }
    fn remember(&self, session: &Session<'_>, thread: Thread, max: usize) {
        if let Some(key) = session.current() {
            self.idle.put(key, thread, max);
        }
    }

    pub async fn plan(
        &self,
        args: &Args,
        plan: &Plan,
        budget: Budget,
        client: &mut Client,
        session: &Session<'_>,
    ) -> Result<Value> {
        let lease = match &self.app {
            Some(pool) => Some(
                exchange(client, budget.remaining()?.min(Duration::from_secs(30)), TIMEOUT, pool.acquire(args)).await?,
            ),
            None => None,
        };
        let server = lease.as_ref().map(|l| &l.server);
        let cached = session
            .current()
            .and_then(|key| self.idle.take(key))
            .filter(|t| t.turns < args.thread_max_turns && t.current(server));
        if let Some(mut thread) = cached {
            let prompt = Prompt::new(args, plan, true)?;
            let result = match server {
                Some(s) => s.turn(args, &mut thread, &prompt, client, budget).await,
                None => exec::run(args, Some(&thread.id), &prompt, client, budget).await.map(|(_, v)| v),
            };
            match result {
                Ok(reply) => {
                    thread.turns += 1;
                    self.remember(session, thread, args.max_threads);
                    return Ok(reply);
                }
                Err(e) if e.0 != 502 => {
                    if thread.settled {
                        self.remember(session, thread, args.max_threads);
                    }
                    return Err(e);
                }
                Err(e) if !budget.fallback() => return Err(e),
                Err(_) => (), // Lost thread: rebuild from complete history once.
            }
        }
        let prompt = Prompt::new(args, plan, false)?;
        let (started, reply) = match &lease {
            Some(lease) => {
                let mut thread = exchange(
                    client,
                    budget.remaining()?.min(Duration::from_secs(30)),
                    TIMEOUT,
                    lease.server.start_thread(args, &prompt),
                )
                .await
                .inspect_err(|e| {
                    if matches!(e, Error(499 | 504, _) | &INVALID) {
                        lease.retire();
                    }
                })?;
                let reply = lease.server.turn(args, &mut thread, &prompt, client, budget).await?;
                (Some(thread), reply)
            }
            None => {
                let (id, reply) = exec::run(args, None, &prompt, client, budget).await?;
                (id.map(|id| Thread::new(id, None)), reply)
            }
        };
        if let Some(mut thread) = started {
            thread.turns = 1;
            self.remember(session, thread, args.max_threads);
        }
        Ok(reply)
    }
}
