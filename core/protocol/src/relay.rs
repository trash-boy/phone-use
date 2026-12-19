//! The relay's frames, between the gateway and a browser or node session: a 16-byte big-endian header — version 1,
//! kind, two zero bytes, request ID, a zero word (once a stream ID), payload length — and a JSON payload of at most
//! [`MAX_PAYLOAD`] bytes. The gateway, the native node and the browser all read and write them here.

use std::fmt;

pub const VERSION: u8 = 1;
pub const HEADER: usize = 16;
/// The gateway's cap on one frame's payload (its WebSocket takes `MAX_PAYLOAD + HEADER`)
pub const MAX_PAYLOAD: usize = 1024 * 1024;

/// device → gateway, first: the device (`{platform, serialNumber, vendorId, productId, …}`)
pub const HELLO: u8 = 1;
/// gateway → device: fatal
pub const ERROR: u8 = 7;
pub const PING: u8 = 8;
pub const PONG: u8 = 9;
/// gateway → device: `{deviceId, request, timeoutMs, lang, remainingMs?, expiresAtMs?, cancelReceipt?}`.
/// A daemon bridge advertising `taskLease` also accepts lease envelopes with `taskLease: bool`.
pub const REQUEST: u8 = 14;
/// device → gateway: `{deviceId, result}` with the request's ID
pub const RESULT: u8 = 15;
/// gateway → device: stop this request. A node reports the final outcome if `cancelReceipt` was requested.
pub const CANCEL: u8 = 16;
/// both ways: `{ready, deviceId}` from the gateway; `{deviceId, event}` from the device
pub const EVENT: u8 = 17;
/// gateway → browser: a service call's reply, with the call's ID
pub const SERVICE_REPLY: u8 = 18;
/// browser → gateway: a service call `{"service": …}`
pub const SERVICE_CALL: u8 = 19;
/// Browser → gateway: negotiated image part of a guarded observation, never a final receipt.
pub const OBSERVATION_IMAGE: u8 = 20;

/// A frame the relay refuses; the texts are the gateway's log categories
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    /// short, another version, a flag or stream word set, or a kind the relay doesn't have
    Header,
    /// the length isn't the payload's, or is over [`MAX_PAYLOAD`]
    Length,
    /// a payload of this many bytes to send, over [`MAX_PAYLOAD`]
    TooLarge(usize),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Header => f.write_str("Invalid relay header"),
            Self::Length => f.write_str("Invalid relay length"),
            Self::TooLarge(n) => write!(f, "frame payload of {n} bytes is over the relay's {MAX_PAYLOAD}"),
        }
    }
}

impl std::error::Error for FrameError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: u8,
    pub request_id: u32,
    /// JSON text
    pub payload: Vec<u8>,
}

fn known(kind: u8) -> bool {
    matches!(kind, HELLO | ERROR | PING | PONG | REQUEST..=OBSERVATION_IMAGE)
}

impl Frame {
    pub fn json(kind: u8, request_id: u32, value: &serde_json::Value) -> Self {
        Self { kind, request_id, payload: serde_json::to_vec(value).expect("JSON value serializes") }
    }

    pub fn value(&self) -> serde_json::Result<serde_json::Value> {
        serde_json::from_slice(&self.payload)
    }

