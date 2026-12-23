//! The Binder focus client against a scripted kernel and focus service.

use std::time::Duration;

use ls9_player::binder::{Parcel, SERVICE_NAME, describe_reply, focus_code, listener_code};
use ls9_player::control::Control;
use ls9_player::fake::{self, Call, FakeOutput};
use ls9_player::fake_binder::{FakeBinder, SERVICE_HANDLE, Scheduled, When};
use ls9_player::player::{Ended, Event, Focus, Format, Reported};
use ls9_player::session::{ToneOptions, play_tone};
use ls9_player::transport::{BinderFocus, Command, Driver};

const LISTENER: u32 = 0x0004_2000;

fn connect(
    grant: bool,
) -> (
    BinderFocus<FakeBinder>,
    std::rc::Rc<std::cell::RefCell<ls9_player::fake_binder::Kernel>>,
) {
    let (driver, kernel) = FakeBinder::new(true, grant);
    (
        BinderFocus::connect(driver, LISTENER, None).unwrap(),
        kernel,
    )
}

fn callback(when: When, code: u32, data: &[u8]) -> Scheduled {
    Scheduled {
        when,
        code,
        data: data.to_vec(),
        one_way: false,
    }
}

#[test]
fn connect_looks_up_the_service_then_acquires_and_enters_the_looper() {
    let (_focus, kernel) = connect(true);
    let k = kernel.borrow();
    let Command::Transaction {
        target,
        code,
        parcel,
    } = &k.writes[0]
    else {
        panic!("first write is {:?}", k.writes[0]);
    };
    assert_eq!((*target, *code), (0, 2));
    assert_eq!(parcel, &ls9_player::binder::lookup_request(SERVICE_NAME));
    // Acquire before freeing the reply: freeing releases its reference.
    let tail = &k.writes[k.writes.len() - 3..];
    assert_eq!(
        tail,
        [
            Command::Acquire(SERVICE_HANDLE),
            Command::FreeBuffer(0x10_1000),
            Command::EnterLooper
        ]
    );
    assert_eq!(k.unfreed(), 0);
    assert!(k.errors.is_empty(), "{:?}", k.errors);
}

#[test]
fn freeing_the_lookup_reply_first_invalidates_the_handle() {
    // The order the first speaker run used: the kernel drops the handle and
    // fails the next call, as dmesg showed on build 3957.
    let (mut driver, kernel) = FakeBinder::new(true, true);
    let lookup = Command::Transaction {
        target: 0,
        code: 2,
        parcel: ls9_player::binder::lookup_request(SERVICE_NAME),
    };
    driver.write_read(&[lookup], true).unwrap();
    driver
        .write_read(
            &[
                Command::FreeBuffer(0x10_1000),
                Command::Acquire(SERVICE_HANDLE),
            ],
            false,
        )
        .unwrap();
    let mut focus_call = Parcel::new();
    focus_call.put_local_object(LISTENER).put_u32(31);
    let reply = driver
        .write_read(
            &[Command::Transaction {
                target: SERVICE_HANDLE,
                code: 1,
                parcel: focus_call,
            }],
            true,
        )
        .unwrap();
    assert!(reply.ends_with(&ls9_player::transport::br::FAILED_REPLY.to_le_bytes()));
    assert_eq!(
        kernel.borrow().errors,
        [
            "refcount change on invalid ref 7",
            "got transaction to invalid handle"
        ]
    );
}

#[test]
fn connect_fails_cleanly_when_the_service_is_missing() {
    let (driver, kernel) = FakeBinder::new(false, true);
    let error = BinderFocus::connect(driver, LISTENER, None).err().unwrap();
    assert!(error.0.contains("not registered"));
    assert_eq!(kernel.borrow().unfreed(), 0);
}

#[test]
fn granted_request_acks_listener_references_and_frees_every_buffer() {
    let (mut focus, kernel) = connect(true);
    assert_eq!(focus.request(31), Ok(true));
    focus.report(Reported::Playing).unwrap();
    let k = kernel.borrow();
    assert_eq!(k.focus_codes(), [1, 4]);
    assert!(k.writes.contains(&Command::IncRefsDone {
        ptr: LISTENER,
        cookie: 0
    }));
    assert!(k.writes.contains(&Command::AcquireDone {
        ptr: LISTENER,
        cookie: 0
    }));
    assert!(k.errors.is_empty(), "{:?}", k.errors);
    assert_eq!(k.unfreed(), 0);
}

#[test]
fn denied_request_returns_false() {
    let (mut focus, _kernel) = connect(false);
    assert_eq!(focus.request(31), Ok(false));
}

