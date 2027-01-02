use super::*;
use crate::{UNAUTHORIZED_STATUS, native::NativeHost, proto::*};
use base64::Engine;
use rsa::{RsaPublicKey, pkcs8::DecodePublicKey, pss::VerifyingKey, sha2::Sha512, signature::Verifier, traits::PublicKeyParts};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::net::TcpListener;

#[test]
fn tcp_payload_stream_boundaries_and_limits() {
    let first = encode_tcp_message(26, CMD_KERNEL_ECHO_RAW, b"answer");
    let end = encode_tcp_message(26, CMD_KERNEL_CHANNEL_CLOSE, &[0]);
    assert_eq!(&first[..5], b"HW\0\0\x01");
    for split in 0..first.len() {
        let mut decoder = TcpStreamDecoder::default();
        decoder.push(&first[..split]).unwrap();
        assert!(decoder.pop().is_none());
        decoder.push(&[&first[split..], &end].concat()).unwrap();
        assert_eq!(decoder.pop().unwrap().payload, b"answer");
        assert_eq!(decoder.pop().unwrap().command, CMD_KERNEL_CHANNEL_CLOSE);
        assert!(decoder.pop().is_none());
    }
    let mut bad = first[..PAYLOAD_HEAD_SIZE].to_vec();
    bad[7..].copy_from_slice(&(MAX_HDC_PAYLOAD as u32 + 1).to_be_bytes());
    assert!(TcpStreamDecoder::default().push(&bad).is_err());
    assert!(TcpStreamDecoder::default().push(&encode_usb_head(1, 0, 0)).is_err());
}

async fn recv(s: &mut TcpStream) -> HdcMessage {
    let mut header = [0; PAYLOAD_HEAD_SIZE];
    s.read_exact(&mut header).await.unwrap();
    assert_eq!(&header[..2], b"HW");
    let len = u16::from_be_bytes(header[5..7].try_into().unwrap()) as usize
        + u32::from_be_bytes(header[7..].try_into().unwrap()) as usize;
    assert!(len < 8192);
    let mut body = vec![0; len];
    s.read_exact(&mut body).await.unwrap();
    let mut decoder = TcpStreamDecoder::default();
    decoder.push(&header).unwrap();
    decoder.push(&body).unwrap();
    decoder.pop().unwrap()
}

async fn handshake(s: &mut TcpStream, kind: u8) -> SessionHandShake {
    let msg = recv(s).await;
    assert_eq!((msg.channel_id, msg.command), (0, CMD_KERNEL_HANDSHAKE));
    let hs = SessionHandShake::decode(&msg.payload).unwrap();
    assert_eq!(hs.auth_type, kind);
    hs
}

