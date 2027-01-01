//! Run the actual event loop against H4 packets, a monotonic test clock,
//! and a two-period PCM device. No sockets, clocks or terminals required.
use super::{iphone_packet, rtp};
use crate::bluetooth::{
    controller::{self, Radio},
    runtime::{self, Interface},
};
use crate::player::{Error, Event, Focus, FocusEvents, Format, Output, Reported};
use crate::source::Host;
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    io::{self, Read, Write},
    rc::Rc,
    sync::{Arc, Mutex},
};

const PEER: [u8; 6] = [1, 2, 3, 4, 5, 6];
const HANDLE: u8 = 42;

#[derive(Default)]
struct Log {
    now: i64,
    calls: Vec<&'static str>,
    deny: bool,
    event: Option<Event>,
    fail_write: bool,
    last_audio_us: Option<i64>,
    queued_until: i64,
}

#[derive(Clone, Default)]
struct Backend(Arc<Mutex<Log>>);
impl Backend {
    fn host(&self) -> Host<Self, Self> {
        let a = self.clone();
        let b = self.clone();
        Host::new(move || Ok(a.clone()), move || b.clone(), || false, |_| {})
    }
    fn record(&self, call: &'static str) {
        self.0.lock().unwrap().calls.push(call);
    }
}
impl Focus for Backend {
    fn request(&mut self, source: u32) -> Result<bool, Error> {
        assert_eq!(source, 31);
        self.record("request");
        Ok(!self.0.lock().unwrap().deny)
    }
    fn report(&mut self, state: Reported) -> Result<(), Error> {
        self.record(match state {
            Reported::Playing => "play",
            Reported::Stopped => "stop",
            Reported::Paused => "pause",
        });
        Ok(())
    }
    fn release(&mut self) {
        self.record("release");
    }
    fn notify_stopped(&mut self) {
        self.record("notify");
    }
}
impl FocusEvents for Backend {
    fn serve(&mut self, _: i32) -> Result<(), Error> {
        Ok(())
    }
    fn take_events(&mut self) -> Vec<Event> {
        self.0.lock().unwrap().event.take().into_iter().collect()
    }
}
impl Output for Backend {
    fn open(&mut self, format: Format) -> Result<(), Error> {
        assert_eq!(format, Format::LS9);
        self.record("open");
        Ok(())
    }
    fn close(&mut self) {
        self.record("close");
    }
    fn delay_frames(&mut self) -> Option<u32> {
        let log = self.0.lock().unwrap();
        Some(((log.queued_until - log.now).max(0) * 48 / 1000) as u32)
    }
    fn write(&mut self, bytes: &[u8]) -> Result<usize, Error> {
        let mut log = self.0.lock().unwrap();
        if log.fail_write {
            return Err(Error("PCM failed".into()));
        }
        let n = bytes.len().min(4096);
        if bytes[..n].iter().any(|&v| v != 0) {
            log.last_audio_us = Some(log.now);
        }
        log.queued_until = log.queued_until.max(log.now) + (n as i64 / 8) * 1000 / 48;
        Ok(n)
    }
}

