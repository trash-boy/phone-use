//! Read once at startup. Invalid overrides should fail startup, not silently
//! disable backpressure or produce zero-capacity channels.
use phone_use_protocol::env;
use std::time::Duration;

#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub sessions: usize,
    pub queue: usize,
    pub replies: usize,
    pub command_ids: usize,
    pub device_timeout: Duration,
    pub task_timeout: Duration,
}
impl Limits {
    pub fn load() -> anyhow::Result<Self> {
        Self::parse(|key| std::env::var(key).ok())
    }
    fn parse(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let limit = |name: &str, default: usize, max: usize| -> anyhow::Result<usize> {
            let Some(value) = get(name) else { return Ok(default) };
            value
                .parse()
                .ok()
                .filter(|n| (1..=max).contains(n))
                .ok_or_else(|| anyhow::anyhow!("{name} must be an integer between 1 and {max}"))
        };
        Ok(Self {
            sessions: limit(env::MAX_SESSIONS, 32, 1024)?,
            queue: limit(env::QUEUE_DEPTH, 256, 4096)?,
            replies: limit(env::REPLY_CACHE, 256, 4096)?,
            command_ids: limit(env::COMMAND_ID_LIMIT, 1_000_000, 10_000_000)?,
            device_timeout: Duration::from_secs(limit(env::DEVICE_TIMEOUT_SECS, 45, 600)? as u64),
            task_timeout: Duration::from_secs(limit(env::TASK_TIMEOUT_SECS, 1800, 86_400)? as u64),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capacity_overrides_are_bounded() {
        let limits = Limits::parse(|key| (key == env::MAX_SESSIONS).then(|| "64".into())).unwrap();
        assert_eq!(limits.sessions, 64);
        assert_eq!(limits.queue, 256);
        for invalid in ["0", "999999999", "NaN"] {
            assert!(Limits::parse(|_| Some(invalid.into())).is_err());
        }
    }
}
