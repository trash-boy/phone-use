//! Single-suite TLS 1.2 PSK test peer. Exercise the production native client over real
//! loopback TCP without OpenSSL, privileges, a virtual interface or an Apple device.
use super::*;
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::NoPadding};
use hmac::{Hmac, Mac};
use idevice::tcp::packets::{Ipv6Packet, ProtocolNumber, TcpFlags, TcpPacket};
use sha2::{Digest, Sha384};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PSK: &[u8; 32] = &[0x55; 32];
const RSD: u16 = 54231;
const HANDSHAKE: u8 = 22;
const DATA: u8 = 23;

fn mac(key: &[u8], bytes: &[u8]) -> Vec<u8> {
    let mut h = Hmac::<Sha384>::new_from_slice(key).unwrap();
    h.update(bytes);
    h.finalize().into_bytes().to_vec()
}

fn prf(key: &[u8], seed: &[u8], length: usize) -> Vec<u8> {
    let mut a = seed.to_vec();
    let mut result = Vec::new();
    while result.len() < length {
        a = mac(key, &a);
        result.extend(mac(key, &[a.as_slice(), seed].concat()));
    }
    result.truncate(length);
    result
}

async fn read_frame(stream: &mut TcpStream, kind: u8) -> Vec<u8> {
    assert_eq!(stream.read_u8().await.unwrap(), kind);
    assert_eq!(stream.read_u16().await.unwrap(), 0x0303);
    let mut body = vec![0; stream.read_u16().await.unwrap() as usize];
    stream.read_exact(&mut body).await.unwrap();
    body
}

async fn write_frame(stream: &mut TcpStream, kind: u8, body: &[u8]) {
    let packet = [&[kind, 3, 3][..], &(body.len() as u16).to_be_bytes(), body].concat();
    stream.write_all(&packet).await.unwrap();
}

fn tag(key: &[u8], seq: u64, kind: u8, data: &[u8]) -> Vec<u8> {
    let header = [kind, 3, 3];
    mac(key, &[&seq.to_be_bytes()[..], &header, &(data.len() as u16).to_be_bytes(), data].concat())
}

struct Peer {
    stream: TcpStream,
    keys: Vec<u8>,
    rx: u64,
    tx: u64,
}

impl Peer {
    // RFC 4279 PSK and TLS_PSK_WITH_AES_256_CBC_SHA384 (0x00af).
    async fn accept(mut stream: TcpStream) -> Self {
        let mut transcript = read_frame(&mut stream, HANDSHAKE).await;
        assert_eq!(transcript[0], 1);
        let random = &transcript[6..38];
        let server = [0x47; 32];
        let premaster = [&[0, 32][..], &[0; 32], &[0, 32], PSK].concat();
        let master = prf(&premaster, &[&b"master secret"[..], random, &server].concat(), 48);
        let keys = prf(&master, &[&b"key expansion"[..], &server, random].concat(), 160);
        let hello = [&[2, 0, 0, 38, 3, 3][..], &server, &[0, 0, 0xaf, 0, 14, 0, 0, 0]].concat();
        write_frame(&mut stream, HANDSHAKE, &hello).await;
        transcript.extend(hello);
        transcript.extend(read_frame(&mut stream, HANDSHAKE).await);
        assert_eq!(read_frame(&mut stream, 20).await, [1]);
        let mut peer = Self { stream, keys, rx: 0, tx: 0 };
        let finished = peer.read(HANDSHAKE).await;
        let seed = [&b"client finished"[..], &Sha384::digest(&transcript)].concat();
        assert_eq!(&finished[4..], prf(&master, &seed, 12));
        transcript.extend(finished);
        let seed = [&b"server finished"[..], &Sha384::digest(&transcript)].concat();
        write_frame(&mut peer.stream, 20, &[1]).await;
        peer.write(HANDSHAKE, &[&[20, 0, 0, 12][..], &prf(&master, &seed, 12)].concat()).await;
        peer
    }

    async fn read(&mut self, kind: u8) -> Vec<u8> {
        let frame = read_frame(&mut self.stream, kind).await;
        let cipher = cbc::Decryptor::<aes::Aes256>::new_from_slices(&self.keys[96..128], &frame[..16]).unwrap();
        let mut data = cipher.decrypt_padded_vec_mut::<NoPadding>(&frame[16..]).unwrap();
        data.truncate(data.len() - 1 - *data.last().unwrap() as usize);
        let received = data.split_off(data.len() - 48);
        assert_eq!(received, tag(&self.keys[..48], self.rx, kind, &data));
        self.rx += 1;
        data
    }

    async fn write(&mut self, kind: u8, data: &[u8]) {
        let mut padded = data.to_vec();
        padded.extend(tag(&self.keys[48..96], self.tx, kind, data));
        let n = 16 - padded.len() % 16;
        padded.extend(std::iter::repeat_n((n - 1) as u8, n));
        let iv = *uuid::Uuid::new_v4().as_bytes();
        let cipher = cbc::Encryptor::<aes::Aes256>::new_from_slices(&self.keys[128..], &iv).unwrap();
        let frame = [&iv[..], &cipher.encrypt_padded_vec_mut::<NoPadding>(&padded)].concat();
        write_frame(&mut self.stream, kind, &frame).await;
        self.tx += 1;
    }