#[derive(Default)]
struct Device {
    bound: Cell<bool>,
    binds: Cell<u8>,
    refuse_second: bool,
    stuck_after_release: bool,
    scanning: bool,
    changed_buffers: bool,
    writes: RefCell<Vec<Vec<u8>>>,
    replies: RefCell<VecDeque<Vec<u8>>>,
    no_ssp: bool,
    stalled: bool,
}
struct Channel(Rc<Device>);
struct Adapter(Rc<Device>);
impl Radio for Adapter {
    type Channel = Channel;
    fn check_services(&self) -> io::Result<()> {
        Ok(())
    }
    fn flags(&self) -> io::Result<u32> {
        let busy = self.0.bound.get() || (self.0.stuck_after_release && self.0.binds.get() > 0);
        Ok(if busy { 5 } else { 0 })
    }
    fn bind_user(&self) -> io::Result<Channel> {
        self.0.binds.set(self.0.binds.get() + 1);
        if self.0.refuse_second && self.0.binds.get() == 2 {
            return Err(io::ErrorKind::ResourceBusy.into());
        }
        assert!(!self.0.bound.replace(true));
        Ok(Channel(self.0.clone()))
    }
}
impl Drop for Channel {
    fn drop(&mut self) {
        self.0.bound.set(false);
    }
}
impl Read for Channel {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let packet = self
            .0
            .replies
            .borrow_mut()
            .pop_front()
            .expect("unexpected controller read");
        buf[..packet.len()].copy_from_slice(&packet);
        Ok(packet.len())
    }
}
impl Write for Channel {
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn write(&mut self, p: &[u8]) -> io::Result<usize> {
        self.0.writes.borrow_mut().push(p.to_vec());
        let reply = match p {
            [1, op, 4, ..] if matches!(op, 6 | 9 | 17 | 19) => {
                if self.0.stalled && *op == 17 {
                    return Ok(p.len());
                }
                vec![4, 15, 4, 0, 1, *op, 4]
            }
            [1, lo, hi, n, args @ ..] => {
                assert_eq!(*n as usize, args.len());
                let body: &[u8] = match u16::from_le_bytes([*lo, *hi]) {
                    0x1001 => &[8, 0, 0, 0, 0, 0, 0, 0],
                    0x1005 if self.0.changed_buffers && self.0.binds.get() == 2 => {
                        &[253, 3, 0, 2, 0, 0, 0]
                    }
                    0x1005 => &[253, 3, 0, 1, 0, 0, 0],
                    0x0c19 if self.0.scanning => &[3],
                    0x0c19 => &[0],
                    0x0c01 => {
                        assert_eq!(args.len(), 8);
                        assert_ne!(args[6] & 4, 0);
                        &[]
                    }
                    0x0c55 if self.0.no_ssp => &[0],
                    0x0c55 => &[1],
                    0x0c56 => {
                        assert_eq!(args, [1]);
                        &[]
                    }
                    0x0c13 => {
                        assert_eq!(args.len(), 248);
                        &[]
                    }
                    0x0c03 | 0x0c1a | 0x0c24 => &[],
                    0x042b..=0x042d => &PEER,
                    _ => panic!("unexpected command"),
                };
                let mut answer = vec![4, 14, 4 + body.len() as u8, 1, *lo, *hi, 0];
                answer.extend(body);
                answer
            }
            [2, HANDLE, 0x20, ..] => vec![4, 19, 5, 1, HANDLE, 0, 1, 0],
            _ => panic!("unexpected write"),
        };
        self.0.replies.borrow_mut().push_back(reply);
        Ok(p.len())
    }
}

#[test]
fn cycle_reclaims_without_advertising_or_accepting_connections() {
    let adapter = Adapter(Rc::default());
    assert_eq!(controller::cycle(&adapter).unwrap().acl_bytes, 1021);
    assert_eq!(adapter.0.binds.get(), 2);
    assert!(!adapter.0.bound.get());
    let opcodes: Vec<_> = adapter
        .0
        .writes
        .borrow()
        .iter()
        .map(|p| u16::from_le_bytes([p[1], p[2]]))
        .collect();
    assert_eq!(
        opcodes,
        [
            0x0c03, 0x0c19, 0x1001, 0x1005, 0x0c01, 0x0c56, 0x0c55, 0x0c24, 0x0c13, 0x0c03
        ]
        .repeat(2)
    );
}

#[test]
fn cycle_stops_on_first_failure_and_releases_the_socket() {
    for (device, attempts, reason) in [
        (
            Device {
                scanning: true,
                ..Default::default()
            },
            1,
            "still scanning",
        ),
        (
            Device {
                no_ssp: true,
                ..Default::default()
            },
            1,
            "simple pairing",
        ),
        (
            Device {
                stuck_after_release: true,
                ..Default::default()
            },
            1,
            "after HCI release",
        ),
        (
            Device {
                changed_buffers: true,
                ..Default::default()
            },
            2,
            "capabilities changed",
        ),
    ] {
        let adapter = Adapter(Rc::new(device));
        let err = controller::cycle(&adapter).unwrap_err();
        assert!(err.to_string().contains(reason), "{err}");
        assert_eq!(adapter.0.binds.get(), attempts);
        assert!(!adapter.0.bound.get());
        assert_eq!(adapter.0.writes.borrow().last().unwrap(), &[1, 3, 12, 0]);
    }
    let adapter = Adapter(Rc::new(Device {
        refuse_second: true,
        ..Default::default()
    }));
    assert_eq!(
        controller::cycle(&adapter).unwrap_err().kind(),
        io::ErrorKind::ResourceBusy
    );
    assert_eq!(adapter.0.binds.get(), 2);
    assert!(!adapter.0.bound.get());
}

