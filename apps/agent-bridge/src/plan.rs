use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::{Error, Result};

pub const FOLLOW_UP: &str = "Next step of the same phone task. You still have no tools; the controller executes the phone_* action you choose. Follow the rules from the first message of this conversation and reply with exactly one JSON object and nothing else.";

pub struct Plan {
    pub model: String,
    pub system: String,
    pub session: Option<String>,
    pub content: Vec<Block>,
    follow_up: Option<Vec<Block>>,
    deadline_ms: Option<u64>,
}

#[derive(Debug)]
pub enum Block {
    Text(String),
    Image { media: String, suffix: &'static str, encoded: String, data: Vec<u8> },
}

impl Block {
    pub fn claude(&self) -> Value {
        match self {
            Self::Text(text) => json!({"type":"text", "text":text}),
            Self::Image { media, encoded, .. } => json!({"type":"image", "source":{
                "type":"base64", "media_type":media, "data":encoded
            }}),
        }
    }

    fn parse(block: &Value) -> Result<Self> {
        if !block.is_object() {
            return Err(Error(400, "Invalid content block"));
        }
        match block["type"].as_str() {
            Some("text") if block["text"].is_string() => Ok(Self::Text(block["text"].as_str().unwrap().into())),
            Some("image_url") => {
                let invalid = Error(400, "Expected a supported base64 image data URL");
                let (media, encoded) = block["image_url"]["url"]
                    .as_str()
                    .and_then(|s| s.strip_prefix("data:"))
                    .and_then(|s| s.split_once(";base64,"))
                    .ok_or(invalid)?;
                let suffix = match media {
                    "image/png" => "png",
                    "image/jpeg" => "jpg",
                    "image/gif" => "gif",
                    "image/webp" => "webp",
                    _ => return Err(invalid),
                };
                let data = STANDARD.decode(encoded).map_err(|_| Error(400, "Invalid base64 image"))?;
                if data.is_empty() {
                    return Err(Error(400, "Empty image"));
                }
                Ok(Self::Image { media: media.into(), suffix, encoded: encoded.into(), data })
            }
            _ => Err(Error(400, "Unsupported content block")),
        }
    }
}

fn blocks(content: &Value) -> Result<Vec<Block>> {
    content
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or(Error(400, "Expected nonempty content"))?
        .iter()
        .map(Block::parse)
        .collect()
}

pub fn valid_model(s: &str, max: usize) -> bool {
    s.len() <= max
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b))
}

fn session(value: &Value) -> Result<String> {
    value
        .as_str()
        .filter(|s| {
            (1..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
        })
        .map(str::to_owned)
        .ok_or(Error(400, "Invalid session"))
}

fn parse(body: &[u8]) -> Result<Value> {
    serde_json::from_slice(body).map_err(|_| Error(400, "Invalid JSON request"))
}

pub fn closing_session(body: &[u8]) -> Result<String> {
    session(&parse(body)?["session"])
}

impl Plan {
    pub fn parse(body: &[u8]) -> Result<Self> {
        let p = parse(body)?;
        if !p.is_object() {
            return Err(Error(400, "Expected a plan object"));
        }
        let model = p["model"].as_str().filter(|s| valid_model(s, 200)).ok_or(Error(400, "Invalid model"))?;
        let system = p["system"].as_str().filter(|s| !s.contains('\0')).ok_or(Error(400, "Invalid system prompt"))?;
        let content = blocks(&p["content"])?;
        let deadline_ms = match &p["deadlineMs"] {
            Value::Null => None,
            v => Some(v.as_u64().ok_or(Error(400, "Invalid deadlineMs"))?),
        };
        Ok(Self {
            model: model.into(),
            system: system.into(),
            content,
            deadline_ms,
            follow_up: (!p["followUp"].is_null()).then(|| blocks(&p["followUp"])).transpose()?,
            session: (!p["session"].is_null()).then(|| session(&p["session"])).transpose()?,
        })
    }

    pub fn blocks(&self, resumed: bool) -> &[Block] {
        if resumed && let Some(delta) = &self.follow_up { delta } else { &self.content }
    }

    pub fn budget(&self, timeout: Duration) -> Result<Budget> {
        Budget::new(timeout, self.deadline_ms)
    }
}

/// With no gateway deadline, each attempt gets the configured timeout. Otherwise
/// all waits and retries share one monotonic deadline, reserving 2s for delivery.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    timeout: Duration,
    deadline: Option<Instant>,
}

