use super::{Args, Budget, Client, Error, INVALID, OUTPUT, Prompt, Result, START, TIMEOUT, command, exchange};
use crate::{bridge::MAX_OUTPUT, plan::json_reply};
use phone_use_agent_runtime::ProcessGroup;
use serde_json::Value;
use std::{cell::Cell, io::ErrorKind};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

const FAILED: Error = Error(502, "Codex execution failed");

pub(super) async fn run(
    args: &Args,
    resume: Option<&str>,
    prompt: &Prompt<'_>,
    client: &mut Client,
    budget: Budget,
) -> Result<(Option<String>, Value)> {
    let mut cmd = command(args, resume);
    if let Some(model) = prompt.model {
        cmd.arg("-m").arg(model);
    }
    for image in &prompt.images {
        cmd.arg("-i").arg(image);
    }
    let text =
        if resume.is_some() { prompt.text.clone() } else { format!("{}\n\n{}", prompt.instructions, prompt.text) };
    let limit = budget.remaining()?;
    let mut proc = ProcessGroup::spawn(&mut cmd).map_err(|_| START)?;
    let child = proc.child_mut();
    let mut stdin = child.stdin.take().ok_or(START)?;
    let stdout = child.stdout.take().ok_or(START)?;
    let stderr = child.stderr.take().ok_or(START)?;
    let work = async {
        let write = async move {
            match stdin.write_all(text.as_bytes()).await {
                Ok(()) => Ok(()),
                Err(e) if matches!(e.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset) => Ok(()),
                _ => Err(FAILED),
            }
            // Dropping stdin signals end-of-prompt to the CLI.
        };
        let used = Cell::new(0);
        let (_, output, _, status) =
            tokio::try_join!(write, drain(stdout, &used, true), drain(stderr, &used, false), async {
                proc.wait().await.map_err(|_| FAILED)
            })?;
        if !status.success() {
            return Err(FAILED);
        }
        parse(&output)
    };
    let result = exchange(client, limit, TIMEOUT, work).await;
    let _ = proc.kill_and_wait().await;
    result
}

async fn drain(mut pipe: impl AsyncRead + Unpin, used: &Cell<usize>, retain: bool) -> Result<Vec<u8>> {
    let mut buf = [0; 8192];
    let mut bytes = Vec::new();
    loop {
        let n = pipe.read(&mut buf).await.map_err(|_| FAILED)?;
        if n == 0 {
            return Ok(bytes);
        }
        used.set(used.get() + n);
        if used.get() > MAX_OUTPUT {
            return Err(OUTPUT);
        }
        if retain {
            bytes.extend_from_slice(&buf[..n]);
        }
    }
}

fn parse(output: &[u8]) -> Result<(Option<String>, Value)> {
    let mut thread = None;
    let mut text = None;
    for line in output.split(|b| *b == b'\n') {
        let Ok(event) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        match event["type"].as_str() {
            Some("thread.started") => {
                if let Some(id) = event["thread_id"].as_str() {
                    // A child-provided ID will later occupy a positional argv slot.
                    if id.is_empty() || id.starts_with('-') || id.contains('\0') {
                        return Err(INVALID);
                    }
                    thread = Some(id.to_owned());
                }
            }
            Some("item.completed") if event["item"]["type"] == "agent_message" => {
                if let Some(t) = event["item"]["text"].as_str() {
                    text = Some(t.to_owned());
                }
            }
            Some("turn.failed" | "error") => return Err(INVALID),
            _ => (),
        }
    }
    Ok((thread, text.as_deref().and_then(json_reply).ok_or(INVALID)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn events_require_a_valid_message_and_no_failure() {
        let valid = br#"noise
{"type":"thread.started","thread_id":"t1"}
{"type":"item.completed","item":{"type":"agent_message","text":"done: {}"}}"#;
        assert_eq!(parse(valid).unwrap().0.as_deref(), Some("t1"));
        let failed = [&valid[..], b"\n{\"type\":\"turn.failed\"}"].concat();
        assert_eq!(parse(&failed), Err(INVALID));
    }
    #[tokio::test]
    async fn stdout_and_stderr_share_a_single_budget() {
        let used = Cell::new(MAX_OUTPUT - 2);
        assert_eq!(drain(&b"ab"[..], &used, false).await.unwrap(), Vec::<u8>::new());
        assert_eq!(drain(&b"c"[..], &used, true).await, Err(OUTPUT));
    }
}