#[derive(Default)]
struct Trial {
    adapter: Device,
    audio: Backend,
    answer: Option<bool>,
    prompts: usize,
    script: VecDeque<(i64, Vec<u8>)>,
}

impl Trial {
    fn event(&mut self, code: u8, args: &[u8]) {
        let mut packet = vec![4, code, args.len() as u8];
        packet.extend(args);
        self.script.push_back((0, packet));
    }
    fn acl(&mut self, cid: u8, body: &[u8]) {
        let mut data = vec![2, HANDLE, 0x20];
        data.extend((4 + body.len() as u16).to_le_bytes());
        data.extend((body.len() as u16).to_le_bytes());
        data.extend([cid, 0]);
        data.extend(body);
        self.script.push_back((0, data));
    }
    fn open(&mut self, psm: u8, id: u8) {
        let cid = 64 + id;
        self.acl(1, &[2, id, 4, 0, psm, 0, cid, 0]);
        self.acl(1, &[4, id, 4, 0, cid, 0, 0, 0]);
        self.acl(1, &[5, id, 6, 0, cid, 0, 0, 0, 0, 0]);
    }
    fn pairing(&mut self) {
        self.event(4, &[9, 9, 9, 9, 9, 9, 0, 0, 0, 1]); // unrelated phone
        self.event(4, &[1, 2, 3, 4, 5, 6, 0, 0, 0, 1]);
        self.event(3, &[0, HANDLE, 0, 1, 2, 3, 4, 5, 6, 1, 0]);
        self.event(0x31, &PEER);
        self.event(0x33, &[1, 2, 3, 4, 5, 6, 42, 0, 0, 0]);
    }
    fn playback() -> Self {
        Self::with_codec(&[0, 3, 4, 8, 1, 0, 7, 6, 0, 0, 0x21, 0x15, 2, 53])
    }
    fn with_codec(set: &[u8]) -> Self {
        let mut t = Self {
            answer: Some(true),
            ..Self::default()
        };
        t.pairing();
        t.event(0x36, &[0, 1, 2, 3, 4, 5, 6]);
        t.event(0x18, &[&PEER[..], &[0; 16], &[8]].concat());
        t.event(6, &[0, HANDLE, 0]);
        t.event(8, &[0, HANDLE, 0, 2]);
        t.open(23, 1);
        t.open(25, 2);
        t.acl(66, set);
        t.acl(66, &[0x10, 6, set[2]]);
        t.open(25, 3);
        t.acl(66, &[0x20, 7, set[2]]);
        t
    }
    fn media(&mut self) {
        for i in 0..8 {
            self.acl(67, &rtp(i, u32::from(i) * 1024, &iphone_packet(8)));
            self.script.push_back((23_000, vec![]));
        }
    }
    fn run(&mut self) -> (io::Result<()>, Vec<Vec<u8>>) {
        let radio = Adapter(Rc::new(std::mem::take(&mut self.adapter)));
        let host = self.audio.host();
        let result = runtime::run(&radio, self, PEER, host);
        assert!(!radio.0.bound.get());
        let writes = radio.0.writes.take();
        assert_eq!(writes.first(), Some(&vec![1, 3, 12, 0]));
        assert_eq!(writes.last(), Some(&vec![1, 3, 12, 0]));
        (result, writes)
    }
}

