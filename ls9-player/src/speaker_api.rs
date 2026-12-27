//! The A100's own control API on port 50007, used from inside the speaker:
//! read its name and volume, follow volume changes, set the volume.
//!
//! Frames are `[length u16][group u16][cmd u8][payload]`, big-endian, the
//! same the Home Assistant integration and the Studioart app use
//! (docs/PROTOCOL.md). Every reply is fanned out to all open connections,
//! and group 2 `0x29` is pushed on every volume change (knob, app, AirPlay),
//! so one open connection sees all changes.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::json::{self, Value};

pub const CONTROL_PORT: u16 = 50007;
const GROUP: u16 = 2;
/// Volume push and the ack of a volume set: one byte, 0-100.
const VOLUME_PUSH: u8 = 0x29;
const VOLUME_SET: u8 = 0x2A;
const WAKE: u8 = 0x33;
const STATUS_GET: u8 = 0x37;
/// Device status JSON: `Name`, `volume`, `STBY`, ...
const STATUS_REPLY: u8 = 0x38;
const STATUS_INTERVAL: Duration = Duration::from_secs(5);
const RECONNECT_DELAY: Duration = Duration::from_secs(3);

/// Build one frame.
pub fn frame(group: u16, cmd: u8, payload: &[u8]) -> Vec<u8> {
    let length = (2 + 1 + payload.len()) as u16;
    let mut out = Vec::with_capacity(2 + length as usize);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(&group.to_be_bytes());
    out.push(cmd);
    out.extend_from_slice(payload);
    out
}

/// One received frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub group: u16,
    pub cmd: u8,
    pub payload: Vec<u8>,
}

/// Take every complete frame from the front of `buf`, leaving a partial
/// one in place. Frames too short to hold group and cmd are skipped.
pub fn take_frames(buf: &mut Vec<u8>) -> Vec<Frame> {
    let mut frames = Vec::new();
    let mut at = 0;
    while buf.len() >= at + 2 {
        let length = u16::from_be_bytes([buf[at], buf[at + 1]]) as usize;
        if buf.len() < at + 2 + length {
            break;
        }
        let body = &buf[at + 2..at + 2 + length];
        if body.len() >= 3 {
            frames.push(Frame {
                group: u16::from_be_bytes([body[0], body[1]]),
                cmd: body[2],
                payload: body[3..].to_vec(),
            });
        }
        at += 2 + length;
    }
    buf.drain(..at);
    frames
}

/// What the speaker reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    Volume(u8),
    Name(String),
}

/// Updates carried by a frame, if any.
pub fn updates(frame: &Frame) -> Vec<Update> {
    if frame.group != GROUP {
        return Vec::new();
    }
    match frame.cmd {
        VOLUME_PUSH => frame
            .payload
            .first()
            .filter(|&&v| v <= 100)
            .map(|&v| vec![Update::Volume(v)])
            .unwrap_or_default(),
        STATUS_REPLY => {
            let Some(status) = std::str::from_utf8(&frame.payload)
                .ok()
                .and_then(|t| json::parse(t).ok())
            else {
                return Vec::new();
            };
            let mut out = Vec::new();
            if let Some(name) = status.get("Name").and_then(Value::as_str)
                && !name.is_empty()
            {
                out.push(Update::Name(name.to_string()));
            }
            if let Some(v) = status.get("volume").and_then(Value::as_i64)
                && (0..=100).contains(&v)
            {
                out.push(Update::Volume(v as u8));
            }
            out
        }
        _ => Vec::new(),
    }
}

