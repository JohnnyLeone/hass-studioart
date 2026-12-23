//! Desktop tests for playback and handover (docs/LS9_USERSPACE.md, step 1).

use ls9_player::control::Control;
use ls9_player::fake::{self, Call, FakeFocus, FakeOutput, Log};
use ls9_player::player::{Ended, Event, Format, Player, Reported, State};

const FRAME: [u8; 32] = [0; 32];

fn granted() -> (Log, Player<FakeFocus, FakeOutput>) {
    let log = fake::log();
    let player = Player::new(FakeFocus::granting(&log), FakeOutput::new(&log));
    (log, player)
}

fn calls(log: &Log) -> Vec<Call> {
    log.borrow().clone()
}

fn count(log: &Log, call: &Call) -> usize {
    log.borrow().iter().filter(|c| *c == call).count()
}

#[test]
fn grant_reports_playing_before_opening_the_output() {
    let (log, mut player) = granted();
    player.start().unwrap();
    assert_eq!(player.state(), State::Playing);
    assert_eq!(
        calls(&log),
        [
            Call::Request(31),
            Call::Report(Reported::Playing),
            Call::Open(Format::LS9),
        ]
    );
    assert_eq!(player.write(&FRAME), FRAME.len());
}

#[test]
fn denial_never_opens_the_output() {
    let log = fake::log();
    let mut player = Player::new(FakeFocus::denying(&log), FakeOutput::new(&log));
    player.start().unwrap();
    assert_eq!(player.state(), State::Idle);
    assert_eq!(player.last_end(), Some(Ended::Denied));
    assert_eq!(player.write(&FRAME), 0);
    assert_eq!(calls(&log), [Call::Request(31)]);
}

#[test]
fn pause_and_resume_report_state_and_gate_audio() {
    let (log, mut player) = granted();
    player.start().unwrap();
    player.handle(Event::Control(Control::Pause));
    assert_eq!(player.state(), State::Paused);
    assert_eq!(player.write(&FRAME), 0);
    player.handle(Event::Control(Control::Pause)); // repeated: ignored
    player.handle(Event::Control(Control::Resume));
    assert_eq!(player.state(), State::Playing);
    assert_eq!(player.write(&FRAME), FRAME.len());
    assert_eq!(count(&log, &Call::Report(Reported::Paused)), 1);
    assert_eq!(count(&log, &Call::Report(Reported::Playing)), 2);
}

#[test]
fn volume_is_recorded_but_audio_stays_full_scale() {
    let (log, mut player) = granted();
    player.start().unwrap();
    player.handle(Event::Volume(27));
    assert_eq!(player.volume(), Some(27));
    player.handle(Event::Volume(140));
    assert_eq!(player.volume(), Some(100));
    assert!(!calls(&log).iter().any(
        |c| matches!(c, Call::Report(_) | Call::Close) && *c != Call::Report(Reported::Playing)
    ));
}

#[test]
fn stop_closes_releases_once_and_repeats_are_harmless() {
    let (log, mut player) = granted();
    player.start().unwrap();
    player.handle(Event::Control(Control::Stop));
    player.stop();
    player.handle(Event::Control(Control::Stop));
    player.handle(Event::FocusLost);
    assert_eq!(player.state(), State::Idle);
    assert_eq!(player.last_end(), Some(Ended::Stopped));
    assert_eq!(
        calls(&log)[3..],
        [Call::Report(Reported::Stopped), Call::Close, Call::Release]
    );
}

#[test]
fn airplay_takeover_closes_and_confirms_without_releasing() {
    let (log, mut player) = granted();
    player.start().unwrap();
    player.handle(Event::FocusLost);
    player.handle(Event::FocusLost); // repeated: nothing more
    assert_eq!(player.last_end(), Some(Ended::FocusLost));
    assert_eq!(player.write(&FRAME), 0);
    // As tools/ssclient: NotifyPlaybackStopped, no DisconnectMySource.
    assert_eq!(calls(&log)[3..], [Call::Close, Call::NotifyStopped]);
    drop(player);
    assert_eq!(count(&log, &Call::Release), 0);
}

