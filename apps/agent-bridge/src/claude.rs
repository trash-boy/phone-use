use phone_use_agent_runtime::ProcessGroup;
use serde_json::{Value, json};
use std::{cell::Cell, io::Write, process::Stdio, rc::Rc, sync::Arc, time::Duration};
use tempfile::NamedTempFile;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
    sync::{OwnedSemaphorePermit, Semaphore},
    task::JoinHandle,
    time::Instant,
};

use crate::{
    Args, Error, Result,
    bridge::{Client, Idle, MAX_OUTPUT, exchange, read_line},
    plan::{Budget, FOLLOW_UP, Plan, json_reply},
};

const START: Error = Error(502, "Could not start Claude");
const FAILED: Error = Error(502, "Claude execution failed");
const INVALID: Error = Error(502, "Invalid Claude response");
const LIMIT: Error = Error(502, "Claude output exceeded limit");
const QUOTA: Error = Error(502, "Claude upstream quota or rate limit exhausted");
const TIMEOUT: Error = Error(504, "Claude request timed out");
const CORRECTION: &str = "Your previous reply was not a single valid JSON object. Reply again with exactly one JSON object that follows the rules and schema from the start of this conversation, with no prose, comments or code fences around it.";

pub struct Claude {
    idle: Idle<Conversation>,
    // A permit follows the process, including while checked out of the idle cache.
    slots: Arc<Semaphore>,
}

impl Claude {
    pub fn new(max: usize) -> Self {
        Self { idle: Idle::default(), slots: Arc::new(Semaphore::new(max)) }
    }
    pub fn expire(&self, idle: Duration) {
        self.idle.expire(|s| s.used.elapsed() >= idle || s.stderr.is_finished());
    }
    pub async fn close(&self, key: &str) {
        if let Some(state) = self.idle.take(key) {
            state.stop().await;
        }
    }
    async fn reserve(&self) -> Result<OwnedSemaphorePermit> {
        loop {
            if let Ok(permit) = self.slots.clone().try_acquire_owned() {
                return Ok(permit);
            }
            let old = self.idle.oldest().ok_or(Error(503, "Bridge session limit reached"))?;
            old.stop().await;
        }
    }
    pub async fn plan(&self, args: &Args, plan: &Plan, budget: Budget, client: &mut Client) -> Result<Value> {
        let mut cached = plan.session.as_deref().and_then(|key| self.idle.take(key));
        if cached.as_mut().is_some_and(|s| !s.reusable(args, plan)) {
            cached.take().unwrap().stop().await;
        }
        for attempt in 0..2 {
            budget.remaining()?;
            let reused = cached.is_some();
            let mut state = match cached.take() {
                Some(state) => state,
                None => Conversation::spawn(args, plan, self.reserve().await?)?,
            };
            let result = exchange(client, budget.remaining()?, TIMEOUT, state.exchange(plan, reused)).await;
            match result {
                Ok(reply) => {
                    if let Some(key) = &plan.session {
                        state.steps += 1;
                        state.used = Instant::now();
                        state.stderr_bytes.set(0);
                        self.idle.put(key, state, args.max_threads);
                    } else {
                        state.stop().await;
                    }
                    return Ok(reply);
                }
                Err(e) => {
                    state.stop().await;
                    if e != QUOTA {
                        return Err(e);
                    }
                    if attempt == 0 {
                        eprintln!("event=claude_session_retry reason=upstream_quota attempt=1");
                    }
                }
            }
        }
        Err(Error(502, "Claude upstream quota or rate limit exhausted after a fresh session retry"))
    }
}

struct Conversation {
    process: ProcessGroup,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr: JoinHandle<Error>,
    stderr_bytes: Rc<Cell<usize>>,
    _prompt: Option<NamedTempFile>,
    _slot: OwnedSemaphorePermit,
    model: String,
    system: String,
    steps: usize,
    used: Instant,
}

impl Drop for Conversation {
    fn drop(&mut self) {
        self.stderr.abort();
    }
}

impl Conversation {
    fn reusable(&mut self, args: &Args, plan: &Plan) -> bool {
        self.model == plan.model
            && self.system == plan.system
            && self.steps < args.max_session_steps
            && self.used.elapsed() < args.session_idle
            && !self.stderr.is_finished()
            && matches!(self.process.try_wait(), Ok(None))
    }
    async fn stop(mut self) {
        let _ = self.process.kill_and_wait().await;
    }

