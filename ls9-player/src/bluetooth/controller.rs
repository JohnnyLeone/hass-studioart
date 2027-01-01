//! Exclusive LS9 radio startup. A failed preflight never stops a service,
//! forces an adapter down, loads a driver or falls back to a shared socket.
use crate::luci;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::time::{Duration, Instant};

/// Use a fresh loopback connection. The stock testenv client has crashed
/// after printing a valid value. Never run it, even as a fallback.
pub fn check_mode() -> io::Result<()> {
    let timeout = Duration::from_secs(2);
    let deadline = Instant::now() + timeout;
    let addr = (Ipv4Addr::LOCALHOST, luci::LUCI_PORT).into();
    let mut socket = TcpStream::connect_timeout(&addr, timeout)?;
    read_mode(&mut socket, |s| {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        s.set_read_timeout(Some(left))?;
        s.set_write_timeout(Some(left))
    })
}

fn read_mode<S: Read + Write>(s: &mut S, budget: impl Fn(&S) -> io::Result<()>) -> io::Result<()> {
    budget(s)?;
    s.write_all(&luci::request(3, 2, &[]))?;
    let mut queried = false;
    let mut buf = Vec::new();
    let mut chunk = [0; 1024];
    loop {
        budget(s)?;
        let n = s.read(&mut chunk)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf.extend_from_slice(&chunk[..n]);
        let mut ack = false;
        while buf.len() >= 10 {
            let size = 10 + usize::from(u16::from_be_bytes([buf[8], buf[9]]));
            if buf.len() < size {
                break;
            }
            // The general event parser can resync after corruption. Never
            // resync or accept unchecked replies for the ownership gate.
            if buf[..3] != [0, 0, 2] || buf[6..8] == [0, 0] {
                return Err(io::Error::other("invalid LUCI reply header"));
            }
            let mut packet = buf.drain(..size).collect();
            let frame = luci::parse(&mut packet)
                .pop()
                .ok_or_else(|| io::Error::other("invalid LUCI checksum"))?;
            match frame.op {
                3 if !queried && !ack && frame.status == 1 && frame.payload.is_empty() => {
                    ack = true
                }
                3 => return Err(io::Error::other("unexpected LUCI handshake")),
                0xd0 if queried && frame.status == 0 => {
                    return match frame.payload.as_slice() {
                        b"BT_CONTROLLER:0" => Ok(()),
                        b"BT_CONTROLLER:3" => Err(io::Error::other(
                            "stock Bluetooth enabled (BT_CONTROLLER=3)",
                        )),
                        _ => Err(io::Error::other("unrecognized BT_CONTROLLER setting")),
                    };
                }
                0xd0 => return Err(io::Error::other("unexpected LUCI setting reply")),
                _ => {} // Unrelated source and volume pushes.
            }
        }
        if ack {
            if !buf.is_empty() {
                return Err(io::Error::other("partial frame before BT_CONTROLLER query"));
            }
            budget(s)?;
            s.write_all(&luci::request(0xd0, 2, b"READ_BT_CONTROLLER"))?;
            queried = true;
        }
    }
}

pub trait Radio {
    type Channel: Read + Write;
    /// Verify the stock feature switch, shared controls and idle output.
    fn check_services(&self) -> io::Result<()>;
    /// Fail if the driver is absent or the controller is ambiguous.
    fn flags(&self) -> io::Result<u32>;
    /// Only HCI_CHANNEL_USER. The returned descriptor owns the radio.
    fn bind_user(&self) -> io::Result<Self::Channel>;
}

pub fn check(radio: &impl Radio) -> io::Result<()> {
    radio.check_services()?;
    if radio.flags()? != 0 {
        return Err(io::Error::other("hci0 is not down"));
    }
    Ok(())
}

pub fn claim<R: Radio>(radio: &R) -> io::Result<R::Channel> {
    check(radio)?;
    let channel = radio.bind_user()?;
    // Check again after the kernel has arbitrated concurrent opens.
    radio.check_services()?;
    if radio.flags()? & 5 != 5 {
        return Err(io::Error::other("hci0 did not come up"));
    }
    Ok(channel)
}

