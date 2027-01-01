//! Apple's authentication coprocessor (MFi) on the speaker's I2C bus.
//!
//! The A100's network module carries the chip at address 0x10 on
//! `/dev/i2c-0`, where the stock AirPlay receiver uses it. Its register
//! sequence, as the stock receiver drives it:
//!
//! - 0x02: authentication protocol major version (2 or 3).
//! - 0x30: certificate length (2 bytes, big-endian), 0x31: certificate.
//! - Signing: a 3.0 chip takes a SHA-256 digest at 0x21; a 2.0 chip takes
//!   a SHA-1 digest with a 2-byte length at 0x20. Writing 1 to 0x10 starts
//!   it; 0x11 holds the signature length (2 bytes), 0x12 the signature.
//!
//! The chip sleeps and stays busy while signing; it then NACKs, so every
//! transfer is retried every 5 ms for up to 2 s, as the stock receiver does.

use std::io;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use sha1::Sha1;
use sha2::{Digest, Sha256};

/// Raw I2C transfers to one device: each write or read is one transaction.
pub trait I2cBus: Send {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize>;
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
}

impl I2cBus for Box<dyn I2cBus> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        (**self).write(bytes)
    }
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (**self).read(buf)
    }
}

/// Opens the chip's bus (`/dev/i2c-0` on the speaker).
pub type OpenBus = fn() -> io::Result<Box<dyn I2cBus>>;

/// The chip's I2C address.
pub const ADDRESS: u16 = 0x10;
const RETRY: Duration = Duration::from_millis(5);
const DEADLINE: Duration = Duration::from_secs(2);
// Local limits on a single I2C transfer. A bad register read must not
// turn into an arbitrary length transaction on the shared bus.
const MAX_CERTIFICATE: usize = 4096;
const MAX_SIGNATURE: usize = 512;

const PROTOCOL_MAJOR: u8 = 0x02;
const CONTROL: u8 = 0x10;
const SIGNATURE_LENGTH: u8 = 0x11;
const SIGNATURE: u8 = 0x12;
const CHALLENGE_LENGTH: u8 = 0x20;
const CHALLENGE: u8 = 0x21;
const CERTIFICATE_LENGTH: u8 = 0x30;
const CERTIFICATE: u8 = 0x31;
/// Control: start a signature.
const START_SIGNATURE: u8 = 1;

pub struct Chip<B> {
    bus: B,
    /// The protocol version, read once: it cannot change at run time.
    major: Option<u8>,
}

impl<B: I2cBus> Chip<B> {
    pub fn new(bus: B) -> Self {
        Chip { bus, major: None }
    }

    /// Retry a NACK. A partial transfer may have moved the device's
    /// internal pointer or partially submitted a command. Do not replay it.
    fn retry(
        &mut self,
        len: usize,
        mut op: impl FnMut(&mut B) -> io::Result<usize>,
    ) -> io::Result<()> {
        let deadline = Instant::now() + DEADLINE;
        loop {
            match op(&mut self.bus) {
                Ok(n) if n == len => return Ok(()),
                Ok(n) => return Err(io::Error::other(format!("short transfer: {n} of {len}"))),
                Err(e) => {
                    // Linux adapters report NACK as EIO, ENXIO or EREMOTEIO.
                    let retryable = matches!(e.raw_os_error(), Some(5 | 6 | 121))
                        || matches!(
                            e.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        );
                    if !retryable || Instant::now() >= deadline {
                        return Err(e);
                    }
                    thread::sleep(RETRY);
                }
            }
        }
    }

    fn write_register(&mut self, register: u8, data: &[u8]) -> io::Result<()> {
        let mut bytes = Vec::with_capacity(1 + data.len());
        bytes.push(register);
        bytes.extend_from_slice(data);
        self.retry(bytes.len(), |bus| bus.write(&bytes))
    }

    fn read_register(&mut self, register: u8, len: usize) -> io::Result<Vec<u8>> {
        self.retry(1, |bus| bus.write(&[register]))?;
        let mut buf = vec![0u8; len];
        self.retry(len, |bus| bus.read(&mut buf))?;
        Ok(buf)
    }

