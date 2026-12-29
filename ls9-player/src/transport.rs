//! Binder transport for the focus service, independent of the kernel.
//!
//! Follows the AOSP servicemanager helpers that tools/ssclient uses
//! (`binder_call`, `binder_parse`, `binder_send_reply`). Everything that
//! touches `/dev/binder` sits behind [`Driver`], so the whole exchange,
//! nested listener callbacks included, runs on a desktop against a
//! scripted driver. [`crate::sys`] has the real driver for the LS9.
//!
//! Layouts are the 32-bit ABI of the LS9's Linux 3.8 kernel:
//! `binder_write_read` is six 32-bit words and a transaction is ten.

use std::collections::VecDeque;

use crate::binder::{
    CHECK_SERVICE, Callback, FocusCall, Parcel, SERVICE_NAME, TYPE_HANDLE, decode_listener,
    describe_reply, focus_request, lookup_request, reply_value,
};
use crate::player::{Error, Event, Focus, Reported};

/// Shared by the supervised streaming clients and the early wake check.
pub const OUTPUT_DIR: &str = "/tmp/ls9-output";

/// Linux `_IOC(dir, type, nr, size)`.
pub const fn ioc(dir: u32, ty: u8, nr: u8, size: u32) -> u32 {
    (dir << 30) | (size << 16) | ((ty as u32) << 8) | nr as u32
}

const NONE: u32 = 0;
const WRITE: u32 = 1;
const READ: u32 = 2;

/// Size of `struct binder_transaction_data` on a 32-bit kernel.
pub const TXN_BYTES: usize = 40;

/// `BINDER_WRITE_READ`, `_IOWR('b', 1, struct binder_write_read)`.
pub const BINDER_WRITE_READ: u32 = ioc(READ | WRITE, b'b', 1, 24);

/// Commands we write (`BC_*`).
pub mod bc {
    use super::{NONE, TXN_BYTES, WRITE, ioc};
    pub const TRANSACTION: u32 = ioc(WRITE, b'c', 0, TXN_BYTES as u32);
    pub const REPLY: u32 = ioc(WRITE, b'c', 1, TXN_BYTES as u32);
    pub const FREE_BUFFER: u32 = ioc(WRITE, b'c', 3, 4);
    pub const INCREFS: u32 = ioc(WRITE, b'c', 4, 4);
    pub const ACQUIRE: u32 = ioc(WRITE, b'c', 5, 4);
    pub const RELEASE: u32 = ioc(WRITE, b'c', 6, 4);
    pub const DECREFS: u32 = ioc(WRITE, b'c', 7, 4);
    pub const INCREFS_DONE: u32 = ioc(WRITE, b'c', 8, 8);
    pub const ACQUIRE_DONE: u32 = ioc(WRITE, b'c', 9, 8);
    pub const ENTER_LOOPER: u32 = ioc(NONE, b'c', 12, 0);
    pub const EXIT_LOOPER: u32 = ioc(NONE, b'c', 13, 0);
}

/// Returns the kernel sends (`BR_*`).
pub mod br {
    use super::{NONE, READ, TXN_BYTES, ioc};
    pub const ERROR: u32 = ioc(READ, b'r', 0, 4);
    pub const OK: u32 = ioc(NONE, b'r', 1, 0);
    pub const TRANSACTION: u32 = ioc(READ, b'r', 2, TXN_BYTES as u32);
    pub const REPLY: u32 = ioc(READ, b'r', 3, TXN_BYTES as u32);
    pub const DEAD_REPLY: u32 = ioc(NONE, b'r', 5, 0);
    pub const TRANSACTION_COMPLETE: u32 = ioc(NONE, b'r', 6, 0);
    pub const INCREFS: u32 = ioc(READ, b'r', 7, 8);
    pub const ACQUIRE: u32 = ioc(READ, b'r', 8, 8);
    pub const RELEASE: u32 = ioc(READ, b'r', 9, 8);
    pub const DECREFS: u32 = ioc(READ, b'r', 10, 8);
    pub const NOOP: u32 = ioc(NONE, b'r', 12, 0);
    pub const SPAWN_LOOPER: u32 = ioc(NONE, b'r', 13, 0);
    pub const FINISHED: u32 = ioc(NONE, b'r', 14, 0);
    pub const DEAD_BINDER: u32 = ioc(READ, b'r', 15, 4);
    pub const CLEAR_DEATH_NOTIFICATION_DONE: u32 = ioc(READ, b'r', 16, 4);
    pub const FAILED_REPLY: u32 = ioc(NONE, b'r', 17, 0);
}

