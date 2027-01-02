//! Pure-Rust OpenHarmony / HarmonyOS NEXT HDC over USB and TCP.
//!
//! Wire format mirrors OpenHarmony `developtools_hdc` (Apache-2.0):
//! - `USBHead` (11 bytes): `b"UB"` + `option: u8` + `session_id: u32 BE` + `data_size: u32 BE`
//! - `PayloadHead` (11 bytes): `b"HW"` + `reserve: [0, 0]` + `ver: 1` + `head_size: u16 BE` + `data_size: u32 BE`
//! - Protobuf-wire `PayloadProtect` + command payload (`SessionHandShake`, `CMD_UNITY_EXECUTE`, etc.)
//! - RSA-3072 authentication supporting both HarmonyOS NEXT (`RSA_3072_SHA512` PSS) and legacy (`RSA_ENCRYPT`).
//!
//! No I/O here: key persistence and USB transfers belong to the caller.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use rsa::{
    BigUint, RsaPrivateKey, RsaPublicKey,
    pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey, LineEnding},
    pss::SigningKey,
    rand_core::OsRng,
    sha2::Sha512,
    signature::{RandomizedSigner, SignatureEncoding},
    traits::{PrivateKeyParts, PublicKeyParts},
};
use std::collections::{HashMap, VecDeque};

pub const USB_PACKET_FLAG: [u8; 2] = *b"UB";
pub const PACKET_FLAG: [u8; 2] = *b"HW";
pub const VER_PROTOCOL: u8 = 0x01;
pub const PAYLOAD_VCODE: u8 = 0x09;
pub const USB_HEAD_SIZE: usize = 11;
pub const PAYLOAD_HEAD_SIZE: usize = 11;
pub const MAX_SIZE_IOBUF: usize = 61_440;
pub const MAX_HDC_PAYLOAD: usize = 16 * 1024 * 1024;

pub const USB_OPTION_HEADER: u8 = 1;
pub const USB_OPTION_RESET: u8 = 2;

pub const HANDSHAKE_MESSAGE: &str = "OHOS HDC";
pub const HANDSHAKE_FAILED: &str = "HANDSHAKE FAILED";
pub const HDC_HOST_VERSION: &str = "Ver: 3.0.0e";
pub const RSA_KEY_BITS: usize = 3072;

// AuthType values (src/common/session.h)
pub const AUTH_NONE: u8 = 0;
pub const AUTH_TOKEN: u8 = 1;
pub const AUTH_SIGNATURE: u8 = 2;
pub const AUTH_PUBLICKEY: u8 = 3;
pub const AUTH_OK: u8 = 4;
pub const AUTH_FAIL: u8 = 5;

// HdcCommand values (src/common/define_enum.h)
pub const CMD_KERNEL_HANDSHAKE: u32 = 1;
pub const CMD_KERNEL_CHANNEL_CLOSE: u32 = 2;
pub const CMD_KERNEL_ECHO: u32 = 9;
pub const CMD_KERNEL_ECHO_RAW: u32 = 10;
pub const CMD_KERNEL_ENABLE_KEEPALIVE: u32 = 11;
pub const CMD_HEARTBEAT_MSG: u32 = 19;
pub const CMD_UNITY_EXECUTE: u32 = 1001;
pub const CMD_UNITY_RUNMODE: u32 = 1004;

// TLV constants (src/common/base.h)
const TLV_TAG_LEN: usize = 16;
const TLV_VAL_LEN: usize = 16;
const TLV_VAL_MAXLEN: usize = 1024;
const TLV_MIN_LEN: usize = TLV_TAG_LEN + TLV_VAL_LEN;

