//! A small mDNS responder (RFC 6762/6763) that advertises one DNS-SD
//! service, here `_sendspin._tcp`, so Music Assistant can find the player.
//!
//! It answers PTR queries for the service type and for
//! `_services._dns-sd._udp.local`, SRV and TXT queries for the instance and
//! A queries for its own host name, and announces on start and says
//! goodbye (TTL 0) on stop. It shares UDP port 5353 with the LS9's own
//! responders through `SO_REUSEADDR`, as they do with each other. No
//! probing or conflict resolution: the host name is unique per device key.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;
const TYPE_ANY: u16 = 255;
const CLASS_IN: u16 = 1;
/// Cache-flush bit on unique records' class.
const CACHE_FLUSH: u16 = 0x8000;
/// Unicast-response bit on a question's class.
const UNICAST: u16 = 0x8000;

pub const MDNS_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const MDNS_PORT: u16 = 5353;
const SERVICES: &str = "_services._dns-sd._udp.local";

/// TTLs RFC 6762 §10 recommends: 120 s for records with host names, 75 min
/// for others.
const HOST_TTL: u32 = 120;
const OTHER_TTL: u32 = 4500;

/// One advertised service instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    /// Instance label, e.g. "Revox A100". Up to 63 bytes.
    pub instance: String,
    /// Service type, e.g. "_sendspin._tcp.local".
    pub service: String,
    /// Our host name, e.g. "ls9-player-1a2b3c.local".
    pub host: String,
    pub port: u16,
    /// TXT entries as "key=value".
    pub txt: Vec<String>,
    pub address: Ipv4Addr,
}

impl Service {
    fn instance_name(&self) -> String {
        format!("{}.{}", label(&self.instance), self.service)
    }
}

/// A question from a query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    /// Lower-case name without the trailing dot.
    pub name: String,
    pub qtype: u16,
    pub unicast: bool,
}

fn put_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

/// A label as sent: at most 63 bytes, cut between characters.
fn label(text: &str) -> &str {
    &text[..text.floor_char_boundary(63)]
}

/// Encode a name. The first label of an instance name may contain dots
/// or spaces, so the caller passes the labels split where it wants.
fn put_labels(out: &mut Vec<u8>, labels: &[&str]) {
    for label in labels {
        let bytes = self::label(label).as_bytes();
        out.push(bytes.len() as u8);
        out.extend_from_slice(bytes);
    }
    out.push(0);
}

fn put_name(out: &mut Vec<u8>, name: &str) {
    let labels: Vec<&str> = name.split('.').filter(|l| !l.is_empty()).collect();
    put_labels(out, &labels);
}

fn put_instance_name(out: &mut Vec<u8>, s: &Service) {
    let mut labels = vec![s.instance.as_str()];
    labels.extend(s.service.split('.').filter(|l| !l.is_empty()));
    put_labels(out, &labels);
}

/// Append one resource record: `name` written by `write_name`, then type,
/// class, TTL and the data.
fn record(
    out: &mut Vec<u8>,
    write_name: impl FnOnce(&mut Vec<u8>),
    rtype: u16,
    class: u16,
    ttl: u32,
    data: &[u8],
) {
    write_name(out);
    put_u16(out, rtype);
    put_u16(out, class);
    put_u32(out, ttl);
    put_u16(out, data.len() as u16);
    out.extend_from_slice(data);
}

