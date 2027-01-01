//! One explicitly authorized connection on the exclusive HCI user socket.
//! No daemon, persistent settings, saved keys or automatic pairing.
use super::{
    audio::{Audio, LEAD_US},
    controller::{self, Info, Radio},
    host::{Error, Incoming, Session, State},
};
use crate::{
    player::{FocusEvents, Output},
    source::Host,
};
use std::io::{self, Read, Write};

/// The LS9 uses poll(2), a monotonic clock and a controlling terminal.
/// Tests drive the same loop using scripted packets and a virtual clock.
pub trait Interface<C> {
    fn now_us(&self) -> i64;
    fn readable(&mut self, channel: &C, timeout_ms: i32) -> io::Result<bool>;
    /// None means no decision yet. Never block the radio on the prompt.
    fn compare(&mut self, value: u32) -> io::Result<Option<bool>>;
}

pub fn peer_address(value: &str) -> Option<[u8; 6]> {
    let mut addr = [0; 6];
    let mut parts = value.split(':');
    for byte in addr.iter_mut().rev() {
        let field = parts.next()?;
        if field.len() != 2 || !field.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        *byte = u8::from_str_radix(field, 16).ok()?;
    }
    (parts.next().is_none() && addr != [0; 6] && addr != [255; 6]).then_some(addr)
}

/// Re-enter the displayed six digits. Any other completed line declines.
pub fn matches_number(value: u32, line: &[u8]) -> bool {
    value < 1_000_000
        && line
            .strip_suffix(b"\n")
            .is_some_and(|s| s.strip_suffix(b"\r").unwrap_or(s) == format!("{value:06}").as_bytes())
}

fn receive<'a, C: Read>(
    channel: &mut C,
    ui: &mut impl Interface<C>,
    buf: &'a mut [u8],
    wait: i32,
) -> io::Result<Option<&'a [u8]>> {
    if !ui.readable(channel, wait)? {
        return Ok(None);
    }
    let n = channel.read(buf)?;
    if n == 0 {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
    }
    let packet = &buf[..n];
    if matches!(packet, [4, 0x10 | 0x1a, ..]) {
        return Err(io::Error::other("Bluetooth controller error or overflow"));
    }
    Ok(Some(packet))
}

fn connect<C: Read + Write>(
    channel: &mut C,
    ui: &mut impl Interface<C>,
    peer: [u8; 6],
    info: &Info,
    stop: fn() -> bool,
) -> io::Result<Option<Session>> {
    let start = ui.now_us();
    let mut buf = [0; 2048];
    let mut pending = None;
    let mut deadline = start + 60_000_000;
    while !stop() {
        if ui.now_us() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Bluetooth connection timed out",
            ));
        }
        let Some(packet) = receive(channel, ui, &mut buf, 50)? else {
            continue;
        };
        let now = ui.now_us() as u64 / 1000;
        if let Some(ref mut link) = pending {
            if matches!(packet, [4, 3 | 15, ..])
                && let Some(s) = Incoming::event(link, packet, info, 50, now)
                    .map_err(|_| io::Error::other("Bluetooth connection failed"))?
            {
                return Ok(Some(s));
            }
        } else if let Ok((link, accept)) = Incoming::accept(peer, packet, now) {
            // Stop announcing before accepting the selected phone.
            controller::scan(channel, false)?;
            controller::send(channel, &accept)?;
            pending = Some(link);
            deadline = ui.now_us() + 10_000_000;
        }
    }
    Ok(None)
}

fn stream<C: Read + Write, F: FocusEvents, O: Output>(
    channel: &mut C,
    ui: &mut impl Interface<C>,
    mut session: Session,
    host: &Host<F, O>,
) -> io::Result<()> {
    let mut buf = [0; 2048];
    let mut audio = Audio::new();
    let mut command_since = None;
    let mut failure = None;
    loop {
        let now = ui.now_us();
        let ms = now as u64 / 1000;
        if (host.should_stop)() {
            session.close();
        }
        session.tick(ms);
        if let State::Confirm(number) = session.state()
            && let Some(accept) = ui.compare(number)?
        {
            session
                .confirm(number, accept, ms)
                .map_err(|_| io::Error::other("pairing confirmation expired"))?;
        }
        audio.pump(host, &mut session, || ui.now_us())?;
        while let Some(packet) = session.next_packet() {
            controller::send(channel, &packet)?;
            if packet[0] == 1 {
                command_since = Some(ui.now_us());
            }
        }
        if session.pending_command() {
            if ui.now_us() - *command_since.get_or_insert(now) > 2_000_000 {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "HCI command timed out",
                ));
            }
        } else {
            command_since = None;
            if session.state() == State::Closed {
                return failure.map_or(Ok(()), Err);
            }
        }
        let wait = if session.streaming() { 5 } else { 50 };
        let Some(packet) = receive(channel, ui, &mut buf, wait)? else {
            continue;
        };
        let now = ui.now_us();
        let result = session.receive(packet, now as u64 / 1000, now + LEAD_US);
        // Link-key notification bytes never enter the log or a saved bond.
        buf.fill(0);
        match result {
            Ok(()) | Err(Error::Media(_)) => {}
            Err(error) => {
                failure = Some(io::Error::other(format!(
                    "Bluetooth session failed ({error:?})"
                )));
                session.close();
            }
        }
    }
}

/// One bounded pairing window. Always release the descriptor and attempt a
/// controller reset even if startup, focus acquisition or packet I/O fails.
pub fn run<R: Radio, F: FocusEvents, O: Output>(
    radio: &R,
    ui: &mut impl Interface<R::Channel>,
    peer: [u8; 6],
    host: Host<F, O>,
) -> io::Result<()> {
    let mut channel = controller::claim(radio)?;
    let result = (|| {
        let info = controller::initialize(&mut channel)?;
        (host.log)("Bluetooth ready for the selected phone for 60 seconds");
        if let Some(session) = connect(&mut channel, ui, peer, &info, host.should_stop)? {
            stream(&mut channel, ui, session, &host)?;
        }
        Ok(())
    })();
    let reset = controller::reset(&mut channel);
    drop(channel);
    let restored = controller::check(radio);
    result.and(reset).and(restored)
}
