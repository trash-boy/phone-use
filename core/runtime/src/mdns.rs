//! Short-lived DNS-SD browse using an ephemeral source port and unicast replies (RFC 6762).
use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;
use tokio::net::{UdpSocket, lookup_host};
use tokio::time::{Instant, timeout_at};

pub const MULTICAST: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(224, 0, 0, 251)), 5353);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    pub instance: String,
    pub target: String,
    pub addr: SocketAddr,
    pub txt: Vec<Vec<u8>>,
}

fn question(service: &str) -> io::Result<Vec<u8>> {
    let mut packet = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in service.trim_end_matches('.').split('.') {
        if !(1..=63).contains(&label.len()) || packet.len() + label.len() + 2 > 12 + 255 {
            return Err(io::Error::new(ErrorKind::InvalidInput, "invalid DNS name"));
        }
        packet.push(label.len() as u8);
        packet.extend_from_slice(label.as_bytes());
    }
    packet.extend_from_slice(&[0, 0, 12, 0x80, 1]); // PTR, QU | IN
    Ok(packet)
}

struct Reader<'a> {
    packet: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let data = self.packet.get(self.pos..self.pos.checked_add(len)?)?;
        self.pos += len;
        Some(data)
    }

    fn word(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }

    fn name(&mut self) -> Option<String> {
        let mut name = String::new();
        let mut cursor = Reader { packet: self.packet, pos: self.pos };
        let mut resume = None;
        let mut jumps = 0;
        loop {
            let len = cursor.take(1)?[0];
            match len {
                0 => {
                    self.pos = resume.unwrap_or(cursor.pos);
                    return Some(name);
                }
                1..=63 => {
                    let label = std::str::from_utf8(cursor.take(len as usize)?).ok()?;
                    name.push_str(label);
                    name.push('.');
                    if name.len() > 254 { return None; }
                }
                0xc0..=0xff => {
                    let offset = usize::from(u16::from_be_bytes([len & 0x3f, cursor.take(1)?[0]]));
                    jumps += 1;
                    if jumps > 16 || offset < 12 || offset >= cursor.pos - 2 { return None; }
                    resume.get_or_insert(cursor.pos);
                    cursor.pos = offset;
                }
                _ => return None,
            }
        }
    }
}

#[derive(Debug)]
enum Record {
    Ptr(String, String),
    Srv(String, String, u16),
    Txt(String, Vec<Vec<u8>>),
    Address(String, IpAddr),
}

// Only publish a packet after validating all sections, including additional RRs.
fn records(packet: &[u8]) -> Option<Vec<Record>> {
    let mut r = Reader { packet, pos: 2 };
    if r.word()? & 0xfa0f != 0x8000 { return None; } // response, standard query, complete, no error
    let questions = r.word()?;
    let count = usize::from(r.word()?) + usize::from(r.word()?) + usize::from(r.word()?);
    if questions > 64 || count > 256 { return None; }
    for _ in 0..questions {
        r.name()?;
        r.take(4)?;
    }
    let mut result = Vec::new();
    for _ in 0..count {
        let owner = r.name()?;
        let kind = r.word()?;
        let class = r.word()? & 0x7fff;
        let ttl = r.take(4)?;
        let len = usize::from(r.word()?);
        let start = r.pos;
        let bytes = r.take(len)?;
        if class != 1 || ttl == [0; 4] { continue; }
        // Keep earlier compression targets addressable but never read past RDLENGTH.
        let mut data = Reader { packet: &packet[..r.pos], pos: start };
        let record = match kind {
            1 => Record::Address(owner, IpAddr::from(<[u8; 4]>::try_from(bytes).ok()?)),
            28 => Record::Address(owner, IpAddr::from(<[u8; 16]>::try_from(bytes).ok()?)),
            12 => Record::Ptr(owner, data.name()?),
            33 => {
                data.take(4)?;
                let port = data.word()?;
                Record::Srv(owner, data.name()?, port)
            }
            16 => {
                let mut values = Vec::new();
                while data.pos < r.pos {
                    let n = data.take(1)?[0];
                    values.push(data.take(n as usize)?.to_vec());
                }
                Record::Txt(owner, values)
            }
            _ => continue,
        };
        if matches!(kind, 12 | 33) && data.pos != r.pos { return None; }
        result.push(record);
    }
    Some(result)
}