impl Interface<Channel> for Trial {
    fn now_us(&self) -> i64 {
        self.audio.0.lock().unwrap().now
    }
    fn readable(&mut self, ch: &Channel, timeout: i32) -> io::Result<bool> {
        let mut log = self.audio.0.lock().unwrap();
        assert!(log.now < 65_000_000, "loop failed to terminate");
        if !ch.0.replies.borrow().is_empty() {
            return Ok(true);
        }
        let wait = i64::from(timeout) * 1000;
        let Some((remaining, _)) = self.script.front_mut() else {
            log.now += wait;
            return Ok(false);
        };
        if *remaining > wait {
            *remaining -= wait;
            log.now += wait;
            return Ok(false);
        }
        let (delay, packet) = self.script.pop_front().unwrap();
        log.now += delay;
        if packet.is_empty() {
            return Ok(false);
        }
        ch.0.replies.borrow_mut().push_back(packet);
        Ok(true)
    }
    fn compare(&mut self, value: u32) -> io::Result<Option<bool>> {
        assert_eq!(value, 42);
        self.prompts += 1;
        Ok(self.answer)
    }
}

#[test]
fn explicit_peer_and_six_digits_only() {
    assert_eq!(runtime::peer_address("06:05:04:03:02:01"), Some(PEER));
    for addr in [
        "ff:ff:ff:ff:ff:ff",
        "01:02",
        "a:bc:de:ff:ff:ff",
        "00:00:00:00:00:00",
    ] {
        assert_eq!(runtime::peer_address(addr), None);
    }
    assert!(runtime::matches_number(42, b"000042\n"));
    assert!(runtime::matches_number(42, b"000042\r\n"));
    for line in ["42\n", "000042", "yes\n", "000043\n", "000042\nyes\n"] {
        assert!(!runtime::matches_number(42, line.as_bytes()));
    }
}

#[test]
fn failed_ssp_or_missing_phone_never_claims_audio() {
    for no_ssp in [true, false] {
        let mut t = Trial::default();
        t.adapter.no_ssp = no_ssp;
        let (result, commands) = t.run();
        assert!(result.is_err());
        assert_eq!(commands.contains(&vec![1, 26, 12, 1, 3]), !no_ssp);
        assert!(t.audio.0.lock().unwrap().calls.is_empty());
    }
}

#[test]
fn decline_timeout_and_lost_command_do_not_accept() {
    for (answer, stalled) in [(None, false), (Some(false), false), (None, true)] {
        let mut t = Trial {
            answer,
            ..Trial::default()
        };
        t.adapter.stalled = stalled;
        t.pairing();
        let (result, commands) = t.run();
        assert_eq!(result.is_err(), stalled);
        assert!(!commands.iter().any(|p| p.starts_with(&[1, 44, 4])));
        assert_eq!(
            commands.iter().any(|p| p.starts_with(&[1, 45, 4])),
            !stalled
        );
        assert!(t.audio.0.lock().unwrap().calls.is_empty());
    }
}

#[test]
fn no_focus_until_media_and_release_on_suspend_and_disconnect() {
    let mut t = Trial::playback();
    t.event(5, &[0, HANDLE, 0, 19]);
    t.run().0.unwrap();
    assert!(t.audio.0.lock().unwrap().calls.is_empty());
    let mut t = Trial::playback();
    t.media();
    t.acl(66, &[0x30, 9, 4]);
    t.acl(66, &[0x40, 7, 4]);
    t.media();
    t.event(5, &[0, HANDLE, 0, 19]);
    let (result, writes) = t.run();
    result.unwrap();
    assert_eq!(t.prompts, 1);
    let at = |prefix: &[u8]| writes.iter().position(|p| p.starts_with(prefix)).unwrap();
    assert!(at(&[1, 26, 12, 1, 0]) < at(&[1, 9, 4]));
    assert_eq!(
        writes.iter().filter(|p| p.starts_with(&[1, 9, 4])).count(),
        1
    );
    let log = t.audio.0.lock().unwrap();
    assert!(log.last_audio_us.is_some());
    assert_eq!(
        log.calls,
        ["request", "play", "open", "stop", "close", "release"].repeat(2)
    );
}

