//! The live screen as one stream: a shell loop on the phone captures frames back to back and writes each as
//! `ICTLFRAME <bytes>\n` + the JPEG on one HDC channel (no command round trip or new process per frame, as the
//! one-screenshot-per-request path has). Nothing but the frame being captured is written on the phone, in
//! `/data/local/tmp`, and removed when the loop ends.

use crate::{
    parse::jpeg_dimensions,
    session::{HdcDevice, Host, Transport},
};
use anyhow::Result;
use futures_channel::mpsc;
use phone_use_protocol::screen::View;

/// Frames per stream: the loop ends by itself after this many (a few minutes), should the phone
/// keep it running after the page went away; the page starts a new one while it still shows the live screen.
pub const LIVE_STREAM_FRAMES: u32 = 600;
const MAX_FRAME_BYTES: usize = 16 << 20;
const HEADER: &[u8] = b"ICTLFRAME ";
const FAIL: &[u8] = b"ICTLFAIL\n";

/// The phone's loop, frames scaled on the phone to `view` when `snapshot_display` takes `-w`/`-h` (else native).
/// A write to a closed channel ends the shell (SIGPIPE), the traps remove the frame file.
pub fn stream_command(view: &View) -> String {
    format!(
        "f=/data/local/tmp/ictl_live_$$.jpeg; trap 'rm -f $f' EXIT; trap 'exit 1' PIPE HUP INT TERM; \
         a='-w {w} -h {h}'; snapshot_display -f $f $a >/dev/null 2>&1 || a=''; n=0; \
         while [ $n -lt {max} ]; do n=$((n+1)); \
         if snapshot_display -f $f $a >/dev/null 2>&1 && [ -s $f ]; then \
         echo \"ICTLFRAME $(wc -c < $f)\" && cat $f || exit 1; rm -f $f; \
         else echo ICTLFAIL || exit 1; sleep 1; fi; done",
        w = view.width as u32,
        h = view.height as u32,
        max = LIVE_STREAM_FRAMES,
    )
}

#[derive(Debug, PartialEq)]
pub enum LiveEvent {
    Frame(Vec<u8>),
    /// The phone couldn't capture (a payment or password screen blocks screenshots)
    Failed,
}

/// Splits the stream back into frames, whatever sizes its chunks come in.
#[derive(Default)]
pub struct LiveFrames {
    buf: Vec<u8>,
}

impl LiveFrames {
    pub fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
    }

    /// The next complete event, if one arrived.
    pub fn next_event(&mut self) -> Option<LiveEvent> {
        loop {
            if self.buf.starts_with(FAIL) {
                self.buf.drain(..FAIL.len());
                return Some(LiveEvent::Failed);
            }
            if !self.buf.starts_with(HEADER) {
                // a partial marker: wait for more; anything else (shell noise): skip to the next marker
                if HEADER.starts_with(&self.buf) || FAIL.starts_with(&self.buf) {
                    return None;
                }
                let skip = find(&self.buf[1..], b"ICTL").map_or(self.buf.len(), |i| i + 1);
                self.buf.drain(..skip);
                continue;
            }
            let line_end = self.buf.iter().position(|&b| b == b'\n')?;
            let size = std::str::from_utf8(&self.buf[HEADER.len()..line_end])
                .ok()
                .and_then(|s| s.trim().parse::<usize>().ok())
                .filter(|&n| n > 0 && n <= MAX_FRAME_BYTES);
            let Some(size) = size else {
                self.buf.drain(..line_end + 1);
                continue;
            };
            let start = line_end + 1;
            if self.buf.len() < start + size {
                return None;
            }
            let frame: Vec<u8> = self.buf[start..start + size].to_vec();
            self.buf.drain(..start + size);
            if jpeg_dimensions(&frame).is_some() {
                return Some(LiveEvent::Frame(frame));
            }
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

impl<T: Transport, H: Host> HdcDevice<T, H> {
    /// Start the phone's frame loop for `view`: `(channel, output)`; stop it with `close_shell_stream`.
    pub async fn open_live_stream(&self, view: &View) -> Result<(u32, mpsc::UnboundedReceiver<Vec<u8>>)> {
        self.open_shell_stream(&stream_command(view)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg(tag: u8) -> Vec<u8> {
        vec![0xff, 0xd8, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x05, 0x00, 0x02, 0x51, 0x03, tag, 0xff, 0xd9]
    }

    #[test]
    fn frames_split_whatever_the_chunks() {
        let mut wire = Vec::new();
        for tag in [1u8, 2] {
            let f = jpeg(tag);
            wire.extend(format!("ICTLFRAME {}\n", f.len()).bytes());
            wire.extend(&f);
        }
        wire.extend(b"ICTLFAIL\n");
        let f = jpeg(3);
        wire.extend(format!("ICTLFRAME   {}\n", f.len()).bytes());
        wire.extend(&f);
        for chunk in [1usize, 3, 7, 4096] {
            let mut frames = LiveFrames::default();
            let mut got = Vec::new();
            for piece in wire.chunks(chunk) {
                frames.push(piece);
                while let Some(e) = frames.next_event() {
                    got.push(e);
                }
            }
            assert_eq!(
                got,
                vec![
                    LiveEvent::Frame(jpeg(1)),
                    LiveEvent::Frame(jpeg(2)),
                    LiveEvent::Failed,
                    LiveEvent::Frame(jpeg(3))
                ],
                "chunks of {chunk}"
            );
        }
    }

    #[test]
    fn noise_and_bad_headers_are_skipped() {
        let mut frames = LiveFrames::default();
        frames.push(b"sh: warning\nICTLFRAME x\nICTLFRAME 3\nabcICTLFRAME ");
        let f = jpeg(9);
        frames.push(format!("{}\n", f.len()).as_bytes());
        frames.push(&f);
        // "abc" isn't a JPEG: dropped; the next frame is read
        assert_eq!(frames.next_event(), Some(LiveEvent::Frame(jpeg(9))));
        assert_eq!(frames.next_event(), None);
    }

    #[test]
    fn the_loop_scales_on_the_phone_and_cleans_up() {
        let cmd = stream_command(&View::for_native(1260.0, 2720.0));
        assert!(cmd.contains("a='-w 593 -h 1280'"), "{cmd}");
        assert!(cmd.contains("trap 'rm -f $f' EXIT") && cmd.contains("|| exit 1"), "{cmd}");
        assert!(cmd.contains(&format!("-lt {LIVE_STREAM_FRAMES}")), "{cmd}");
    }
}