/// Transaction flags.
pub const TF_ONE_WAY: u32 = 0x01;
pub const TF_STATUS_CODE: u32 = 0x08;

/// Handle of the service manager.
pub const SERVICE_MANAGER: u32 = 0;

/// `struct binder_transaction_data` with 32-bit pointers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Txn {
    /// Handle for an outgoing call, our object pointer for an incoming one.
    pub target: u32,
    pub cookie: u32,
    pub code: u32,
    pub flags: u32,
    pub sender_pid: u32,
    pub sender_euid: u32,
    pub data_size: u32,
    pub offsets_size: u32,
    /// Address of the payload: ours when sending, in the mmap when receiving.
    pub buffer: u32,
    pub offsets: u32,
}

impl Txn {
    pub fn decode(bytes: &[u8]) -> Option<Txn> {
        let w = |i: usize| word(bytes, i * 4);
        Some(Txn {
            target: w(0)?,
            cookie: w(1)?,
            code: w(2)?,
            flags: w(3)?,
            sender_pid: w(4)?,
            sender_euid: w(5)?,
            data_size: w(6)?,
            offsets_size: w(7)?,
            buffer: w(8)?,
            offsets: w(9)?,
        })
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        for value in [
            self.target,
            self.cookie,
            self.code,
            self.flags,
            self.sender_pid,
            self.sender_euid,
            self.data_size,
            self.offsets_size,
            self.buffer,
            self.offsets,
        ] {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    let b = bytes.get(at..at + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// A command for the write half of `BINDER_WRITE_READ`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Transaction {
        target: u32,
        code: u32,
        parcel: Parcel,
    },
    Reply(Parcel),
    FreeBuffer(u32),
    Acquire(u32),
    Release(u32),
    IncRefsDone {
        ptr: u32,
        cookie: u32,
    },
    AcquireDone {
        ptr: u32,
        cookie: u32,
    },
    EnterLooper,
    ExitLooper,
}

/// Encode commands. `addresses` gives the user-space addresses of a
/// Parcel's data and offsets, which the kernel copies from during the ioctl.
pub fn encode(commands: &[Command], addresses: &dyn Fn(&Parcel) -> (u32, u32)) -> Vec<u8> {
    let mut out = Vec::new();
    let put = |out: &mut Vec<u8>, value: u32| out.extend_from_slice(&value.to_le_bytes());
    for command in commands {
        match command {
            Command::Transaction {
                target,
                code,
                parcel,
            } => {
                put(&mut out, bc::TRANSACTION);
                outgoing(*target, *code, parcel, addresses).encode(&mut out);
            }
            Command::Reply(parcel) => {
                put(&mut out, bc::REPLY);
                outgoing(0, 0, parcel, addresses).encode(&mut out);
            }
            Command::FreeBuffer(ptr) => {
                put(&mut out, bc::FREE_BUFFER);
                put(&mut out, *ptr);
            }
            Command::Acquire(handle) => {
                put(&mut out, bc::ACQUIRE);
                put(&mut out, *handle);
            }
            Command::Release(handle) => {
                put(&mut out, bc::RELEASE);
                put(&mut out, *handle);
            }
            Command::IncRefsDone { ptr, cookie } => {
                put(&mut out, bc::INCREFS_DONE);
                put(&mut out, *ptr);
                put(&mut out, *cookie);
            }
            Command::AcquireDone { ptr, cookie } => {
                put(&mut out, bc::ACQUIRE_DONE);
                put(&mut out, *ptr);
                put(&mut out, *cookie);
            }
            Command::EnterLooper => put(&mut out, bc::ENTER_LOOPER),
            Command::ExitLooper => put(&mut out, bc::EXIT_LOOPER),
        }
    }
    out
}

fn outgoing(
    target: u32,
    code: u32,
    parcel: &Parcel,
    addresses: &dyn Fn(&Parcel) -> (u32, u32),
) -> Txn {
    let (buffer, offsets) = addresses(parcel);
    Txn {
        target,
        code,
        data_size: parcel.data.len() as u32,
        offsets_size: (parcel.offsets.len() * 4) as u32,
        buffer,
        offsets,
        ..Txn::default()
    }
}

/// One return from the read half of `BINDER_WRITE_READ`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Return {
    Noop,
    Ok,
    TransactionComplete,
    SpawnLooper,
    Finished,
    Error(u32),
    IncRefs { ptr: u32, cookie: u32 },
    Acquire { ptr: u32, cookie: u32 },
    Release { ptr: u32, cookie: u32 },
    DecRefs { ptr: u32, cookie: u32 },
    Transaction(Txn),
    Reply(Txn),
    DeadReply,
    FailedReply,
    DeadBinder(u32),
    ClearDeathNotificationDone(u32),
}

/// Parse the read buffer. An unknown or truncated return is an error, since
/// its length is unknown: the rest of the buffer can't be trusted.
pub fn parse_returns(bytes: &[u8]) -> Result<Vec<Return>, Error> {
    let mut returns = Vec::new();
    let mut at = 0;
    let truncated = |cmd: u32| Error(format!("binder: truncated return {cmd:#x}"));
    while at < bytes.len() {
        let cmd = word(bytes, at).ok_or_else(|| truncated(0))?;
        at += 4;
        let pair = |at: usize| Some((word(bytes, at)?, word(bytes, at + 4)?));
        let (ret, size) = match cmd {
            br::NOOP => (Return::Noop, 0),
            br::OK => (Return::Ok, 0),
            br::TRANSACTION_COMPLETE => (Return::TransactionComplete, 0),
            br::SPAWN_LOOPER => (Return::SpawnLooper, 0),
            br::FINISHED => (Return::Finished, 0),
            br::DEAD_REPLY => (Return::DeadReply, 0),
            br::FAILED_REPLY => (Return::FailedReply, 0),
            br::ERROR => (
                Return::Error(word(bytes, at).ok_or_else(|| truncated(cmd))?),
                4,
            ),
            br::DEAD_BINDER => (
                Return::DeadBinder(word(bytes, at).ok_or_else(|| truncated(cmd))?),
                4,
            ),
            br::CLEAR_DEATH_NOTIFICATION_DONE => (
                Return::ClearDeathNotificationDone(word(bytes, at).ok_or_else(|| truncated(cmd))?),
                4,
            ),
            br::INCREFS | br::ACQUIRE | br::RELEASE | br::DECREFS => {
                let (ptr, cookie) = pair(at).ok_or_else(|| truncated(cmd))?;
                let ret = match cmd {
                    br::INCREFS => Return::IncRefs { ptr, cookie },
                    br::ACQUIRE => Return::Acquire { ptr, cookie },
                    br::RELEASE => Return::Release { ptr, cookie },
                    _ => Return::DecRefs { ptr, cookie },
                };
                (ret, 8)
            }
            br::TRANSACTION | br::REPLY => {
                let txn = bytes
                    .get(at..at + TXN_BYTES)
                    .and_then(Txn::decode)
                    .ok_or_else(|| truncated(cmd))?;
                let ret = if cmd == br::TRANSACTION {
                    Return::Transaction(txn)
                } else {
                    Return::Reply(txn)
                };
                (ret, TXN_BYTES)
            }
            _ => return Err(Error(format!("binder: unknown return {cmd:#x}"))),
        };
        returns.push(ret);
        at += size;
    }
    Ok(returns)
}

/// Access to `/dev/binder`.
pub trait Driver {
    /// One `BINDER_WRITE_READ`: write all `commands`, then, if `read`, block
    /// until the kernel has returns and give back the bytes it filled in.
    fn write_read(&mut self, commands: &[Command], read: bool) -> Result<Vec<u8>, Error>;
    /// Wait up to `timeout_ms` for returns. `Ok(true)` when some are ready.
    fn wait(&mut self, timeout_ms: i32) -> Result<bool, Error>;
    /// Copy `len` bytes at `ptr` in the receive mapping.
    fn payload(&self, ptr: u32, len: u32) -> Result<Vec<u8>, Error>;
}

/// A received reply.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reply {
    pub data: Vec<u8>,
    /// Offsets of Binder objects in `data`.
    pub objects: Vec<u32>,
    /// Receive buffer still to free. Freeing releases the references the
    /// reply carries, so take your own (`BC_ACQUIRE`) first.
    pub buffer: u32,
}

