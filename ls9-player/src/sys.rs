//! `/dev/binder` and ALSA through ioctls, for the LS9 only.
//!
//! Built on 32-bit Linux, where the Binder and ALSA layouts in
//! [`crate::transport`] and [`crate::alsa`] match the kernel. The C library
//! functions come from the libc that std already links (musl in the static
//! ARMv7 build).

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::raw::{c_int, c_short, c_uint, c_ulong};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::alsa::{self, PcmConfig};
use crate::player::{Error, Format, Output};
use crate::transport::{BINDER_WRITE_READ, Command, Driver, encode};

#[cfg(feature = "bluetooth")]
pub mod bluetooth;

#[cfg(target_env = "musl")]
type OffT = i64;
#[cfg(not(target_env = "musl"))]
type OffT = i32;

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: c_short,
    revents: c_short,
}

unsafe extern "C" {
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: OffT,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn poll(fds: *mut PollFd, count: c_ulong, timeout: c_int) -> c_int;
    fn signal(signum: c_int, handler: usize) -> usize;
    fn kill(pid: c_int, signum: c_int) -> c_int;
}

pub const SIGHUP: i32 = 1;
pub const SIGINT: i32 = 2;
pub const SIGTERM: i32 = 15;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_stop_signal(_: c_int) {
    STOP.store(true, Ordering::SeqCst);
}

/// Turn SIGHUP, SIGINT and SIGTERM into a flag, so the player can report
/// stopped and release instead of dying with the output held.
pub fn catch_stop_signals() {
    for signum in [SIGHUP, SIGINT, SIGTERM] {
        // SAFETY: the handler only stores to an atomic.
        unsafe {
            signal(signum, on_stop_signal as extern "C" fn(c_int) as usize);
        }
    }
}

/// A stop signal has arrived.
pub fn stop_requested() -> bool {
    STOP.load(Ordering::SeqCst)
}

/// Send `signum` to process `pid`.
pub fn send_signal(pid: u32, signum: i32) -> bool {
    // SAFETY: plain kill(2).
    unsafe { kill(pid as c_int, signum) == 0 }
}

const PROT_READ: c_int = 1;
const MAP_PRIVATE: c_int = 2;
const POLLIN: c_short = 1;
const EINTR: i32 = 4;
const EPIPE: i32 = 32;

fn os_error(what: &str) -> Error {
    Error(format!("{what}: {}", io::Error::last_os_error()))
}

/// Receive mapping size, as ssclient (`binder_open(128 * 1024)`).
pub const BINDER_MAP_BYTES: usize = 128 * 1024;

/// `/dev/binder` with its receive mapping.
pub struct LinuxBinder {
    file: File,
    map: *mut c_void,
    read_buf: Vec<u8>,
}

impl LinuxBinder {
    pub fn open() -> Result<LinuxBinder, Error> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/binder")
            .map_err(|e| Error(format!("open /dev/binder: {e}")))?;
        // SAFETY: plain mmap of the binder fd; the result is checked.
        let map = unsafe {
            mmap(
                std::ptr::null_mut(),
                BINDER_MAP_BYTES,
                PROT_READ,
                MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        if map as isize == -1 {
            return Err(os_error("mmap /dev/binder"));
        }
        Ok(LinuxBinder {
            file,
            map,
            read_buf: vec![0; 256],
        })
    }
}

impl Drop for LinuxBinder {
    fn drop(&mut self) {
        // SAFETY: unmaps exactly the region mapped in open().
        unsafe {
            munmap(self.map, BINDER_MAP_BYTES);
        }
    }
}

/// `struct binder_write_read` on a 32-bit kernel.
#[repr(C)]
#[derive(Default)]
struct WriteRead {
    write_size: u32,
    write_consumed: u32,
    write_buffer: u32,
    read_size: u32,
    read_consumed: u32,
    read_buffer: u32,
}

impl Driver for LinuxBinder {
    fn write_read(&mut self, commands: &[Command], read: bool) -> Result<Vec<u8>, Error> {
        // The Parcels inside `commands` stay alive until the ioctl returns,
        // so their addresses are valid for the kernel's copy.
        let write = encode(commands, &|parcel| {
            (parcel.data.as_ptr() as u32, parcel.offsets.as_ptr() as u32)
        });
        let mut bwr = WriteRead {
            write_size: write.len() as u32,
            write_buffer: write.as_ptr() as u32,
            ..WriteRead::default()
        };
        if read {
            bwr.read_size = self.read_buf.len() as u32;
            bwr.read_buffer = self.read_buf.as_mut_ptr() as u32;
        }
        loop {
            // SAFETY: bwr points at live buffers of the stated sizes.
            let rc = unsafe {
                ioctl(
                    self.file.as_raw_fd(),
                    BINDER_WRITE_READ as c_ulong,
                    &mut bwr as *mut WriteRead,
                )
            };
            if rc >= 0 {
                break;
            }
            // Interrupted: the kernel kept what it consumed; retry the rest.
            if io::Error::last_os_error().raw_os_error() != Some(EINTR) {
                return Err(os_error("BINDER_WRITE_READ"));
            }
        }
        Ok(self.read_buf[..bwr.read_consumed as usize].to_vec())
    }

