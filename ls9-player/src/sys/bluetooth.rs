//! LS9 build 3957. Leave the shared MessageBoxHandler alive throughout.
use super::ioctl;
use crate::bluetooth::controller::{self, Radio};
use crate::bluetooth::runtime::{self, Interface};
use crate::{
    player::{FocusEvents, Output},
    source::Host,
};
use socket2::{Domain, Protocol, Socket, Type};
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::time::{Duration, Instant};

struct Ls9;

struct Terminal {
    start: Instant,
    tty: fs::File,
    prompted: bool,
}

fn readable(fd: &impl AsRawFd, timeout: i32) -> io::Result<bool> {
    let mut slot = super::PollFd {
        fd: fd.as_raw_fd(),
        events: super::POLLIN,
        revents: 0,
    };
    // SAFETY: poll is passed a single valid, live descriptor entry.
    let n = unsafe { super::poll(&mut slot, 1, timeout) };
    if n < 0 {
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(err);
    }
    if slot.revents & !super::POLLIN != 0 {
        return Err(io::Error::other("Bluetooth socket or terminal lost"));
    }
    Ok(n > 0)
}

impl Interface<Socket> for Terminal {
    fn now_us(&self) -> i64 {
        self.start.elapsed().as_micros() as i64
    }
    fn readable(&mut self, socket: &Socket, timeout: i32) -> io::Result<bool> {
        readable(socket, timeout)
    }
    fn compare(&mut self, value: u32) -> io::Result<Option<bool>> {
        if !self.prompted {
            // Never consume an already queued line as consent.
            if readable(&self.tty, 0)? {
                return Ok(Some(false));
            }
            writeln!(
                self.tty,
                "Compare {value:06} with the phone. If they match, enter all six digits now. Anything else declines."
            )?;
            self.prompted = true;
        }
        if !readable(&self.tty, 0)? {
            return Ok(None);
        }
        let mut line = [0; 64];
        let n = self.tty.read(&mut line)?;
        Ok(Some(runtime::matches_number(value, &line[..n])))
    }
}

pub fn run<F: FocusEvents, O: Output>(peer: [u8; 6], host: Host<F, O>) -> io::Result<()> {
    check()?;
    let tty = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")?;
    if !tty.is_terminal() {
        return Err(io::Error::other("interactive terminal required"));
    }
    let mut ui = Terminal {
        tty,
        start: Instant::now(),
        prompted: false,
    };
    runtime::run(&Ls9, &mut ui, peer, host)
}

pub fn check() -> io::Result<()> {
    controller::check(&Ls9)
}

pub fn probe() -> io::Result<controller::Info> {
    controller::probe(&Ls9)
}

pub fn cycle() -> io::Result<controller::Info> {
    controller::cycle(&Ls9)
}

fn check_handler() -> io::Result<()> {
    let mut found = false;
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().parse::<u32>().is_err() {
            continue;
        }
        let path = entry.path();
        if fs::read_link(path.join("exe")).ok().as_deref()
            != Some(Path::new("/system/bin/MessageBoxHandler"))
        {
            continue;
        }
        if found {
            return Err(io::Error::other("multiple stock handlers"));
        }
        for thread in fs::read_dir(path.join("task"))? {
            if fs::read_to_string(thread?.path().join("comm"))?.trim() == "hci_single_chan" {
                return Err(io::Error::other("stock HCI worker active"));
            }
        }
        found = true;
    }
    if !found {
        return Err(io::Error::other("shared handler missing"));
    }
    Ok(())
}

fn socket() -> io::Result<Socket> {
    Socket::new(Domain::from(31), Type::RAW, Some(Protocol::from(1)))
}

impl Radio for Ls9 {
    type Channel = Socket;

    fn check_services(&self) -> io::Result<()> {
        controller::check_mode()?;
        check_handler()?;
        if fs::read_to_string("/proc/asound/card0/pcm0p/sub0/status")?.trim() != "closed" {
            return Err(io::Error::other("audio output busy"));
        }
        let mut ports = [false; 2];
        for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
            let table = match fs::read_to_string(path) {
                Err(e) if path.ends_with('6') && e.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            for row in table.lines() {
                let mut fields = row.split_ascii_whitespace();
                let local = fields.nth(1).unwrap_or_default();
                if fields.nth(1) == Some("0A") {
                    ports[0] |= local.ends_with(":1E61");
                    ports[1] |= local.ends_with(":C357");
                }
            }
        }
        if ports != [true, true] {
            return Err(io::Error::other("missing LUCI or controller listener"));
        }
        Ok(())
    }

    fn flags(&self) -> io::Result<u32> {
        // HCIGETDEVLIST: count and padded {u16 id, u32 flags} entries.
        // Ask for two so a second adapter can never be silently ignored.
        let mut list = [2u32, 0, 0, 0, 0];
        let sock = socket()?;
        // SAFETY: the aligned buffer holds both entries on little-endian ARM.
        if unsafe { ioctl(sock.as_raw_fd(), 0x800448d2, list.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        if list[0] as u16 != 1 || list[1] as u16 != 0 {
            return Err(io::Error::other("expected exactly one controller, hci0"));
        }
        Ok(list[2])
    }

    fn bind_user(&self) -> io::Result<Socket> {
        unsafe extern "C" {
            fn bind(fd: i32, address: *const u16, len: u32) -> i32;
        }
        let sock = socket()?;
        let limit = Some(Duration::from_secs(1));
        sock.set_read_timeout(limit)?;
        sock.set_write_timeout(limit)?;
        let addr = [31u16, 0, 1]; // AF_BLUETOOTH, hci0, HCI_CHANNEL_USER
        // SAFETY: sockaddr_hci is three adjacent native u16 fields.
        if unsafe { bind(sock.as_raw_fd(), addr.as_ptr(), 6) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(sock)
    }
}
