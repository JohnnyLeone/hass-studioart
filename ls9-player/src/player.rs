//! Player state machine, separate from the focus service and PCM output.
//!
//! The order of calls follows the C reference client (tools/ssclient):
//!
//! 1. ask the focus service for the output (`PlayMySource`). Never open the
//!    output after a denial
//! 2. report playing (`UpdatePlayerState(0)`) so the V44 controller unmutes
//! 3. open the PCM output and deliver audio
//!
//! On a stop request, an output error or a disconnect, the player closes
//! the output and releases its claim (`DisconnectMySource`). When the service
//! takes the output away (listener callback 1, for example an AirPlay
//! takeover), the player closes the output and confirms with
//! `NotifyPlaybackStopped` instead, as the C reference client does. Repeated
//! stop events are harmless.

use std::fmt;

use crate::control::Control;

/// Libre source number the player claims. 31 is the URL stream source.
pub const DEFAULT_SOURCE: u32 = 31;

/// Player state reported through `UpdatePlayerState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reported {
    Playing = 0,
    Stopped = 1,
    Paused = 2,
}

/// Audio format of the LS9 output path (`hw:0,0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub rate: u32,
    pub channels: u16,
    /// Bytes per sample. 4 for signed 32-bit little-endian.
    pub sample_bytes: u16,
}

impl Format {
    /// 48 kHz stereo `S32_LE`, as `airplay_v2` and ssclient use.
    pub const LS9: Format = Format {
        rate: 48_000,
        channels: 2,
        sample_bytes: 4,
    };

    pub fn frame_bytes(self) -> usize {
        usize::from(self.channels) * usize::from(self.sample_bytes)
    }
}

/// A failure reported by a backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// The audio focus service (`libre.sourceswitch` on the LS9).
pub trait Focus {
    /// Ask for the output. `Ok(true)` means granted.
    fn request(&mut self, source: u32) -> Result<bool, Error>;
    /// Report the player state (`UpdatePlayerState`).
    fn report(&mut self, state: Reported) -> Result<(), Error>;
    /// Give up the claim (`DisconnectMySource`). Must tolerate repeats.
    fn release(&mut self);
    /// Confirm a stop the service asked for (`NotifyPlaybackStopped`).
    /// Used after listener callback 1, when another renderer took the
    /// output. The C reference client answers that callback this way.
    fn notify_stopped(&mut self);
}

/// The PCM output (`hw:0,0` through ALSA on the LS9).
pub trait Output {
    fn open(&mut self, format: Format) -> Result<(), Error>;
    /// Write interleaved frames. Returns the number of bytes accepted.
    fn write(&mut self, data: &[u8]) -> Result<usize, Error>;
    /// Close the output. Must tolerate repeats.
    fn close(&mut self);
    /// Frames written but not yet played, if the output can tell.
    fn delay_frames(&mut self) -> Option<u32> {
        None
    }
}

/// A focus service that delivers callbacks between calls (the Binder
/// client does; the in-memory fake does not need to).
pub trait FocusEvents: Focus {
    /// Only a recent server-side pause can offer a speculative handoff.
    fn offer_preparation(&mut self, _offered: bool) {}
    fn grant_preparation(&mut self) -> bool {
        false
    }
    fn handoff_requested(&mut self) -> bool {
        false
    }
    /// Serve callbacks for up to `timeout_ms`.
    fn serve(&mut self, timeout_ms: i32) -> Result<(), Error>;
    /// Callbacks received so far, oldest first.
    fn take_events(&mut self) -> Vec<Event>;
}

/// Player state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Nothing claimed, output closed.
    Idle,
    /// Output open and audio flowing.
    Playing,
    /// Claim held, output open, no audio written.
    Paused,
}

/// Why playback ended, for logs and callers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    Denied,
    Stopped,
    FocusLost,
    OutputError,
    Disconnected,
}

/// Events delivered to the player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The focus service called the listener's stop (transaction 1):
    /// another renderer took the output.
    FocusLost,
    /// Another local source is waiting. We still own the Libre claim.
    Handoff,
    /// `OnPlayControlEvent`.
    Control(Control),
    /// `OnVolumeChangeEvent`, already parsed to 0–100.
    Volume(u8),
    /// The connection to the focus service broke.
    Disconnected,
}

pub struct Player<F: Focus, O: Output> {
    focus: F,
    output: O,
    state: State,
    source: u32,
    volume: Option<u8>,
    last_end: Option<Ended>,
    /// The focus service granted the output and we have not released it.
    claimed: bool,
    /// The PCM output is open.
    output_open: bool,
}

impl<F: Focus, O: Output> Player<F, O> {
    pub fn new(focus: F, output: O) -> Self {
        Self {
            focus,
            output,
            state: State::Idle,
            source: DEFAULT_SOURCE,
            volume: None,
            last_end: None,
            claimed: false,
            output_open: false,
        }
    }