#[derive(Debug, PartialEq, Eq)]
pub struct Info {
    pub hci_version: u8,
    pub acl_bytes: u16,
    pub acl_packets: u16,
}

pub(super) fn send(channel: &mut impl Write, packet: &[u8]) -> io::Result<()> {
    if channel.write(packet)? != packet.len() {
        return Err(io::Error::other("short HCI command"));
    }
    Ok(())
}

/// Unrelated packets skipped while waiting for a command's completion:
/// after a link closes, Disconnection Complete, Number of Completed Packets
/// and late media can still be queued ahead of it.
const MAX_SKIPPED: usize = 64;

/// One H4 command followed by its Command Complete, skipping other events
/// and ACL data. The LS9 backend supplies packet I/O with bounded waits.
fn command<const N: usize>(
    channel: &mut (impl Read + Write),
    opcode: u16,
    params: &[u8],
) -> io::Result<[u8; N]> {
    let [a, b] = opcode.to_le_bytes();
    let mut packet = vec![1, a, b, params.len() as u8];
    packet.extend(params);
    send(channel, &packet)?;
    let mut event = [0; 1100];
    for _ in 0..=MAX_SKIPPED {
        let len = channel.read(&mut event)?;
        match &event[..len] {
            [4, 0x0e, size, credits, lo, hi, 0, body @ ..]
                if (*lo, *hi) == (a, b) && *size as usize == N + 4 && *credits > 0 =>
            {
                if let Ok(data) = body.try_into() {
                    return Ok(data);
                }
                break;
            }
            // Our opcode completing with an error status, or a failed
            // Command Status for it.
            [4, 0x0e, _, _, lo, hi, ..] | [4, 0x0f, _, _, _, lo, hi, ..]
                if (*lo, *hi) == (a, b) =>
            {
                break;
            }
            _ => {}
        }
    }
    Err(io::Error::other("unexpected HCI command completion"))
}

fn info(channel: &mut (impl Read + Write)) -> io::Result<Info> {
    let [hci_version, ..] = command::<8>(channel, 0x1001, &[])?;
    let [lo, hi, _, nlo, nhi, _, _] = command(channel, 0x1005, &[])?;
    Ok(Info {
        hci_version,
        acl_bytes: u16::from_le_bytes([lo, hi]),
        acl_packets: u16::from_le_bytes([nlo, nhi]),
    })
}

/// Release on success, failed command or timeout. Never retry a busy bind.
pub fn probe(radio: &impl Radio) -> io::Result<Info> {
    let mut channel = claim(radio)?;
    let result = info(&mut channel);
    drop(channel);
    check(radio)?;
    result
}

/// Run twice from a completely released controller. Only the interactive
/// receiver enables scanning. A failed first pass never triggers a retry.
pub fn cycle(radio: &impl Radio) -> io::Result<Info> {
    let pass = || with_initialized(radio, |_, info| Ok(info));
    let first = pass()?;
    if pass()? != first {
        return Err(io::Error::other(
            "controller capabilities changed on reacquisition",
        ));
    }
    Ok(first)
}

/// Always try to reset after configuration, even on partial startup.
/// A failed release must be visible even when the session itself failed.
pub(super) fn with_initialized<R: Radio, T>(
    radio: &R,
    session: impl FnOnce(&mut R::Channel, Info) -> io::Result<T>,
) -> io::Result<T> {
    let mut channel = claim(radio)?;
    let result = initialize(&mut channel).and_then(|info| session(&mut channel, info));
    let cleanup = reset(&mut channel);
    drop(channel);
    check(radio).map_err(|e| io::Error::new(e.kind(), format!("after HCI release: {e}")))?;
    cleanup.map_err(|e| io::Error::new(e.kind(), format!("HCI cleanup reset: {e}")))?;
    result
}

pub(super) fn reset(channel: &mut (impl Read + Write)) -> io::Result<()> {
    command::<0>(channel, 0x0c03, &[]).map(drop)
}