    pub fn encode(&self) -> Result<Vec<u8>, FrameError> {
        if !known(self.kind) {
            return Err(FrameError::Header);
        }
        if self.payload.len() > MAX_PAYLOAD {
            return Err(FrameError::TooLarge(self.payload.len()));
        }
        let mut bytes = Vec::with_capacity(HEADER + self.payload.len());
        bytes.extend_from_slice(&[VERSION, self.kind, 0, 0]);
        bytes.extend_from_slice(&self.request_id.to_be_bytes());
        bytes.extend_from_slice(&[0; 4]);
        bytes.extend_from_slice(&(self.payload.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&self.payload);
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, FrameError> {
        if bytes.len() < HEADER || bytes[0] != VERSION || bytes[2..4] != [0; 2] || bytes[8..12] != [0; 4] {
            return Err(FrameError::Header);
        }
        if !known(bytes[1]) {
            return Err(FrameError::Header);
        }
        let word = |at: usize| u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        let len = word(12) as usize;
        if len > MAX_PAYLOAD || len != bytes.len() - HEADER {
            return Err(FrameError::Length);
        }
        Ok(Self { kind: bytes[1], request_id: word(4), payload: bytes[HEADER..].to_vec() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trips_with_the_header_layout() {
        let frame = Frame::json(RESULT, 0x0102_0304, &json!({"deviceId": "android:x", "result": {"kind": "text"}}));
        let bytes = frame.encode().unwrap();
        let len = (frame.payload.len() as u32).to_be_bytes();
        assert_eq!(&bytes[..12], &[1, 15, 0, 0, 1, 2, 3, 4, 0, 0, 0, 0]);
        assert_eq!(&bytes[12..16], &len);
        assert_eq!(&bytes[16..], br#"{"deviceId":"android:x","result":{"kind":"text"}}"#);
        assert_eq!(Frame::decode(&bytes).unwrap(), frame);
        assert_eq!(frame.value().unwrap()["deviceId"], "android:x");
        let null = Frame::json(CANCEL, 3, &serde_json::Value::Null).encode().unwrap();
        assert_eq!(&null[12..], &[0, 0, 0, 4, b'n', b'u', b'l', b'l']);
    }

    #[test]
    fn rejects_bad_headers_lengths_and_kinds() {
        let bytes = Frame::json(PING, 17, &json!(null)).encode().unwrap();
        for index in [0, 2, 3, 8, 11] {
            let mut bad = bytes.clone();
            bad[index] ^= 1;
            assert_eq!(Frame::decode(&bad), Err(FrameError::Header), "byte {index}");
        }
        let image = Frame::json(OBSERVATION_IMAGE, 17, &json!({"text":"part"}));
        assert_eq!(Frame::decode(&image.encode().unwrap()).unwrap(), image);
        for kind in [0, 2, 4, 6, 10, 13, 21, 255] {
            let mut bad = bytes.clone();
            bad[1] = kind;
            assert_eq!(Frame::decode(&bad), Err(FrameError::Header), "kind {kind}");
            assert_eq!(Frame { kind, request_id: 0, payload: vec![] }.encode(), Err(FrameError::Header));
        }
        assert_eq!(Frame::decode(&bytes[..15]), Err(FrameError::Header));
        assert_eq!(Frame::decode(&bytes[..bytes.len() - 1]), Err(FrameError::Length));
        let mut long = bytes.clone();
        long.push(b' ');
        assert_eq!(Frame::decode(&long), Err(FrameError::Length));
        assert_eq!(FrameError::Header.to_string(), "Invalid relay header");
        assert_eq!(FrameError::Length.to_string(), "Invalid relay length");
    }

    #[test]
    fn holds_payloads_to_the_cap() {
        let full = Frame { kind: RESULT, request_id: 1, payload: vec![b' '; MAX_PAYLOAD] };
        let bytes = full.encode().unwrap();
        assert_eq!(bytes.len(), HEADER + MAX_PAYLOAD);
        assert_eq!(Frame::decode(&bytes).unwrap(), full);
        let over = Frame { kind: RESULT, request_id: 1, payload: vec![b' '; MAX_PAYLOAD + 1] };
        assert_eq!(over.encode(), Err(FrameError::TooLarge(MAX_PAYLOAD + 1)));
        let mut oversize = bytes;
        oversize.push(b' ');
        oversize[12..16].copy_from_slice(&(MAX_PAYLOAD as u32 + 1).to_be_bytes());
        assert_eq!(Frame::decode(&oversize), Err(FrameError::Length));
    }
}
