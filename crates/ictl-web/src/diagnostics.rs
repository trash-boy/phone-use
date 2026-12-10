//! Redact request content from device errors before limiting their length.
use serde_json::Value;

#[derive(Default)]
pub(crate) struct ErrorRedactor {
    secrets: Vec<String>,
}
impl ErrorRedactor {
    pub(crate) fn for_request(request: &Value) -> Self {
        let mut this = Self::default();
        this.collect(request, false);
        // Redact longer values first (a token may contain another secret).
        this.secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        this.secrets.dedup();
        this
    }
    fn collect(&mut self, value: &Value, sensitive: bool) {
        match value {
            Value::String(text) if sensitive && !text.is_empty() => {
                self.secrets.push(text.clone());
                if let Ok(escaped) = serde_json::to_string(text) {
                    self.secrets.push(escaped[1..escaped.len() - 1].into());
                }
            }
            Value::Number(_) | Value::Bool(_) if sensitive => self.secrets.push(value.to_string()),
            Value::Object(fields) => {
                let text_input = matches!(fields.get("op").and_then(Value::as_str), Some("type_text" | "replace_text"))
                    || fields.get("tool").and_then(Value::as_str) == Some("iphone_type_text");
                for (key, value) in fields {
                    let name: String =
                        key.chars().filter(|c| c.is_ascii_alphanumeric()).flat_map(char::to_lowercase).collect();
                    let private = sensitive
                        || matches!(
                            name.as_str(),
                            "token"
                                | "password"
                                | "passcode"
                                | "approvaltoken"
                                | "pairrecord"
                                | "authorization"
                                | "cookie"
                                | "apikey"
                                | "accesstoken"
                                | "refreshtoken"
                        )
                        || (text_input && key == "text");
                    if text_input
                        && key == "args"
                        && let Some(text) = value.get("text")
                    {
                        self.collect(text, true);
                    }
                    self.collect(value, private);
                }
            }
            Value::Array(values) => {
                for value in values {
                    self.collect(value, sensitive);
                }
            }
            _ => {}
        }
    }
    pub(crate) fn message(&self, message: &str) -> String {
        let mut message = message.to_owned();
        for secret in &self.secrets {
            message = message.replace(secret, "[redacted]");
        }
        message.chars().take(1600).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn preserves_diagnostics_and_redacts_content_before_truncating() {
        let secret = "输入的秘密\n\"password\"";
        let redactor = ErrorRedactor::for_request(
            &json!({"op":"type_text","text":secret,"token":"TOKEN_SECRET","pairRecord":{"data":"PAIR_SECRET"}}),
        );
        let escaped = serde_json::to_string(secret).unwrap();
        let output = redactor
            .message(&format!("ADB disconnected {secret} {escaped} TOKEN_SECRET PAIR_SECRET {}", "x".repeat(2000)));
        assert!(output.starts_with("ADB disconnected"));
        for value in [secret, "TOKEN_SECRET", "PAIR_SECRET"] {
            assert!(!output.contains(value));
        }
        assert_eq!(output.chars().count(), 1600);
        assert_eq!(ErrorRedactor::default().message("Target not found"), "Target not found");
    }
}