pub(super) fn scan(channel: &mut (impl Read + Write), enabled: bool) -> io::Result<()> {
    command::<0>(channel, 0x0c1a, &[if enabled { 3 } else { 0 }]).map(drop)
}

/// Configure the controller with inquiry and page scans disabled.
fn initialize(channel: &mut (impl Read + Write)) -> io::Result<Info> {
    reset(channel)?;
    if command::<1>(channel, 0x0c19, &[])? != [0] {
        return Err(io::Error::other("controller still scanning after reset"));
    }
    let info = info(channel)?;
    if info.hci_version < 4 || info.acl_bytes < 4 || info.acl_packets == 0 {
        return Err(io::Error::other("controller lacks SSP or ACL buffers"));
    }
    // Core Vol 4 Part E, Set Event Mask. Event code n maps to bit n-1.
    let mut mask = 0u64;
    for event in [
        3, 4, 5, 6, 8, 0x10, 0x12, 0x13, 0x16, 0x17, 0x18, 0x1a, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36,
    ] {
        mask |= 1u64 << (event - 1);
    }
    command::<0>(channel, 0x0c01, &mask.to_le_bytes())?;
    command::<0>(channel, 0x0c56, &[1])?;
    if command::<1>(channel, 0x0c55, &[])? != [1] {
        return Err(io::Error::other("controller did not enable simple pairing"));
    }
    command::<0>(channel, 0x0c24, &[0x14, 0x04, 0x24])?;
    let mut name = [0; 248];
    let label = b"Studioart LS9 trial";
    name[..label.len()].copy_from_slice(label);
    command::<0>(channel, 0x0c13, &name)?;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[derive(Default)]
    struct Wire {
        replies: std::collections::VecDeque<Vec<u8>>,
        requests: Vec<u8>,
    }
    impl Read for Wire {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.replies
                .pop_front()
                .unwrap_or_default()
                .as_slice()
                .read(buf)
        }
    }
    impl Write for Wire {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.requests.write(data)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn reset_skips_events_queued_after_a_closed_link() {
        let mut wire = Wire {
            replies: [
                vec![4, 0x05, 4, 0, 0x01, 0x00, 0x13], // Disconnection Complete
                vec![4, 0x13, 5, 1, 0x01, 0x00, 2, 0], // Number of Completed Packets
                vec![2, 0x01, 0x20, 4, 0, 0, 0, 0x41, 0], // late media
                vec![4, 0x0e, 4, 1, 0x03, 0x0c, 0],    // Reset complete
            ]
            .into(),
            ..Wire::default()
        };
        reset(&mut wire).unwrap();
        assert_eq!(wire.requests, [1, 0x03, 0x0c, 0]);
    }

    #[test]
    fn reset_reports_an_error_status() {
        let mut wire = Wire {
            replies: [vec![4, 0x0e, 4, 1, 0x03, 0x0c, 0x1f]].into(),
            ..Wire::default()
        };
        assert!(reset(&mut wire).is_err());
    }

    const ACK: &[u8] = &[0, 0, 2, 0, 3, 1, 0x27, 0xac, 0, 0];
    fn reply(status: u8, value: &[u8]) -> Vec<u8> {
        let mut frame = vec![0, 0, 2, 0, 0xd0, status, 0, 0, 0, value.len() as u8];
        frame.extend(value);
        let crc = luci::crc16(&[&frame[..6], &frame[8..]].concat());
        frame[6..8].copy_from_slice(&crc.to_be_bytes());
        frame
    }

    #[test]
    fn only_explicit_zero_disables_stock() {
        let ok = reply(0, b"BT_CONTROLLER:0");
        let mut push = [0, 0, 2, 0, 0x40, 0, 0, 0, 0, 1, 20];
        let crc = luci::crc16(&[&push[..6], &push[8..]].concat());
        push[6..8].copy_from_slice(&crc.to_be_bytes());
        let mut wire = Wire {
            replies: [
                ACK[..2].to_vec(),
                [&ACK[2..], &push].concat(),
                ok[..13].to_vec(),
                ok[13..].to_vec(),
            ]
            .into(),
            ..Wire::default()
        };
        read_mode(&mut wire, |_| Ok(())).unwrap();
        assert_eq!(
            wire.requests,
            [
                luci::request(3, 2, &[]),
                luci::request(0xd0, 2, b"READ_BT_CONTROLLER")
            ]
            .concat()
        );
        let mut bad = ok.clone();
        bad[6] ^= 1;
        let mut unchecked = ok.clone();
        unchecked[6..8].fill(0);
        for frames in [
            vec![ok.clone()],
            vec![[ACK, &ok].concat()],
            vec![ACK.to_vec(), bad],
            vec![ACK.to_vec(), unchecked],
            vec![ACK.to_vec(), reply(2, b"BT_CONTROLLER:0")],
            vec![ACK.to_vec(), reply(0, b"BT_CONTROLLER:3")],
            vec![ACK.to_vec(), reply(0, b"BT_CONTROLLER:0 ")],
            vec![ACK.to_vec(), reply(0, b"OTHER:0")],
            vec![ACK.to_vec(), reply(0, b"0")],
            vec![ACK.to_vec(), ok[..12].to_vec()],
        ] {
            let mut wire = Wire {
                replies: frames.into(),
                ..Wire::default()
            };
            assert!(read_mode(&mut wire, |_| Ok(())).is_err());
        }
        assert_eq!(
            read_mode(&mut wire, |_| Err(io::ErrorKind::TimedOut.into()))
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[derive(Default)]
    struct Fake {
        blocked: bool,
        busy: bool,
        race: bool,
        bad_reply: bool,
        attempts: Cell<u8>,
        held: Rc<Cell<bool>>,
    }
    struct Channel {
        held: Rc<Cell<bool>>,
        command: u8,
        bad_reply: bool,
    }
    impl Drop for Channel {
        fn drop(&mut self) {
            self.held.set(false);
        }
    }
    impl Radio for Fake {
        type Channel = Channel;
        fn check_services(&self) -> io::Result<()> {
            if self.blocked || (self.race && self.held.get()) {
                return Err(io::Error::other("stock enabled"));
            }
            Ok(())
        }
        fn flags(&self) -> io::Result<u32> {
            Ok(if self.busy || self.held.get() { 5 } else { 0 })
        }
        fn bind_user(&self) -> io::Result<Channel> {
            self.attempts.set(self.attempts.get() + 1);
            assert!(!self.held.replace(true));
            Ok(Channel {
                held: self.held.clone(),
                command: 0,
                bad_reply: self.bad_reply,
            })
        }
    }
    impl Write for Channel {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.command = if self.command == 0 { 1 } else { 5 };
            assert_eq!(data, [1, self.command, 0x10, 0]);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl Read for Channel {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let data: &[u8] = match self.command {
                1 => &[4, 14, 12, 1, 1, 16, 0, 8, 0, 0, 0, 0, 0, 0, 0],
                _ => &[4, 14, 11, 1, 5, 16, 0, 0xfd, 3, 0, 8, 0, 0, 0],
            };
            buf[..data.len()].copy_from_slice(data);
            if self.bad_reply {
                buf[6] = 1;
            }
            Ok(data.len())
        }
    }

    #[test]
    fn never_competes_or_retries_and_always_releases() {
        for radio in [
            Fake {
                blocked: true,
                ..Fake::default()
            },
            Fake {
                busy: true,
                ..Fake::default()
            },
            Fake {
                race: true,
                ..Fake::default()
            },
            Fake {
                bad_reply: true,
                ..Fake::default()
            },
        ] {
            assert!(probe(&radio).is_err());
            assert_eq!(
                radio.attempts.get(),
                u8::from(radio.race || radio.bad_reply)
            );
            assert!(!radio.held.get());
        }
        let radio = Fake::default();
        check(&radio).unwrap();
        assert_eq!(radio.attempts.get(), 0);
        assert_eq!(
            probe(&radio).unwrap(),
            Info {
                hci_version: 8,
                acl_bytes: 1021,
                acl_packets: 8
            }
        );
        assert!(!radio.held.get());
    }
}