    fn wait(&mut self, timeout_ms: i32) -> Result<bool, Error> {
        let mut fd = PollFd {
            fd: self.file.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        let rc = unsafe { poll(&mut fd, 1, timeout_ms) };
        if rc < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(EINTR) {
                return Ok(false);
            }
            return Err(os_error("poll /dev/binder"));
        }
        Ok(rc > 0)
    }

    fn payload(&self, ptr: u32, len: u32) -> Result<Vec<u8>, Error> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let base = self.map as usize;
        let start = ptr as usize;
        let inside = start >= base
            && start
                .checked_add(len as usize)
                .is_some_and(|end| end <= base + BINDER_MAP_BYTES);
        if !inside {
            return Err(Error(format!(
                "binder: payload {ptr:#x}+{len} outside the mapping"
            )));
        }
        // SAFETY: the range lies inside our read-only mapping.
        Ok(unsafe { std::slice::from_raw_parts(start as *const u8, len as usize) }.to_vec())
    }
}

/// `struct snd_xferi` on a 32-bit kernel.
#[repr(C)]
struct XferI {
    result: i32,
    buf: *const c_void,
    frames: c_uint,
}

/// Playback on `hw:0,0`, as tinyalsa's `pcm_open` / `pcm_write`.
#[derive(Default)]
pub struct AlsaOutput {
    file: Option<File>,
    frame_bytes: usize,
    running: bool,
    pub underruns: u32,
}

impl AlsaOutput {
    pub fn new() -> AlsaOutput {
        AlsaOutput::default()
    }

    fn ioctl(&self, request: u32, arg: *mut c_void) -> Result<(), i32> {
        let fd = self.file.as_ref().map_or(-1, |f| f.as_raw_fd());
        // SAFETY: arg points at a structure of the size encoded in request,
        // or is null for argument-less requests.
        let rc = unsafe { ioctl(fd, request as c_ulong, arg) };
        if rc < 0 {
            Err(io::Error::last_os_error().raw_os_error().unwrap_or(0))
        } else {
            Ok(())
        }
    }
}

fn alsa_error(what: &str, errno: i32) -> Error {
    Error(format!("{what}: {}", io::Error::from_raw_os_error(errno)))
}

