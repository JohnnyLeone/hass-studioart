//! `ls9-player` command line.
//!
//! - `probe` prints runtime facts and exits, for the first check on the LS9
//! - `selftest` runs a scripted handover against in-memory backends
//!
//! There is no real audio backend yet. Nothing here talks to a speaker.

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
        "--version" | "-V" => {
            println!("ls9-player {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("usage: ls9-player probe | selftest | --version");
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