impl Reply {
    /// The first remote object's handle (`bio_get_ref`).
    pub fn handle(&self) -> Option<u32> {
        self.objects.iter().find_map(|&at| {
            let at = at as usize;
            (word(&self.data, at)? == TYPE_HANDLE).then(|| word(&self.data, at + 8))?
        })
    }
}

/// The focus service over Binder: implements [`Focus`] and queues the
/// listener's callbacks as player [`Event`]s.
pub struct BinderFocus<D: Driver> {
    driver: D,
    service: u32,
    listener: u32,
    events: VecDeque<Event>,
    lease: Option<crate::handoff::Lease>,
    log: Option<fn(&str)>,
}

impl<D: Driver> BinderFocus<D> {
    /// Look up `libre.sourceswitch`, take a reference and enter the looper,
    /// as ssclient does. `listener` is the address that names our listener
    /// object to the kernel; any stable non-zero value works.
    pub fn connect(driver: D, listener: u32, log: Option<fn(&str)>) -> Result<Self, Error> {
        let mut focus = BinderFocus {
            driver,
            service: 0,
            listener,
            events: VecDeque::new(),
            lease: None,
            log,
        };
        let reply = focus.call(SERVICE_MANAGER, CHECK_SERVICE, lookup_request(SERVICE_NAME))?;
        let handle = reply
            .handle()
            .ok_or_else(|| Error(format!("{SERVICE_NAME} not registered")));
        let handle = match handle {
            Ok(handle) => handle,
            Err(error) => {
                focus.free(&reply);
                return Err(error);
            }
        };
        focus.service = handle;
        focus.say(&format!("{SERVICE_NAME} handle {handle}"));
        // As ssclient's lookup: acquire before freeing the reply, whose
        // release would otherwise drop the only reference to the handle.
        focus.driver.write_read(
            &[
                Command::Acquire(handle),
                Command::FreeBuffer(reply.buffer),
                Command::EnterLooper,
            ],
            false,
        )?;
        Ok(focus)
    }

