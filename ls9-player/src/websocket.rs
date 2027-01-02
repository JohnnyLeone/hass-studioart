//! Server side of RFC 6455 WebSocket, enough for Sendspin: the HTTP
//! upgrade (refusing requests with an `Origin` header, as the spec
//! requires), masked client frames, fragmented messages, ping/pong and
//! close. Messages are capped so a peer can't make us allocate without
//! bound.

use std::io::{self, Read, Write};

use sha1::{Digest, Sha1};

use crate::b64;

const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// Largest message we accept. A Noise transport message is at most
/// 65535 bytes; cleartext handshake messages are far smaller.
pub const MAX_MESSAGE: usize = 1 << 17;
const MAX_REQUEST: usize = 8192;

const OP_CONTINUATION: u8 = 0;
const OP_TEXT: u8 = 1;
const OP_BINARY: u8 = 2;
const OP_CLOSE: u8 = 8;
const OP_PING: u8 = 9;
const OP_PONG: u8 = 10;

/// `Sec-WebSocket-Accept` for a client key.
pub fn accept_key(key: &str) -> String {
    let mut sha = Sha1::new();
    sha.update(key.trim().as_bytes());
    sha.update(GUID.as_bytes());
    b64::encode_standard(&sha.finalize())
}

/// The parts of an upgrade request we check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub key: Option<String>,
    pub version: Option<String>,
    pub upgrade: bool,
    pub origin: bool,
}

/// Parse the request head (up to the blank line).
pub fn parse_request(head: &str) -> Option<Request> {
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let path = first.next()?.to_string();
    let mut req = Request {
        method,
        path,
        key: None,
        version: None,
        upgrade: false,
        origin: false,
    };
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "sec-websocket-key" => req.key = Some(value.to_string()),
            "sec-websocket-version" => req.version = Some(value.to_string()),
            "upgrade" => req.upgrade = value.eq_ignore_ascii_case("websocket"),
            "origin" => req.origin = true,
            _ => {}
        }
    }
    Some(req)
}

/// Read the request head from the stream, byte by byte so nothing after
/// it is consumed.
fn read_head<S: Read>(stream: &mut S) -> io::Result<String> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_REQUEST {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "request too large",
            ));
        }
        stream.read_exact(&mut byte)?;
        head.push(byte[0]);
    }
    String::from_utf8(head)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "request not UTF-8"))
}

fn refuse<S: Write>(stream: &mut S, status: &str) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )?;
    stream.flush()
}

/// Accept an upgrade for `path`, or answer with an HTTP error and fail.
pub fn accept<S: Read + Write>(stream: &mut S, path: &str) -> io::Result<()> {
    let head = read_head(stream)?;
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_string());
    let Some(req) = parse_request(&head) else {
        refuse(stream, "400 Bad Request")?;
        return Err(bad("malformed request"));
    };
    let request_path = req.path.split('?').next().unwrap_or("");
    if req.method != "GET" || request_path != path {
        refuse(stream, "404 Not Found")?;
        return Err(bad(&format!("{} {}", req.method, req.path)));
    }
    if req.origin {
        refuse(stream, "403 Forbidden")?;
        return Err(bad("upgrade request carries an Origin header"));
    }
    let key = match (&req.key, req.upgrade, req.version.as_deref()) {
        (Some(key), true, Some("13")) => key.clone(),
        _ => {
            refuse(stream, "400 Bad Request")?;
            return Err(bad("not a WebSocket upgrade"));
        }
    };
    write!(
        stream,
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        accept_key(&key)
    )?;
    stream.flush()
}

/// A complete message or a control frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Text(Vec<u8>),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong,
    /// Close frame: status code and reason, when the peer sent them.
    Close(Option<u16>, String),
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

/// Reads frames from a client and assembles messages.
pub struct Reader<R: Read> {
    stream: R,
    partial: Option<(u8, Vec<u8>)>,
}

impl<R: Read> Reader<R> {
    pub fn new(stream: R) -> Self {
        Reader {
            stream,
            partial: None,
        }
    }

