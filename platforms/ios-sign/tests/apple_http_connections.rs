use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::Duration,
};

fn read_headers(stream: &mut TcpStream) -> std::io::Result<bool> {
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut headers = Vec::new();
    let mut byte = [0];
    while !headers.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte)? == 0 {
            return Ok(false);
        }
        headers.push(byte[0]);
        if headers.len() > 8192 {
            return Ok(false);
        }
    }
    Ok(headers.starts_with(b"POST / HTTP/1.1\r\n"))
}

#[tokio::test]
async fn apple_posts_use_fresh_connections_when_a_peer_rejects_keep_alive_reuse() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let accept_post = || loop {
            let (mut stream, _) = listener.accept().unwrap();
            if read_headers(&mut stream).unwrap_or(false) {
                break stream;
            }
        };
        let mut first = accept_post();
        first.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap();

        // Reproduce the observed peer closing a reused connection after receiving
        // the next request. A fresh connection receives a normal response.
        if read_headers(&mut first).unwrap_or(false) {
            return;
        }
        let mut second = accept_post();
        second.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap();
    });

    let client = plume_core::client().unwrap();
    let first = client.post(&url).timeout(Duration::from_secs(3)).send().await.unwrap();
    assert_eq!(first.text().await.unwrap(), "ok");
    let second = client.post(&url).timeout(Duration::from_secs(3)).send().await;
    assert!(second.is_ok(), "Apple POST reused a rejected connection: {second:?}");
    assert_eq!(second.unwrap().text().await.unwrap(), "ok");
    server.join().unwrap();
}
