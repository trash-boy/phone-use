//! Optional Android 14+ framework reader. One ADB exec stream per attachment,
//! never a listening socket. The warm process owns no UI connection between reads.
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::time::{Instant, timeout};

use super::{AdbShell, request};

const MAX_XML: usize = 8 * 1024 * 1024;
const MAX_DEX: u64 = 24 * 1024;
const REUSE: Duration = Duration::from_secs(10); // Device watchdog expires at 15s.

#[derive(Default)]
struct State {
    stream: Option<(TcpStream, Instant)>,
    retry_at: Option<Instant>,
    command: Option<String>,
}

pub(super) struct WindowReader {
    path: PathBuf,
    state: Mutex<State>,
}

impl std::fmt::Debug for WindowReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WindowReader")
    }
}

impl WindowReader {
    pub(super) fn configured() -> Option<Arc<Self>> {
        // Only the local daemon operator can select executable code, never an RPC.
        let path = PathBuf::from(phone_use_protocol::env::get_os(phone_use_protocol::env::ANDROID_UI_DEX)?);
        path.is_absolute().then(|| Arc::new(Self { path, state: Mutex::default() }))
    }

    async fn command(&self) -> Result<String> {
        let meta = tokio::fs::metadata(&self.path).await?;
        ensure!(meta.is_file() && meta.len() <= MAX_DEX);
        let mut dex = Vec::new();
        tokio::fs::File::open(&self.path).await?.take(MAX_DEX + 1).read_to_end(&mut dex).await?;
        ensure!(dex.starts_with(b"dex\n") && dex.len() as u64 == meta.len());
        // Only standard base64 enters the fixed command. The host path never crosses ADB.
        let data = STANDARD.encode(dex);
        Ok(format!(
            r#"exec:[ "$(getprop ro.build.version.sdk)" -ge 34 ] || exit 1
umask 077
dir=$(mktemp -d /data/local/tmp/phone-use.XXXXXXXX) || exit 1
trap 'if [ -d "$dir" ]; then rm -f "$dir/ui.dex"; rmdir "$dir"; fi' EXIT HUP INT TERM
printf %s '{data}' | base64 -d > "$dir/ui.dex" && chmod 400 "$dir/ui.dex" &&
CLASSPATH=/system/framework/uiautomator.jar:"$dir/ui.dex" app_process / phoneuse.WindowReader "$dir""#
        ))
    }

    pub(super) async fn read(&self, shell: &AdbShell, budget: Duration) -> Option<String> {
        let mut state = self.state.try_lock().ok()?;
        if state.retry_at.is_some_and(|t| Instant::now() < t) || budget < Duration::from_millis(150) {
            return None;
        }
        // Take ownership before awaiting. Cancellation, a timeout or a partial reply
        // closes this stream, so a delayed response can never satisfy a later call.
        let stream = state.stream.take().filter(|(_, t)| t.elapsed() < REUSE);
        let result = timeout(budget.min(Duration::from_millis(1500)), async {
            let mut socket = match stream {
                Some((socket, _)) => socket,
                None => {
                    if state.command.is_none() {
                        state.command = Some(self.command().await?);
                    }
                    let mut socket = shell.server.open(&format!("host:transport:{}", shell.serial)).await?;
                    request(&mut socket, state.command.as_deref().unwrap()).await?;
                    socket
                }
            };
            socket.write_all(b"W").await?;
            let size = socket.read_u32().await? as usize;
            ensure!((1..=MAX_XML).contains(&size));
            let mut bytes = vec![0; size];
            socket.read_exact(&mut bytes).await?;
            let xml = String::from_utf8(bytes)?;
            ensure!(xml.contains("<displays>") && xml.trim_end().ends_with("</displays>"));
            Ok::<_, anyhow::Error>((socket, xml))
        })
        .await;
        match result {
            Ok(Ok((socket, xml))) => {
                state.stream = Some((socket, Instant::now()));
                state.retry_at = None;
                Some(xml)
            }
            _ => {
                state.retry_at = Some(Instant::now() + Duration::from_secs(30));
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::AdbServer;
    use tokio::net::TcpListener;

    async fn connected() -> (WindowReader, AdbShell, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (peer, _) = listener.accept().await.unwrap();
        let state = State { stream: Some((stream, Instant::now())), ..State::default() };
        let reader = WindowReader { path: PathBuf::new(), state: Mutex::new(state) };
        (reader, AdbServer::at("127.0.0.1", 0).shell("fixture"), peer)
    }

    #[tokio::test]
    async fn reuses_transport_but_not_previous_response() {
        let (reader, shell, mut peer) = connected().await;
        for frame in ["<displays>one</displays>", "<displays>two</displays>"] {
            let (result, ()) = tokio::join!(reader.read(&shell, Duration::from_secs(1)), async {
                assert_eq!(peer.read_u8().await.unwrap(), b'W');
                peer.write_u32(frame.len() as u32).await.unwrap();
                peer.write_all(frame.as_bytes()).await.unwrap();
            });
            assert_eq!(result.as_deref(), Some(frame));
        }
    }

    #[tokio::test]
    async fn cancelled_read_discards_the_stream_before_a_late_reply() {
        let (reader, shell, mut peer) = connected().await;
        tokio::select! {
            result = reader.read(&shell, Duration::from_secs(1)) => panic!("unexpected reply: {result:?}"),
            sent = peer.read_u8() => assert_eq!(sent.unwrap(), b'W'),
        }
        assert!(reader.state.lock().await.stream.is_none());
        assert_eq!(timeout(Duration::from_secs(1), peer.read(&mut [0])).await.unwrap().unwrap(), 0);
    }

    #[tokio::test]
    async fn oversize_and_short_frames_retire_the_stream_and_back_off() {
        for size in [0, 20, MAX_XML + 1] {
            let (reader, shell, mut peer) = connected().await;
            let (result, ()) = tokio::join!(reader.read(&shell, Duration::from_secs(1)), async {
                assert_eq!(peer.read_u8().await.unwrap(), b'W');
                peer.write_u32(size as u32).await.unwrap();
                peer.shutdown().await.unwrap();
            });
            assert!(result.is_none());
            let state = reader.state.lock().await;
            assert!(state.stream.is_none());
            assert!(state.retry_at.unwrap() > Instant::now());
        }
    }
}
