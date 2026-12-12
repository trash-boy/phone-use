//! Where a request's time went, stage by stage (`png=1x3412 ax=2x380 …`): the host attaches it to the answer and
//! the gateway logs it beside the request's duration. Only stage names and milliseconds, nothing from the screen
use phone_use_runtime::Instant;

#[derive(Debug, Default)]
pub struct Timings {
    /// (stage, how many times, total ms), in the order first seen
    stages: Vec<(String, u32, u64)>,
}

impl Timings {
    pub fn clear(&mut self) {
        self.stages.clear();
    }

    /// Counts the time since `since` for `stage`
    pub fn add(&mut self, stage: &str, since: Instant) {
        self.merge(stage, 1, since.elapsed().as_millis() as u64);
    }

    /// Adds `count` times of `stage` taking `ms` in all
    pub fn merge(&mut self, stage: &str, count: u32, ms: u64) {
        match self.stages.iter_mut().find(|s| s.0 == stage) {
            Some(s) => {
                s.1 += count;
                s.2 += ms;
            }
            None => self.stages.push((stage.to_owned(), count, ms)),
        }
    }

    /// `stage=count×ms` pairs, space separated (empty when nothing was timed)
    pub fn summary(&self) -> String {
        self.stages.iter().map(|(s, n, ms)| format!("{s}={n}x{ms}")).collect::<Vec<_>>().join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_by_stage_in_first_seen_order() {
        let mut t = Timings::default();
        let now = Instant::now();
        t.add("png", now);
        t.add("ax", now);
        t.add("png", now);
        assert!(t.summary().starts_with("png=2x"), "{}", t.summary());
        assert!(t.summary().contains(" ax=1x"), "{}", t.summary());
        t.clear();
        assert_eq!(t.summary(), "");
    }
}
