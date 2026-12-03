//! Session WebSocket framing: a 16-byte header (version, kind, request ID, stream ID,
//! length) followed by a JSON payload. Kinds: 1 hello, 7 error, 8/9 ping/pong,
//! 14-16 executor calls, 17 device events, 18/19 browser service calls.
use anyhow::{Result, bail};
use serde_json::Value;

pub const MAX_PAYLOAD: usize = 1024 * 1024;

#[derive(Debug)]
pub struct Frame {
    pub kind: u8,
    pub request_id: u32,
    pub stream_id: u32,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn json(kind: u8, request_id: u32, stream_id: u32, value: &Value) -> Self {
        Self { kind, request_id, stream_id, payload: serde_json::to_vec(value).expect("JSON value serializes") }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = vec![0; 16];
        bytes[0] = 1;
        bytes[1] = self.kind;
        bytes[4..8].copy_from_slice(&self.request_id.to_be_bytes());
        bytes[8..12].copy_from_slice(&self.stream_id.to_be_bytes());
        bytes[12..16].copy_from_slice(&(self.payload.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&self.payload);
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 16 || bytes[0] != 1 || bytes[2] != 0 || bytes[3] != 0 {
            bail!("Invalid relay header");
        }
        let read = |start| u32::from_be_bytes(bytes[start..start + 4].try_into().expect("header bounded"));
        let size = read(12) as usize;
        if size > MAX_PAYLOAD || bytes.len() != size + 16 {
            bail!("Invalid relay length");
        }
        Ok(Self { kind: bytes[1], request_id: read(4), stream_id: read(8), payload: bytes[16..].to_vec() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn binary_frames_reject_flags_lengths_and_versions() {
        let frame = Frame::json(2, 17, 19, &json!({"port":8100}));
        let bytes = frame.encode();
        let decoded = Frame::decode(&bytes).unwrap();
        assert_eq!(decoded.request_id, 17);
        assert_eq!(decoded.stream_id, 19);
        assert_eq!(&bytes[4..8], &17u32.to_be_bytes());
        for index in [0, 2, 3, 15] {
            let mut bad = bytes.clone();
            bad[index] ^= 1;
            assert!(Frame::decode(&bad).is_err());
        }
        assert!(Frame::decode(&bytes[..15]).is_err());
    }
}
