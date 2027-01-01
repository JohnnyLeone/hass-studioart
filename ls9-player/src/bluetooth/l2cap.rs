//! Incoming BR/EDR Basic Mode channels for one ACL link. Both configuration
//! directions must succeed before a channel can reach its profile.
use super::{
    MediaError,
    avdtp::{Sink, State},
    avrcp::Remote,
    sdp::Server,
};
use crate::control::Control;

pub(super) const MTU: usize = 1024;
pub(super) type Frame = (u16, Vec<u8>);
const SIGNAL: u16 = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Discovery,
    Control,
    Signal,
    Media,
}

struct Channel {
    kind: Kind,
    local: u16,
    peer: u16,
    request: u8,
    expires: u64,
    mtu: usize,
    local_ok: bool,
    peer_ok: bool,
}
impl Channel {
    fn ready(&self) -> bool {
        self.local_ok && self.peer_ok
    }
}

#[derive(Default)]
pub(super) struct Link {
    channels: Vec<Channel>,
    serial: u8,
    opening_until: Option<u64>,
    discovery: Server,
    remote: Remote,
    pub sink: Sink,
    pub volume: u8,
}

fn le(data: &[u8]) -> u16 {
    u16::from_le_bytes([data[0], data[1]])
}

fn signal(code: u8, id: u8, words: &[u16]) -> Frame {
    let mut packet = vec![code, id, (words.len() * 2) as u8, 0];
    for word in words {
        packet.extend(word.to_le_bytes());
    }
    (SIGNAL, packet)
}

impl Link {
    pub fn timed_out(&self, now: u64) -> bool {
        self.opening_until.is_some_and(|end| now >= end)
            || self.channels.iter().any(|c| !c.ready() && now >= c.expires)
    }

    pub fn new(volume: u8) -> Self {
        Self {
            volume: volume.min(100),
            ..Self::default()
        }
    }

    fn peer(&self, kind: Kind) -> Option<u16> {
        self.channels
            .iter()
            .find(|c| c.kind == kind && c.ready())
            .map(|c| c.peer)
    }

    pub fn keys(&mut self, control: Control) -> Option<[Frame; 2]> {
        let cid = self.peer(Kind::Control)?;
        Some(self.remote.keys(control).map(|p| (cid, p)))
    }

    pub fn set_volume(&mut self, volume: u8) -> Option<Frame> {
        let value = volume.min(100);
        if self.volume == value {
            return None;
        }
        self.volume = value;
        Some((self.peer(Kind::Control)?, self.remote.changed(value)?))
    }

    pub fn receive(
        &mut self,
        cid: u16,
        body: &[u8],
        secure: bool,
        now: u64,
        deadline: i64,
    ) -> Result<Vec<Frame>, MediaError> {
        let mut out = vec![];
        if cid == SIGNAL {
            let mut rest = body;
            // Do not process a partial tail or generate unbounded replies.
            for _ in 0..8 {
                let [code, id, a, b, data @ ..] = rest else {
                    break;
                };
                let Some((args, tail)) =
                    data.split_at_checked(u16::from_le_bytes([*a, *b]) as usize)
                else {
                    break;
                };
                if *id != 0 {
                    self.command(*code, *id, args, secure, now, &mut out);
                }
                rest = tail;
            }
        } else if let Some(ch) = self.channels.iter().find(|c| c.local == cid && c.ready()) {
            if ch.kind != Kind::Discovery && !secure {
                return Ok(out);
            }
            let peer = ch.peer;
            let response = match ch.kind {
                Kind::Discovery => self.discovery.reply(body, ch.mtu),
                Kind::Control => self.remote.receive(body, &mut self.volume),
                Kind::Signal => self.sink.signal(body),
                Kind::Media => {
                    self.sink.media(body, deadline)?;
                    None
                }
            };
            if let Some(data) = response
                && data.len() <= ch.mtu
            {
                out.push((peer, data));
            }
            if ch.kind == Kind::Signal && matches!(self.sink.state(), State::Closing | State::Idle)
            {
                self.close_media(&mut out);
            }
        }
        if self.sink.state() == State::Opening {
            self.opening_until.get_or_insert(now.saturating_add(10_000));
        } else {
            self.opening_until = None;
        }
        Ok(out)
    }

    fn next_id(&mut self) -> u8 {
        loop {
            self.serial = self.serial.wrapping_add(1).max(1);
            if !self.channels.iter().any(|c| c.request == self.serial) {
                return self.serial;
            }
        }
    }

    fn close_media(&mut self, out: &mut Vec<Frame>) {
        if let Some(i) = self.channels.iter().position(|c| c.kind == Kind::Media) {
            let ch = self.channels.remove(i);
            out.push(signal(6, self.next_id(), &[ch.peer, ch.local]));
            self.sink.disconnected();
        }
    }