    /// Serialize streaming clients before either can report Playing.
    pub fn with_handoff(mut self, dir: &std::path::Path) -> Result<Self, Error> {
        self.lease = Some(
            crate::handoff::Lease::acquire(dir, std::time::Duration::from_millis(500))
                .map_err(|e| Error(format!("waiting for the previous source: {e}")))?,
        );
        Ok(self)
    }

    /// A speculative claim must never cause an ordinary handoff.
    #[cfg(feature = "airplay2")]
    pub fn with_preparation(mut self, dir: &std::path::Path) -> Result<Self, Error> {
        self.lease = Some(
            crate::handoff::Lease::prepare(dir, std::time::Duration::from_millis(200))
                .map_err(|e| Error(format!("waiting for paused source: {e}")))?,
        );
        Ok(self)
    }

    pub fn driver(&self) -> &D {
        &self.driver
    }

    /// Serve callbacks for up to `timeout_ms`.
    pub fn serve(&mut self, timeout_ms: i32) -> Result<(), Error> {
        if self.driver.wait(timeout_ms)? {
            let bytes = self.driver.write_read(&[], true)?;
            self.process(&bytes)?;
        }
        if let Some(lease) = &mut self.lease
            && lease
                .requested()
                .map_err(|e| Error(format!("checking output request: {e}")))?
            && !self.events.contains(&Event::FocusLost)
        {
            self.say("handoff: another local source requested the output");
            self.events.push_back(Event::Handoff);
        }
        Ok(())
    }