#[test]
fn aac_focus_requires_decoded_audio_and_survives_a_stalled_sender() {
    use super::aac::{SET, STEREO, elements, packet};
    let frames = elements(STEREO);
    let mut invalid = Trial::with_codec(&SET);
    invalid.acl(67, &packet(0, 0, frames[1])); // missing StreamMuxConfig
    invalid.event(5, &[0, HANDLE, 0, 19]);
    invalid.run().0.unwrap();
    assert!(invalid.audio.0.lock().unwrap().calls.is_empty());

    let mut t = Trial::with_codec(&SET);
    let mut seq = 0u16;
    for i in 0..60 {
        if i == 8 {
            t.script.push_back((350_000, vec![]));
        }
        let frame = frames[i % frames.len()];
        let (first, last) = frame.split_at(frame.len() / 2);
        t.acl(67, &rtp(seq, i as u32 * 1024, first));
        t.acl(67, &packet(seq + 1, i as u32 * 1024, last));
        seq += 2;
        t.script.push_back((23_220, vec![]));
    }
    t.acl(66, &[0x30, 9, 8]);
    t.event(5, &[0, HANDLE, 0, 19]);
    t.run().0.unwrap();
    let log = t.audio.0.lock().unwrap();
    assert!(log.last_audio_us.unwrap() > 1_600_000);
    assert_eq!(
        log.calls,
        ["request", "play", "open", "stop", "close", "release"]
    );
}

#[test]
fn media_recovers_after_a_delivery_pause_without_reclaiming_focus() {
    let mut t = Trial::playback();
    t.media();
    // The phone holds its RTP clock for 350 ms without sending SUSPEND.
    // The output drains while the player continues serving the controller.
    t.script.push_back((350_000, vec![]));
    for i in 8..60 {
        t.acl(67, &rtp(i, u32::from(i) * 1024, &iphone_packet(8)));
        t.script.push_back((23_220, vec![]));
    }
    t.event(5, &[0, HANDLE, 0, 19]);
    t.run().0.unwrap();
    let log = t.audio.0.lock().unwrap();
    assert!(log.last_audio_us.unwrap() > 1_600_000);
    assert_eq!(
        log.calls,
        ["request", "play", "open", "stop", "close", "release"]
    );
}

#[test]
fn focus_denial_loss_handoff_and_write_failure_do_not_reclaim() {
    for (event, deny, fail, expected) in [
        (None, true, false, vec!["request"]),
        (
            Some(Event::FocusLost),
            false,
            false,
            vec!["request", "play", "open", "close", "notify"],
        ),
        (
            Some(Event::Handoff),
            false,
            false,
            vec!["request", "play", "open", "stop", "close", "release"],
        ),
        (
            None,
            false,
            true,
            vec!["request", "play", "open", "close", "release"],
        ),
    ] {
        let mut t = Trial::playback();
        {
            let mut log = t.audio.0.lock().unwrap();
            log.event = event;
            log.deny = deny;
            log.fail_write = fail;
        }
        t.media();
        t.event(5, &[0, HANDLE, 0, 19]);
        assert_eq!(t.run().0.is_err(), fail);
        assert_eq!(t.audio.0.lock().unwrap().calls, expected);
    }
}

#[test]
fn remote_mute_is_applied_in_software_and_a_stall_yields_once() {
    let mut t = Trial::playback();
    t.acl(65, &[0x40, 17, 14, 0, 0x48, 0, 0, 25, 88, 80, 0, 0, 1, 0]);
    t.media();
    t.script.push_back((1_500_000, vec![]));
    t.acl(67, &rtp(8, 8192, &iphone_packet(8)));
    t.event(5, &[0, HANDLE, 0, 19]);
    let (result, writes) = t.run();
    result.unwrap();
    let log = t.audio.0.lock().unwrap();
    assert!(log.last_audio_us.is_none());
    assert_eq!(
        log.calls,
        ["request", "play", "open", "stop", "close", "release"]
    );
    assert!(writes.iter().any(|p| p.ends_with(&[0x7c, 0x46, 0])));
}

#[test]
fn speaker_stop_sends_one_key_pair_and_no_pause() {
    let mut t = Trial::playback();
    t.audio.0.lock().unwrap().event = Some(Event::Control(crate::control::Control::Stop));
    t.media();
    t.event(5, &[0, HANDLE, 0, 19]);
    let (result, writes) = t.run();
    result.unwrap();
    let keys: Vec<_> = writes
        .iter()
        .filter(|p| p.len() == 17 && p[14] == 0x7c)
        .map(|p| p[15])
        .collect();
    assert_eq!(keys, [0x45, 0xc5]);
}