    fn spawn(args: &Args, plan: &Plan, slot: OwnedSemaphorePermit) -> Result<Self> {
        let mut cmd = Command::new(&args.claude_bin);
        cmd.current_dir(args.work()).env_remove("CLAUDECODE").env_remove("CLAUDE_CODE_ENTRYPOINT").args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--tools",
            "",
            "--strict-mcp-config",
            "--mcp-config",
            r#"{"mcpServers":{}}"#,
            "--setting-sources",
            "",
            "--disable-slash-commands",
            "--no-session-persistence",
            "--safe-mode",
            "--permission-mode",
            "dontAsk",
        ]);
        let prompt = if plan.system.len() > 32 * 1024 {
            let mut file = tempfile::Builder::new()
                .prefix(".system-")
                .suffix(".txt")
                .tempfile_in(args.work())
                .map_err(|_| START)?;
            file.write_all(plan.system.as_bytes()).map_err(|_| START)?;
            cmd.arg("--system-prompt-file").arg(file.path());
            Some(file)
        } else {
            cmd.arg("--system-prompt").arg(&plan.system);
            None
        };
        cmd.args(["--model", &plan.model, "--settings", r#"{"disableAllHooks":true}"#]);
        if !args.reasoning_effort.is_empty() {
            cmd.arg("--effort").arg(&args.reasoning_effort);
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut process = ProcessGroup::spawn(&mut cmd).map_err(|_| START)?;
        let child = process.child_mut();
        let stdin = child.stdin.take().ok_or(START)?;
        let stdout = BufReader::new(child.stdout.take().ok_or(START)?);
        let mut pipe = child.stderr.take().ok_or(START)?;
        let stderr_bytes = Rc::new(Cell::new(0));
        let bytes = stderr_bytes.clone();
        let stderr = tokio::task::spawn_local(async move {
            let mut buf = [0; 8192];
            loop {
                match pipe.read(&mut buf).await {
                    Ok(0) | Err(_) => return FAILED,
                    Ok(n) => {
                        bytes.set(bytes.get() + n);
                        if bytes.get() > MAX_OUTPUT {
                            return LIMIT;
                        }
                    }
                }
            }
        });
        Ok(Self {
            process,
            stdin,
            stdout,
            stderr,
            stderr_bytes,
            _prompt: prompt,
            _slot: slot,
            model: plan.model.clone(),
            system: plan.system.clone(),
            steps: 0,
            used: Instant::now(),
        })
    }

    async fn exchange(&mut self, plan: &Plan, reused: bool) -> Result<Value> {
        let mut content = Vec::new();
        if reused {
            content.push(json!({"type":"text","text":FOLLOW_UP}));
        }
        content.extend(plan.blocks(reused).iter().map(|b| b.claude()));
        // Correction is a separate user message, not a second device step.
        for attempt in 1..=2 {
            let event = tokio::select! {
                result = turn(&mut self.stdin,&mut self.stdout,&self.stderr_bytes,content) => result?,
                result = &mut self.stderr => return Err(result.unwrap_or(FAILED)),
            };
            if let Some(reply) = result(&event)? {
                return Ok(reply);
            }
            let text = event["result"].as_str().unwrap_or_default();
            let excerpt: String = text.chars().take(200).collect();
            eprintln!(
                "event=claude_invalid_reply attempt={attempt} chars={} excerpt={excerpt:?}",
                text.chars().count()
            );
            content = vec![json!({"type":"text","text":CORRECTION})];
        }
        Err(INVALID)
    }
}

async fn turn(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    stderr: &Cell<usize>,
    content: Vec<Value>,
) -> Result<Value> {
    let mut outgoing = json!({"type":"user","message":{"role":"user","content":content}}).to_string();
    outgoing.push('\n');
    stdin.write_all(outgoing.as_bytes()).await.map_err(|_| INVALID)?;
    let mut used = 0;
    loop {
        let line = read_line(stdout, MAX_OUTPUT - used, LIMIT, FAILED).await?;
        used += line.len();
        if used + stderr.get() > MAX_OUTPUT {
            return Err(LIMIT);
        }
        let event: Value = serde_json::from_slice(&line).map_err(|_| INVALID)?;
        if event["type"] == "result" {
            return Ok(event);
        }
    }
}

/// Only an explicit upstream error may cause an account/session retry. Invalid
/// text instead gets one schema correction in the existing conversation.
fn result(event: &Value) -> Result<Option<Value>> {
    if event["is_error"] == true || event.get("subtype").is_some_and(|s| s != "success") {
        eprintln!("event=claude_error_result");
        let detail = format!("{} {}", event["result"], event["errors"]).to_ascii_lowercase();
        if ["quota", "resource_exhausted", "429", "rate limit", "rate_limit", "capacity"]
            .iter()
            .any(|m| detail.contains(m))
        {
            return Err(QUOTA);
        }
        return Err(Error(502, "Claude returned an error"));
    }
    Ok(event["result"].as_str().and_then(json_reply))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_error_results_trigger_quota_retry() {
        for marker in ["quota", "RESOURCE_EXHAUSTED", "429", "Rate Limit", "capacity", "rate_limit"] {
            assert_eq!(result(&json!({"is_error":true,"errors":[marker]})), Err(QUOTA));
        }
        assert_eq!(result(&json!({"result":r#"{"message":"quota"}"#})), Ok(Some(json!({"message":"quota"}))));
        assert_eq!(result(&json!({"result":"no object"})), Ok(None));
        assert!(result(&json!({"subtype":"error","result":"{}"})).is_err());
    }
    #[tokio::test]
    async fn inflight_slots_cannot_be_evicted_and_are_returned_on_error() {
        let pool = Claude::new(1);
        let held = pool.reserve().await.unwrap();
        assert_eq!(pool.reserve().await.unwrap_err().0, 503);
        drop(held);
        assert!(pool.reserve().await.is_ok());
    }
}