#[test]
fn failed_reply_is_an_error() {
    let (mut focus, kernel) = connect(true);
    kernel.borrow_mut().fail_code = Some(focus_code::UPDATE_PLAYER_STATE);
    assert!(focus.report(Reported::Playing).is_err());
}

#[test]
fn nested_stop_is_answered_before_the_reply_and_queued() {
    let (mut focus, kernel) = connect(true);
    kernel.borrow_mut().scheduled.push(callback(
        When::During(focus_code::UPDATE_PLAYER_STATE),
        listener_code::STOP,
        &[],
    ));
    focus.request(31).unwrap();
    focus.report(Reported::Playing).unwrap();
    assert_eq!(focus.take_events(), [Event::FocusLost]);
    let k = kernel.borrow();
    assert_eq!(k.listener_replies, [Parcel::new()]);
    assert_eq!(k.unfreed(), 0);
}

#[test]
fn interface_query_gets_the_listener_descriptor() {
    let (mut focus, kernel) = connect(true);
    kernel.borrow_mut().scheduled.push(callback(
        When::Idle { after_waits: 0 },
        listener_code::INTERFACE,
        &[],
    ));
    focus.serve(0).unwrap();
    assert!(focus.take_events().is_empty());
    assert_eq!(kernel.borrow().listener_replies, [describe_reply()]);
}

#[test]
fn one_way_callbacks_are_freed_without_a_reply() {
    let (mut focus, kernel) = connect(true);
    kernel.borrow_mut().scheduled.push(Scheduled {
        when: When::Idle { after_waits: 0 },
        code: listener_code::VOLUME_CHANGE,
        data: b"29\0\0".to_vec(),
        one_way: true,
    });
    focus.serve(0).unwrap();
    assert_eq!(focus.take_events(), [Event::Volume(29)]);
    let k = kernel.borrow();
    assert!(k.listener_replies.is_empty());
    assert_eq!(k.unfreed(), 0);
}

#[test]
fn idle_serve_delivers_play_control() {
    let (mut focus, kernel) = connect(true);
    kernel.borrow_mut().scheduled.push(callback(
        When::Idle { after_waits: 1 },
        listener_code::PLAY_CONTROL,
        b"PAUSE\0\0\0",
    ));
    focus.serve(0).unwrap();
    assert!(focus.take_events().is_empty());
    focus.serve(0).unwrap();
    assert_eq!(focus.take_events(), [Event::Control(Control::Pause)]);
}

#[test]
fn close_leaves_the_looper() {
    let (mut focus, kernel) = connect(true);
    focus.close();
    assert_eq!(kernel.borrow().writes.last(), Some(&Command::ExitLooper));
    assert!(focus.driver().payload(0, 0).unwrap().is_empty());
}

fn quick(seconds: f64) -> ToneOptions {
    ToneOptions {
        seconds,
        settle: Duration::ZERO,
        ..ToneOptions::default()
    }
}

#[test]
fn tone_follows_the_ssclient_order() {
    let (focus, kernel) = connect(true);
    let log = fake::log();
    let outcome = play_tone(focus, FakeOutput::new(&log), quick(0.1), &|| false).unwrap();
    assert!(outcome.granted);
    assert_eq!(outcome.frames, 4800);
    assert_eq!(outcome.ended, Some(Ended::Stopped));
    // PlayMySource, playing, stopped, DisconnectMySource
    assert_eq!(kernel.borrow().focus_codes(), [1, 4, 4, 2]);
    let calls = log.borrow();
    assert_eq!(calls.first(), Some(&Call::Open(Format::LS9)));
    assert_eq!(calls.last(), Some(&Call::Close));
    let bytes: usize = calls
        .iter()
        .map(|c| if let Call::Write(n) = c { *n } else { 0 })
        .sum();
    // 0.1 s of tone plus 0.1 s of silence, 8 bytes per frame
    assert_eq!(bytes, (4800 + 4800) * 8);
    let k = kernel.borrow();
    assert_eq!(k.writes.last(), Some(&Command::ExitLooper));
    assert_eq!(k.unfreed(), 0);
}

#[test]
fn tone_is_never_played_after_a_denial() {
    let (focus, kernel) = connect(false);
    let log = fake::log();
    let outcome = play_tone(focus, FakeOutput::new(&log), quick(0.1), &|| false).unwrap();
    assert!(!outcome.granted);
    assert_eq!(outcome.ended, Some(Ended::Denied));
    assert!(log.borrow().is_empty());
    assert_eq!(kernel.borrow().focus_codes(), [1]);
}