    /// Events received so far, oldest first.
    pub fn take_events(&mut self) -> Vec<Event> {
        self.events.drain(..).collect()
    }

    /// Leave the looper. The kernel drops our references when the file
    /// closes.
    pub fn close(&mut self) {
        let _ = self.driver.write_read(&[Command::ExitLooper], false);
    }

    fn say(&self, text: &str) {
        if let Some(log) = self.log {
            log(text);
        }
    }

    fn focus_call(&mut self, call: FocusCall) -> Result<Option<u32>, Error> {
        let (code, parcel) = focus_request(call, self.listener);
        let reply = self.call(self.service, code, parcel)?;
        self.free(&reply);
        let value = reply_value(&reply.data);
        self.say(&format!("{call:?} returned {value:?}"));
        Ok(value)
    }

    /// `binder_call`: send, then read until the reply, serving nested
    /// callbacks on the way.
    fn call(&mut self, target: u32, code: u32, parcel: Parcel) -> Result<Reply, Error> {
        let mut commands = vec![Command::Transaction {
            target,
            code,
            parcel,
        }];
        loop {
            let bytes = self.driver.write_read(&commands, true)?;
            commands.clear();
            if let Some(reply) = self.process(&bytes)? {
                return Ok(reply);
            }
        }
    }

    /// `BC_FREE_BUFFER` for a reply from [`call`](Self::call).
    fn free(&mut self, reply: &Reply) {
        let _ = self
            .driver
            .write_read(&[Command::FreeBuffer(reply.buffer)], false);
    }

    /// `binder_parse`: handle every return in the buffer. Gives back the
    /// reply, if one came, with its buffer not yet freed.
    fn process(&mut self, bytes: &[u8]) -> Result<Option<Reply>, Error> {
        let mut reply = None;
        let result = self.process_into(bytes, &mut reply);
        if result.is_err()
            && let Some(reply) = reply.take()
        {
            self.free(&reply);
        }
        result.map(|()| reply)
    }

    fn process_into(&mut self, bytes: &[u8], reply: &mut Option<Reply>) -> Result<(), Error> {
        for ret in parse_returns(bytes)? {
            match ret {
                Return::Noop
                | Return::Ok
                | Return::TransactionComplete
                | Return::SpawnLooper
                | Return::Finished
                | Return::Release { .. }
                | Return::DecRefs { .. }
                | Return::ClearDeathNotificationDone(_) => {}
                Return::IncRefs { ptr, cookie } => {
                    self.driver
                        .write_read(&[Command::IncRefsDone { ptr, cookie }], false)?;
                }
                Return::Acquire { ptr, cookie } => {
                    self.driver
                        .write_read(&[Command::AcquireDone { ptr, cookie }], false)?;
                }
                Return::Transaction(txn) => self.incoming(txn)?,
                Return::Reply(txn) => {
                    let received = self.received(&txn);
                    let keep =
                        reply.is_none() && txn.flags & TF_STATUS_CODE == 0 && received.is_ok();
                    if !keep {
                        self.driver
                            .write_read(&[Command::FreeBuffer(txn.buffer)], false)?;
                    }
                    let received = received?;
                    if txn.flags & TF_STATUS_CODE != 0 {
                        let status = reply_value(&received.data).unwrap_or(0) as i32;
                        return Err(Error(format!("binder: call failed with status {status}")));
                    }
                    if keep {
                        *reply = Some(received);
                    }
                }
                Return::DeadReply => return Err(Error("binder: target is dead".into())),
                Return::FailedReply => return Err(Error("binder: call failed".into())),
                Return::Error(code) => return Err(Error(format!("binder: error {}", code as i32))),
                Return::DeadBinder(_) => self.events.push_back(Event::Disconnected),
            }
        }
        Ok(())
    }