pub const TAG_DEVNAME: &str = "devname";
pub const TAG_EMGMSG: &str = "emgmsg";
pub const TAG_DAEMON_AUTHSTATUS: &str = "daemonauthstatus";
pub const TAG_AUTH_TYPE: &str = "authtype";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthVerifyType {
    RsaEncrypt,
    Rsa3072Sha512,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionHandShake {
    pub banner: String,
    pub auth_type: u8,
    pub session_id: u32,
    pub connect_key: String,
    pub buf: String,
    pub version: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PayloadProtect {
    pub channel_id: u32,
    pub command_flag: u32,
    pub check_sum: u8,
    pub v_code: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HdcMessage {
    pub channel_id: u32,
    pub command: u32,
    pub payload: Vec<u8>,
}

// ---------- Minimal protobuf wire encoder / decoder ----------

fn encode_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut byte = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

fn decode_varint(input: &[u8], pos: &mut usize) -> Result<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    loop {
        if *pos >= input.len() || shift >= 64 {
            bail!("truncated or invalid protobuf varint");
        }
        let b = input[*pos];
        *pos += 1;
        val |= ((b & 0x7f) as u64) << shift;
        if (b & 0x80) == 0 {
            return Ok(val);
        }
        shift += 7;
    }
}

fn encode_varint_field(out: &mut Vec<u8>, field_num: u32, value: u64) {
    if value == 0 {
        return;
    }
    encode_varint(out, (field_num as u64) << 3);
    encode_varint(out, value);
}

fn encode_bytes_field(out: &mut Vec<u8>, field_num: u32, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    encode_varint(out, ((field_num as u64) << 3) | 2);
    encode_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn skip_wire_field(input: &[u8], pos: &mut usize, wire_type: u64) -> Result<()> {
    match wire_type {
        0 => {
            decode_varint(input, pos)?;
        }
        1 => {
            if *pos + 8 > input.len() {
                bail!("truncated fixed64");
            }
            *pos += 8;
        }
        2 => {
            let len = decode_varint(input, pos)? as usize;
            if len > input.len() - *pos {
                bail!("truncated length-delimited field");
            }
            *pos += len;
        }
        5 => {
            if *pos + 4 > input.len() {
                bail!("truncated fixed32");
            }
            *pos += 4;
        }
        other => bail!("unsupported protobuf wire type {other}"),
    }
    Ok(())
}

impl PayloadProtect {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(24);
        encode_varint_field(&mut out, 1, self.channel_id as u64);
        encode_varint_field(&mut out, 2, self.command_flag as u64);
        encode_varint_field(&mut out, 3, self.check_sum as u64);
        encode_varint_field(&mut out, 4, self.v_code as u64);
        out
    }

    pub fn decode(input: &[u8]) -> Result<Self> {
        let mut res = Self::default();
        let mut pos = 0;
        while pos < input.len() {
            let tag = decode_varint(input, &mut pos)?;
            let field = (tag >> 3) as u32;
            let wire = tag & 0x7;
            match (field, wire) {
                (1, 0) => res.channel_id = decode_varint(input, &mut pos)? as u32,
                (2, 0) => res.command_flag = decode_varint(input, &mut pos)? as u32,
                (3, 0) => res.check_sum = decode_varint(input, &mut pos)? as u8,
                (4, 0) => res.v_code = decode_varint(input, &mut pos)? as u8,
                _ => skip_wire_field(input, &mut pos, wire)?,
            }
        }
        Ok(res)
    }
}

impl SessionHandShake {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.buf.len());
        encode_bytes_field(&mut out, 1, self.banner.as_bytes());
        encode_varint_field(&mut out, 2, self.auth_type as u64);
        encode_varint_field(&mut out, 3, self.session_id as u64);
        encode_bytes_field(&mut out, 4, self.connect_key.as_bytes());
        encode_bytes_field(&mut out, 5, self.buf.as_bytes());
        encode_bytes_field(&mut out, 6, self.version.as_bytes());
        out
    }

    pub fn decode(input: &[u8]) -> Result<Self> {
        let mut res = Self::default();
        let mut pos = 0;
        while pos < input.len() {
            let tag = decode_varint(input, &mut pos)?;
            let field = (tag >> 3) as u32;
            let wire = tag & 0x7;
            match (field, wire) {
                (1, 2) => {
                    let len = decode_varint(input, &mut pos)? as usize;
                    let end =
                        pos.checked_add(len).filter(|&e| e <= input.len()).ok_or_else(|| anyhow!("bad banner"))?;
                    res.banner = String::from_utf8_lossy(&input[pos..end]).into_owned();
                    pos = end;
                }
                (2, 0) => res.auth_type = decode_varint(input, &mut pos)? as u8,
                (3, 0) => res.session_id = decode_varint(input, &mut pos)? as u32,
                (4, 2) => {
                    let len = decode_varint(input, &mut pos)? as usize;
                    let end = pos.checked_add(len).filter(|&e| e <= input.len()).ok_or_else(|| anyhow!("bad key"))?;
                    res.connect_key = String::from_utf8_lossy(&input[pos..end]).into_owned();
                    pos = end;
                }
                (5, 2) => {
                    let len = decode_varint(input, &mut pos)? as usize;
                    let end = pos.checked_add(len).filter(|&e| e <= input.len()).ok_or_else(|| anyhow!("bad buf"))?;
                    res.buf = String::from_utf8_lossy(&input[pos..end]).into_owned();
                    pos = end;
                }
                (6, 2) => {
                    let len = decode_varint(input, &mut pos)? as usize;
                    let end = pos.checked_add(len).filter(|&e| e <= input.len()).ok_or_else(|| anyhow!("bad ver"))?;
                    res.version = String::from_utf8_lossy(&input[pos..end]).into_owned();
                    pos = end;
                }
                _ => skip_wire_field(input, &mut pos, wire)?,
            }
        }
        Ok(res)
    }
}