/// A full answer for the service: PTRs, SRV, TXT and A. `ttl_scale` 0
/// makes it a goodbye.
pub fn response(s: &Service, goodbye: bool) -> Vec<u8> {
    let ttl = |t: u32| if goodbye { 0 } else { t };
    let mut out = Vec::with_capacity(512);
    put_u16(&mut out, 0); // id
    put_u16(&mut out, 0x8400); // response, authoritative
    put_u16(&mut out, 0); // questions
    put_u16(&mut out, 5); // answers
    put_u16(&mut out, 0);
    put_u16(&mut out, 0);

    let mut target = Vec::new();
    put_instance_name(&mut target, s);
    record(
        &mut out,
        |o| put_name(o, &s.service),
        TYPE_PTR,
        CLASS_IN,
        ttl(OTHER_TTL),
        &target,
    );

    let mut service_name = Vec::new();
    put_name(&mut service_name, &s.service);
    record(
        &mut out,
        |o| put_name(o, SERVICES),
        TYPE_PTR,
        CLASS_IN,
        ttl(OTHER_TTL),
        &service_name,
    );

    let mut srv = Vec::new();
    put_u16(&mut srv, 0); // priority
    put_u16(&mut srv, 0); // weight
    put_u16(&mut srv, s.port);
    put_name(&mut srv, &s.host);
    let flush = CLASS_IN | CACHE_FLUSH;
    record(
        &mut out,
        |o| put_instance_name(o, s),
        TYPE_SRV,
        flush,
        ttl(HOST_TTL),
        &srv,
    );

    let mut txt = Vec::new();
    for entry in &s.txt {
        let bytes = &entry.as_bytes()[..entry.len().min(255)];
        txt.push(bytes.len() as u8);
        txt.extend_from_slice(bytes);
    }
    if txt.is_empty() {
        txt.push(0);
    }
    record(
        &mut out,
        |o| put_instance_name(o, s),
        TYPE_TXT,
        flush,
        ttl(OTHER_TTL),
        &txt,
    );

    record(
        &mut out,
        |o| put_name(o, &s.host),
        TYPE_A,
        flush,
        ttl(HOST_TTL),
        &s.address.octets(),
    );
    out
}

/// Read a possibly compressed name at `at`. Returns the name and the
/// offset after it in the original position.
fn read_name(packet: &[u8], mut at: usize) -> Option<(String, usize)> {
    let mut labels: Vec<String> = Vec::new();
    let mut end = None;
    let mut jumps = 0;
    let mut size = 0;
    loop {
        let len = *packet.get(at)? as usize;
        if len & 0xC0 == 0xC0 {
            let pointer = ((len & 0x3F) << 8) | *packet.get(at + 1)? as usize;
            end.get_or_insert(at + 2);
            jumps += 1;
            if jumps > 16 || pointer >= packet.len() {
                return None;
            }
            at = pointer;
            continue;
        }
        if len & 0xC0 != 0 {
            return None;
        }
        if len == 0 {
            let after = end.unwrap_or(at + 1);
            return Some((labels.join(".").to_lowercase(), after));
        }
        // DNS names have at most 255 bytes. Without the limit every
        // compressed question could expand into the whole packet.
        size += len + 1;
        if size > 255 {
            return None;
        }
        let label = packet.get(at + 1..at + 1 + len)?;
        labels.push(String::from_utf8_lossy(label).into_owned());
        at += 1 + len;
    }
}

/// The questions of a query. Responses and malformed packets give `None`.
pub fn questions(packet: &[u8]) -> Option<Vec<Question>> {
    if packet.len() < 12 || packet[2] & 0x80 != 0 {
        return None;
    }
    let count = u16::from_be_bytes([packet[4], packet[5]]);
    let mut at = 12;
    let mut out = Vec::new();
    for _ in 0..count {
        let (name, after) = read_name(packet, at)?;
        let qtype = u16::from_be_bytes([*packet.get(after)?, *packet.get(after + 1)?]);
        let class = u16::from_be_bytes([*packet.get(after + 2)?, *packet.get(after + 3)?]);
        out.push(Question {
            name,
            qtype,
            unicast: class & UNICAST != 0,
        });
        at = after + 4;
    }
    Some(out)
}

/// Whether a question is about our service.
pub fn concerns(s: &Service, q: &Question) -> bool {
    let is = |name: &str, types: &[u16]| {
        q.name == name.trim_end_matches('.').to_lowercase()
            && (q.qtype == TYPE_ANY || types.contains(&q.qtype))
    };
    is(&s.service, &[TYPE_PTR])
        || is(SERVICES, &[TYPE_PTR])
        || is(&s.instance_name(), &[TYPE_SRV, TYPE_TXT])
        || is(&s.host, &[TYPE_A])
}

