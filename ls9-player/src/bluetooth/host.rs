//! Packet interface for a single selected peer on an SSP-enabled BR/EDR
//! controller. Supply one H4 packet per receive and drain next_packet
//! after every event. The caller owns the HCI descriptor and monotonic clock.
pub use super::pairing::State;
use super::{
    MediaError,
    controller::Info,
    l2cap::{Frame, Link, MTU},
    pairing::Pairing,
};
use crate::{control::Control, playout::Playout};
use std::collections::VecDeque;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Controller,
    Command,
    Pairing,
    Packet,
    Backpressure,
    Media(MediaError),
}

/// One incoming connection. The controller must already be initialized
/// and have a command credit. Only accept the explicitly selected peer.
pub struct Incoming {
    peer: [u8; 6],
    expires: u64,
    accepted: bool,
}

impl Incoming {
    pub fn accept(peer: [u8; 6], request: &[u8], now_ms: u64) -> Result<(Self, Vec<u8>), Error> {
        if !matches!(request, [4, 4, 10, .., 1]) || request.len() != 13 || request[3..9] != peer {
            return Err(Error::Controller);
        }
        let mut command = vec![1, 9, 4, 7];
        command.extend(peer);
        command.push(1); // Accept Connection Request, remain peripheral
        Ok((
            Self {
                peer,
                expires: now_ms.saturating_add(10_000),
                accepted: false,
            },
            command,
        ))
    }

    /// Feed the matching command status and connection complete events.
    /// Discard this attempt on error or after receiving the session.
    pub fn event(
        &mut self,
        packet: &[u8],
        info: &Info,
        volume: u8,
        now_ms: u64,
    ) -> Result<Option<Session>, Error> {
        if now_ms >= self.expires {
            return Err(Error::Controller);
        }
        match packet {
            [4, 15, 4, 0, 1..=255, 9, 4] if !self.accepted => {
                self.accepted = true;
                Ok(None)
            }
            [4, 3, 11, 0, a, b, addr @ .., 1, 0] if self.accepted && addr == self.peer => {
                self.expires = 0;
                Session::new(
                    info,
                    u16::from_le_bytes([*a, *b]),
                    self.peer,
                    volume,
                    now_ms,
                )
                .map(Some)
            }
            _ => {
                self.expires = 0;
                Err(Error::Controller)
            }
        }
    }
}

pub struct Session {
    pairing: Pairing,
    link: Link,
    input: Vec<u8>,
    acl_bytes: usize,
    credits: u16,
    capacity: u16,
    outbound: VecDeque<Vec<u8>>,
    offset: usize,
}

impl Session {
    /// Start authentication only for the selected peer, in controller byte
    /// order, on a fresh ACL handle. No radio, key store or file access here.
    pub fn new(
        info: &Info,
        handle: u16,
        peer: [u8; 6],
        volume: u8,
        now_ms: u64,
    ) -> Result<Self, Error> {
        if handle > 0x0eff || info.acl_bytes < 4 || info.acl_packets == 0 {
            return Err(Error::Controller);
        }
        Ok(Self {
            pairing: Pairing::new(handle, peer, now_ms),
            link: Link::new(volume),
            input: vec![],
            acl_bytes: info.acl_bytes.into(),
            credits: info.acl_packets,
            capacity: info.acl_packets,
            outbound: VecDeque::new(),
            offset: 0,
        })
    }

    pub fn state(&self) -> State {
        self.pairing.state
    }
    pub fn streaming(&self) -> bool {
        self.link.sink.state() == super::avdtp::State::Streaming
    }

    pub(super) fn close(&mut self) {
        self.pairing.close(true);
        self.clear_if_closed();
    }

    pub(super) fn pending_command(&self) -> bool {
        self.pairing.busy()
    }
    pub fn volume(&self) -> u8 {
        self.link.volume
    }
    pub fn output(&mut self) -> &mut Playout {
        &mut self.link.sink.output
    }

    pub fn confirm(&mut self, value: u32, accept: bool, now_ms: u64) -> Result<(), Error> {
        self.tick(now_ms);
        let result = self.pairing.confirm(value, accept);
        self.clear_if_closed();
        result
    }

    fn clear_if_closed(&mut self) {
        if self.state() == State::Closed {
            self.link = Link::new(self.volume());
            self.input.clear();
            self.outbound.clear();
            self.offset = 0;
        }
    }

    pub fn tick(&mut self, now_ms: u64) {
        self.pairing.tick(now_ms);
        if self.link.timed_out(now_ms) {
            self.pairing.close(true);
        }
        self.clear_if_closed();
    }