#[test]
fn player_can_claim_again_after_a_takeover() {
    let (_log, mut player) = granted();
    player.start().unwrap();
    player.handle(Event::FocusLost);
    player.start().unwrap();
    assert_eq!(player.state(), State::Playing);
}

#[test]
fn output_failures_release_the_claim() {
    let log = fake::log();
    let mut output = FakeOutput::new(&log);
    output.fail_open = true;
    let mut player = Player::new(FakeFocus::granting(&log), output);
    assert!(player.start().is_err());
    assert_eq!(player.state(), State::Idle);
    assert_eq!(player.last_end(), Some(Ended::OutputError));
    assert_eq!(count(&log, &Call::Release), 1);
    assert_eq!(count(&log, &Call::Close), 0); // it never opened

    let (log, mut player) = granted();
    player.start().unwrap();
    let mut failing = FakeOutput::new(&log);
    failing.fail_write = true;
    let mut player2 = Player::new(FakeFocus::granting(&log), failing);
    player2.start().unwrap();
    assert_eq!(player2.write(&FRAME), 0);
    assert_eq!(player2.last_end(), Some(Ended::OutputError));
    player.stop();
}

#[test]
fn focus_errors_leave_nothing_claimed() {
    let log = fake::log();
    let mut focus = FakeFocus::granting(&log);
    focus.fail_report = true;
    let mut player = Player::new(focus, FakeOutput::new(&log));
    assert!(player.start().is_err());
    assert_eq!(count(&log, &Call::Release), 1);
    assert!(!calls(&log).iter().any(|c| matches!(c, Call::Open(_))));

    let log = fake::log();
    let mut focus = FakeFocus::granting(&log);
    focus.fail_request = true;
    let mut player = Player::new(focus, FakeOutput::new(&log));
    assert!(player.start().is_err());
    assert_eq!(calls(&log), [Call::Request(31)]);
}

#[test]
fn disconnect_closes_output_and_releases() {
    let (log, mut player) = granted();
    player.start().unwrap();
    player.handle(Event::Disconnected);
    assert_eq!(player.last_end(), Some(Ended::Disconnected));
    assert_eq!(calls(&log)[3..], [Call::Close, Call::Release]);
}

#[test]
fn dropping_a_playing_player_frees_the_speaker() {
    let (log, mut player) = granted();
    player.start().unwrap();
    drop(player);
    assert_eq!(calls(&log)[3..], [Call::Close, Call::Release]);
}

#[test]
fn next_and_previous_are_ignored_without_a_playlist() {
    let (log, mut player) = granted();
    player.start().unwrap();
    player.handle(Event::Control(Control::Next));
    player.handle(Event::Control(Control::Previous));
    assert_eq!(player.state(), State::Playing);
    assert_eq!(calls(&log).len(), 3);
}

#[test]
fn custom_source_is_requested() {
    let log = fake::log();
    let mut player = Player::new(FakeFocus::granting(&log), FakeOutput::new(&log)).with_source(12);
    player.start().unwrap();
    assert_eq!(calls(&log)[0], Call::Request(12));
}

#[test]
fn a_paused_claim_can_be_resumed_from_our_side() {
    let (log, mut player) = granted();
    player.resume(); // idle: nothing happens
    assert!(calls(&log).is_empty());
    player.start().unwrap();
    player.resume(); // already playing: nothing reported
    assert_eq!(count(&log, &Call::Report(Reported::Playing)), 1);
    player.handle(Event::Control(Control::Pause));
    player.resume();
    assert_eq!(player.state(), State::Playing);
    assert_eq!(count(&log, &Call::Report(Reported::Playing)), 2);
    assert_eq!(player.write(&FRAME), FRAME.len());
}
