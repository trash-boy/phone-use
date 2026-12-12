//! WDA's MJPEG stream: one bounded frame ([`capture`], then the connection is released) or every frame as it comes
//! ([`MjpegStream`], the live view).
use std::io::{Error, ErrorKind, Result};
use std::{future::Future, pin::Pin};

/// Arrival metadata belongs to the stream, not to a caller's repeated use of a frame.
pub struct Frame {
    pub jpeg: Vec<u8>,
    pub sequence: u64,
    pub arrived_at: phone_use_runtime::time::Instant,
}
/// Owned by one settle request. Dropping it closes the socket, including on cancellation.
pub trait FrameStream: Send {
    fn next(&mut self) -> Pin<Box<dyn Future<Output = Result<Frame>> + Send + '_>>;
}

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

const MAX_HEADER: usize = 16 * 1024;
/// A full-size frame at quality 100 (what [`crate::WdaClient::fast_stream`] asks for) of a busy, colourful screen
/// (a game) is over 2 MB on a 1179x2556 iPhone
const MAX_FRAME: usize = 12 * 1024 * 1024;

fn invalid_because(why: &str) -> Error {
    Error::new(ErrorKind::InvalidData, format!("Invalid MJPEG response: {why}"))
}

fn invalid() -> Error {
    invalid_because("malformed")
}

async fn line<R: AsyncBufRead + Unpin>(input: &mut R, remaining: &mut usize) -> Result<String> {
    let mut bytes = Vec::new();
    input.take((*remaining + 1) as u64).read_until(b'\n', &mut bytes).await?;
    if bytes.is_empty() || bytes.len() > *remaining {
        return Err(invalid());
    }
    *remaining -= bytes.len();
    Ok(std::str::from_utf8(&bytes).map_err(|_| invalid())?.trim_end_matches(['\r', '\n']).to_owned())
}

pub(crate) async fn capture<S: idevice::ReadWrite + ?Sized>(socket: &mut S) -> Result<Vec<u8>> {
    MjpegStream::open(socket).await?.next_frame().await
}

/// WDA's MJPEG stream, its frames read one after another (JPEGs, each checked and bounded)
pub struct MjpegStream<S> {
    input: BufReader<S>,
    sequence: u64,
}

impl<S: AsyncRead + AsyncWrite + Unpin> MjpegStream<S> {
    /// Asks for the stream on `socket` (connected to WDA's MJPEG port) and reads its response head
    pub async fn open(mut socket: S) -> Result<Self> {
        socket.write_all(b"GET / HTTP/1.0\r\nHost: localhost:9100\r\nConnection: close\r\n\r\n").await?;
        socket.flush().await?;
        let mut input = BufReader::new(socket);
        let mut budget = MAX_HEADER;
        let status = line(&mut input, &mut budget).await?;
        if status.split_whitespace().nth(1) != Some("200") {
            return Err(invalid_because(&format!("status {}", status.chars().take(40).collect::<String>())));
        }
        let mut multipart = false;
        loop {
            let header = line(&mut input, &mut budget).await?;
            if header.is_empty() {
                break;
            }
            if let Some((key, value)) = header.split_once(':') {
                if key.eq_ignore_ascii_case("transfer-encoding") {
                    return Err(invalid_because("chunked"));
                }
                if key.eq_ignore_ascii_case("content-type") {
                    multipart = value.trim().to_ascii_lowercase().starts_with("multipart/x-mixed-replace");
                }
            }
        }
        if !multipart {
            return Err(invalid_because("not multipart"));
        }
        Ok(Self { input, sequence: 0 })
    }
}

impl<S: AsyncRead + Unpin> MjpegStream<S> {
    /// The next frame: waits for WDA to send it
    pub async fn next_frame(&mut self) -> Result<Vec<u8>> {
        let input = &mut self.input;
        let mut budget = MAX_HEADER;
        let mut length = None;
        loop {
            let header = line(input, &mut budget).await?;
            if header.is_empty() && length.is_some() {
                break;
            }
            if let Some((key, value)) = header.split_once(':')
                && key.eq_ignore_ascii_case("content-length")
            {
                let size = value.trim().parse::<usize>().map_err(|_| invalid())?;
                if length.is_some() {
                    return Err(invalid_because("two lengths"));
                }
                if !(4..=MAX_FRAME).contains(&size) {
                    return Err(invalid_because(&format!("frame of {size} bytes")));
                }
                length = Some(size);
            }
        }
        let mut jpeg = vec![0; length.ok_or_else(invalid)?];
        input.read_exact(&mut jpeg).await?;
        if !jpeg.starts_with(b"\xff\xd8") || !jpeg.ends_with(b"\xff\xd9") {
            return Err(invalid_because("not a JPEG"));
        }
        Ok(jpeg)
    }
}

