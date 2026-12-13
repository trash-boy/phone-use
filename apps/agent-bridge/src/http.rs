//! Single-request HTTP/1.x subset used by the local gateway. No keepalive,
//! transfer encodings, duplicate headers or unbounded reads.
use crate::{
    Error, Result,
    bridge::{Bridge, Client, read_line},
    plan::closing_session,
};
use phone_use_protocol::planner::MAX_BRIDGE_BODY;
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{Semaphore, SemaphorePermit},
    time::timeout,
};

const MAX_HEADERS: usize = 16 * 1024;
const INVALID: Error = Error(400, "Invalid HTTP request");

#[derive(Debug)]
struct Request<'a> {
    _permit: Option<SemaphorePermit<'a>>,
    method: String,
    path: String,
    body: Vec<u8>,
}

async fn request<'a>(reader: &mut (impl AsyncBufRead + Unpin), slots: &'a Semaphore) -> Result<Request<'a>> {
    let mut left = MAX_HEADERS;
    let mut headers = HashSet::new();
    let mut length = None;
    let mut start = None;
    loop {
        let line =
            read_line(reader, left, Error(431, "Request headers too large"), Error(400, "Incomplete request")).await?;
        left -= line.len();
        if !line.is_ascii() {
            return Err(INVALID);
        }
        let line = std::str::from_utf8(&line).map_err(|_| INVALID)?.strip_suffix("\r\n").ok_or(INVALID)?;
        if line.is_empty() {
            break;
        }
        if start.is_none() {
            let mut words = line.split(' ');
            let method = words.next().ok_or(INVALID)?;
            let path = words.next().ok_or(INVALID)?;
            if !matches!(words.next(), Some("HTTP/1.0" | "HTTP/1.1")) || words.next().is_some() {
                return Err(INVALID);
            }
            start = Some((method.to_owned(), path.to_owned()));
            continue;
        }
        let (name, value) = line.split_once(':').ok_or(INVALID)?;
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+.^_`|~-".contains(&b)) {
            return Err(INVALID);
        }
        let name = name.to_ascii_lowercase();
        match name.as_str() {
            "transfer-encoding" | "expect" => return Err(INVALID),
            "content-length" => {
                let value = value.trim();
                if !(1..=10).contains(&value.len()) || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(INVALID);
                }
                length = Some(value.parse::<u64>().map_err(|_| INVALID)?);
            }
            _ => {}
        }
        if !headers.insert(name) {
            return Err(INVALID);
        }
    }
    let (method, path) = start.ok_or(INVALID)?;
    if method == "POST" && length.is_none() {
        return Err(Error(411, "Content-Length required"));
    }
    let length = length.unwrap_or_default();
    let plan = method == "POST" && path == "/plan";
    let limit = if plan { MAX_BRIDGE_BODY } else { MAX_HEADERS };
    if length > limit as u64 {
        return Err(Error(413, "Request body too large"));
    }
    // Bound large body buffers by backend concurrency, not by the much
    // larger connection limit. Keep health and close outside that budget.
    let permit = if plan { Some(slots.try_acquire().map_err(|_| Error(503, "Bridge is busy"))?) } else { None };
    let mut body = Vec::new();
    reader.take(length).read_to_end(&mut body).await.map_err(|_| Error(400, "Incomplete request body"))?;
    if body.len() != length as usize {
        return Err(Error(400, "Incomplete request body"));
    }
    Ok(Request { method, path, body, _permit: permit })
}

async fn dispatch(bridge: &Bridge, client: &mut Client) -> Result<Value> {
    let req = timeout(Duration::from_secs(15), request(client, &bridge.active))
        .await
        .map_err(|_| Error(408, "Request timed out"))??;
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/health") => Ok(json!({"ok":true})),
        ("POST", "/plan") => Ok(json!({"reply":bridge.plan(req.body,client).await?})),
        ("POST", "/session/close") => {
            bridge.close(&closing_session(&req.body)?).await;
            Ok(json!({"ok":true}))
        }
        _ => Err(Error(404, "Not found")),
    }
}

pub async fn handle(bridge: &Bridge, stream: UnixStream) {
    let mut client = BufReader::new(stream);
    let (status, payload) = match dispatch(bridge, &mut client).await {
        Ok(response) => (200, response),
        Err(Error(code, message)) => (code, json!({"error":message})),
    };
    let body = payload.to_string();
    let response = format!(
        "HTTP/1.1 {status} Response\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = timeout(Duration::from_secs(15), client.get_mut().write_all(response.as_bytes())).await;
}

pub async fn check(path: &Path) -> anyhow::Result<()> {
    timeout(Duration::from_secs(3), async {
        let mut client = UnixStream::connect(path).await?;
        client.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n").await?;
        let mut data = Vec::new();
        client.take((MAX_HEADERS + 1) as u64).read_to_end(&mut data).await?;
        anyhow::ensure!(data.len() <= MAX_HEADERS && data.starts_with(b"HTTP/1.1 200 "));
        let (_, body) =
            std::str::from_utf8(&data)?.split_once("\r\n\r\n").ok_or_else(|| anyhow::anyhow!("missing body"))?;
        anyhow::ensure!(serde_json::from_str::<Value>(body)? == json!({"ok":true}));
        Ok(())
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn request_framing_and_limits() {
        let slots = Semaphore::new(1);
        let oversize = format!("Content-Length: {}\r\n", MAX_BRIDGE_BODY + 1);
        for (header, status) in [
            ("", 411),
            (oversize.as_str(), 413),
            ("Content-Length: 2\r\nCONTENT-length: 2\r\n", 400),
            ("Expect: 100-continue\r\n", 400),
            ("Transfer-Encoding: chunked\r\n", 400),
            ("Content-Length: -1\r\n", 400),
            ("Content-Length: 4\r\n", 400),
            (&format!("X: {}", "x".repeat(MAX_HEADERS)), 431),
        ] {
            let s = format!("POST /plan HTTP/1.1\r\n{header}\r\n{{}}");
            assert_eq!(request(&mut s.as_bytes(), &slots).await.unwrap_err().0, status);
        }
        let mut bytes = &b"POST /plan HTTP/1.0\r\nContent-Length: 2\r\n\r\n{}more"[..];
        assert_eq!(request(&mut bytes, &slots).await.unwrap().body, b"{}");
        assert_eq!(bytes, b"more");
        let held = slots.try_acquire().unwrap();
        let mut plan = &b"POST /plan HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}"[..];
        assert_eq!(request(&mut plan, &slots).await.unwrap_err().0, 503);
        assert_eq!(plan, b"{}", "busy requests must be rejected before reading the body");
        let mut health = &b"GET /health HTTP/1.1\r\n\r\n"[..];
        assert!(request(&mut health, &slots).await.is_ok());
        drop(held);
    }
}