    fn command(
        &mut self,
        code: u8,
        id: u8,
        data: &[u8],
        secure: bool,
        now: u64,
        out: &mut Vec<Frame>,
    ) {
        match code {
            2 if data.len() == 4 => {
                let peer = le(&data[2..]);
                let kind = match le(data) {
                    1 => Kind::Discovery,
                    0x17 => Kind::Control,
                    0x19 if self.sink.state() == State::Opening => Kind::Media,
                    0x19 => Kind::Signal,
                    _ => {
                        out.push(signal(3, id, &[0, peer, 2, 0]));
                        return;
                    }
                };
                let result = if peer < 0x40 {
                    6
                } else if self.channels.iter().any(|c| c.peer == peer) {
                    7
                } else if !secure && kind != Kind::Discovery {
                    3
                } else if self.channels.iter().any(|c| c.kind == kind) {
                    4
                } else {
                    0
                };
                if result != 0 {
                    out.push(signal(3, id, &[0, peer, result, 0]));
                    return;
                }
                let request = self.next_id();
                let local = 0x40 + u16::from(request);
                self.channels.push(Channel {
                    kind,
                    local,
                    peer,
                    request,
                    expires: now.saturating_add(10_000),
                    mtu: 672,
                    local_ok: false,
                    peer_ok: false,
                });
                out.push(signal(3, id, &[local, peer, 0, 0]));
                out.push(signal(4, request, &[peer, 0, 0x0201, MTU as u16]));
            }
            4..=6 if data.len() >= 4 => {
                let cid = le(data);
                let Some(i) = self.channels.iter().position(|c| c.local == cid) else {
                    out.push(signal(1, id, &[2, cid, 0]));
                    return;
                };
                let ch = &mut self.channels[i];
                let ready = ch.ready();
                match code {
                    4 => {
                        let (result, options, mtu) = configure(&data[2..]);
                        let mut reply = signal(5, id, &[ch.peer, 0, result]);
                        reply.1[2..4].copy_from_slice(&((6 + options.len()) as u16).to_le_bytes());
                        reply.1.extend(options);
                        out.push(reply);
                        if result == 0 {
                            ch.peer_ok = true;
                            ch.mtu = mtu;
                        }
                    }
                    5 if id == ch.request && data.len() >= 6 && !ch.local_ok => {
                        if le(&data[2..]) != 0 || le(&data[4..]) == 4 {
                            return;
                        }
                        if le(&data[4..]) != 0 {
                            let ch = self.channels.remove(i);
                            out.push(signal(6, self.next_id(), &[ch.peer, cid]));
                            if ch.kind == Kind::Media {
                                self.sink.disconnected();
                            }
                            return;
                        }
                        ch.local_ok = true;
                    }
                    6 if data.len() == 4 && le(&data[2..]) == ch.peer => {
                        out.push(signal(7, id, &[cid, ch.peer]));
                        match self.channels.remove(i).kind {
                            Kind::Signal => {
                                self.close_media(out);
                                self.sink.disconnected();
                            }
                            Kind::Media => self.sink.disconnected(),
                            Kind::Discovery => self.discovery = Server::default(),
                            Kind::Control => self.remote = Remote::default(),
                        }
                        return;
                    }
                    _ => return,
                }
                if !ready && ch.ready() && ch.kind == Kind::Media {
                    self.sink.media_connected();
                }
            }
            8 if data.len() <= 44 => {
                let mut echo = vec![9, id, data.len() as u8, 0];
                echo.extend(data);
                out.push((SIGNAL, echo));
            }
            10 if data.len() == 2 => out.push(match le(data) {
                2 => signal(11, id, &[2, 0, 0, 0]),
                3 => signal(11, id, &[3, 0, 2, 0, 0, 0]),
                other => signal(11, id, &[other, 1]),
            }),
            1 | 3 | 5 | 7 | 9 | 11 => {}
            _ => out.push(signal(1, id, &[0])),
        }
    }
}

// One complete configuration request. Reject continuation and unknown
// mandatory options, skip hints. The peer's MTU limits our outbound data.
fn configure(data: &[u8]) -> (u16, Vec<u8>, usize) {
    let rejected = (2, vec![], 0);
    if le(data) != 0 {
        return rejected;
    }
    let mut options = &data[2..];
    let mut mtu = 672;
    while !options.is_empty() {
        let [kind, len, tail @ ..] = options else {
            return rejected;
        };
        let Some((value, next)) = tail.split_at_checked(*len as usize) else {
            return rejected;
        };
        match (kind & 127, value) {
            (1, [a, b]) => {
                mtu = u16::from_le_bytes([*a, *b]) as usize;
                if mtu < 48 {
                    return (1, vec![1, 2, 48, 0], 0);
                }
            }
            (2, [_, _]) | (4, [0, _, _, _, _, _, _, _, _]) => {}
            _ if kind & 128 != 0 => {}
            _ if *len <= 36 => return (3, options[..2 + *len as usize].to_vec(), 0),
            _ => return rejected,
        }
        options = next;
    }
    (0, vec![], mtu)
}
