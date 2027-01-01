//! Controller-assisted BR/EDR Secure Simple Pairing on one selected ACL.
//! Numeric Comparison requires a display/confirmation UI. No legacy PIN,
//! automatic consent, persistent bond or link key storage.
use super::host::Error;
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Authenticating,
    Confirm(u32),
    WaitingForEncryption,
    Encrypted,
    Closed,
}

pub(super) struct Pairing {
    pub state: State,
    pub handle: u16,
    peer: [u8; 6],
    expires: u64,
    io_sent: bool,
    confirmed: bool,
    paired: bool,
    authenticated_key: bool,
    pending: VecDeque<Vec<u8>>,
    inflight: Option<u16>,
    credit: bool,
}

impl Pairing {
    pub fn new(handle: u16, peer: [u8; 6], now: u64) -> Self {
        let mut p = Self {
            handle,
            peer,
            state: State::Authenticating,
            expires: now.saturating_add(30_000),
            io_sent: false,
            confirmed: false,
            paired: false,
            authenticated_key: false,
            pending: VecDeque::new(),
            inflight: None,
            credit: true,
        };
        p.command(0x0411, &handle.to_le_bytes()); // Authentication Requested
        p
    }

    fn command(&mut self, opcode: u16, params: &[u8]) {
        let [a, b] = opcode.to_le_bytes();
        let mut packet = vec![1, a, b, params.len() as u8];
        packet.extend(params);
        self.pending.push_back(packet);
    }

    pub fn next(&mut self) -> Option<Vec<u8>> {
        if !self.credit || self.inflight.is_some() {
            return None;
        }
        let cmd = self.pending.pop_front()?;
        self.inflight = Some(u16::from_le_bytes([cmd[1], cmd[2]]));
        self.credit = false;
        Some(cmd)
    }

    pub fn busy(&self) -> bool {
        self.inflight.is_some() || !self.pending.is_empty()
    }

    pub fn close(&mut self, disconnect: bool) {
        if self.state == State::Closed {
            return;
        }
        self.state = State::Closed;
        self.pending.clear();
        if disconnect {
            let [a, b] = self.handle.to_le_bytes();
            self.command(0x0406, &[a, b, 0x13]);
        }
    }

    pub fn tick(&mut self, now: u64) {
        if !matches!(self.state, State::Closed | State::Encrypted) && now >= self.expires {
            if matches!(self.state, State::Confirm(_)) {
                self.reject();
            } else {
                self.close(true);
            }
        }
    }

    fn reject(&mut self) {
        self.close(false);
        let peer = self.peer;
        self.command(0x042d, &peer);
        let [a, b] = self.handle.to_le_bytes();
        self.command(0x0406, &[a, b, 0x13]);
    }

    pub fn confirm(&mut self, number: u32, accept: bool) -> Result<(), Error> {
        if self.state != State::Confirm(number) {
            return Err(Error::Pairing);
        }
        if !accept {
            self.reject();
            return Ok(());
        }
        self.state = State::Authenticating;
        self.confirmed = true;
        let peer = self.peer;
        self.command(0x042c, &peer);
        Ok(())
    }

    fn completion(&mut self, status: u8, credit: u8, opcode: u16) -> Result<(), Error> {
        if opcode != 0 {
            if self.inflight != Some(opcode) {
                return Err(Error::Command);
            }
            self.inflight = None;
        }
        self.credit = credit != 0;
        if status != 0 {
            return Err(Error::Command);
        }
        Ok(())
    }

    pub fn event(&mut self, code: u8, args: &[u8]) -> Result<(), Error> {
        let [lo, hi] = self.handle.to_le_bytes();
        let peer = self.peer;
        match (code, args) {
            (0x0e, [n, 0, 0]) => return self.completion(0, *n, 0),
            (0x0e, [n, a, b, status, ..]) => {
                return self.completion(*status, *n, u16::from_le_bytes([*a, *b]));
            }
            (0x0f, [status, n, a, b]) => {
                return self.completion(*status, *n, u16::from_le_bytes([*a, *b]));
            }
            (5, [0, a, b, _]) if (*a, *b) == (lo, hi) => {
                self.close(false);
                self.pending.clear();
            }
            _ if self.state == State::Closed => return Ok(()),
            (0x17, addr) if addr == peer && self.state == State::Authenticating => {
                self.command(0x040c, &peer); // Link Key Request Negative Reply
            }
            (0x31, addr)
                if addr == peer && !self.io_sent && self.state == State::Authenticating =>
            {
                self.io_sent = true;
                let mut reply = peer.to_vec();
                reply.extend([1, 0, 1]); // DisplayYesNo, no OOB, MITM required / no bonding
                self.command(0x042b, &reply);
            }
            (0x33, data)
                if data.len() == 10
                    && data[..6] == peer
                    && self.io_sent
                    && !self.confirmed
                    && self.state == State::Authenticating =>
            {
                let value = u32::from_le_bytes(data[6..].try_into().unwrap());
                if value >= 1_000_000 {
                    return Err(Error::Pairing);
                }
                self.state = State::Confirm(value);
            }
            (0x36, [0, addr @ ..]) if addr == peer && self.confirmed => self.paired = true,
            // Only inspect the controller's key type. The key stays out of
            // application state and diagnostics.
            (0x18, data)
                if data.len() == 23
                    && data[..6] == peer
                    && self.confirmed
                    && matches!(data[22], 5 | 8) =>
            {
                self.authenticated_key = true;
            }
            (6, [0, a, b])
                if (*a, *b) == (lo, hi)
                    && self.paired
                    && self.authenticated_key
                    && self.state == State::Authenticating =>
            {
                self.state = State::WaitingForEncryption;
                self.command(0x0413, &[lo, hi, 1]);
            }
            (8, [0, a, b, 1 | 2])
                if (*a, *b) == (lo, hi) && self.state == State::WaitingForEncryption =>
            {
                self.state = State::Encrypted;
            }
            (0x16 | 0x17 | 0x18 | 0x31 | 0x33 | 0x34 | 0x36 | 6 | 8 | 0x0e | 0x0f, _) => {
                return Err(Error::Pairing);
            }
            _ => {}
        }
        if self.pending.len() > 4 {
            return Err(Error::Command);
        }
        Ok(())
    }
}