impl Budget {
    const EXPIRED: Error = Error(504, "Planning deadline exceeded");

    fn new(timeout: Duration, ms: Option<u64>) -> Result<Self> {
        let deadline = if let Some(ms) = ms {
            let left = timeout.min(Duration::from_millis(ms.saturating_sub(2000)));
            if left < Duration::from_secs(1) {
                return Err(Self::EXPIRED);
            }
            Some(Instant::now() + left)
        } else {
            None
        };
        Ok(Self { timeout, deadline })
    }

    pub fn remaining(self) -> Result<Duration> {
        let remaining = self.deadline.map_or(self.timeout, |d| d.saturating_duration_since(Instant::now()));
        if remaining.is_zero() { Err(Self::EXPIRED) } else { Ok(remaining) }
    }

    pub fn fallback(self) -> bool {
        self.deadline.is_none_or(|d| d.saturating_duration_since(Instant::now()) >= Duration::from_secs(20))
    }
}

/// Accept a single object or the first object in a prose reply. A JSON array
/// containing an object is still an array and must not be promoted to an action.
pub fn json_reply(text: &str) -> Option<Value> {
    let text = text.trim();
    let text = text
        .strip_prefix("```")
        .and_then(|s| s.strip_suffix("\n```"))
        .and_then(|s| s.split_once('\n'))
        .filter(|(tag, _)| matches!(tag.trim(), "" | "json"))
        .map_or(text, |(_, body)| body);
    let value = match serde_json::from_str::<Value>(text) {
        Ok(value) => value,
        Err(_) => serde_json::Deserializer::from_str(&text[text.find('{')?..]).into_iter::<Value>().next()?.ok()?,
    };
    value.is_object().then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Value {
        json!({"model":"m", "system":"rules", "content":[{"type":"text", "text":"full"}]})
    }

    #[test]
    fn validates_each_field_and_delta_before_starting_work() {
        for (key, bad) in [
            ("model", json!("--foo")),
            ("model", json!("a".repeat(201))),
            ("system", json!("a\0b")),
            ("content", json!([])),
            ("followUp", json!([])),
            ("followUp", json!([{"type":"image_url","image_url":{"url":"file:/picture"}}])),
            ("deadlineMs", json!(true)),
            ("deadlineMs", json!(1.5)),
            ("deadlineMs", json!(-1)),
            ("session", json!("/")),
            ("session", json!("x".repeat(129))),
        ] {
            let mut p = plan();
            p[key] = bad;
            assert!(matches!(Plan::parse(p.to_string().as_bytes()), Err(Error(400, _))), "{p}");
        }
        assert!(valid_model("agent:lab/model-1.0", 100));
        assert!(closing_session(br#"{"session":null}"#).is_err());
        assert_eq!(closing_session(br#"{"session":"t:2_3-x"}"#).unwrap(), "t:2_3-x");
    }

    #[test]
    fn image_data_is_validated_even_for_unused_deltas() {
        let image = |url: &str| json!({"type":"image_url", "image_url":{"url":url}});
        for url in ["data:image/png;base64,", "data:image/svg+xml;base64,aGk=", "data:image/png;base64,a"] {
            assert!(Block::parse(&image(url)).is_err());
        }
        let block = Block::parse(&image("data:image/jpeg;base64,aGk=")).unwrap();
        assert_eq!(block.claude()["source"]["media_type"], "image/jpeg");
        assert!(matches!(block, Block::Image{suffix:"jpg", data, ..} if data == b"hi"));
    }

    #[test]
    fn object_only_even_when_fenced() {
        for text in ["[]", "[{\"x\":1}]", "```json\n[{}]\n```", "bad"] {
            assert!(json_reply(text).is_none());
        }
        for text in ["{}", "```json\n{}\n```", "prose {} more {}"] {
            assert_eq!(json_reply(text), Some(json!({})));
        }
    }

    #[test]
    fn gateway_deadline_caps_retries_and_reserves_reply_time() {
        let timeout = Duration::from_secs(90);
        assert_eq!(Budget::new(timeout, Some(2999)).unwrap_err().0, 504);
        let short = Budget::new(timeout, Some(4000)).unwrap();
        assert!(short.remaining().unwrap() <= Duration::from_secs(2));
        assert!(!short.fallback());
        assert!(Budget::new(timeout, Some(u64::MAX)).unwrap().fallback());
        assert!(Budget::new(Duration::from_millis(50), None).unwrap().fallback());
    }
}