async fn resolve(
    service: &str,
    records: &[Record],
    deadline: Instant,
    lookup: impl AsyncFn(&str, u16) -> io::Result<Vec<SocketAddr>>,
) -> Vec<Service> {
    let suffix = format!(".{}.", service.trim_end_matches('.'));
    let mut found = Vec::new();
    for record in records {
        let Record::Ptr(owner, full) = record else { continue };
        if !owner.eq_ignore_ascii_case(&suffix[1..]) || full.len() <= suffix.len() { continue; }
        let Some((instance, tail)) = full.split_at_checked(full.len() - suffix.len()) else { continue };
        if !tail.eq_ignore_ascii_case(&suffix) { continue; }
        let Some((target, port)) = records.iter().rev().find_map(|rr| match rr {
            Record::Srv(name, host, port) if name.eq_ignore_ascii_case(full) && *port != 0 => Some((host, *port)),
            _ => None,
        }) else { continue };
        let txt = records.iter().rev().find_map(|rr| match rr {
            Record::Txt(name, txt) if name.eq_ignore_ascii_case(full) => Some(txt),
            _ => None,
        });
        let mut addresses: Vec<_> = records.iter().filter_map(|rr| match rr {
            Record::Address(host, ip) if host.eq_ignore_ascii_case(target) => Some(SocketAddr::new(*ip, port)),
            _ => None,
        }).collect();
        if addresses.is_empty() && target.to_ascii_lowercase().ends_with(".local.") && Instant::now() < deadline
            && let Ok(Ok(addrs)) = timeout_at(deadline, lookup(target, port)).await
        {
            addresses.extend(addrs);
        }
        for addr in addresses {
            if found.iter().any(|s: &Service| s.addr == addr && s.instance == instance) { continue; }
            found.push(Service { instance: instance.to_owned(), target: target.clone(), addr, txt: txt.cloned().unwrap_or_default() });
            if found.len() == 128 { return found; }
        }
    }
    found.sort_by_key(|s| s.addr.is_ipv6());
    found
}