    pub fn with_source(mut self, source: u32) -> Self {
        self.source = source;
        self
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// Last volume the speaker reported. The V44 controller applies volume in
    /// the DSP, so the player keeps writing full-scale audio.
    pub fn volume(&self) -> Option<u8> {
        self.volume
    }

    pub fn last_end(&self) -> Option<Ended> {
        self.last_end
    }

    pub fn focus(&self) -> &F {
        &self.focus
    }

    /// The focus backend, for serving its callbacks between writes.
    pub fn focus_mut(&mut self) -> &mut F {
        &mut self.focus
    }

    pub fn output(&self) -> &O {
        &self.output
    }

    /// Frames queued in the open output, if it can tell.
    pub fn output_delay_frames(&mut self) -> Option<u32> {
        if self.output_open {
            self.output.delay_frames()
        } else {
            None
        }
    }

    /// Claim the output and start playing. Does nothing while already
    /// playing or paused.
    pub fn start(&mut self) -> Result<(), Error> {
        self.start_with(|_| {})
    }

    /// As [`start`](Self::start), with `settle` run after reporting playing
    /// and before opening the output. ssclient serves callbacks for 1.5 s
    /// there while the controller unmutes.
    pub fn start_with(&mut self, settle: impl FnOnce(&mut F)) -> Result<(), Error> {
        if self.state != State::Idle {
            return Ok(());
        }
        match self.focus.request(self.source) {
            Ok(true) => self.claimed = true,
            Ok(false) => {
                self.last_end = Some(Ended::Denied);
                return Ok(());
            }
            Err(error) => return Err(error),
        }
        if let Err(error) = self.focus.report(Reported::Playing) {
            self.end(Ended::Disconnected);
            return Err(error);
        }
        settle(&mut self.focus);
        if let Err(error) = self.output.open(Format::LS9) {
            self.end(Ended::OutputError);
            return Err(error);
        }
        self.output_open = true;
        self.state = State::Playing;
        self.last_end = None;
        Ok(())
    }

    /// Write audio. Accepted only while playing. Returns the bytes written.
    pub fn write(&mut self, data: &[u8]) -> usize {
        if self.state != State::Playing {
            return 0;
        }
        match self.output.write(data) {
            Ok(written) => written,
            Err(_) => {
                self.end(Ended::OutputError);
                0
            }
        }
    }

    /// Handle a callback from the focus service.
    pub fn handle(&mut self, event: Event) {
        match event {
            Event::FocusLost if self.state != State::Idle => {
                // The service already moved the output: confirm, don't release.
                self.claimed = false;
                self.end(Ended::FocusLost);
                self.focus.notify_stopped();
            }
            Event::Disconnected if self.state != State::Idle => self.end(Ended::Disconnected),
            Event::FocusLost | Event::Disconnected => {}
            Event::Volume(volume) => self.volume = Some(volume.min(100)),
            Event::Control(Control::Pause) if self.state == State::Playing => {
                if self.focus.report(Reported::Paused).is_ok() {
                    self.state = State::Paused;
                } else {
                    self.end(Ended::Disconnected);
                }
            }
            Event::Control(Control::Resume) if self.state == State::Paused => {
                if self.focus.report(Reported::Playing).is_ok() {
                    self.state = State::Playing;
                } else {
                    self.end(Ended::Disconnected);
                }
            }
            Event::Handoff | Event::Control(Control::Stop) => self.stop(),
            // Next/previous need a playlist. Pause or resume in the wrong
            // state is ignored.
            Event::Control(_) => {}
        }
    }

    /// Resume a paused claim from our side (the server started playing
    /// again). Harmless unless paused.
    pub fn resume(&mut self) {
        if self.state == State::Paused {
            self.handle(Event::Control(Control::Resume));
        }
    }

    /// Stop on request: report stopped, close the output and release the
    /// claim. Harmless when already idle.
    pub fn stop(&mut self) {
        if self.state == State::Idle {
            return;
        }
        let _ = self.focus.report(Reported::Stopped);
        self.end(Ended::Stopped);
    }

    /// Close the output and release the claim, each at most once.
    fn end(&mut self, reason: Ended) {
        let active = self.output_open || self.claimed || self.state != State::Idle;
        if self.output_open {
            self.output.close();
            self.output_open = false;
        }
        if self.claimed {
            self.focus.release();
            self.claimed = false;
        }
        if active {
            self.last_end = Some(reason);
        }
        self.state = State::Idle;
    }
}

impl<F: Focus, O: Output> Drop for Player<F, O> {
    /// Leave the speaker usable when the player goes away: close the output
    /// and release the claim even if nobody called `stop`.
    fn drop(&mut self) {
        self.end(Ended::Stopped);
    }
}
