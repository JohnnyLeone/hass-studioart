//! Push events from the LS9's LUCI port (7777, Libre's protocol on the
//! Linux board): which source holds the speaker's output.
//!
//! The player listens for the current source (ops `0x0A` and `0x32`) and
//! `Play Status` (op `0x33`: 0 playing, 1 stopped, 2 paused). When another
//! source (AirPlay, a URL the Home Assistant integration plays) took the
//! output and then stops, the player can ask the server to resume its
//! queue. The URL player keeps the output after its clip ends and only
//! reports "stopped" (seen on the A100, 2026-12-23); the source does not
//! return to 0.
//!
//! Frames, as documented for the Home Assistant integration
//! (`custom_components/revox_studioart/api.py`, docs/PROTOCOL.md):
//!
//! - client to speaker: `[00 00 VV][op u8][00 00 00 00][len u16 LE][payload]`
//! - speaker to client: `[00 00 VV][op u16 BE][status][crc u16 BE][len u16 BE][payload]`
//!
//! The CRC is CRC-16/XMODEM over the header without the CRC field, plus the
//! payload; 0 means the speaker did not compute one. Status 2 marks a
//! request echo, not a push.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const LUCI_PORT: u16 = 7777;
/// Subscribe, as the official app does on connect.
const HANDSHAKE: u8 = 0x03;
/// Volume query (version 1): a harmless poke that keeps the link checked.
const VOLUME: u8 = 0x40;
/// `IsAllowedRequest`: the source asking for the output, sent first.
const SOURCE_REQUEST: u16 = 0x0A;
const CURRENT_SOURCE: u16 = 0x32;
const PLAY_STATUS: u16 = 0x33;
/// `Play Status` value of a source that stopped.
pub const STOPPED: u32 = 1;
const HEADER: usize = 10;
const MAX_PAYLOAD: usize = 64 * 1024;
const RECONNECT_DELAY: Duration = Duration::from_secs(5);
const POKE_EVERY: Duration = Duration::from_secs(30);

/// A client request frame.
pub fn request(op: u8, version: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0, 0, version, op, 0, 0, 0, 0];
    out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// CRC-16/XMODEM (poly 0x1021, init 0), as Python's `binascii.crc_hqx(.., 0)`.
pub fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &byte in data {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub op: u16,
    pub status: u8,
    pub payload: Vec<u8>,
}

/// Take every complete speaker frame off the front of `buf`. Bytes that
/// cannot start a frame are skipped one at a time to find the next one;
/// frames with a wrong CRC are dropped.
pub fn parse(buf: &mut Vec<u8>) -> Vec<Frame> {
    let mut frames = Vec::new();
    let mut at = 0;
    while buf.len() - at >= HEADER {
        let h = &buf[at..at + HEADER];
        if h[0] != 0 || h[1] != 0 {
            at += 1;
            continue;
        }
        let len = usize::from(u16::from_be_bytes([h[8], h[9]]));
        if len > MAX_PAYLOAD {
            at += 1;
            continue;
        }
        if buf.len() - at < HEADER + len {
            break;
        }
        let payload = buf[at + HEADER..at + HEADER + len].to_vec();
        let crc = u16::from_be_bytes([h[6], h[7]]);
        let checked = [&h[..6], &h[8..], &payload[..]].concat();
        if crc == 0 || crc == crc16(&checked) {
            frames.push(Frame {
                op: u16::from_be_bytes([h[3], h[4]]),
                status: h[5],
                payload,
            });
        }
        at += HEADER + len;
    }
    buf.drain(..at);
    frames
}

/// What a push says about the output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Push {
    /// The source holding (or asking for) the output; 0 when none.
    Source(u32),
    /// The current source's play status: 0 playing, 1 stopped, 2 paused.
    PlayStatus(u32),
}

/// The push a frame carries, if it is one the player follows.
pub fn push(frame: &Frame) -> Option<Push> {
    if frame.status == 2 {
        return None;
    }
    let number: u32 = std::str::from_utf8(&frame.payload)
        .ok()?
        .trim()
        .parse()
        .ok()?;
    match frame.op {
        SOURCE_REQUEST | CURRENT_SOURCE => Some(Push::Source(number)),
        PLAY_STATUS => Some(Push::PlayStatus(number)),
        _ => None,
    }
}