/// Browse one service type. The same deadline covers UDP I/O and missing-host lookups.
pub async fn browse(service: &str, destination: SocketAddr, budget: Duration) -> io::Result<Vec<Service>> {
    let query = question(service)?;
    let deadline = Instant::now() + budget;
    let receive_until = deadline - budget / 3;
    let socket = timeout_at(receive_until, async {
        let bind = if destination.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
        let socket = UdpSocket::bind(bind).await?;
        if destination.is_ipv4() && destination.ip().is_multicast() { socket.set_multicast_ttl_v4(255)?; }
        socket.send_to(&query, destination).await?;
        Ok::<_, io::Error>(socket)
    }).await??;
    let mut all = Vec::new();
    let mut buf = [0; 9000];
    while Instant::now() < receive_until && all.len() < 256 {
        let Ok(reply) = timeout_at(receive_until, socket.recv_from(&mut buf)).await else { break };
        let (len, from) = reply?;
        if from.port() == destination.port() && let Some(rr) = records(&buf[..len]) {
            all.extend(rr);
        }
    }
    Ok(resolve(service, &all, deadline, async |host, port| {
        Ok(lookup_host((host, port)).await?.collect())
    }).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    const SERVICE: &str = "_test._tcp.local.";

    fn rr(packet: &mut Vec<u8>, owner: u8, kind: u8, data: &[u8]) {
        packet.extend([0xc0, owner, 0, kind, 0x80, 1, 0, 0, 0, 60, 0, data.len() as u8]);
        packet.extend(data);
    }

    fn response() -> Vec<u8> {
        let mut packet = question(SERVICE).unwrap();
        packet[2] = 0x84;
        packet[7] = 1;
        packet[11] = 4;
        let instance = packet.len() as u8 + 12;
        rr(&mut packet, 12, 12, b"\x03One\xc0\x0c");
        let host = packet.len() as u8 + 18;
        rr(&mut packet, instance, 33, b"\0\0\0\0\x12\x34\x04host\xc0\x17");
        rr(&mut packet, instance, 16, b"\x03k=v\x01\xff");
        rr(&mut packet, host, 1, &[10, 0, 0, 2]);
        rr(&mut packet, host, 28, &std::net::Ipv6Addr::LOCALHOST.octets());
        packet
    }

    #[tokio::test]
    async fn mdns_ptr_qu_compressed_answers_and_additional_records() {
        let q = question(SERVICE).unwrap();
        assert_eq!(&q[12..], b"\x05_test\x04_tcp\x05local\0\0\x0c\x80\x01");
        assert_eq!(q, question("_test._tcp.local").unwrap());
        for bad in ["", "a..b", &"x".repeat(64), &"a.".repeat(128)] { assert!(question(bad).is_err()); }
        let packet = response();
        let parsed = records(&packet).unwrap();
        let no_lookup = async |_: &str, _: u16| -> io::Result<Vec<SocketAddr>> { panic!("unexpected lookup") };
        let result = resolve(SERVICE, &parsed, Instant::now() + Duration::from_secs(1), no_lookup).await;
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].addr.to_string(), "10.0.0.2:4660");
        assert_eq!(result[1].addr.to_string(), "[::1]:4660");
        assert_eq!(result[0].target, "host.local.");
        assert_eq!(result[0].instance, "One");
        assert_eq!(result[0].txt, [b"k=v".to_vec(), vec![255]]);
        assert!(resolve("_other._tcp.local.", &parsed, Instant::now(), no_lookup).await.is_empty());
        assert!(resolve(SERVICE, &parsed[..3], Instant::now(), no_lookup).await.is_empty());
        for end in 0..packet.len() { assert!(records(&packet[..end]).is_none(), "cut at {end}"); }
    }

    #[tokio::test(start_paused = true)]
    async fn mdns_missing_addresses_use_bounded_local_host_lookup() {
        let parsed = records(&response()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        let found = resolve(SERVICE, &parsed[..3], deadline, async |host, port| {
            assert_eq!((host, port), ("host.local.", 4660));
            Ok(vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)])
        }).await;
        assert_eq!(found[0].addr.to_string(), "127.0.0.1:4660");
        let stalled = resolve(SERVICE, &parsed[..3], deadline, async |_, _| std::future::pending().await).await;
        assert!(stalled.is_empty());
        assert_eq!(Instant::now(), deadline);
    }

    #[test]
    fn mdns_bad_pointers_lengths_and_loops_are_rejected() {
        for data in [&b"\xc0\x0c"[..], b"\xc0\x0e\xc0\x0c", b"\xff\xff", b"\xc0", b"\x40", b"\x01x\xc0\x0c"] {
            let mut packet = vec![0; 12];
            packet.extend(data);
            assert!(Reader { packet: &packet, pos: 12 }.name().is_none());
        }
        let mut chain = vec![0; 13];
        for _ in 0..17 { chain.extend([0xc0, if chain.len() == 13 { 12 } else { chain.len() as u8 - 2 }]); }
        assert!(Reader { packet: &chain, pos: chain.len() - 2 }.name().is_none());
        let mut bad = response();
        let start = question(SERVICE).unwrap().len();
        bad[start + 11] = 5; // pointer spills out of PTR RDATA
        assert!(records(&bad).is_none());
        let mut bad = response();
        bad[2] |= 2;
        assert!(records(&bad).is_none());
    }
}