    async fn handshake(&mut self, mtu: u16) {
        let request = self.read(DATA).await;
        assert_eq!(&request[..8], b"CDTunnel");
        let json: serde_json::Value = serde_json::from_slice(&request[10..]).unwrap();
        assert_eq!(json["type"], "clientHandshakeRequest");
        let response = json!({"clientParameters":{"address":"fd00::2", "mtu":mtu},
            "serverAddress":"fd00::1", "serverRSDPort":RSD}).to_string();
        self.write(DATA, &[&b"CDTunnel"[..], &(response.len() as u16).to_be_bytes(), response.as_bytes()].concat()).await;
    }

    async fn packet(&mut self) -> TcpPacket {
        self.packet_to(RSD).await
    }

    async fn packet_to(&mut self, port: u16) -> TcpPacket {
        let mut bytes = self.read(DATA).await;
        while bytes.len() < 40 || bytes.len() < 40 + u16::from_be_bytes([bytes[4], bytes[5]]) as usize {
            bytes.extend(self.read(DATA).await);
        }
        assert_eq!(bytes[0] >> 4, 6);
        assert_eq!(bytes[6], 6);
        assert_eq!(&bytes[8..24], &"fd00::2".parse::<Ipv6Addr>().unwrap().octets());
        assert_eq!(&bytes[24..40], &"fd00::1".parse::<Ipv6Addr>().unwrap().octets());
        let packet = TcpPacket::parse(&bytes[40..]).unwrap();
        assert_eq!(packet.destination_port, port);
        packet
    }