/// Parse OpenHarmony's 16-byte-tag + 16-byte-decimal-len ASCII TLV map.
pub fn parse_tlv(tlv: &str) -> Option<HashMap<String, String>> {
    if tlv.len() < TLV_MIN_LEN {
        return None;
    }
    let mut map = HashMap::new();
    let mut cur = 0usize;
    while cur < tlv.len() {
        let tag_end = cur.checked_add(TLV_TAG_LEN)?;
        let len_end = tag_end.checked_add(TLV_VAL_LEN)?;
        let tag = tlv.get(cur..tag_end)?.trim();
        let vlen: usize = tlv.get(tag_end..len_end)?.trim().parse().ok()?;
        if vlen > TLV_VAL_MAXLEN {
            return None;
        }
        let val_end = len_end.checked_add(vlen)?;
        let val = tlv.get(len_end..val_end)?.trim();
        map.insert(tag.to_owned(), val.to_owned());
        cur = val_end;
    }
    Some(map)
}

// ---------- USB + Payload framing ----------

pub fn encode_usb_head(session_id: u32, option: u8, data_size: u32) -> [u8; USB_HEAD_SIZE] {
    let mut out = [0u8; USB_HEAD_SIZE];
    out[0..2].copy_from_slice(&USB_PACKET_FLAG);
    out[2] = option;
    out[3..7].copy_from_slice(&session_id.to_be_bytes());
    out[7..11].copy_from_slice(&data_size.to_be_bytes());
    out
}

pub fn decode_usb_head(bytes: &[u8]) -> Option<(u8, u32, u32)> {
    if bytes.len() < USB_HEAD_SIZE || bytes[0..2] != USB_PACKET_FLAG {
        return None;
    }
    let option = bytes[2];
    let session_id = u32::from_be_bytes(bytes[3..7].try_into().ok()?);
    let data_size = u32::from_be_bytes(bytes[7..11].try_into().ok()?);
    Some((option, session_id, data_size))
}

/// Encode an HDC message into the sequence of raw USB bulk-OUT transfers.
/// Each returned `Vec<u8>` is sent as one `transferOut` so USB packet boundaries
/// match `HdcUSBBase::SendUSBBlock` (including dummy header when divisible by maxPacketSize).
pub fn encode_usb_message(
    session_id: u32,
    channel_id: u32,
    command: u32,
    payload: &[u8],
    max_packet_size: usize,
) -> Vec<Vec<u8>> {
    let frame = encode_tcp_message(channel_id, command, payload);

    let mps = max_packet_size.max(64);
    let mut transfers = Vec::new();
    for chunk in frame.chunks(MAX_SIZE_IOBUF) {
        transfers.push(encode_usb_head(session_id, USB_OPTION_HEADER, chunk.len() as u32).to_vec());
        transfers.push(chunk.to_vec());
        if chunk.len() % mps == 0 {
            transfers.push(encode_usb_head(session_id, 0, 0).to_vec());
        }
    }
    transfers
}

/// One self-delimiting frame without a USB envelope.
pub fn encode_tcp_message(channel_id: u32, command: u32, payload: &[u8]) -> Vec<u8> {
    let protect = PayloadProtect { channel_id, command_flag: command, check_sum: 0, v_code: PAYLOAD_VCODE }.encode();
    let mut frame = Vec::with_capacity(PAYLOAD_HEAD_SIZE + protect.len() + payload.len());
    frame.extend_from_slice(&PACKET_FLAG);
    frame.extend_from_slice(&[0u8, 0u8]);
    frame.push(VER_PROTOCOL);
    frame.extend_from_slice(&(protect.len() as u16).to_be_bytes());
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(&protect);
    frame.extend_from_slice(payload);
    frame
}