#[tokio::test]
async fn tcp_auth_waits_on_same_socket_verifies_rsa3072_and_runs_shell() {
    tokio::task::LocalSet::new().run_until(async {
        let key = HdcKeypair::generate(RSA_KEY_BITS).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = async {
            let (mut s, _) = listener.accept().await.unwrap();
            let hello = handshake(&mut s, AUTH_NONE).await;
            assert_eq!(hello.connect_key, addr);
            let reply = |auth_type, buf: String| {
                let hs = SessionHandShake { auth_type, buf, ..hello.clone() };
                encode_tcp_message(0, CMD_KERNEL_HANDSHAKE, &hs.encode())
            };
            let public = reply(AUTH_PUBLICKEY, format!("{TAG_AUTH_TYPE:<16}{:<16}1", 1));
            s.write_all(&public[..3]).await.unwrap();
            tokio::task::yield_now().await;
            s.write_all(&public[3..]).await.unwrap();
            let auth = handshake(&mut s, AUTH_PUBLICKEY).await;
            let public = RsaPublicKey::from_public_key_pem(auth.buf.strip_prefix("phone-use\x0c").unwrap()).unwrap();
            assert_eq!(public.size() * 8, RSA_KEY_BITS);
            let msg = "[E000002] permission pending";
            let asking = reply(AUTH_OK, format!("{TAG_EMGMSG:<16}{:<16}{msg}{TAG_DAEMON_AUTHSTATUS:<16}{:<16}DAEMON_UNAUTH", msg.len(), 13));
            let challenge = "hdcd-tcp-test-challenge";
            s.write_all(&[asking, reply(AUTH_SIGNATURE, challenge.into())].concat()).await.unwrap();
            let signed = handshake(&mut s, AUTH_SIGNATURE).await;
            assert_eq!(signed.session_id, hello.session_id);
            let bytes = base64::engine::general_purpose::STANDARD.decode(signed.buf).unwrap();
            VerifyingKey::<Sha512>::new(public).verify(challenge.as_bytes(), &rsa::pss::Signature::try_from(bytes.as_slice()).unwrap()).unwrap();
            s.write_all(&reply(AUTH_OK, "Mate".into())).await.unwrap();
            for (cmd, output) in [("param get ohos.boot.sn\0", "SN123\n"), ("echo hi\0", "hi\n")] {
                let msg = recv(&mut s).await;
                assert_eq!(msg.command, CMD_UNITY_EXECUTE);
                assert_eq!(msg.payload, cmd.as_bytes());
                let out = encode_tcp_message(msg.channel_id, CMD_KERNEL_ECHO_RAW, output.as_bytes());
                let end = encode_tcp_message(msg.channel_id, CMD_KERNEL_CHANNEL_CLOSE, &[0]);
                s.write_all(&[out, end].concat()).await.unwrap();
            }
            assert_eq!(recv(&mut s).await.payload, b"wait\0");
        };
        let client = async {
            let statuses = Arc::new(StdMutex::new(Vec::new()));
            let log = statuses.clone();
            let host = NativeHost::new(move |s| log.lock().unwrap().push(s.to_string()));
            let abort = Abort::new();
            let session = connect_tcp(&addr, key, host, &abort, Default::default()).await.unwrap();
            assert!(statuses.lock().unwrap().iter().any(|s| s == UNAUTHORIZED_STATUS));
            assert_eq!(session.device.device_id(), "harmony:SN123");
            assert_eq!(session.device.exec_shell_text("echo hi", 2000, &abort).await.unwrap(), "hi\n");
            assert!(session.device.exec_shell("wait", 2000, &abort).await.is_err());
            assert!(session.device.is_closed());
        };
        tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(client, server) }).await.unwrap();
    }).await;
}

async fn authorized_peer(listener: &TcpListener, connect_key: &str) -> TcpStream {
    let (mut s, _) = listener.accept().await.unwrap();
    let mut hs = handshake(&mut s, AUTH_NONE).await;
    hs.auth_type = AUTH_OK;
    hs.connect_key = connect_key.into();
    hs.buf = "Mate".into();
    s.write_all(&encode_tcp_message(0, CMD_KERNEL_HANDSHAKE, &hs.encode())).await.unwrap();
    s
}

#[tokio::test]
async fn tcp_placeholder_keys_fall_back_to_serial_query_or_endpoint() {
    tokio::task::LocalSet::new().run_until(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let key = HdcKeypair::generate(1024).unwrap();
        for (placeholder, serial) in [("any", "SN1"), ("ANY", "SN2"), ("192.168.1.3", "SN3"), ("::1", "unknown")] {
            let server = async {
                let mut s = authorized_peer(&listener, placeholder).await;
                let msg = recv(&mut s).await;
                assert_eq!(msg.command, CMD_UNITY_EXECUTE);
                assert_eq!(msg.payload, b"param get ohos.boot.sn\0");
                let output = encode_tcp_message(msg.channel_id, CMD_KERNEL_ECHO_RAW, serial.as_bytes());
                let end = encode_tcp_message(msg.channel_id, CMD_KERNEL_CHANNEL_CLOSE, &[0]);
                s.write_all(&[output, end].concat()).await.unwrap();
                s
            };
            let abort = Abort::new();
            let client = connect_tcp(&addr, key.clone(), NativeHost::new(|_| {}), &abort, Default::default());
            let (session, _peer) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(client, server)
            }).await.unwrap();
            let expected = if serial == "unknown" { &addr } else { serial };
            assert_eq!(session.unwrap().device.device_id(), format!("harmony:{expected}"));
        }
    }).await;
}

