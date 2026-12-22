//! `ls9-player` command line.
//!
//! - `probe` prints runtime facts and exits, for the first check on the LS9
//! - `selftest` runs a scripted handover against in-memory backends
//! - `tone [source] [seconds]` claims the output through `libre.sourceswitch`
//!   and plays 440 Hz at −30 dBFS on `hw:0,0`, like ssclient's `tone` mode.
//!   Only on the LS9 (32-bit Linux). The only command that talks to the
//!   speaker

use std::process::ExitCode;

use ls9_player::control::Control;
use ls9_player::fake::{self, Call, FakeFocus, FakeOutput};
use ls9_player::player::{Ended, Event, Player, Reported, State};
use ls9_player::probe;

fn main() -> ExitCode {
    let command = std::env::args().nth(1).unwrap_or_default();
    match command.as_str() {
        "probe" => {
            for (key, value) in probe::report() {
                println!("{key}={value}");
            }
            ExitCode::SUCCESS
        }
        "selftest" => selftest(),
        "tone" => tone(),
        "--version" | "-V" => {
            println!("ls9-player {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("usage: ls9-player probe | selftest | tone [source] [seconds] | --version");
            ExitCode::from(2)
        }
    }
}

/// Grant, play, pause, resume, lose focus to another renderer, then a
/// denied request. Prints the backend calls and checks the invariants.
fn selftest() -> ExitCode {
    let log = fake::log();
    let mut player = Player::new(FakeFocus::granting(&log), FakeOutput::new(&log));
    let frame = vec![0u8; 1024 * 8];

    let mut ok = player.start().is_ok() && player.state() == State::Playing;
    ok &= player.write(&frame) == frame.len();
    player.handle(Event::Control(Control::Pause));
    ok &= player.write(&frame) == 0;
    player.handle(Event::Control(Control::Resume));
    player.handle(Event::Volume(27));
    player.handle(Event::FocusLost);
    ok &= player.state() == State::Idle && player.last_end() == Some(Ended::FocusLost);
    ok &= player.write(&frame) == 0;
    player.stop();
    drop(player);

    let calls = log.borrow().clone();
    for call in &calls {
        println!("{call:?}");
    }
    ok &= calls.first() == Some(&Call::Request(31))
        && calls.get(1) == Some(&Call::Report(Reported::Playing))
        && calls.contains(&Call::NotifyStopped)
        && !calls.contains(&Call::Release);

    let denied = fake::log();
    let mut player = Player::new(FakeFocus::denying(&denied), FakeOutput::new(&denied));
    ok &= player.start().is_ok() && player.last_end() == Some(Ended::Denied);
    ok &= !denied.borrow().iter().any(|c| matches!(c, Call::Open(_)));

    println!("selftest {}", if ok { "passed" } else { "FAILED" });
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(all(target_os = "linux", target_pointer_width = "32"))]
fn tone() -> ExitCode {
    use ls9_player::session::{play_tone, ToneOptions};
    use ls9_player::sys::{AlsaOutput, LinuxBinder};
    use ls9_player::transport::BinderFocus;
    use std::time::Instant;

    thread_local!(static START: Instant = Instant::now());
    fn log(text: &str) {
        let t = START.with(|s| s.elapsed().as_secs_f64());
        println!("{t:7.3} {text}");
    }
    // Its address names our listener object to the kernel, as ssclient's
    // g_listener_token does.
    static LISTENER: u32 = 0;

    let mut options = ToneOptions::default();
    let args: Vec<String> = std::env::args().skip(2).collect();
    if let Some(source) = args.first() {
        match source.parse() {
            Ok(value) => options.source = value,
            Err(_) => return usage_error("source must be a number"),
        }
    }
    if let Some(seconds) = args.get(1) {
        match seconds.parse::<f64>() {
            Ok(value) if (0.1..=60.0).contains(&value) => options.seconds = value,
            _ => return usage_error("seconds must be between 0.1 and 60"),
        }
    }
    log("opening /dev/binder");
    let focus = match LinuxBinder::open()
        .and_then(|driver| BinderFocus::connect(driver, &LISTENER as *const u32 as u32, Some(log)))
    {
        Ok(focus) => focus,
        Err(error) => {
            log(&format!("error: {error}"));
            return ExitCode::from(3);
        }
    };
    log(&format!(
        "source {}, {:.1} s of {} Hz at {} dBFS",
        options.source, options.seconds, options.frequency, options.dbfs
    ));
    match play_tone(focus, AlsaOutput::new(), options) {
        Ok(outcome) => {
            log(&format!(
                "granted={} frames={} ended={:?} events={:?}",
                outcome.granted, outcome.frames, outcome.ended, outcome.events
            ));
            if outcome.granted {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(4)
            }
        }
        Err(error) => {
            log(&format!("error: {error}"));
            ExitCode::FAILURE
        }
    }
}

#[cfg(all(target_os = "linux", target_pointer_width = "32"))]
fn usage_error(text: &str) -> ExitCode {
    eprintln!("ls9-player tone: {text}");
    ExitCode::from(2)
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "32")))]
fn tone() -> ExitCode {
    eprintln!("ls9-player tone: needs the LS9 (32-bit Linux with /dev/binder)");
    ExitCode::from(2)
}