/// Incremental reassembler from arbitrary WebUSB bulk-IN chunks to complete `HdcMessage`s.
#[derive(Default)]
pub struct UsbStreamDecoder {
    /// The session whose packets this host reads (`None`: any): another session's — a previous page's, still
    /// draining from the phone — are skipped, so their bytes don't splice into this one's messages
    session: Option<u32>,
    /// The packet being read belongs to another session: its bytes are dropped
    skipping: bool,
    usb_remaining: usize,
    usb_head_buf: Vec<u8>,
    pub(crate) payloads: TcpStreamDecoder,
}

impl UsbStreamDecoder {
    /// A decoder reading only `session`'s packets
    pub fn for_session(session: u32) -> Self {
        Self { session: Some(session), ..Self::default() }
    }

    pub fn push(&mut self, mut chunk: &[u8]) -> Result<()> {
        while !chunk.is_empty() {
            if self.usb_remaining > 0 {
                let take = chunk.len().min(self.usb_remaining);
                if !self.skipping {
                    self.payloads.push(&chunk[..take])?;
                }
                self.usb_remaining -= take;
                chunk = &chunk[take..];
                continue;
            }
            // Accumulate an 11-byte USBHead.
            let need = USB_HEAD_SIZE - self.usb_head_buf.len();
            let take = chunk.len().min(need);
            self.usb_head_buf.extend_from_slice(&chunk[..take]);
            chunk = &chunk[take..];
            if self.usb_head_buf.len() < USB_HEAD_SIZE {
                break;
            }
            if let Some((option, sid, data_size)) = decode_usb_head(&self.usb_head_buf) {
                self.usb_head_buf.clear();
                let size = data_size as usize;
                if size > MAX_HDC_PAYLOAD {
                    bail!("HDC USB packet too large: {size}");
                }
                self.skipping = self.session.is_some_and(|ours| ours != sid);
                if self.skipping {
                    self.usb_remaining = size;
                    continue;
                }
                if (option & USB_OPTION_RESET) != 0 {
                    self.payloads.payload_buf.clear();
                    self.usb_remaining = 0;
                    continue;
                }
                if size == 0 {
                    // Dummy packet to prevent ZLP; ignore.
                    continue;
                }
                self.usb_remaining = size;
            } else {
                // Resynchronize by scanning for next `b"UB"` marker (e.g. stale USB residue after reset).
                if let Some(pos) = self.usb_head_buf[1..].windows(2).position(|w| w == USB_PACKET_FLAG) {
                    self.usb_head_buf.drain(..pos + 1);
                } else {
                    let keep_last = self.usb_head_buf.last().copied() == Some(USB_PACKET_FLAG[0]);
                    self.usb_head_buf.clear();
                    if keep_last {
                        self.usb_head_buf.push(USB_PACKET_FLAG[0]);
                    }
                }
            }
        }
        Ok(())
    }

    pub fn pop(&mut self) -> Option<HdcMessage> {
        self.payloads.pop()
    }
}

/// Payload stream common to TCP and reassembled USB transfers.
#[derive(Default)]
pub struct TcpStreamDecoder {
    payload_buf: Vec<u8>,
    ready: VecDeque<HdcMessage>,
}

impl TcpStreamDecoder {
    pub fn push(&mut self, bytes: &[u8]) -> Result<()> {
        self.payload_buf.extend_from_slice(bytes);
        self.drain_payloads()
    }

    fn drain_payloads(&mut self) -> Result<()> {
        loop {
            if self.payload_buf.len() < PAYLOAD_HEAD_SIZE {
                break;
            }
            if self.payload_buf[0..2] != PACKET_FLAG {
                bail!("invalid HDC PayloadHead flag: {:02x?}", &self.payload_buf[0..2]);
            }
            let head_size = u16::from_be_bytes([self.payload_buf[5], self.payload_buf[6]]) as usize;
            let data_size = u32::from_be_bytes([
                self.payload_buf[7],
                self.payload_buf[8],
                self.payload_buf[9],
                self.payload_buf[10],
            ]) as usize;
            let total = PAYLOAD_HEAD_SIZE
                .checked_add(head_size)
                .and_then(|v| v.checked_add(data_size))
                .ok_or_else(|| anyhow!("HDC payload length overflow"))?;
            if data_size > MAX_HDC_PAYLOAD || head_size > 1024 {
                bail!("HDC payload exceeds maximum allowed size: {total}");
            }
            if self.payload_buf.len() < total {
                break;
            }
            let protect = PayloadProtect::decode(&self.payload_buf[PAYLOAD_HEAD_SIZE..PAYLOAD_HEAD_SIZE + head_size])?;
            let payload = self.payload_buf[PAYLOAD_HEAD_SIZE + head_size..total].to_vec();
            self.payload_buf.drain(..total);
            self.ready.push_back(HdcMessage { channel_id: protect.channel_id, command: protect.command_flag, payload });
        }
        Ok(())
    }