    fn received(&self, txn: &Txn) -> Result<Reply, Error> {
        let data = self.driver.payload(txn.buffer, txn.data_size)?;
        let offsets = self.driver.payload(txn.offsets, txn.offsets_size)?;
        let objects = offsets
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        Ok(Reply {
            data,
            objects,
            buffer: txn.buffer,
        })
    }

    /// A transaction on our listener: decode, queue the event, answer.
    fn incoming(&mut self, txn: Txn) -> Result<(), Error> {
        let data = self.driver.payload(txn.buffer, txn.data_size)?;
        let callback = decode_listener(txn.code, &data);
        self.say(&format!(
            "callback code {:#x} from pid {}: {callback:?}",
            txn.code, txn.sender_pid
        ));
        let answer = match callback {
            Callback::Event(event) => {
                self.events.push_back(event);
                Parcel::new()
            }
            Callback::Describe => describe_reply(),
            Callback::Ignore => Parcel::new(),
        };
        let mut commands = vec![Command::FreeBuffer(txn.buffer)];
        if txn.flags & TF_ONE_WAY == 0 {
            commands.push(Command::Reply(answer));
        }
        self.driver.write_read(&commands, false)?;
        Ok(())
    }
}

impl<D: Driver> crate::player::FocusEvents for BinderFocus<D> {
    fn offer_preparation(&mut self, offered: bool) {
        if let Some(lease) = &self.lease {
            let _ = lease.offer_preparation(offered);
        }
    }

    fn grant_preparation(&mut self) -> bool {
        self.lease
            .as_ref()
            .is_some_and(|lease| lease.grant_preparation().unwrap_or(false))
    }

    fn handoff_requested(&mut self) -> bool {
        self.lease
            .as_mut()
            .is_some_and(|lease| lease.requested().unwrap_or(true))
    }

    fn serve(&mut self, timeout_ms: i32) -> Result<(), Error> {
        BinderFocus::serve(self, timeout_ms)
    }

    fn take_events(&mut self) -> Vec<Event> {
        BinderFocus::take_events(self)
    }
}

impl<D: Driver> Focus for BinderFocus<D> {
    fn request(&mut self, source: u32) -> Result<bool, Error> {
        let granted = self.focus_call(FocusCall::PlayMySource(source))? == Some(1);
        if granted {
            self.say(&crate::supervisor::claimed_line(source));
        }
        Ok(granted)
    }

    fn report(&mut self, state: Reported) -> Result<(), Error> {
        self.focus_call(FocusCall::UpdatePlayerState(state))
            .map(|_| ())
    }

    fn release(&mut self) {
        let _ = self.focus_call(FocusCall::DisconnectMySource);
        self.say(crate::supervisor::RELEASED_LINE);
        self.lease = None;
    }