#[tokio::test]
async fn tcp_interrupted_write_stops_reader_and_fails_pending_shell() {
    tokio::task::LocalSet::new().run_until(async {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(4096).unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let listener = socket.listen(2).unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let key = HdcKeypair::generate(1024).unwrap();
        for cancel in [true, false] {
            let abort = Abort::new();
            let client = connect_tcp(&addr, key.clone(), NativeHost::new(|_| {}), &abort, Default::default());
            let (session, mut peer) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(client, authorized_peer(&listener, "SN4"))
            }).await.unwrap();
            let session = session.unwrap();
            let dev = &session.device;
            let pending = dev.exec_shell("wait", 60_000, &abort);
            tokio::pin!(pending);
            tokio::select! {
                result = &mut pending => panic!("unexpected shell completion: {result:?}"),
                cmd = recv(&mut peer) => assert_eq!(cmd.payload, b"wait\0"),
            }
            // Keep the remote read window full and its write half open. No EOF or probe
            // should be needed to retire the session after a cancelled or timed-out write.
            tokio::time::pause();
            let write = dev.0.transport.write(vec![0; 16 * 1024 * 1024]);
            if cancel {
                tokio::select! {
                    biased;
                    result = write => panic!("expected backpressure: {result:?}"),
                    () = std::future::ready(()) => {}
                }
            } else {
                assert!(write.await.unwrap_err().is::<tokio::time::error::Elapsed>());
            }
            tokio::time::resume();
            let error = tokio::time::timeout(Duration::from_secs(1), pending).await.unwrap().unwrap_err();
            assert!(error.to_string().contains("write failed or cancelled"));
            assert!(dev.is_closed());
            assert!(!dev.is_ready());
        }
    }).await;
}

#[tokio::test]
async fn tcp_abort_and_refusal_release_reader() {
    tokio::task::LocalSet::new().run_until(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let key = HdcKeypair::generate(1024).unwrap();
        for refuse in [false, true] {
            let abort = Abort::new();
            let server = async {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut hs = handshake(&mut s, AUTH_NONE).await;
                if refuse {
                    hs.auth_type = AUTH_FAIL;
                    hs.buf = "denied".into();
                    s.write_all(&encode_tcp_message(0, CMD_KERNEL_HANDSHAKE, &hs.encode())).await.unwrap();
                } else {
                    abort.abort();
                }
                assert_eq!(s.read(&mut [0]).await.unwrap(), 0);
            };
            let client = connect_tcp(&addr, key.clone(), NativeHost::new(|_| {}), &abort, Default::default());
            let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(client, server) }).await.unwrap();
            let err = result.err().unwrap();
            assert_eq!(err.is::<Refused>(), refuse);
        }
    }).await;
}

#[tokio::test]
async fn usb_enable_reads_address_then_sends_hdc_runmode() {
    struct UsbOut(tokio::sync::mpsc::UnboundedSender<Vec<u8>>);
    impl Transport for UsbOut {
        async fn write(&self, bytes: Vec<u8>) -> Result<()> {
            self.0.send(bytes)?;
            Ok(())
        }
    }
    for bad in ["", "inet6 ::1", "inet 127.0.0.1/8", "inet 0.0.0.0", "inet 255.255.255.255"] {
        assert!(wlan_ipv4(bad).is_err());
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let dev = HdcDevice::new("harmony:SN".into(), 512, HdcKeypair::generate(1024).unwrap(), UsbOut(tx), NativeHost::new(|_| {}));
    let abort = Abort::new();
    assert!(enable_tcp(&dev, 8710, &abort).await.is_err());
    let server = async {
        let mut decoder = UsbStreamDecoder::default();
        while let Some(bytes) = rx.recv().await {
            decoder.push(&bytes).unwrap();
            let Some(msg) = decoder.pop() else { continue };
            let send = |cmd, data: &[u8]| encode_usb_message(dev.session_id(), msg.channel_id, cmd, data, 512).concat();
            match msg.command {
                CMD_KERNEL_HANDSHAKE => {
                    let mut hs = SessionHandShake::decode(&msg.payload).unwrap();
                    hs.auth_type = AUTH_OK;
                    dev.feed(&send(CMD_KERNEL_HANDSHAKE, &hs.encode())).await.unwrap();
                }
                CMD_UNITY_EXECUTE => {
                    assert_eq!(msg.payload, b"ip -4 addr show wlan0\0");
                    dev.feed(&send(CMD_KERNEL_ECHO_RAW, b"inet 10.2.3.4/24 brd 10.2.3.255")).await.unwrap();
                    dev.feed(&send(CMD_KERNEL_CHANNEL_CLOSE, &[0])).await.unwrap();
                }
                1004 => { assert_eq!(msg.payload, b"port 8710\0"); return; }
                other => panic!("unexpected command {other}"),
            }
        }
    };
    let client = async {
        dev.connect(1000, &abort).await.unwrap();
        assert!(enable_tcp(&dev, 0, &abort).await.is_err());
        assert_eq!(enable_tcp(&dev, 8710, &abort).await.unwrap(), "10.2.3.4:8710");
    };
    tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(client, server) }).await.unwrap();
}