/// A stock renderer may still own the PCM after a focus grant. Bound
/// contention at open only. Writes must block to pace the audio thread.
fn open_pcm() -> io::Result<File> {
    const O_NONBLOCK: c_int = 0x800;
    const F_GETFL: c_int = 3;
    const F_SETFL: c_int = 4;
    let file = crate::handoff::retry_busy(std::time::Duration::from_millis(500), || {
        OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(O_NONBLOCK)
            .open(alsa::PLAYBACK_DEVICE)
    })?;
    let fd = file.as_raw_fd();
    // SAFETY: fd stays open. F_GETFL takes no argument, F_SETFL takes an int.
    unsafe {
        let flags = fcntl(fd, F_GETFL);
        if flags < 0 || fcntl(fd, F_SETFL, flags & !O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(file)
}

impl Output for AlsaOutput {
    fn open(&mut self, format: Format) -> Result<(), Error> {
        if format != Format::LS9 {
            return Err(Error(format!("unsupported format {format:?}")));
        }
        self.close();
        let file = open_pcm().map_err(|e| Error(format!("open {}: {e}", alsa::PLAYBACK_DEVICE)))?;
        self.file = Some(file);
        let config = PcmConfig::LS9;
        let mut hw = alsa::hw_params(config);
        if let Err(errno) = self.ioctl(alsa::IOCTL_HW_PARAMS, hw.as_mut_ptr().cast()) {
            self.close();
            return Err(alsa_error("cannot set hw params", errno));
        }
        let (period_size, period_count) = alsa::refined(&hw);
        let mut sw = alsa::sw_params(period_size, period_count);
        if let Err(errno) = self.ioctl(alsa::IOCTL_SW_PARAMS, sw.as_mut_ptr().cast()) {
            self.close();
            return Err(alsa_error("cannot set sw params", errno));
        }
        self.frame_bytes = format.frame_bytes();
        self.running = false;
        Ok(())
    }

    fn write(&mut self, data: &[u8]) -> Result<usize, Error> {
        if self.file.is_none() {
            return Err(Error("output not open".into()));
        }
        let mut x = XferI {
            result: 0,
            buf: data.as_ptr().cast(),
            frames: (data.len() / self.frame_bytes) as c_uint,
        };
        let arg: *mut c_void = (&mut x as *mut XferI).cast();
        loop {
            if !self.running {
                self.ioctl(alsa::IOCTL_PREPARE, std::ptr::null_mut())
                    .map_err(|e| alsa_error("cannot prepare channel", e))?;
                self.ioctl(alsa::IOCTL_WRITEI_FRAMES, arg)
                    .map_err(|e| alsa_error("cannot write initial data", e))?;
                self.running = true;
                break;
            }
            match self.ioctl(alsa::IOCTL_WRITEI_FRAMES, arg) {
                Ok(()) => break,
                Err(EPIPE) => {
                    // Underrun: prepare again and resend, as tinyalsa does.
                    self.running = false;
                    self.underruns += 1;
                }
                Err(errno) => {
                    self.running = false;
                    return Err(alsa_error("cannot write stream data", errno));
                }
            }
        }
        Ok(x.result.max(0) as usize * self.frame_bytes)
    }

    fn delay_frames(&mut self) -> Option<u32> {
        if self.file.is_none() || !self.running {
            return Some(0);
        }
        let mut frames: i32 = 0;
        let arg: *mut c_void = (&mut frames as *mut i32).cast();
        match self.ioctl(alsa::IOCTL_DELAY, arg) {
            Ok(()) => Some(frames.max(0) as u32),
            // EPIPE: underrun, nothing queued.
            Err(_) => Some(0),
        }
    }

    fn close(&mut self) {
        if self.file.is_some() {
            let _ = self.ioctl(alsa::IOCTL_DROP, std::ptr::null_mut());
        }
        self.file = None;
        self.running = false;
    }
}

/// `I2C_SLAVE`: address the following reads and writes to one device.
const I2C_SLAVE: c_ulong = 0x0703;

/// One device on a Linux I2C bus (`/dev/i2c-N`): each `read` or `write` is
/// one transaction.
pub struct LinuxI2c {
    file: File,
}

impl LinuxI2c {
    pub fn open(path: &str, address: u16) -> io::Result<LinuxI2c> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        // SAFETY: I2C_SLAVE takes the address by value.
        let rc = unsafe { ioctl(file.as_raw_fd(), I2C_SLAVE, c_ulong::from(address)) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(LinuxI2c { file })
    }

    pub fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        io::Write::write(&mut self.file, bytes)
    }

    pub fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        io::Read::read(&mut self.file, buf)
    }
}