    fn read_blob(&mut self, length: u8, data: u8, max: usize) -> io::Result<Vec<u8>> {
        let b = self.read_register(length, 2)?;
        let len = usize::from(u16::from_be_bytes([b[0], b[1]]));
        if !(1..=max).contains(&len) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid length {len} at register {length:#04x}"),
            ));
        }
        self.read_register(data, len)
    }

    /// Authentication protocol major version: 2 or 3.
    pub fn protocol_major(&mut self) -> io::Result<u8> {
        if let Some(major) = self.major {
            return Ok(major);
        }
        match self.read_register(PROTOCOL_MAJOR, 1)?[0] {
            major @ (2 | 3) => {
                self.major = Some(major);
                Ok(major)
            }
            major => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported MFi protocol {major}"),
            )),
        }
    }

    pub fn certificate(&mut self) -> io::Result<Vec<u8>> {
        self.read_blob(CERTIFICATE_LENGTH, CERTIFICATE, MAX_CERTIFICATE)
    }

    /// The chip's signature over `data`, hashed as its version needs.
    pub fn sign(&mut self, data: &[u8]) -> io::Result<Vec<u8>> {
        if self.protocol_major()? == 3 {
            let digest = Sha256::digest(data);
            self.write_register(CHALLENGE, &digest)?;
        } else {
            let digest = Sha1::digest(data);
            let mut challenge = (digest.len() as u16).to_be_bytes().to_vec();
            challenge.extend_from_slice(&digest);
            self.write_register(CHALLENGE_LENGTH, &challenge)?;
        }
        self.write_register(CONTROL, &[START_SIGNATURE])?;
        self.read_blob(SIGNATURE_LENGTH, SIGNATURE, MAX_SIGNATURE)
    }
}

/// shairplay's signer on the chip; the certificate is read once.
pub struct Signer<B> {
    chip: Mutex<Chip<B>>,
    certificate: Vec<u8>,
}

impl<B: I2cBus> Signer<B> {
    /// Check the chip and read its certificate. Returns the protocol
    /// version too, for the log.
    pub fn open(bus: B) -> io::Result<(Self, u8)> {
        let mut chip = Chip::new(bus);
        let major = chip.protocol_major()?;
        let certificate = chip.certificate()?;
        Ok((
            Signer {
                chip: Mutex::new(chip),
                certificate,
            },
            major,
        ))
    }

    pub fn certificate_len(&self) -> usize {
        self.certificate.len()
    }
}

impl<B: I2cBus> shairplay::MfiSigner for Signer<B> {
    fn certificate(&self) -> Result<Vec<u8>, String> {
        Ok(self.certificate.clone())
    }

