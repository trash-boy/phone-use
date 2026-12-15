//! Render-source and control visibility policy, independent of the DOM.
#[derive(Default)]
pub struct ScreenLoad {
    source: Option<(bool, Option<String>)>,
}
impl ScreenLoad {
    pub fn sync(&mut self, local: bool, source: Option<String>, loaded: bool) -> bool {
        let source = (local, source);
        let unchanged = self.source.as_ref() == Some(&source);
        self.source = Some(source);
        unchanged && loaded
    }
}

pub fn live_button_available(ios: bool, local_capture: bool, local_session: bool, live: bool) -> bool {
    ios || (local_capture && (local_session || live))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn p0b_same_image_source_keeps_decoded_pixels_through_metadata_refresh() {
        let mut state = ScreenLoad::default();
        let src = Some("data:image/jpeg;base64,current".to_owned());
        assert!(!state.sync(false, src.clone(), false));
        // The browser decoded this source once. Metadata/age updates do not emit another load.
        assert!(state.sync(false, src.clone(), true));
        assert!(state.sync(false, src.clone(), true));
        assert!(!state.sync(false, Some("other.jpg".into()), true));
        assert!(!state.sync(true, src.clone(), true), "switching to canvas requires its first frame");
        assert!(!state.sync(false, src, true), "switching back to img requires decoding");
    }
    #[test]
    fn p0b_android_preview_only_shows_live_toggle_with_a_local_session_or_stream() {
        assert!(!live_button_available(false, true, false, false));
        assert!(live_button_available(false, true, true, false));
        assert!(live_button_available(false, true, false, true));
        assert!(live_button_available(true, false, false, false));
        assert!(!live_button_available(false, false, true, false));
    }
}