    /// The next message or control frame.
    pub fn read_event(&mut self) -> io::Result<Event> {
        loop {
            let mut head = [0u8; 2];
            self.stream.read_exact(&mut head)?;
            let fin = head[0] & 0x80 != 0;
            if head[0] & 0x70 != 0 {
                return Err(invalid("reserved bits set"));
            }
            let opcode = head[0] & 0x0F;
            if head[1] & 0x80 == 0 {
                return Err(invalid("client frame not masked"));
            }
            let mut len = u64::from(head[1] & 0x7F);
            if len == 126 {
                let mut ext = [0u8; 2];
                self.stream.read_exact(&mut ext)?;
                len = u64::from(u16::from_be_bytes(ext));
            } else if len == 127 {
                let mut ext = [0u8; 8];
                self.stream.read_exact(&mut ext)?;
                len = u64::from_be_bytes(ext);
            }
            let control = opcode >= 8;
            if control && (len > 125 || !fin) {
                return Err(invalid("bad control frame"));
            }
            let have = self.partial.as_ref().map_or(0, |(_, d)| d.len());
            // Compare in 64 bits: `usize` has 32 on the LS9.
            if len > (MAX_MESSAGE - have) as u64 {
                return Err(invalid("message too large"));
            }
            let mut mask = [0u8; 4];
            self.stream.read_exact(&mut mask)?;
            let mut payload = vec![0u8; len as usize];
            self.stream.read_exact(&mut payload)?;
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
            match opcode {
                OP_PING => return Ok(Event::Ping(payload)),
                OP_PONG => return Ok(Event::Pong),
                OP_CLOSE => {
                    let code =
                        (payload.len() >= 2).then(|| u16::from_be_bytes([payload[0], payload[1]]));
                    let reason =
                        String::from_utf8_lossy(payload.get(2..).unwrap_or(&[])).into_owned();
                    return Ok(Event::Close(code, reason));
                }
                OP_TEXT | OP_BINARY => {
                    if self.partial.is_some() {
                        return Err(invalid("new message inside a fragmented one"));
                    }
                    if fin {
                        return Ok(message(opcode, payload));
                    }
                    self.partial = Some((opcode, payload));
                }
                OP_CONTINUATION => {
                    let Some((op, mut data)) = self.partial.take() else {
                        return Err(invalid("continuation without a message"));
                    };
                    data.extend_from_slice(&payload);
                    if fin {
                        return Ok(message(op, data));
                    }
                    self.partial = Some((op, data));
                }
                _ => return Err(invalid("unknown opcode")),
            }
        }
    }
}

fn message(opcode: u8, data: Vec<u8>) -> Event {
    if opcode == OP_TEXT {
        Event::Text(data)
    } else {
        Event::Binary(data)
    }
}