impl<S: AsyncRead + Unpin + Send> FrameStream for MjpegStream<S> {
    fn next(&mut self) -> Pin<Box<dyn Future<Output = Result<Frame>> + Send + '_>> {
        Box::pin(async move {
            let jpeg = self.next_frame().await?;
            self.sequence += 1;
            Ok(Frame { jpeg, sequence: self.sequence, arrived_at: phone_use_runtime::time::Instant::now() })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn captures_fragmented_first_frame_without_waiting_for_eof_or_next_frame() {
        let (mut server, mut client) = tokio::io::duplex(64);
        let peer = tokio::spawn(async move {
            let mut request = BufReader::new(&mut server);
            let mut budget = MAX_HEADER;
            assert_eq!(line(&mut request, &mut budget).await.unwrap(), "GET / HTTP/1.0");
            while !line(&mut request, &mut budget).await.unwrap().is_empty() {}
            let response = b"HTTP/1.0 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=frame\r\n\r\n--frame\r\nContent-Length: 4\r\n\r\n\xff\xd8\xff\xd9";
            for byte in response {
                server.write_all(&[*byte]).await.unwrap();
            }
            std::future::pending::<()>().await;
        });
        let jpeg =
            tokio::time::timeout(std::time::Duration::from_secs(1), capture(&mut client)).await.unwrap().unwrap();
        assert_eq!(jpeg, b"\xff\xd8\xff\xd9");
        peer.abort();
    }

    #[tokio::test]
    async fn streams_frame_after_frame() {
        let (mut server, client) = tokio::io::duplex(64);
        let peer = tokio::spawn(async move {
            let mut request = BufReader::new(&mut server);
            let mut budget = MAX_HEADER;
            while !line(&mut request, &mut budget).await.unwrap().is_empty() {}
            let mut response =
                b"HTTP/1.0 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=--BoundaryString\r\n\r\n"
                    .to_vec();
            for body in [&b"\xff\xd8\x01\xff\xd9"[..], &b"\xff\xd8\x02\x02\xff\xd9"[..]] {
                response.extend_from_slice(
                    format!("--BoundaryString\r\nContent-type: image/jpg\r\nContent-Length: {}\r\n\r\n", body.len())
                        .as_bytes(),
                );
                response.extend_from_slice(body);
                response.extend_from_slice(b"\r\n\r\n");
            }
            server.write_all(&response).await.unwrap();
            std::future::pending::<()>().await;
        });
        let mut stream = MjpegStream::open(client).await.unwrap();
        assert_eq!(stream.next_frame().await.unwrap(), b"\xff\xd8\x01\xff\xd9");
        assert_eq!(stream.next_frame().await.unwrap(), b"\xff\xd8\x02\x02\xff\xd9");
        peer.abort();
    }

    #[tokio::test]
    async fn takes_a_frame_over_two_megabytes() {
        let size = 3 * 1024 * 1024;
        let (mut server, mut client) = tokio::io::duplex(64 * 1024);
        let peer = tokio::spawn(async move {
            let mut request = BufReader::new(&mut server);
            let mut budget = MAX_HEADER;
            while !line(&mut request, &mut budget).await.unwrap().is_empty() {}
            let head = format!(
                "HTTP/1.0 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=--BoundaryString\r\n\r\n--BoundaryString\r\nContent-type: image/jpg\r\nContent-Length: {size}\r\n\r\n"
            );
            server.write_all(head.as_bytes()).await.unwrap();
            let mut jpeg = vec![0u8; size];
            jpeg[..2].copy_from_slice(b"\xff\xd8");
            jpeg[size - 2..].copy_from_slice(b"\xff\xd9");
            server.write_all(&jpeg).await.unwrap();
            std::future::pending::<()>().await;
        });
        let jpeg =
            tokio::time::timeout(std::time::Duration::from_secs(5), capture(&mut client)).await.unwrap().unwrap();
        assert_eq!(jpeg.len(), size);
        peer.abort();
    }

    #[tokio::test]
    async fn rejects_invalid_or_unbounded_frames() {
        for response in [
            b"HTTP/1.0 500 Error\r\n\r\n".to_vec(),
            b"HTTP/1.0 200 OK\r\nContent-Type: image/png\r\n\r\n".to_vec(),
            b"HTTP/1.0 200 OK\r\nContent-Type: multipart/x-mixed-replace\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec(),
            b"HTTP/1.0 200 OK\r\nContent-Type: multipart/x-mixed-replace\r\n\r\n--frame\r\nContent-Length: 999999999\r\n\r\n".to_vec(),
            b"HTTP/1.0 200 OK\r\nContent-Type: multipart/x-mixed-replace\r\n\r\n--frame\r\nContent-Length: 4\r\nContent-Length: 4\r\n\r\n".to_vec(),
            b"HTTP/1.0 200 OK\r\nContent-Type: multipart/x-mixed-replace\r\n\r\n--frame\r\nContent-Length: 4\r\n\r\nxxxx".to_vec(),
            vec![b'x'; MAX_HEADER + 1],
        ] {
            let (mut server, mut client) = tokio::io::duplex(64);
            let peer = tokio::spawn(async move {
                let mut request = BufReader::new(&mut server);
                let mut budget = MAX_HEADER;
                while !line(&mut request, &mut budget).await.unwrap().is_empty() {}
                let _ = server.write_all(&response).await;
            });
            assert!(capture(&mut client).await.is_err());
            peer.await.unwrap();
        }
    }
}