    pub fn pop(&mut self) -> Option<HdcMessage> {
        self.ready.pop_front()
    }
}

// ---------- RSA-3072 identity & signing ----------

#[derive(Clone)]
pub struct HdcKeypair {
    private: RsaPrivateKey,
}

impl HdcKeypair {
    /// Generate a fresh key (RSA-3072 for real use; tests may pass fewer bits). Slow: seconds in a debug build and in
    /// the browser, where callers should generate with WebCrypto and import the PKCS#8 instead.
    pub fn generate(bits: usize) -> Result<Self> {
        let private = RsaPrivateKey::new(&mut OsRng, bits).context("generate HDC RSA key")?;
        Ok(Self { private })
    }

    /// Load a persisted key from PKCS#8 PEM (`-----BEGIN PRIVATE KEY-----`).
    pub fn from_pkcs8_pem(pem: &str) -> Result<Self> {
        Ok(Self { private: RsaPrivateKey::from_pkcs8_pem(pem).context("decode HDC private key PEM")? })
    }

    /// Load a key from PKCS#8 DER (what WebCrypto `exportKey("pkcs8")` produces).
    pub fn from_pkcs8_der(der: &[u8]) -> Result<Self> {
        Ok(Self { private: RsaPrivateKey::from_pkcs8_der(der).context("decode HDC private key DER")? })
    }

    /// PKCS#8 PEM for persisting the key (the caller decides where: a file, IndexedDB, localStorage).
    pub fn to_pkcs8_pem(&self) -> Result<String> {
        Ok(self.private.to_pkcs8_pem(LineEnding::LF).context("encode HDC private key")?.to_string())
    }

    pub fn public_key_pem(&self) -> Result<String> {
        let pubkey = RsaPublicKey::from(&self.private);
        pubkey.to_public_key_pem(LineEnding::LF).context("encode HDC public key PEM")
    }

    pub fn sign_base64(&self, challenge: &[u8], verify_type: AuthVerifyType) -> Result<String> {
        let sig_bytes = match verify_type {
            AuthVerifyType::Rsa3072Sha512 => {
                // Matches OpenHarmony auth.cpp RsaSign: RSA_PKCS1_PSS_PADDING + RSA_PSS_SALTLEN_DIGEST + SHA512.
                let signing_key = SigningKey::<Sha512>::new(self.private.clone());
                let mut rng = OsRng;
                signing_key.sign_with_rng(&mut rng, challenge).to_vec()
            }
            AuthVerifyType::RsaEncrypt => {
                // Matches OpenHarmony auth.cpp RsaEncrypt: RSA_private_encrypt(..., RSA_PKCS1_PADDING).
                raw_pkcs1_private_encrypt(&self.private, challenge)?
            }
        };
        Ok(base64::engine::general_purpose::STANDARD.encode(sig_bytes))
    }
}

