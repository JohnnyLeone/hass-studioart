//! In-memory backends for desktop tests and `ls9-player selftest`.
//!
//! They record every call in a shared log, so a test can check the exact
//! order of focus requests, state reports and output calls.

use std::cell::RefCell;
use std::rc::Rc;

use crate::player::{Error, Focus, Format, Output, Reported};

/// One recorded backend call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    Request(u32),
    Report(Reported),
    Release,
    NotifyStopped,
    Open(Format),
    Write(usize),
    Close,
}

pub type Log = Rc<RefCell<Vec<Call>>>;

pub fn log() -> Log {
    Rc::new(RefCell::new(Vec::new()))
}

/// A focus service that grants or denies and can fail state reports.
pub struct FakeFocus {
    pub log: Log,
    pub grant: bool,
    pub fail_request: bool,
    pub fail_report: bool,
}

impl FakeFocus {
    pub fn granting(log: &Log) -> Self {
        Self {
            log: Rc::clone(log),
            grant: true,
            fail_request: false,
            fail_report: false,
        }
    }

    pub fn denying(log: &Log) -> Self {
        Self {
            grant: false,
            ..Self::granting(log)
        }
    }
}

impl Focus for FakeFocus {
    fn request(&mut self, source: u32) -> Result<bool, Error> {
        self.log.borrow_mut().push(Call::Request(source));
        if self.fail_request {
            return Err(Error("focus service unreachable".into()));
        }
        Ok(self.grant)
    }

    fn report(&mut self, state: Reported) -> Result<(), Error> {
        self.log.borrow_mut().push(Call::Report(state));
        if self.fail_report {
            return Err(Error("report failed".into()));
        }
        Ok(())
    }

    fn release(&mut self) {
        self.log.borrow_mut().push(Call::Release);
    }

    fn notify_stopped(&mut self) {
        self.log.borrow_mut().push(Call::NotifyStopped);
    }
}

/// A PCM output that accepts everything or fails on open or write.
pub struct FakeOutput {
    pub log: Log,
    pub fail_open: bool,
    pub fail_write: bool,
}

impl FakeOutput {
    pub fn new(log: &Log) -> Self {
        Self {
            log: Rc::clone(log),
            fail_open: false,
            fail_write: false,
        }
    }
}

impl Output for FakeOutput {
    fn open(&mut self, format: Format) -> Result<(), Error> {
        self.log.borrow_mut().push(Call::Open(format));
        if self.fail_open {
            return Err(Error("no PCM device".into()));
        }
        Ok(())
    }

    fn write(&mut self, data: &[u8]) -> Result<usize, Error> {
        if self.fail_write {
            return Err(Error("PCM write failed".into()));
        }
        self.log.borrow_mut().push(Call::Write(data.len()));
        Ok(data.len())
    }

    fn close(&mut self) {
        self.log.borrow_mut().push(Call::Close);
    }
}