/// Write one unmasked frame (server to client).
pub fn write_frame<W: Write>(w: &mut W, opcode: u8, payload: &[u8]) -> io::Result<()> {
    let mut head = Vec::with_capacity(10);
    head.push(0x80 | opcode);
    match payload.len() {
        n if n < 126 => head.push(n as u8),
        n if n <= 0xFFFF => {
            head.push(126);
            head.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            head.push(127);
            head.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    // One write so frames from different threads never interleave when
    // the caller serialises writes per frame.
    head.extend_from_slice(payload);
    w.write_all(&head)?;
    w.flush()
}

pub fn write_text<W: Write>(w: &mut W, text: &[u8]) -> io::Result<()> {
    write_frame(w, OP_TEXT, text)
}

pub fn write_binary<W: Write>(w: &mut W, data: &[u8]) -> io::Result<()> {
    write_frame(w, OP_BINARY, data)
}

pub fn write_pong<W: Write>(w: &mut W, data: &[u8]) -> io::Result<()> {
    write_frame(w, OP_PONG, data)
}

pub fn write_close<W: Write>(w: &mut W) -> io::Result<()> {
    write_frame(w, OP_CLOSE, &[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A fake socket: reads from `input`, collects writes.
    struct Duplex {
        input: Cursor<Vec<u8>>,
        output: Vec<u8>,
    }

    impl Read for Duplex {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.input.read(buf)
        }
    }

    impl Write for Duplex {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.output.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn duplex(input: &[u8]) -> Duplex {
        Duplex {
            input: Cursor::new(input.to_vec()),
            output: Vec::new(),
        }
    }

    fn masked(opcode: u8, fin: bool, payload: &[u8]) -> Vec<u8> {
        let mask = [0x37, 0xfa, 0x21, 0x3d];
        let mut f = vec![if fin { 0x80 } else { 0 } | opcode];
        match payload.len() {
            n if n < 126 => f.push(0x80 | n as u8),
            n => {
                f.push(0x80 | 126);
                f.extend_from_slice(&(n as u16).to_be_bytes());
            }
        }
        f.extend_from_slice(&mask);
        f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        f
    }

    #[test]
    fn rfc6455_accept_key() {
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    const UPGRADE: &str = "GET /sendspin HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";

    #[test]
    fn accepts_an_upgrade_and_leaves_frames_unread() {
        let mut input = UPGRADE.as_bytes().to_vec();
        input.extend_from_slice(&masked(OP_TEXT, true, b"Hello"));
        let mut s = duplex(&input);
        accept(&mut s, "/sendspin").unwrap();
        let reply = String::from_utf8(s.output.clone()).unwrap();
        assert!(reply.starts_with("HTTP/1.1 101"));
        assert!(reply.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n"));
        assert_eq!(
            Reader::new(&mut s).read_event().unwrap(),
            Event::Text(b"Hello".to_vec())
        );
    }

    #[test]
    fn refuses_origin_wrong_path_and_plain_http() {
        let with_origin = UPGRADE.replace("Host: x\r\n", "Host: x\r\nOrigin: http://evil\r\n");
        let mut s = duplex(with_origin.as_bytes());
        assert!(accept(&mut s, "/sendspin").is_err());
        assert!(String::from_utf8_lossy(&s.output).starts_with("HTTP/1.1 403"));

        let mut s = duplex(UPGRADE.replace("/sendspin", "/other").as_bytes());
        assert!(accept(&mut s, "/sendspin").is_err());
        assert!(String::from_utf8_lossy(&s.output).starts_with("HTTP/1.1 404"));

        let mut s = duplex(b"GET /sendspin HTTP/1.1\r\nHost: x\r\n\r\n");
        assert!(accept(&mut s, "/sendspin").is_err());
        assert!(String::from_utf8_lossy(&s.output).starts_with("HTTP/1.1 400"));
    }

    #[test]
    fn rfc6455_masked_hello_frame() {
        let frame = [
            0x81, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58,
        ];
        let mut r = Reader::new(&frame[..]);
        assert_eq!(r.read_event().unwrap(), Event::Text(b"Hello".to_vec()));
    }

    #[test]
    fn assembles_fragments_around_a_ping() {
        let mut input = masked(OP_BINARY, false, b"ab");
        input.extend(masked(OP_PING, true, b"p"));
        input.extend(masked(OP_CONTINUATION, false, b"cd"));
        input.extend(masked(OP_CONTINUATION, true, &[0u8; 300]));
        input.extend(masked(OP_CLOSE, true, b""));
        let mut r = Reader::new(&input[..]);
        assert_eq!(r.read_event().unwrap(), Event::Ping(b"p".to_vec()));
        let Event::Binary(data) = r.read_event().unwrap() else {
            panic!()
        };
        assert_eq!((&data[..4], data.len()), (&b"abcd"[..], 304));
        assert_eq!(r.read_event().unwrap(), Event::Close(None, String::new()));
    }

    #[test]
    fn close_frames_carry_code_and_reason() {
        let mut payload = 1001u16.to_be_bytes().to_vec();
        payload.extend_from_slice(b"going away");
        let input = masked(OP_CLOSE, true, &payload);
        let mut r = Reader::new(&input[..]);
        assert_eq!(
            r.read_event().unwrap(),
            Event::Close(Some(1001), "going away".into())
        );
    }

    #[test]
    fn rejects_unmasked_oversized_and_out_of_order_frames() {
        let unmasked = [0x81, 0x01, b'x'];
        assert!(Reader::new(&unmasked[..]).read_event().is_err());
        let mut huge = vec![0x82, 0x80 | 127];
        huge.extend_from_slice(&(MAX_MESSAGE as u64 + 1).to_be_bytes());
        huge.extend_from_slice(&[0; 4]);
        assert!(Reader::new(&huge[..]).read_event().is_err());
        let stray = masked(OP_CONTINUATION, true, b"x");
        assert!(Reader::new(&stray[..]).read_event().is_err());
    }

    #[test]
    fn server_frames_are_unmasked_with_extended_lengths() {
        let mut out = Vec::new();
        write_binary(&mut out, &[7; 200]).unwrap();
        assert_eq!(&out[..4], &[0x82, 126, 0, 200]);
        assert_eq!(out.len(), 4 + 200);
        let mut out = Vec::new();
        write_text(&mut out, b"hi").unwrap();
        assert_eq!(out, [0x81, 2, b'h', b'i']);
    }

    #[test]
    fn a_64_bit_length_is_checked_before_it_is_narrowed() {
        // On 32-bit targets this length used to narrow to 1.
        let mut frame = vec![0x82, 0x80 | 127];
        frame.extend_from_slice(&((1u64 << 32) + 1).to_be_bytes());
        frame.extend_from_slice(&[0, 0, 0, 0, b'x']);
        let error = Reader::new(&frame[..]).read_event().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