/// A legacy unicast query for `name` (source port not 5353, so responders
/// answer this socket directly, RFC 6762 §6.7).
pub fn legacy_query(name: &str, qtype: u16) -> Vec<u8> {
    let mut out = vec![0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    put_name(&mut out, name);
    put_u16(&mut out, qtype);
    put_u16(&mut out, CLASS_IN);
    out
}

/// The port of the SRV record for `name` in a response, if any.
pub fn srv_port(packet: &[u8], name: &str) -> Option<u16> {
    if packet.len() < 12 || packet[2] & 0x80 == 0 {
        return None;
    }
    let count = |i: usize| usize::from(u16::from_be_bytes([packet[i], packet[i + 1]]));
    let mut at = 12;
    for _ in 0..count(4) {
        at = read_name(packet, at)?.1 + 4;
    }
    let want = name.trim_end_matches('.').to_lowercase();
    for _ in 0..count(6) + count(8) + count(10) {
        let (rname, after) = read_name(packet, at)?;
        let rtype = u16::from_be_bytes([*packet.get(after)?, *packet.get(after + 1)?]);
        let len = usize::from(u16::from_be_bytes([
            *packet.get(after + 8)?,
            *packet.get(after + 9)?,
        ]));
        let data = after + 10;
        if rtype == TYPE_SRV && rname == want && len >= 6 {
            return Some(u16::from_be_bytes([
                *packet.get(data + 4)?,
                *packet.get(data + 5)?,
            ]));
        }
        at = data + len;
    }
    None
}

/// Ask the network for the SRV record of `name` and return its port.
pub fn resolve_srv(name: &str, timeout: Duration) -> io::Result<Option<u16>> {
    let address = local_ipv4()?;
    let socket = {
        use socket2::{Domain, Protocol, Socket, Type};
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        socket.set_multicast_if_v4(&address)?;
        socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0).into())?;
        UdpSocket::from(socket)
    };
    socket.set_read_timeout(Some(Duration::from_millis(250)))?;
    let packet = legacy_query(name, TYPE_SRV);
    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 9000];
    let mut next_send = Instant::now();
    while Instant::now() < deadline {
        if Instant::now() >= next_send {
            socket.send_to(&packet, SocketAddrV4::new(MDNS_GROUP, MDNS_PORT))?;
            next_send = Instant::now() + Duration::from_secs(1);
        }
        if let Ok((n, _)) = socket.recv_from(&mut buf)
            && let Some(port) = srv_port(&buf[..n], name)
        {
            return Ok(Some(port));
        }
    }
    Ok(None)
}

/// Our IPv4 address on the interface that routes multicast.
pub fn local_ipv4() -> io::Result<Ipv4Addr> {
    let probe = UdpSocket::bind("0.0.0.0:0")?;
    probe.connect((MDNS_GROUP, MDNS_PORT))?;
    match probe.local_addr()? {
        SocketAddr::V4(addr) if !addr.ip().is_unspecified() => Ok(*addr.ip()),
        _ => Err(io::Error::other("no IPv4 address for multicast")),
    }
}

fn bind(address: Ipv4Addr) -> io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    // Linux 3.8 predates SO_REUSEPORT; SO_REUSEADDR shares the port with
    // the speaker's own mdnsd.
    socket.set_reuse_address(true)?;
    let any = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, MDNS_PORT);
    socket.bind(&any.into())?;
    socket.join_multicast_v4(&MDNS_GROUP, &address)?;
    socket.set_multicast_if_v4(&address)?;
    socket.set_multicast_ttl_v4(255)?;
    socket.set_multicast_loop_v4(true)?;
    socket.set_read_timeout(Some(Duration::from_millis(500)))?;
    Ok(socket.into())
}

