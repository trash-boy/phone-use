//! The page's own connection log (USB pairing, HarmonyOS/Android handshakes), sent while it connects so a failure
//! that never reaches the relay is still diagnosable from the gateway log. One `event=client_log` line per entry.
use crate::error::{ApiError, Result};
use serde_json::Value;

const MAX_LINES: usize = 200;
const MAX_TEXT: usize = 600;

/// `{"lines":[{"at": <ms since epoch>, "text": "..."}]}`
pub fn record(session: &str, input: Value) -> Result<usize> {
    let lines = input
        .get("lines")
        .and_then(Value::as_array)
        .filter(|l| l.len() <= MAX_LINES)
        .ok_or_else(|| ApiError::new(400, "Invalid client log"))?;
    for line in lines {
        let at = line.get("at").and_then(Value::as_f64).unwrap_or(0.0);
        let text = line.get("text").and_then(Value::as_str).ok_or_else(|| ApiError::new(400, "Invalid client log"))?;
        let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(MAX_TEXT).collect();
        let at = chrono::DateTime::from_timestamp_millis(at as i64).map(|t| t.to_rfc3339()).unwrap_or_default();
        eprintln!(
            "{} event=client_log session={session} client_at={at} text={}",
            chrono::Utc::now().to_rfc3339(),
            serde_json::to_string(&text).unwrap_or_default()
        );
    }
    Ok(lines.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn records_bounded_lines_and_refuses_malformed_input() {
        assert_eq!(record("s", json!({"lines":[{"at":1.7e12,"text":"Claimed usbmux interface"}]})).unwrap(), 1);
        assert!(record("s", json!({"lines":[{"at":1}]})).is_err());
        assert!(record("s", json!({})).is_err());
        let many: Vec<_> = (0..=MAX_LINES).map(|_| json!({"at":0,"text":"x"})).collect();
        assert!(record("s", json!({ "lines": many })).is_err());
    }
}