    pub fn control(&mut self, key: Control) -> Result<(), Error> {
        let packets = self.link.keys(key).ok_or(Error::Controller)?;
        self.queue(&packets)
    }

    pub fn set_volume(&mut self, value: u8) -> Result<(), Error> {
        if let Some(frame) = self.link.set_volume(value) {
            self.queue(&[frame])?;
        }
        Ok(())
    }

    fn queue(&mut self, frames: &[Frame]) -> Result<(), Error> {
        if self.outbound.len() + frames.len() > 32 {
            return Err(Error::Backpressure);
        }
        for (cid, body) in frames {
            let mut frame = Vec::with_capacity(body.len() + 4);
            frame.extend((body.len() as u16).to_le_bytes());
            frame.extend(cid.to_le_bytes());
            frame.extend(body);
            self.outbound.push_back(frame);
        }
        Ok(())
    }

    /// The caller must send the returned packet exactly once or discard
    /// the session. Commands and ACL use independent controller credits.
    pub fn next_packet(&mut self) -> Option<Vec<u8>> {
        if let Some(command) = self.pairing.next() {
            return Some(command);
        }
        if self.credits == 0 {
            return None;
        }
        let frame = self.outbound.front()?;
        let end = frame.len().min(self.offset + self.acl_bytes);
        let flags = if self.offset == 0 { 0x2000 } else { 0x1000 };
        let mut packet = vec![2];
        packet.extend((self.pairing.handle | flags).to_le_bytes());
        packet.extend(((end - self.offset) as u16).to_le_bytes());
        packet.extend(&frame[self.offset..end]);
        self.credits -= 1;
        self.offset = end;
        if end == frame.len() {
            self.outbound.pop_front();
            self.offset = 0;
        }
        Some(packet)
    }

    pub fn receive(&mut self, packet: &[u8], now_ms: u64, play_at_us: i64) -> Result<(), Error> {
        self.tick(now_ms);
        let result = match packet {
            [4, code, n, args @ ..] if *n as usize == args.len() => {
                if *code == 0x13 {
                    self.completed(args)
                } else {
                    self.pairing.event(*code, args)
                }
            }
            [2, a, b, c, d, data @ ..]
                if u16::from_le_bytes([*c, *d]) as usize == data.len()
                    && self.state() != State::Closed =>
            {
                self.acl(u16::from_le_bytes([*a, *b]), data, now_ms, play_at_us)
            }
            // The phone keeps sending media until our close completes.
            [2, ..] if self.state() == State::Closed => Ok(()),
            _ => Err(Error::Packet),
        };
        if matches!(
            result,
            Err(Error::Command | Error::Pairing | Error::Backpressure)
        ) {
            self.pairing.close(true);
        }
        self.clear_if_closed();
        result
    }

    fn completed(&mut self, args: &[u8]) -> Result<(), Error> {
        let Some((&count, pairs)) = args.split_first() else {
            return Err(Error::Packet);
        };
        if pairs.len() != count as usize * 4 {
            return Err(Error::Packet);
        }
        let mut credits = self.credits;
        for pair in pairs.as_chunks::<4>().0 {
            if u16::from_le_bytes([pair[0], pair[1]]) == self.pairing.handle {
                credits = credits
                    .checked_add(u16::from_le_bytes([pair[2], pair[3]]))
                    .filter(|&n| n <= self.capacity)
                    .ok_or(Error::Packet)?;
            }
        }
        self.credits = credits;
        Ok(())
    }

    fn acl(&mut self, flags: u16, data: &[u8], now_ms: u64, deadline: i64) -> Result<(), Error> {
        if flags & 0xcfff != self.pairing.handle {
            return Err(Error::Packet);
        }
        match flags >> 12 {
            0 | 2 => self.input.clear(),
            1 if !self.input.is_empty() => {}
            _ => return Err(Error::Packet),
        }
        if data.is_empty() || self.input.len() + data.len() > MTU + 4 {
            self.input.clear();
            return Err(Error::Packet);
        }
        self.input.extend(data);
        let [a, b, c, d, body @ ..] = self.input.as_slice() else {
            return Ok(());
        };
        let len = u16::from_le_bytes([*a, *b]) as usize;
        if len > MTU || body.len() > len {
            self.input.clear();
            return Err(Error::Packet);
        }
        if body.len() < len {
            return Ok(());
        }
        let frames = self.link.receive(
            u16::from_le_bytes([*c, *d]),
            body,
            self.pairing.state == State::Encrypted,
            now_ms,
            deadline,
        );
        self.input.clear();
        self.queue(&frames.map_err(Error::Media)?)
    }
}