/// A connection to the local control port that reconnects by itself.
pub struct Speaker {
    writer: Arc<Mutex<Option<TcpStream>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Speaker {
    /// Connect to `host` and hand every update to `on_update`.
    pub fn start(
        host: &str,
        on_update: impl Fn(Update) + Send + 'static,
        log: fn(&str),
    ) -> Speaker {
        let writer = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let (w, s, host) = (Arc::clone(&writer), Arc::clone(&stop), host.to_string());
        let thread = thread::spawn(move || run(&host, &w, &s, &on_update, log));
        Speaker {
            writer,
            stop,
            thread: Some(thread),
        }
    }

    fn send(&self, bytes: &[u8]) -> io::Result<()> {
        let mut guard = self.writer.lock().expect("writer");
        match guard.as_mut() {
            Some(stream) => stream.write_all(bytes),
            None => Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "control port not connected",
            )),
        }
    }

    /// Set the speaker's volume, 0-100. The speaker answers with a `0x29`
    /// push, which arrives as an [`Update::Volume`].
    pub fn set_volume(&self, volume: u8) -> io::Result<()> {
        self.send(&frame(GROUP, VOLUME_SET, &[volume.min(100)]))
    }

    /// V44 takes an empty wake frame. There is no reply or power readback.
    pub fn wake(&self) -> io::Result<()> {
        self.send(&frame(GROUP, WAKE, &[]))
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(stream) = self.writer.lock().expect("writer").take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(
    host: &str,
    writer: &Mutex<Option<TcpStream>>,
    stop: &AtomicBool,
    on_update: &dyn Fn(Update),
    log: fn(&str),
) {
    let mut announced = false;
    while !stop.load(Ordering::SeqCst) {
        let stream = match TcpStream::connect((host, CONTROL_PORT)) {
            Ok(s) => s,
            Err(e) => {
                if !announced {
                    log(&format!("speaker: control port unavailable: {e}"));
                    announced = true;
                }
                thread::sleep(RECONNECT_DELAY);
                continue;
            }
        };
        announced = false;
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        // A local control write must not stall a pending Play indefinitely.
        let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
        let _ = stream.set_nodelay(true);
        let Ok(mut reader) = stream.try_clone() else {
            thread::sleep(RECONNECT_DELAY);
            continue;
        };
        *writer.lock().expect("writer") = Some(stream);
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut next_status = Instant::now();
        loop {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            if Instant::now() >= next_status {
                let sent = writer
                    .lock()
                    .expect("writer")
                    .as_mut()
                    .map(|s| s.write_all(&frame(GROUP, STATUS_GET, &[])));
                if !matches!(sent, Some(Ok(()))) {
                    break;
                }
                next_status = Instant::now() + STATUS_INTERVAL;
            }
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    // A frame never exceeds 64 KiB; anything bigger is junk.
                    if buf.len() > 1 << 17 {
                        buf.clear();
                    }
                    for frame in take_frames(&mut buf) {
                        for update in updates(&frame) {
                            on_update(update);
                        }
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => break,
            }
        }
        *writer.lock().expect("writer") = None;
        if !stop.load(Ordering::SeqCst) {
            thread::sleep(RECONNECT_DELAY);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_match_the_integration() {
        // group 2, set 0x2A, volume 37: what the app and Home Assistant send.
        assert_eq!(frame(2, 0x2A, &[37]), [0, 4, 0, 2, 0x2A, 37]);
        assert_eq!(frame(2, 0x37, &[]), [0, 3, 0, 2, 0x37]);
        assert_eq!(frame(GROUP, WAKE, &[]), [0, 3, 0, 2, 0x33]);
    }

    #[test]
    fn frames_are_split_and_partial_ones_kept() {
        let mut buf = frame(2, 0x29, &[44]);
        buf.extend(frame(0x00FF, 0xFF, b"{\"cmd\":\"set volume:44 OK\"}"));
        let partial = frame(2, 0x29, &[45]);
        buf.extend_from_slice(&partial[..3]);
        let frames = take_frames(&mut buf);
        assert_eq!(frames.len(), 2);
        assert_eq!(
            frames[0],
            Frame {
                group: 2,
                cmd: 0x29,
                payload: vec![44]
            }
        );
        assert_eq!(buf, partial[..3]);
        buf.extend_from_slice(&partial[3..]);
        assert_eq!(take_frames(&mut buf)[0].payload, [45]);
        assert!(buf.is_empty());
    }

    #[test]
    fn volume_pushes_and_status_become_updates() {
        assert_eq!(
            updates(&Frame {
                group: 2,
                cmd: 0x29,
                payload: vec![31]
            }),
            [Update::Volume(31)]
        );
        assert!(
            updates(&Frame {
                group: 2,
                cmd: 0x29,
                payload: vec![130]
            })
            .is_empty()
        );
        assert!(
            updates(&Frame {
                group: 3,
                cmd: 0x29,
                payload: vec![31]
            })
            .is_empty()
        );
        let status = br#"{"SSID":"x","Name":"K\u00fcche","volume":22,"STBY":0}"#;
        assert_eq!(
            updates(&Frame {
                group: 2,
                cmd: 0x38,
                payload: status.to_vec()
            }),
            [Update::Name("Küche".into()), Update::Volume(22)]
        );
        assert!(
            updates(&Frame {
                group: 2,
                cmd: 0x38,
                payload: b"not json".to_vec()
            })
            .is_empty()
        );
    }
}