/// A running responder. Dropping it (or calling `stop`) sends goodbyes.
pub struct Responder {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Responder {
    pub fn start(service: Service, log: fn(&str)) -> io::Result<Responder> {
        let socket = bind(service.address)?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = thread::spawn(move || run(socket, service, flag, log));
        Ok(Responder {
            stop,
            thread: Some(thread),
        })
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Responder {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(socket: UdpSocket, service: Service, stop: Arc<AtomicBool>, log: fn(&str)) {
    let group = SocketAddrV4::new(MDNS_GROUP, MDNS_PORT);
    let answer = response(&service, false);
    // Announce twice, a second apart (RFC 6762 §8.3), then on a slow
    // cadence so caches stay warm even if a query is missed.
    let mut next_announce = Instant::now();
    let mut announced = 0u32;
    let mut buf = [0u8; 9000];
    log(&format!(
        "mdns: advertising \"{}\" {} on {}:{}",
        service.instance, service.service, service.address, service.port
    ));
    while !stop.load(Ordering::SeqCst) {
        if Instant::now() >= next_announce {
            let _ = socket.send_to(&answer, group);
            announced += 1;
            let gap = if announced < 2 { 1 } else { 60 };
            next_announce = Instant::now() + Duration::from_secs(gap);
        }
        let (n, from) = match socket.recv_from(&mut buf) {
            Ok(got) => got,
            Err(_) => continue, // timeout or interrupted
        };
        let Some(questions) = questions(&buf[..n]) else {
            continue;
        };
        let ours: Vec<&Question> = questions.iter().filter(|q| concerns(&service, q)).collect();
        if ours.is_empty() {
            continue;
        }
        // Legacy unicast resolvers (source port not 5353) and QU questions
        // get a direct reply too.
        if from.port() != MDNS_PORT || ours.iter().any(|q| q.unicast) {
            let _ = socket.send_to(&answer, from);
        }
        if from.port() == MDNS_PORT {
            let _ = socket.send_to(&answer, group);
        }
    }
    let _ = socket.send_to(&response(&service, true), group);
    log("mdns: goodbye sent");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srv_port_reads_our_own_answer() {
        let service = Service {
            instance: "iTunes_Ctrl_ABCDEF".into(),
            service: "_dacp._tcp.local".into(),
            host: "ma.local".into(),
            port: 41234,
            txt: vec![],
            address: Ipv4Addr::new(192, 0, 2, 1),
        };
        let packet = response(&service, false);
        assert_eq!(
            srv_port(&packet, "iTunes_Ctrl_ABCDEF._dacp._tcp.local"),
            Some(41234)
        );
        assert_eq!(
            srv_port(&packet, "iTunes_Ctrl_OTHER._dacp._tcp.local"),
            None
        );
        assert_eq!(
            srv_port(&legacy_query("x.local", TYPE_SRV), "x.local"),
            None
        );
    }

    fn service() -> Service {
        Service {
            instance: "Revox A100".into(),
            service: "_sendspin._tcp.local".into(),
            host: "ls9-player-abc123.local".into(),
            port: 8928,
            txt: vec!["path=/sendspin".into(), "name=Revox A100".into()],
            address: Ipv4Addr::new(192, 0, 2, 7),
        }
    }

    fn query(name: &str, qtype: u16, class: u16) -> Vec<u8> {
        let mut q = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        put_name(&mut q, name);
        put_u16(&mut q, qtype);
        put_u16(&mut q, class);
        q
    }

    #[test]
    fn response_has_five_well_formed_records() {
        let r = response(&service(), false);
        assert_eq!(&r[..12], &[0, 0, 0x84, 0, 0, 0, 0, 5, 0, 0, 0, 0]);
        // Walk the records with the parser's name reader.
        let mut at = 12;
        let mut seen = Vec::new();
        for _ in 0..5 {
            let (name, after) = read_name(&r, at).unwrap();
            let rtype = u16::from_be_bytes([r[after], r[after + 1]]);
            let ttl = u32::from_be_bytes([r[after + 4], r[after + 5], r[after + 6], r[after + 7]]);
            let len = u16::from_be_bytes([r[after + 8], r[after + 9]]) as usize;
            seen.push((name, rtype, ttl, r[after + 10..after + 10 + len].to_vec()));
            at = after + 10 + len;
        }
        assert_eq!(at, r.len());
        assert_eq!(seen[0].0, "_sendspin._tcp.local");
        assert_eq!(seen[0].1, TYPE_PTR);
        assert_eq!(
            read_name(&seen[0].3, 0).unwrap().0,
            "revox a100._sendspin._tcp.local"
        );
        assert_eq!((seen[1].0.as_str(), seen[1].1), (SERVICES, TYPE_PTR));
        assert_eq!(seen[2].1, TYPE_SRV);
        assert_eq!(&seen[2].3[4..6], &8928u16.to_be_bytes());
        assert_eq!(
            read_name(&seen[2].3, 6).unwrap().0,
            "ls9-player-abc123.local"
        );
        assert_eq!(seen[3].1, TYPE_TXT);
        assert_eq!(&seen[3].3[..15], b"\x0epath=/sendspin");
        assert_eq!(
            (seen[4].1, seen[4].2, seen[4].3.as_slice()),
            (TYPE_A, 120, &[192, 0, 2, 7][..])
        );
    }

    #[test]
    fn goodbye_sets_every_ttl_to_zero() {
        let r = response(&service(), true);
        let mut at = 12;
        for _ in 0..5 {
            let (_, after) = read_name(&r, at).unwrap();
            assert_eq!(&r[after + 4..after + 8], &[0, 0, 0, 0]);
            let len = u16::from_be_bytes([r[after + 8], r[after + 9]]) as usize;
            at = after + 10 + len;
        }
    }

    #[test]
    fn matches_the_questions_about_us_only() {
        let s = service();
        let ask = |name: &str, qtype| {
            let q = questions(&query(name, qtype, CLASS_IN)).unwrap();
            concerns(&s, &q[0])
        };
        assert!(ask("_sendspin._tcp.local", TYPE_PTR));
        assert!(ask("_SENDSPIN._tcp.local", TYPE_ANY));
        assert!(ask("_services._dns-sd._udp.local", TYPE_PTR));
        assert!(ask("ls9-player-abc123.local", TYPE_A));
        assert!(!ask("ls9-player-abc123.local", 28)); // AAAA
        assert!(!ask("_airplay._tcp.local", TYPE_PTR));
        assert!(!ask("_sendspin-server._tcp.local", TYPE_PTR));
    }

    #[test]
    fn reads_compressed_names_and_the_unicast_bit() {
        // Two questions; the second points into the first.
        let mut q = vec![0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0];
        put_name(&mut q, "_sendspin._tcp.local");
        put_u16(&mut q, TYPE_PTR);
        put_u16(&mut q, CLASS_IN | UNICAST);
        q.extend_from_slice(&[4, b'h', b'o', b's', b't', 0xC0, 12 + 10]); // host + "_tcp.local"
        put_u16(&mut q, TYPE_A);
        put_u16(&mut q, CLASS_IN);
        let qs = questions(&q).unwrap();
        assert_eq!(qs[0].name, "_sendspin._tcp.local");
        assert!(qs[0].unicast);
        assert_eq!(qs[1].name, "host._tcp.local");
        assert_eq!(qs[1].qtype, TYPE_A);
        assert!(!qs[1].unicast);
    }

    #[test]
    fn responses_loops_and_truncation_are_rejected() {
        let mut response_packet = query("x.local", TYPE_A, CLASS_IN);
        response_packet[2] = 0x84;
        assert!(questions(&response_packet).is_none());
        let looped = [0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0xC0, 12, 0, 1, 0, 1];
        assert!(questions(&looped).is_none());
        assert!(questions(&[0; 5]).is_none());
        let mut cut = query("x.local", TYPE_A, CLASS_IN);
        cut.truncate(cut.len() - 2);
        assert!(questions(&cut).is_none());
    }

    #[test]
    fn names_longer_than_dns_allows_are_rejected() {
        // One long chain of labels, then many questions pointing at it:
        // each 6-byte question would expand into the whole chain.
        let mut q = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        for _ in 0..100 {
            q.push(63);
            q.extend([b'a'; 63]);
        }
        q.extend([0, 0, 1, 0, 1]);
        assert!(questions(&q).is_none());
        // A 63-byte instance plus its service is still a valid name.
        let longest = format!("{}._sendspin._tcp.local", "n".repeat(63));
        assert!(questions(&query(&longest, TYPE_SRV, CLASS_IN)).is_some());
    }

    #[test]
    fn a_long_instance_name_is_cut_between_characters() {
        let mut s = service();
        s.instance = format!("{}ü", "n".repeat(62));
        let r = response(&s, false);
        let (_, after) = read_name(&r, 12).unwrap();
        let (advertised, _) = read_name(&r, after + 10).unwrap();
        assert_eq!(
            advertised,
            format!("{}._sendspin._tcp.local", "n".repeat(62))
        );
        let q = questions(&query(&advertised, TYPE_SRV, CLASS_IN)).unwrap();
        assert!(concerns(&s, &q[0]));
    }
}