/// A reconnecting listener for the speaker's source changes.
pub struct Events {
    stream: Arc<Mutex<Option<TcpStream>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Events {
    pub fn start(host: &str, on_push: impl Fn(Push) + Send + 'static, log: fn(&str)) -> Events {
        let stream = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let (st, sp, host) = (Arc::clone(&stream), Arc::clone(&stop), host.to_string());
        let thread = thread::spawn(move || run(&host, &st, &sp, &on_push, log));
        Events {
            stream,
            stop,
            thread: Some(thread),
        }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(s) = self.stream.lock().expect("stream").take() {
            let _ = s.shutdown(Shutdown::Both);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(
    host: &str,
    slot: &Mutex<Option<TcpStream>>,
    stop: &AtomicBool,
    on_push: &dyn Fn(Push),
    log: fn(&str),
) {
    let mut announced = false;
    while !stop.load(Ordering::SeqCst) {
        match listen(host, slot, stop, on_push) {
            Ok(()) => {}
            Err(e) if !announced => {
                log(&format!("luci: event port unavailable: {e}"));
                announced = true;
            }
            Err(_) => {}
        }
        *slot.lock().expect("stream") = None;
        if !stop.load(Ordering::SeqCst) {
            thread::sleep(RECONNECT_DELAY);
        }
    }
}

fn listen(
    host: &str,
    slot: &Mutex<Option<TcpStream>>,
    stop: &AtomicBool,
    on_push: &dyn Fn(Push),
) -> io::Result<()> {
    let mut stream = TcpStream::connect((host, LUCI_PORT))?;
    stream.set_read_timeout(Some(Duration::from_secs(1)))?;
    *slot.lock().expect("stream") = Some(stream.try_clone()?);
    stream.write_all(&request(HANDSHAKE, 2, &[]))?;
    stream.write_all(&request(VOLUME, 1, &[]))?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut poked = Instant::now();
    while !stop.load(Ordering::SeqCst) {
        match stream.read(&mut chunk) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed")),
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                for frame in parse(&mut buf) {
                    if let Some(p) = push(&frame) {
                        on_push(p);
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(e) => return Err(e),
        }
        if poked.elapsed() > POKE_EVERY {
            stream.write_all(&request(VOLUME, 1, &[]))?;
            poked = Instant::now();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A speaker frame with a correct CRC.
    fn speaker_frame(op: u16, status: u8, payload: &[u8]) -> Vec<u8> {
        let mut head = vec![0, 0, 2];
        head.extend_from_slice(&op.to_be_bytes());
        head.push(status);
        let len = (payload.len() as u16).to_be_bytes();
        let crc = crc16(&[&head[..], &len[..], payload].concat());
        let mut out = head;
        out.extend_from_slice(&crc.to_be_bytes());
        out.extend_from_slice(&len);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn requests_match_the_integration_framing() {
        assert_eq!(request(0x03, 2, &[]), [0, 0, 2, 3, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            request(0x6A, 2, b"ab"),
            [0, 0, 2, 0x6A, 0, 0, 0, 0, 2, 0, b'a', b'b']
        );
    }

    #[test]
    fn crc_is_xmodem() {
        // The CRC-16/XMODEM check value.
        assert_eq!(crc16(b"123456789"), 0x31C3);
    }

    #[test]
    fn source_pushes_are_parsed_across_reads_and_noise() {
        let mut stream = vec![0xFF, 0x12]; // garbage before a frame
        stream.extend(speaker_frame(0x32, 0, b"17"));
        stream.extend(speaker_frame(0x33, 0, b"0"));
        let mut bad = speaker_frame(0x32, 0, b"25");
        bad[6] ^= 0xFF; // wrong CRC: dropped
        stream.extend(bad);
        stream.extend(speaker_frame(0x32, 2, b"31")); // an echo, not a push
        stream.extend(speaker_frame(0x32, 0, b"0"));
        // Delivered in two reads, split inside a frame.
        let (a, b) = stream.split_at(15);
        let mut buf = a.to_vec();
        let mut frames = parse(&mut buf);
        buf.extend_from_slice(b);
        frames.extend(parse(&mut buf));
        assert!(buf.is_empty());
        let pushes: Vec<Push> = frames.iter().filter_map(super::push).collect();
        assert_eq!(
            pushes,
            [Push::Source(17), Push::PlayStatus(0), Push::Source(0)]
        );
        assert_eq!(frames.len(), 4);
    }
}