/// Raw PKCS#1 v1.5 type-1 padding + private exponentiation (`m^d mod n`),
/// matching OpenSSL `RSA_private_encrypt(..., RSA_PKCS1_PADDING)` for legacy HDC daemons.
fn raw_pkcs1_private_encrypt(key: &RsaPrivateKey, data: &[u8]) -> Result<Vec<u8>> {
    let k = key.size();
    if data.len() + 11 > k {
        bail!("challenge too long for RSA PKCS1 private encrypt");
    }
    let ps_len = k - data.len() - 3;
    let mut em = Vec::with_capacity(k);
    em.push(0x00);
    em.push(0x01);
    em.resize(2 + ps_len, 0xff);
    em.push(0x00);
    em.extend_from_slice(data);
    let m = BigUint::from_bytes_be(&em);
    let c = m.modpow(key.d(), key.n());
    let raw = c.to_bytes_be();
    if raw.len() >= k {
        return Ok(raw);
    }
    let mut padded = vec![0u8; k - raw.len()];
    padded.extend_from_slice(&raw);
    Ok(padded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::{pss::VerifyingKey, signature::Verifier};

    #[test]
    fn handshake_and_protect_protobuf_roundtrip() {
        let hs = SessionHandShake {
            banner: HANDSHAKE_MESSAGE.into(),
            auth_type: AUTH_PUBLICKEY,
            session_id: 0x1234_5678,
            connect_key: "HARMONY001".into(),
            buf: "host\x0C-----BEGIN PUBLIC KEY-----".into(),
            version: HDC_HOST_VERSION.into(),
        };
        let encoded = hs.encode();
        assert_eq!(SessionHandShake::decode(&encoded).unwrap(), hs);

        let protect =
            PayloadProtect { channel_id: 42, command_flag: CMD_UNITY_EXECUTE, check_sum: 0, v_code: PAYLOAD_VCODE };
        assert_eq!(PayloadProtect::decode(&protect.encode()).unwrap(), protect);
    }

    #[test]
    fn usb_stream_decoder_handles_fragmentation_dummy_packets_and_multi_block_payload() {
        let big_payload: Vec<u8> = (0..(MAX_SIZE_IOBUF + 1024)).map(|i| (i % 251) as u8).collect();
        let transfers = encode_usb_message(77, 9, CMD_KERNEL_ECHO_RAW, &big_payload, 512);
        // Flatten and feed in weird 13-byte fragments with leading garbage before first UB.
        let mut wire = vec![0x00, 0x99, 0x55];
        for t in transfers {
            wire.extend_from_slice(&t);
        }
        // Also append a second small message.
        for t in encode_usb_message(77, 9, CMD_KERNEL_CHANNEL_CLOSE, &[0], 512) {
            wire.extend_from_slice(&t);
        }

        let mut dec = UsbStreamDecoder::default();
        for piece in wire.chunks(13) {
            dec.push(piece).unwrap();
        }
        let m1 = dec.pop().expect("first message");
        assert_eq!((m1.channel_id, m1.command, m1.payload), (9, CMD_KERNEL_ECHO_RAW, big_payload));
        let m2 = dec.pop().expect("second message");
        assert_eq!((m2.channel_id, m2.command, m2.payload), (9, CMD_KERNEL_CHANNEL_CLOSE, vec![0]));
        assert!(dec.pop().is_none());
    }

    #[test]
    fn usb_decoder_skips_other_sessions_packets() {
        let mut wire = Vec::new();
        // a previous session's output, cut off mid-message, then ours
        let stale = encode_usb_message(5, 3, CMD_KERNEL_ECHO_RAW, &[7; 900], 512);
        for t in &stale[..2] {
            wire.extend_from_slice(t);
        }
        for t in encode_usb_message(42, 9, CMD_KERNEL_CHANNEL_CLOSE, &[1], 512) {
            wire.extend_from_slice(&t);
        }
        for t in stale[2..].iter() {
            wire.extend_from_slice(t);
        }
        let mut dec = UsbStreamDecoder::for_session(42);
        for piece in wire.chunks(17) {
            dec.push(piece).unwrap();
        }
        let m = dec.pop().expect("our message");
        assert_eq!((m.channel_id, m.command, m.payload), (9, CMD_KERNEL_CHANNEL_CLOSE, vec![1]));
        assert!(dec.pop().is_none());
    }

    #[test]
    fn tlv_parser_decodes_openharmony_auth_and_devname_tags() {
        let tlv = format!("{:<16}{:<16}1{:<16}{:<16}Mate70Pro", TAG_AUTH_TYPE, "1", TAG_DEVNAME, "9");
        let parsed = parse_tlv(&tlv).expect("valid tlv");
        assert_eq!(parsed.get(TAG_AUTH_TYPE).map(String::as_str), Some("1"));
        assert_eq!(parsed.get(TAG_DEVNAME).map(String::as_str), Some("Mate70Pro"));
    }

    #[test]
    fn rsa_pss_sha512_signature_verifies_with_spki_public_key() {
        let kp = HdcKeypair::generate(2048).unwrap();
        let pem = kp.public_key_pem().unwrap();
        assert!(pem.starts_with("-----BEGIN PUBLIC KEY-----"));
        let challenge = b"0123456789abcdef0123456789abcdef";
        let sig_b64 = kp.sign_base64(challenge, AuthVerifyType::Rsa3072Sha512).unwrap();
        let sig_bytes = base64::engine::general_purpose::STANDARD.decode(&sig_b64).unwrap();

        let pubkey = <RsaPublicKey as rsa::pkcs8::DecodePublicKey>::from_public_key_pem(&pem).unwrap();
        let verifying_key = VerifyingKey::<Sha512>::new(pubkey);
        let sig = rsa::pss::Signature::try_from(sig_bytes.as_slice()).unwrap();
        verifying_key.verify(challenge, &sig).expect("PSS-SHA512 signature must verify");
    }
}