    fn notify_stopped(&mut self) {
        let _ = self.focus_call(FocusCall::NotifyPlaybackStopped);
        self.say(crate::supervisor::RELEASED_LINE);
        self.lease = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_the_32_bit_arm_kernel() {
        assert_eq!(BINDER_WRITE_READ, 0xC018_6201);
        assert_eq!(bc::TRANSACTION, 0x4028_6300);
        assert_eq!(bc::REPLY, 0x4028_6301);
        assert_eq!(bc::FREE_BUFFER, 0x4004_6303);
        assert_eq!(
            [bc::INCREFS, bc::ACQUIRE, bc::RELEASE, bc::DECREFS],
            [0x4004_6304, 0x4004_6305, 0x4004_6306, 0x4004_6307]
        );
        assert_eq!(bc::INCREFS_DONE, 0x4008_6308);
        assert_eq!(bc::ACQUIRE_DONE, 0x4008_6309);
        assert_eq!((bc::ENTER_LOOPER, bc::EXIT_LOOPER), (0x630C, 0x630D));
        assert_eq!(br::ERROR, 0x8004_7200);
        assert_eq!(br::OK, 0x7201);
        assert_eq!(br::TRANSACTION, 0x8028_7202);
        assert_eq!(br::REPLY, 0x8028_7203);
        assert_eq!(br::DEAD_REPLY, 0x7205);
        assert_eq!(br::TRANSACTION_COMPLETE, 0x7206);
        assert_eq!(
            [br::INCREFS, br::ACQUIRE, br::RELEASE, br::DECREFS],
            [0x8008_7207, 0x8008_7208, 0x8008_7209, 0x8008_720A]
        );
        assert_eq!((br::NOOP, br::SPAWN_LOOPER), (0x720C, 0x720D));
        assert_eq!(br::DEAD_BINDER, 0x8004_720F);
        assert_eq!(br::FAILED_REPLY, 0x7211);
    }

    #[test]
    fn transaction_encodes_as_command_plus_ten_words() {
        let mut parcel = Parcel::new();
        parcel.put_local_object(0x40).put_u32(31);
        let bytes = encode(
            &[Command::Transaction {
                target: 7,
                code: 1,
                parcel,
            }],
            &|_| (0x1000, 0x2000),
        );
        let words: Vec<u32> = bytes
            .chunks(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        assert_eq!(
            words,
            [bc::TRANSACTION, 7, 0, 1, 0, 0, 0, 20, 4, 0x1000, 0x2000]
        );
    }

    #[test]
    fn free_then_reply_packs_like_binder_send_reply() {
        let bytes = encode(
            &[Command::FreeBuffer(0xAB00), Command::Reply(Parcel::new())],
            &|_| (0x10, 0x20),
        );
        assert_eq!(bytes.len(), 4 + 4 + 4 + TXN_BYTES);
        assert_eq!(word(&bytes, 0), Some(bc::FREE_BUFFER));
        assert_eq!(word(&bytes, 4), Some(0xAB00));
        assert_eq!(word(&bytes, 8), Some(bc::REPLY));
    }

    #[test]
    fn returns_parse_with_their_payloads() {
        let mut bytes = Vec::new();
        for w in [br::NOOP, br::INCREFS, 0x40, 0, br::TRANSACTION_COMPLETE] {
            bytes.extend_from_slice(&w.to_le_bytes());
        }
        bytes.extend_from_slice(&br::REPLY.to_le_bytes());
        Txn {
            data_size: 4,
            buffer: 0x9000,
            ..Txn::default()
        }
        .encode(&mut bytes);
        let returns = parse_returns(&bytes).unwrap();
        assert_eq!(returns.len(), 4);
        assert_eq!(
            returns[1],
            Return::IncRefs {
                ptr: 0x40,
                cookie: 0
            }
        );
        assert!(matches!(returns[3], Return::Reply(t) if t.buffer == 0x9000));
    }

    #[test]
    fn unknown_or_truncated_returns_are_errors() {
        assert!(parse_returns(&0x1234u32.to_le_bytes()).is_err());
        assert!(parse_returns(&br::REPLY.to_le_bytes()).is_err());
        assert!(parse_returns(&[1, 2]).is_err());
    }

    #[test]
    fn reply_handle_reads_the_flat_object() {
        let mut data = Vec::new();
        for w in [TYPE_HANDLE, 0x17f, 5, 0] {
            data.extend_from_slice(&w.to_le_bytes());
        }
        let reply = Reply {
            data,
            objects: vec![0],
            buffer: 0,
        };
        assert_eq!(reply.handle(), Some(5));
        assert_eq!(Reply::default().handle(), None);
    }
}
