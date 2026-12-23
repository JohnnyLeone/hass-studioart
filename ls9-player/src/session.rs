//! Playback runs that tie the player, the Binder focus service and an
//! output together. Generic over the driver and output, so the same code
//! runs against the kernel on the LS9 and against fakes on a desktop.

use std::time::{Duration, Instant};

use crate::player::{Ended, Error, Event, Format, Output, Player, State};
use crate::tone::Tone;
use crate::transport::{BinderFocus, Driver};

/// Interleaved stereo `S32_LE` audio at 48 kHz, produced in chunks.
pub trait Source {
    /// Replace `out` with up to `frames` frames. Returns the frames
    /// produced, 0 at the end.
    fn fill(&mut self, out: &mut Vec<u8>, frames: usize) -> Result<usize, Error>;
}

impl Source for Tone {
    fn fill(&mut self, out: &mut Vec<u8>, frames: usize) -> Result<usize, Error> {
        Ok(Tone::fill(self, out, frames))
    }
}

/// How a run claims the output and ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunOptions {
    /// Libre source number to claim.
    pub source: u32,
    /// Serve callbacks this long between reporting playing and opening the
    /// output, while the controller unmutes.
    pub settle: Duration,
    /// Silence after the audio so dropping the stream at the end loses
    /// none of it.
    pub tail_frames: usize,
}

impl Default for RunOptions {
    fn default() -> Self {
        RunOptions {
            source: crate::player::DEFAULT_SOURCE,
            settle: Duration::from_millis(1500),
            tail_frames: 4800,
        }
    }
}

/// What `ls9-player tone` plays. Defaults follow ssclient's `tone` mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToneOptions {
    pub source: u32,
    pub seconds: f64,
    pub frequency: f64,
    pub dbfs: f64,
    /// Serve callbacks this long between reporting playing and opening the
    /// output, while the controller unmutes.
    pub settle: Duration,
    /// Silence after the tone so dropping the stream at the end loses no
    /// audio.
    pub tail_frames: usize,
}

impl Default for ToneOptions {
    fn default() -> Self {
        ToneOptions {
            source: crate::player::DEFAULT_SOURCE,
            seconds: 4.0,
            frequency: 440.0,
            dbfs: -30.0,
            settle: Duration::from_millis(1500),
            tail_frames: 4800,
        }
    }
}

/// How a run went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub granted: bool,
    /// Source frames the output accepted.
    pub frames: u64,
    /// Why playback ended. `Stopped` when the source ran out.
    pub ended: Option<Ended>,
    /// Callbacks received, in order.
    pub events: Vec<Event>,
}

/// The outcome of a tone run.
pub type ToneOutcome = Outcome;

const PERIOD_FRAMES: usize = 1024;

/// [`play`] a tone.
pub fn play_tone<D: Driver, O: Output>(
    focus: BinderFocus<D>,
    output: O,
    options: ToneOptions,
    should_stop: &dyn Fn() -> bool,
) -> Result<Outcome, Error> {
    let mut tone = Tone::new(
        options.frequency,
        options.dbfs,
        options.seconds,
        Format::LS9,
    );
    let run = RunOptions {
        source: options.source,
        settle: options.settle,
        tail_frames: options.tail_frames,
    };
    play(focus, output, &mut tone, run, should_stop)
}

/// Claim the output, report playing, wait for the unmute, play `audio`
/// while serving callbacks, then report stopped and release. Ends early
/// when the service takes the output away, the user presses stop,
/// `should_stop` turns true (a signal) or `audio` fails, always releasing
/// cleanly.
pub fn play<D: Driver, O: Output, S: Source>(
    focus: BinderFocus<D>,
    output: O,
    audio: &mut S,
    options: RunOptions,
    should_stop: &dyn Fn() -> bool,
) -> Result<Outcome, Error> {
    let mut player = Player::new(focus, output).with_source(options.source);
    let mut events = Vec::new();
    let mut serve_error = None;
    let settle = options.settle;
    player.start_with(|focus| {
        let deadline = Instant::now() + settle;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if let Err(error) = focus.serve(left.as_millis().min(250) as i32) {
                serve_error = Some(error);
                break;
            }
            if left.is_zero() || should_stop() {
                break;
            }
        }
    })?;
    let granted = player.state() != State::Idle || player.last_end() != Some(Ended::Denied);
    if !granted {
        return Ok(finish(player, false, 0, events));
    }
    if let Some(error) = serve_error {
        return Err(error);
    }
    deliver(&mut player, &mut events);

    let mut buf = Vec::with_capacity(PERIOD_FRAMES * Format::LS9.frame_bytes());
    let mut frames = 0u64;
    let mut tail = options.tail_frames;
    let mut drained = false;
    let mut audio_error = None;
    while player.state() != State::Idle {
        if should_stop() {
            player.stop();
        } else if player.state() == State::Paused {
            player.focus_mut().serve(250)?;
        } else if !drained {
            match audio.fill(&mut buf, PERIOD_FRAMES) {
                Ok(0) => drained = true,
                Ok(count) => {
                    let written = player.write(&buf) / Format::LS9.frame_bytes();
                    frames += written.min(count) as u64;
                    player.focus_mut().serve(0)?;
                }
                Err(error) => {
                    audio_error = Some(error);
                    player.stop();
                }
            }
        } else if tail > 0 {
            let count = tail.min(PERIOD_FRAMES);
            buf.clear();
            buf.resize(count * Format::LS9.frame_bytes(), 0);
            player.write(&buf);
            tail -= count;
            player.focus_mut().serve(0)?;
        } else {
            player.stop();
        }
        deliver(&mut player, &mut events);
    }
    let outcome = finish(player, true, frames, events);
    match audio_error {
        Some(error) => Err(error),
        None => Ok(outcome),
    }
}

fn deliver<D: Driver, O: Output>(player: &mut Player<BinderFocus<D>, O>, seen: &mut Vec<Event>) {
    for event in player.focus_mut().take_events() {
        seen.push(event.clone());
        player.handle(event);
    }
}

/// Serve the last reference-count traffic, as ssclient does, and leave the
/// looper.
fn finish<D: Driver, O: Output>(
    mut player: Player<BinderFocus<D>, O>,
    granted: bool,
    frames: u64,
    mut events: Vec<Event>,
) -> Outcome {
    let _ = player.focus_mut().serve(0);
    events.extend(player.focus_mut().take_events());
    player.focus_mut().close();
    Outcome {
        granted,
        frames,
        ended: player.last_end(),
        events,
    }
}