#[test]
fn takeover_mid_tone_closes_and_confirms_without_disconnect() {
    let (focus, kernel) = connect(true);
    kernel.borrow_mut().scheduled.push(callback(
        When::Idle { after_waits: 3 },
        listener_code::STOP,
        &[],
    ));
    let log = fake::log();
    let outcome = play_tone(focus, FakeOutput::new(&log), quick(1.0), &|| false).unwrap();
    assert_eq!(outcome.ended, Some(Ended::FocusLost));
    assert!(outcome.frames < 48_000);
    assert_eq!(outcome.events, [Event::FocusLost]);
    // PlayMySource, playing, NotifyPlaybackStopped. No DisconnectMySource.
    assert_eq!(kernel.borrow().focus_codes(), [1, 4, 3]);
    assert_eq!(log.borrow().last(), Some(&Call::Close));
}

#[test]
fn pause_and_resume_mid_tone_are_mirrored() {
    let (focus, kernel) = connect(true);
    {
        let mut k = kernel.borrow_mut();
        k.scheduled.push(callback(
            When::Idle { after_waits: 2 },
            listener_code::PLAY_CONTROL,
            b"PAUSE\0\0\0",
        ));
        k.scheduled.push(callback(
            When::Idle { after_waits: 5 },
            listener_code::PLAY_CONTROL,
            b"RESUME\0\0",
        ));
    }
    let log = fake::log();
    let outcome = play_tone(focus, FakeOutput::new(&log), quick(0.2), &|| false).unwrap();
    assert_eq!(outcome.ended, Some(Ended::Stopped));
    assert_eq!(outcome.frames, 9600);
    let codes = kernel.borrow().focus_codes();
    assert_eq!(codes, [1, 4, 4, 4, 4, 2]);
    let states: Vec<u32> = kernel
        .borrow()
        .writes
        .iter()
        .filter_map(|c| match c {
            Command::Transaction {
                target,
                code: 4,
                parcel,
            } if *target == SERVICE_HANDLE => {
                Some(u32::from_le_bytes(parcel.data[16..20].try_into().unwrap()))
            }
            _ => None,
        })
        .collect();
    // playing, paused, playing, stopped
    assert_eq!(states, [0, 2, 0, 1]);
}

#[test]
fn a_stop_signal_mid_tone_reports_stopped_and_releases() {
    let (focus, kernel) = connect(true);
    let log = fake::log();
    let calls = std::cell::Cell::new(0);
    let stop = || {
        calls.set(calls.get() + 1);
        calls.get() > 5
    };
    let outcome = play_tone(focus, FakeOutput::new(&log), quick(1.0), &stop).unwrap();
    assert_eq!(outcome.ended, Some(Ended::Stopped));
    assert!(outcome.frames > 0 && outcome.frames < 48_000);
    // PlayMySource, playing, stopped, DisconnectMySource
    assert_eq!(kernel.borrow().focus_codes(), [1, 4, 4, 2]);
    assert_eq!(log.borrow().last(), Some(&Call::Close));
}

#[test]
fn focus_client_logs_the_markers_the_supervisor_tracks() {
    use std::sync::Mutex;
    static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
    fn record(line: &str) {
        LINES.lock().unwrap().push(line.to_string());
    }
    let (driver, _kernel) = FakeBinder::new(true, true);
    let mut focus = BinderFocus::connect(driver, LISTENER, Some(record)).unwrap();
    let mut tracker = ls9_player::supervisor::Tracker::default();
    focus.request(31).unwrap();
    LINES
        .lock()
        .unwrap()
        .iter()
        .for_each(|l| tracker.observe(l));
    assert_eq!(tracker.held(), Some(31));
    focus.release();
    LINES
        .lock()
        .unwrap()
        .iter()
        .for_each(|l| tracker.observe(l));
    assert_eq!(tracker.held(), None);
}

#[test]
fn a_wav_clip_plays_through_the_same_session() {
    use ls9_player::session::{RunOptions, play};
    use ls9_player::wav::{WavReader, encode};
    // 0.05 s of 16-bit stereo: left ramps up, right is its negative.
    let samples: Vec<i32> = (0..2400).flat_map(|n| [n << 16, -(n << 16)]).collect();
    let wav = encode(2, 16, &samples);
    let mut clip = WavReader::new(&wav[..]).unwrap();
    let (focus, kernel) = connect(true);
    let log = fake::log();
    let options = RunOptions {
        settle: Duration::ZERO,
        ..RunOptions::default()
    };
    let outcome = play(focus, FakeOutput::new(&log), &mut clip, options, &|| false).unwrap();
    assert_eq!(outcome.frames, 2400);
    assert_eq!(outcome.ended, Some(Ended::Stopped));
    assert_eq!(kernel.borrow().focus_codes(), [1, 4, 4, 2]);
    let written: usize = log
        .borrow()
        .iter()
        .map(|c| if let Call::Write(n) = c { *n } else { 0 })
        .sum();
    assert_eq!(written, (2400 + 4800) * 8);
}
