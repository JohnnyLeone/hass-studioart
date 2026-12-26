//! A scripted `/dev/binder` for desktop tests: plays the kernel, the
//! service manager and Libre's focus service in `mediaserver`.
//!
//! It answers the lookup with a handle, grants or denies `PlayMySource`,
//! sends the reference-count requests the kernel sends for our listener
//! object, and delivers listener callbacks either while a call is in flight
//! (nested, as `mediaserver` does when it stops us) or while idle. The
//! reply to an in-flight call waits until our listener has answered, as in
//! the kernel. Everything written is recorded for the test to check.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::binder::{OBJECT_FLAGS, Parcel, TYPE_HANDLE};
use crate::player::Error;
use crate::transport::{Command, Driver, TF_ONE_WAY, Txn, br};

/// Handle the fake service manager gives out for `libre.sourceswitch`.
pub const SERVICE_HANDLE: u32 = 7;
/// Sender pid on delivered callbacks.
pub const MEDIASERVER_PID: u32 = 1234;

/// When a scheduled callback arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    /// While idle, on the wait after `after_waits` earlier waits.
    Idle { after_waits: usize },
    /// Nested in the next call with this focus transaction code.
    During(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scheduled {
    pub when: When,
    pub code: u32,
    pub data: Vec<u8>,
    pub one_way: bool,
}

#[derive(Debug, Default)]
pub struct Kernel {
    pub registered: bool,
    pub grant: bool,
    /// Fail calls with this focus transaction code (`BR_FAILED_REPLY`).
    pub fail_code: Option<u32>,
    /// Simulate a failure while polling for listener callbacks.
    pub fail_wait: bool,
    pub writes: Vec<Command>,
    /// What our listener answered, in order.
    pub listener_replies: Vec<Parcel>,
    pub scheduled: Vec<Scheduled>,
    pending: Vec<u8>,
    deferred: Vec<u8>,
    buffers: HashMap<u32, Vec<u8>>,
    next_buffer: u32,
    listener: Option<u32>,
    /// Our strong references on the service handle, as the kernel counts
    /// them: one per unfreed reply that carries it, plus each `BC_ACQUIRE`.
    service_refs: u32,
    /// Unfreed reply buffers that carry the service handle.
    handle_buffers: Vec<u32>,
    /// Kernel complaints, as `dmesg` would show them.
    pub errors: Vec<String>,
    waits: usize,
}

impl Kernel {
    /// Receive buffers not yet freed with `BC_FREE_BUFFER`.
    pub fn unfreed(&self) -> usize {
        self.buffers.len()
    }

    /// Focus transaction codes sent to the service, in order.
    pub fn focus_codes(&self) -> Vec<u32> {
        self.writes
            .iter()
            .filter_map(|c| match c {
                Command::Transaction { target, code, .. } if *target == SERVICE_HANDLE => {
                    Some(*code)
                }
                _ => None,
            })
            .collect()
    }

    fn put(&mut self, value: u32) {
        self.pending.extend_from_slice(&value.to_le_bytes());
    }

    /// One receive buffer holding the data, then the offsets at the next
    /// 4-byte boundary, as the kernel lays them out. Returns both addresses.
    fn alloc(&mut self, mut data: Vec<u8>, offsets: &[u32]) -> (u32, u32) {
        self.next_buffer += 0x1000;
        let ptr = 0x10_0000 + self.next_buffer;
        while !data.len().is_multiple_of(4) {
            data.push(0);
        }
        let offsets_ptr = ptr + data.len() as u32;
        data.extend(offsets.iter().flat_map(|o| o.to_le_bytes()));
        self.buffers.insert(ptr, data);
        let offsets_ptr = if offsets.is_empty() { 0 } else { offsets_ptr };
        (ptr, offsets_ptr)
    }

    fn reply_bytes(&mut self, data: Vec<u8>, objects: &[u32]) -> Vec<u8> {
        let data_size = data.len() as u32;
        let (buffer, offsets) = self.alloc(data, objects);
        let txn = Txn {
            data_size,
            offsets_size: (objects.len() * 4) as u32,
            buffer,
            offsets,
            ..Txn::default()
        };
        let mut out = br::REPLY.to_le_bytes().to_vec();
        txn.encode(&mut out);
        out
    }

    fn answer(&mut self, target: u32, code: u32) -> Vec<u8> {
        let word = |v: u32| v.to_le_bytes().to_vec();
        if target == 0 {
            if !self.registered {
                // servicemanager answers an unknown name with a bare 0.
                return self.reply_bytes(word(0), &[]);
            }
            let object = [TYPE_HANDLE, OBJECT_FLAGS, SERVICE_HANDLE, 0]
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect();
            let reply = self.reply_bytes(object, &[0]);
            self.service_refs += 1;
            self.handle_buffers.push(0x10_0000 + self.next_buffer);
            return reply;
        }
        if self.service_refs == 0 {
            self.errors.push("got transaction to invalid handle".into());
            return br::FAILED_REPLY.to_le_bytes().to_vec();
        }
        if self.fail_code == Some(code) {
            return br::FAILED_REPLY.to_le_bytes().to_vec();
        }
        let value = match code {
            1 => u32::from(self.grant),
            _ => 0,
        };
        self.reply_bytes(word(value), &[])
    }

    fn deliver(&mut self, callback: Scheduled) {
        let data_size = callback.data.len() as u32;
        let (buffer, _) = self.alloc(callback.data, &[]);
        let txn = Txn {
            target: self.listener.unwrap_or(0),
            code: callback.code,
            flags: if callback.one_way { TF_ONE_WAY } else { 0 },
            sender_pid: MEDIASERVER_PID,
            data_size,
            buffer,
            ..Txn::default()
        };
        self.put(br::TRANSACTION);
        let mut bytes = Vec::new();
        txn.encode(&mut bytes);
        self.pending.extend(bytes);
    }

    fn transaction(&mut self, target: u32, code: u32, parcel: &Parcel) {
        self.put(br::NOOP);
        self.put(br::TRANSACTION_COMPLETE);
        if target != 0
            && self.listener.is_none()
            && let Some(&at) = parcel.offsets.first()
        {
            let at = at as usize + 8;
            let b = &parcel.data[at..at + 4];
            let ptr = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            self.listener = Some(ptr);
            for cmd in [br::INCREFS, br::ACQUIRE] {
                self.put(cmd);
                self.put(ptr);
                self.put(0);
            }
        }
        let reply = self.answer(target, code);
        let nested = self
            .scheduled
            .iter()
            .position(|s| target == SERVICE_HANDLE && s.when == When::During(code));
        match nested.map(|i| self.scheduled.remove(i)) {
            Some(callback) => {
                let one_way = callback.one_way;
                self.deliver(callback);
                if one_way {
                    self.pending.extend(reply);
                } else {
                    self.deferred = reply;
                }
            }
            None => self.pending.extend(reply),
        }
    }
}

/// The driver handed to [`crate::transport::BinderFocus`]; the test keeps a
/// second handle on the same [`Kernel`].
pub struct FakeBinder(pub Rc<RefCell<Kernel>>);

impl FakeBinder {
    pub fn new(registered: bool, grant: bool) -> (FakeBinder, Rc<RefCell<Kernel>>) {
        let kernel = Rc::new(RefCell::new(Kernel {
            registered,
            grant,
            ..Kernel::default()
        }));
        (FakeBinder(Rc::clone(&kernel)), kernel)
    }
}

impl Driver for FakeBinder {
    fn write_read(&mut self, commands: &[Command], read: bool) -> Result<Vec<u8>, Error> {
        let mut k = self.0.borrow_mut();
        for command in commands {
            k.writes.push(command.clone());
            match command {
                Command::Transaction {
                    target,
                    code,
                    parcel,
                } => k.transaction(*target, *code, parcel),
                Command::Reply(parcel) => {
                    k.listener_replies.push(parcel.clone());
                    let deferred = std::mem::take(&mut k.deferred);
                    k.pending.extend(deferred);
                }
                Command::FreeBuffer(ptr) => {
                    k.buffers.remove(ptr);
                    if let Some(i) = k.handle_buffers.iter().position(|b| b == ptr) {
                        // Releasing the buffer drops the reference it carried.
                        k.handle_buffers.remove(i);
                        k.service_refs -= 1;
                    }
                }
                Command::Acquire(handle) => {
                    if *handle == SERVICE_HANDLE && k.service_refs > 0 {
                        k.service_refs += 1;
                    } else {
                        k.errors
                            .push(format!("refcount change on invalid ref {handle}"));
                    }
                }
                _ => {}
            }
        }
        if !read {
            return Ok(Vec::new());
        }
        if k.pending.is_empty() {
            return Err(Error("fake binder: read would block forever".into()));
        }
        Ok(std::mem::take(&mut k.pending))
    }

    fn wait(&mut self, _timeout_ms: i32) -> Result<bool, Error> {
        let mut k = self.0.borrow_mut();
        if k.fail_wait {
            return Err(Error("fake binder: poll failed".into()));
        }
        k.waits += 1;
        if !k.pending.is_empty() {
            return Ok(true);
        }
        let waits = k.waits;
        let due = k
            .scheduled
            .iter()
            .position(|s| matches!(s.when, When::Idle { after_waits } if waits > after_waits));
        match due {
            Some(i) => {
                let callback = k.scheduled.remove(i);
                k.deliver(callback);
                Ok(true)
            }
            None => Ok(false),
        }
    }

    fn payload(&self, ptr: u32, len: u32) -> Result<Vec<u8>, Error> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let k = self.0.borrow();
        let (start, bytes) = k
            .buffers
            .iter()
            .find(|&(&start, bytes)| ptr >= start && ptr < start + bytes.len() as u32)
            .ok_or_else(|| Error(format!("fake binder: no buffer at {ptr:#x}")))?;
        let at = (ptr - start) as usize;
        bytes
            .get(at..at + len as usize)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| Error("fake binder: payload too long".into()))
    }
}
