//! Compare frame identities rather than their age: a poll can arrive long after the capture.

pub(crate) fn needs_frame(revision: Option<u64>, downloaded: Option<u64>) -> bool {
    revision.is_some_and(|r| downloaded.is_none_or(|d| r > d))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missed_poll_still_downloads_a_newer_frame_once() {
        assert!(!needs_frame(None, None));
        assert!(needs_frame(Some(1), None));
        // Even after a long outage, frame 2 is newer than the local frame 1.
        assert!(needs_frame(Some(2), Some(1)));
        assert!(!needs_frame(Some(2), Some(2)));
        assert!(!needs_frame(Some(1), Some(2)));
        // A failed download leaves the local revision unchanged and is retried.
        assert!(needs_frame(Some(2), Some(1)));
    }
}