    async fn serve_rsd(&mut self) {
        let syn = self.packet().await;
        assert!(syn.flags.syn);
        self.reply(syn, 5000, &[]).await;
        let mut received = Vec::new();
        loop {
            let packet = self.packet().await;
            if packet.payload.is_empty() {
                continue;
            }
            received.extend_from_slice(&packet.payload);
            if received.windows(b"SensitivePropertiesVisible".len()).any(|w| w == b"SensitivePropertiesVisible") {
                assert!(received.starts_with(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n"));
                let response = idevice::xpc!({
                    "UUID": "00000000-0000-4000-8000-000000000001",
                    "MessagingProtocolVersion": 7i64,
                    "Properties": { "UniqueDeviceID": UDID },
                    "Services": { "test.service": { "Entitlement": "test", "Port": "1234" } }
                });
                let body = idevice::xpc::XPCMessage::new(None, Some(response), None).encode(1).unwrap();
                // HTTP/2 DATA on the RemoteXPC root channel (stream 1).
                let mut frame = (body.len() as u32).to_be_bytes()[1..].to_vec();
                frame.extend([0, 0, 0, 0, 0, 1]);
                frame.extend(body);
                self.reply(packet, 5001, &frame).await;
                return;
            }
            self.reply(packet, 5001, &[]).await;
        }
    }

    async fn reply(&mut self, request: TcpPacket, seq: u32, payload: &[u8]) {
        let source: Ipv6Addr = "fd00::1".parse().unwrap();
        let dest: Ipv6Addr = "fd00::2".parse().unwrap();
        let flags = TcpFlags { syn: request.flags.syn, ack: true, ..Default::default() };
        let ack = request.sequence_number.wrapping_add(request.payload.len() as u32 + u32::from(flags.syn));
        let segment = TcpPacket::create(source.into(), dest.into(), request.destination_port, request.source_port, seq, ack, flags,
            32768, &[], payload);
        self.write(DATA, &Ipv6Packet::create(source, dest, ProtocolNumber::Tcp, 64, &segment)).await;
    }
}

#[tokio::test]
async fn wifi_remote_device_dispatches_lockdown_and_wda_inside_the_same_tunnel() {
    timeout(Duration::from_secs(8), async {
        let dir = tempfile::tempdir().unwrap();
        let store = RemotePairingStore::new(dir.path());
        let saved = record();
        store.save(&saved).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let device = Device::from_usb(&crate::UsbDevice {
            udid: UDID.into(), device_id: 0,
            transport: MuxTransport::RemotePairing { addr, store: store.clone(), revision: saved.keys.e_public_key.to_bytes() },
        });
        let server = async {
            let mut peer = Peer::accept(listener.accept().await.unwrap().0).await;
            peer.handshake(1500).await;
            // Keep WDA open while the service connection is established.
            for port in [8100, 1234] {
                let syn = peer.packet_to(port).await;
                assert!(syn.flags.syn);
                peer.reply(syn, 5000, &[]).await;
                let ack = peer.packet_to(port).await;
                assert!(ack.flags.ack);
                let mut bytes = Vec::new();
                let mut seq = 5001;
                for step in 0..if port == 8100 { 1 } else { 2 } {
                    loop {
                        let packet = peer.packet_to(port).await;
                        if packet.payload.is_empty() { continue; }
                        bytes.extend(&packet.payload);
                        let complete = if port == 8100 { bytes.len() == 4 } else {
                            bytes.len() >= 4 && bytes.len() == 4 + u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize
                        };
                        if !complete {
                            peer.reply(packet, seq, &[]).await;
                            continue;
                        }
                        let mut reply = Vec::new();
                        if port == 8100 {
                            assert_eq!(bytes, b"ping");
                            reply.extend(b"pong");
                        } else {
                            let request: plist::Dictionary = plist::from_bytes(&bytes[4..]).unwrap();
                            let mut send = |value: plist::Dictionary| {
                                let mut xml = Vec::new();
                                plist::to_writer_xml(&mut xml, &value).unwrap();
                                reply.extend((xml.len() as u32).to_be_bytes());
                                reply.extend(xml);
                            };
                            if step == 0 {
                                assert_eq!(request["Request"].as_string(), Some("RSDCheckin"));
                                for name in ["RSDCheckin", "StartService"] {
                                    let mut dict = plist::Dictionary::new();
                                    dict.insert("Request".into(), name.into());
                                    send(dict);
                                }
                            } else {
                                assert_eq!(request["Key"].as_string(), Some("PasswordProtected"));
                                let mut dict = plist::Dictionary::new();
                                dict.insert("Value".into(), true.into());
                                send(dict);
                            }
                        }
                        peer.reply(packet, seq, &reply).await;
                        seq += reply.len() as u32;
                        bytes.clear();
                        break;
                    }
                }
                assert_eq!(peer.packet_to(port).await.acknowledgment_number, seq);
            }
            peer
        };
        let client = async {
            let (adapter, _, address) = connect_adapter(addr, PSK).await.unwrap();
            let service = idevice::rsd::RsdService { entitlement: String::new(), port: 1234,
                uses_remote_xpc: false, features: None, service_version: None };
            let handshake = idevice::rsd::RsdHandshake { properties: Default::default(), uuid: UDID.into(), protocol_version: 7,
                services: [("com.apple.mobile.lockdown.remote.trusted".into(), service)].into() };
            device.remote.as_ref().unwrap().seed(RsdConnection { adapter: adapter.to_async_handle(), handshake, address }).await;
            assert!(device.paired().await.unwrap());
            assert!(device.list_apps(false).await.is_err());
            let mut wda = device.connect_port(8100).await.unwrap();
            wda.write_all(b"ping").await.unwrap();
            let mut bytes = [0; 4];
            wda.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"pong");
            assert!(device.passcode_locked().await.unwrap());
            store.save(&record()).unwrap();
            assert!(!device.paired().await.unwrap());
            assert!(matches!(device.connect_port(9100).await, Err(DeviceError::NotPaired)));
        };
        tokio::join!(client, server);
    }).await.unwrap();
}

#[tokio::test]
async fn wireless_rsd_returns_a_usable_tunnel_only_for_the_expected_device() {
    timeout(Duration::from_secs(10), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        for expected in [UDID, "00008110-0000000000000001"] {
            let server = async {
                let mut peer = Peer::accept(listener.accept().await.unwrap().0).await;
                peer.handshake(1500).await;
                peer.serve_rsd().await;
                peer
            };
            let (result, _peer) = tokio::join!(connect_rsd(addr, PSK, expected), server);
            if expected == UDID {
                let link = result.unwrap();
                let tunnel = Tunnel::new(link.adapter, link.handshake);
                assert!(tunnel.has_service("test.service"));
                assert!(!tunnel.has_service("missing.service"));
            } else {
                assert!(matches!(result, Err(DeviceError::Idevice(message)) if message.contains("identity mismatch")));
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn native_tls_psk_cdtunnel_carries_bidirectional_ipv6_tcp_and_rejects_invalid_mtu() {
    timeout(Duration::from_secs(10), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = async {
            let mut invalid = Peer::accept(listener.accept().await.unwrap().0).await;
            invalid.handshake(40).await;
            let mut peer = Peer::accept(listener.accept().await.unwrap().0).await;
            peer.handshake(16000).await;
            let syn = peer.packet().await;
            assert!(syn.flags.syn);
            peer.reply(syn, 5000, &[]).await;
            let ack = peer.packet().await;
            assert!(ack.flags.ack);
            let data = peer.packet().await;
            assert_eq!(data.payload, b"ping");
            peer.reply(data, 5001, b"pong").await;
            assert_eq!(peer.packet().await.acknowledgment_number, 5005);
        };
        let client = async {
            assert!(matches!(connect_adapter(addr, PSK).await, Err(DeviceError::Idevice(_))));
            let (adapter, port, address) = connect_adapter(addr, PSK).await.unwrap();
            assert_eq!(address, "fd00::1".parse::<Ipv6Addr>().unwrap());
            assert_eq!(port, RSD);
            let mut handle = adapter.to_async_handle();
            let mut stream = handle.connect(port).await.unwrap();
            stream.write_all(b"ping").await.unwrap();
            let mut reply = [0; 4];
            stream.read_exact(&mut reply).await.unwrap();
            assert_eq!(&reply, b"pong");
        };
        tokio::join!(server, client);
    })
    .await
    .unwrap();
}
