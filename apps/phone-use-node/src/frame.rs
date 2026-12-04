//! The relay's frames (`ictl-gateway/src/relay.rs`): a 16-byte big-endian header — version 1, kind, two zero
//! bytes, request id, stream id (0), payload length — and a JSON payload of at most [`MAX_PAYLOAD`] bytes

use anyhow::{Result, bail};
use serde_json::Value;

pub const VERSION: u8 = 1;
pub const MAX_PAYLOAD: usize = 1024 * 1024;

/// node → gateway, first: the device
pub const DEVICE_HELLO: u8 = 1;
/// gateway → node: fatal
pub const ERROR: u8 = 7;
pub const PING: u8 = 8;
pub const PONG: u8 = 9;
/// gateway → node: `{deviceId, request, timeoutMs, lang}`
pub const REQUEST: u8 = 14;
/// node → gateway: `{deviceId, result}` with the request's id
pub const RESULT: u8 = 15;
/// gateway → node: give up the request with this id, no result
pub const CANCEL: u8 = 16;
/// both ways: `{ready, deviceId}` from the gateway; `{deviceId, event}` from the node
pub const DEVICE_EVENT: u8 = 17;

#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub kind: u8,
    pub request_id: u32,
    pub payload: Value,
}

impl Frame {
    pub fn new(kind: u8, request_id: u32, payload: Value) -> Self {
        Self { kind, request_id, payload }
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let payload = serde_json::to_vec(&self.payload)?;
        if payload.len() > MAX_PAYLOAD {
            bail!("frame payload of {} bytes is over the relay's {MAX_PAYLOAD}", payload.len());
        }
        let mut out = Vec::with_capacity(16 + payload.len());
        out.extend_from_slice(&[VERSION, self.kind, 0, 0]);
        out.extend_from_slice(&self.request_id.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(&payload);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 16 || bytes[0] != VERSION || bytes[2..4] != [0, 0] {
            bail!("invalid relay frame");
        }
        let word = |at: usize| u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        let len = word(12) as usize;
        if len != bytes.len() - 16 || len > MAX_PAYLOAD {
            bail!("relay frame length {len} doesn't match its {} bytes", bytes.len() - 16);
        }
        let payload = if len == 0 { Value::Null } else { serde_json::from_slice(&bytes[16..])? };
        Ok(Self { kind: bytes[1], request_id: word(4), payload })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trips_and_rejects_bad_headers() {
        let f = Frame::new(RESULT, 7, json!({"deviceId": "android:x", "result": {"kind": "text", "text": "ok"}}));
        let bytes = f.encode().unwrap();
        assert_eq!(&bytes[..8], &[1, 15, 0, 0, 0, 0, 0, 7]);
        assert_eq!(Frame::decode(&bytes).unwrap(), f);
        let mut bad = bytes.clone();
        bad[0] = 2;
        assert!(Frame::decode(&bad).is_err());
        assert!(Frame::decode(&bytes[..bytes.len() - 1]).is_err());
        let empty = Frame::new(CANCEL, 3, Value::Null).encode().unwrap();
        assert_eq!(Frame::decode(&empty).unwrap().payload, Value::Null);
    }
}