    fn sign(&self, data: &[u8]) -> Result<Vec<u8>, String> {
        self.chip
            .lock()
            .map_err(|_| "chip lock poisoned".to_string())?
            .sign(data)
            .map_err(|e| format!("MFi chip: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex as StdMutex};

    /// A simulated chip: registers, NACKs while waking, a fixed signature.
    #[derive(Default)]
    struct State {
        registers: HashMap<u8, Vec<u8>>,
        pointer: u8,
        naks: usize,
        writes: Vec<Vec<u8>>,
    }

    #[derive(Clone, Default)]
    struct FakeBus(Arc<StdMutex<State>>);

    impl I2cBus for FakeBus {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let mut s = self.0.lock().unwrap();
            if s.naks > 0 {
                s.naks -= 1;
                return Err(io::Error::from_raw_os_error(6)); // ENXIO: NACK
            }
            s.writes.push(bytes.to_vec());
            s.pointer = bytes[0];
            if bytes.len() > 1 {
                let register = bytes[0];
                s.registers.insert(register, bytes[1..].to_vec());
                if register == CONTROL && bytes[1] == START_SIGNATURE {
                    s.registers.insert(SIGNATURE_LENGTH, vec![0, 4]);
                    s.registers.insert(SIGNATURE, vec![0xDE, 0xAD, 0xBE, 0xEF]);
                    s.naks = 2; // busy signing
                }
            }
            Ok(bytes.len())
        }

        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut s = self.0.lock().unwrap();
            if s.naks > 0 {
                s.naks -= 1;
                return Err(io::Error::from_raw_os_error(6));
            }
            let value = s.registers.get(&s.pointer).cloned().unwrap_or_default();
            let n = buf.len().min(value.len());
            buf[..n].copy_from_slice(&value[..n]);
            Ok(n)
        }
    }

    fn chip(major: u8) -> FakeBus {
        let bus = FakeBus::default();
        {
            let mut s = bus.0.lock().unwrap();
            s.registers.insert(PROTOCOL_MAJOR, vec![major]);
            s.registers.insert(CERTIFICATE_LENGTH, vec![0, 3]);
            s.registers.insert(CERTIFICATE, vec![1, 2, 3]);
            s.naks = 1; // asleep at first
        }
        bus
    }

    #[test]
    fn reads_version_and_certificate_after_waking() {
        let (signer, major) = Signer::open(chip(2)).unwrap();
        assert_eq!(major, 2);
        assert_eq!(signer.certificate_len(), 3);
    }

    #[test]
    fn a_2_0_chip_signs_a_sha1_digest_with_its_length() {
        let bus = chip(2);
        let mut c = Chip::new(bus.clone());
        assert_eq!(c.sign(b"data").unwrap(), vec![0xDE, 0xAD, 0xBE, 0xEF]);
        let writes = bus.0.lock().unwrap().writes.clone();
        let challenge = writes.iter().find(|w| w[0] == CHALLENGE_LENGTH).unwrap();
        assert_eq!(&challenge[1..3], &[0, 20]);
        assert_eq!(&challenge[3..], &Sha1::digest(b"data")[..]);
        assert!(writes.contains(&vec![CONTROL, START_SIGNATURE]));
    }

    #[test]
    fn a_3_0_chip_signs_a_sha256_digest() {
        let bus = chip(3);
        let mut c = Chip::new(bus.clone());
        c.sign(b"data").unwrap();
        let writes = bus.0.lock().unwrap().writes.clone();
        let challenge = writes.iter().find(|w| w[0] == CHALLENGE).unwrap();
        assert_eq!(&challenge[1..], &Sha256::digest(b"data")[..]);
    }

    #[test]
    fn unknown_protocol_never_submits_a_challenge() {
        let bus = chip(0xff);
        assert!(Signer::open(bus.clone()).is_err());
        assert!(Chip::new(bus.clone()).sign(b"data").is_err());
        assert_eq!(bus.0.lock().unwrap().writes, [[PROTOCOL_MAJOR]; 2]);
    }

    #[test]
    fn invalid_lengths_are_rejected_before_selecting_data() {
        for (length, data, max) in [
            (CERTIFICATE_LENGTH, CERTIFICATE, MAX_CERTIFICATE),
            (SIGNATURE_LENGTH, SIGNATURE, MAX_SIGNATURE),
        ] {
            for size in [0u16, (max + 1) as u16, u16::MAX] {
                let bus = FakeBus::default();
                bus.0
                    .lock()
                    .unwrap()
                    .registers
                    .insert(length, size.to_be_bytes().to_vec());
                let err = Chip::new(bus.clone())
                    .read_blob(length, data, max)
                    .unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                assert_eq!(bus.0.lock().unwrap().writes, [[length]]);
            }
        }
    }

    #[test]
    fn partial_transfers_are_not_replayed() {
        let mut calls = 0;
        let mut chip = Chip::new(FakeBus::default());
        assert!(
            chip.retry(2, |_| {
                calls += 1;
                Ok(1)
            })
            .is_err()
        );
        assert_eq!(calls, 1);
    }

    #[test]
    fn gives_up_when_the_chip_never_answers() {
        let bus = FakeBus::default();
        bus.0.lock().unwrap().naks = usize::MAX;
        let start = Instant::now();
        assert!(Chip::new(bus).protocol_major().is_err());
        assert!(start.elapsed() >= DEADLINE);
    }
}
