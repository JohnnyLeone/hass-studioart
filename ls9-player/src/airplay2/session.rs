//! shairplay's audio callbacks: each decoded frame gets its local play time
//! and goes to the audio loop as a playout chunk.

use std::collections::VecDeque;
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock};

use shairplay::{
    Anchor, AudioFormat, AudioFrame, AudioHandler, AudioSession, FlushRange, PtpClock,
};

/// Messages from the receiver to the audio loop.
#[derive(Debug, PartialEq)]
pub enum ToAudio {
    /// Stereo frames whose first frame plays at `at_us` (local Unix µs).
    Frames { at_us: i64, frames: Vec<[i32; 2]> },
    /// The sender paused, or its timing restarts (after a flush).
    Paused,
    /// The sender dropped buffered audio (seek, skip).
    Flushed,
    /// The stream ended (teardown or a newer stream took over).
    Ended,
    /// Sender volume in dB (0 max, -30 lowest, -144 mute).
    Volume(f32),
}

/// Frames held while no anchor is known yet: about 10 s at 48 kHz.
const MAX_PENDING_FRAMES: usize = 480_000;

/// Creates a [`Session`] per stream and forwards the sender's volume.
pub struct Handler {
    pub tx: Sender<ToAudio>,
    /// Set once the server exists; shared with every session.
    pub clock: Arc<OnceLock<PtpClock>>,
    pub log: fn(&str),
}

impl AudioHandler for Handler {
    fn audio_init(&self, format: AudioFormat) -> Box<dyn AudioSession> {
        (self.log)(&format!(
            "airplay2: stream {} Hz, {} channel(s)",
            format.sample_rate, format.channels
        ));
        Box::new(Session {
            tx: self.tx.clone(),
            clock: self.clock.get().cloned(),
            channels: usize::from(format.channels.max(1)),
            anchor: None,
            pending: VecDeque::new(),
            pending_frames: 0,
        })
    }

    fn on_volume(&self, volume: f32) {
        let _ = self.tx.send(ToAudio::Volume(volume));
    }

    fn on_client_connected(&self, _addr: &str) {
        (self.log)("airplay2: sender connected");
    }

    fn on_client_disconnected(&self, _addr: &str) {
        (self.log)("airplay2: sender disconnected");
    }

    fn on_error(&self, error: &shairplay::ShairplayError) {
        (self.log)(&format!("airplay2: {error}"));
    }
}

/// One stream: converts frames and times them with the anchor.
pub struct Session {
    tx: Sender<ToAudio>,
    clock: Option<PtpClock>,
    channels: usize,
    anchor: Option<Anchor>,
    /// Frames received before the first anchor, with their RTP timestamps.
    pending: VecDeque<(u32, Vec<[i32; 2]>)>,
    pending_frames: usize,
}

impl Session {
    /// Local play time (Unix µs) of the frame at `rtp`.
    fn play_time(&self, rtp: u32) -> Option<i64> {
        let anchor = self.anchor?;
        let local_ns = self
            .clock
            .as_ref()?
            .local_time_for(anchor.master_time_of(rtp))?;
        Some((local_ns / 1000) as i64)
    }

    fn send(&self, rtp: u32, frames: Vec<[i32; 2]>) -> bool {
        match self.play_time(rtp) {
            Some(at_us) => {
                let _ = self.tx.send(ToAudio::Frames { at_us, frames });
                true
            }
            None => false,
        }
    }

    /// Send held frames, oldest first, while they can be timed.
    fn send_pending(&mut self) {
        while let Some(&(rtp, _)) = self.pending.front() {
            let Some(at_us) = self.play_time(rtp) else {
                break;
            };
            let (_, frames) = self.pending.pop_front().expect("front exists");
            self.pending_frames -= frames.len();
            let _ = self.tx.send(ToAudio::Frames { at_us, frames });
        }
    }
}

/// Interleaved f32 samples to full-scale stereo i32 frames.
pub fn to_frames(samples: &[f32], channels: usize) -> Vec<[i32; 2]> {
    let full = |s: f32| (s.clamp(-1.0, 1.0) * i32::MAX as f32) as i32;
    samples
        .chunks_exact(channels)
        .map(|f| {
            let left = full(f[0]);
            let right = if channels > 1 { full(f[1]) } else { left };
            [left, right]
        })
        .collect()
}

impl AudioSession for Session {
    // With timed delivery every frame arrives through `audio_frame`.
    fn audio_process(&mut self, _samples: &[f32]) {}

    fn audio_frame(&mut self, frame: &AudioFrame<'_>) {
        let frames = to_frames(frame.samples, self.channels);
        if self.pending.is_empty() && self.send(frame.rtp, frames.clone()) {
            return;
        }
        // No anchor yet (or older frames still waiting): hold, oldest first.
        self.pending_frames += frames.len();
        self.pending.push_back((frame.rtp, frames));
        while self.pending_frames > MAX_PENDING_FRAMES {
            if let Some((_, dropped)) = self.pending.pop_front() {
                self.pending_frames -= dropped.len();
            }
        }
        self.send_pending();
    }

    fn audio_anchor(&mut self, anchor: Option<Anchor>) {
        self.anchor = anchor;
        if anchor.is_some() {
            self.send_pending();
        } else {
            self.pending.clear();
            self.pending_frames = 0;
            let _ = self.tx.send(ToAudio::Paused);
        }
    }

    fn audio_flush_range(&mut self, _range: &FlushRange) {
        self.pending.clear();
        self.pending_frames = 0;
        let _ = self.tx.send(ToAudio::Flushed);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.tx.send(ToAudio::Ended);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn session(clock: Option<PtpClock>) -> (Session, mpsc::Receiver<ToAudio>) {
        let (tx, rx) = mpsc::channel();
        let s = Session {
            tx,
            clock,
            channels: 2,
            anchor: None,
            pending: VecDeque::new(),
            pending_frames: 0,
        };
        (s, rx)
    }

    /// A clock whose master time equals local time plus `offset` ns.
    fn clock(offset: u64) -> PtpClock {
        let c = PtpClock::new();
        c.update(1, 0, offset, 0);
        c
    }

    #[test]
    fn converts_mono_and_stereo_to_full_scale() {
        assert_eq!(to_frames(&[1.0, -1.0], 2), vec![[i32::MAX, i32::MIN]]);
        assert_eq!(to_frames(&[0.5], 1), vec![[1_073_741_824, 1_073_741_824]]);
        assert_eq!(to_frames(&[2.0, 0.0], 2)[0][0], i32::MAX);
    }

    #[test]
    fn frames_wait_for_the_anchor_then_play_on_its_timeline() {
        let (mut s, rx) = session(Some(clock(5_000_000_000)));
        let samples = [0.0f32; 704];
        s.audio_frame(&AudioFrame {
            samples: &samples,
            rtp: 44_100,
            sequence: Some(1),
        });
        assert!(rx.try_recv().is_err());
        // RTP 0 plays at master 6 s, i.e. local 1 s; RTP 44100 one second later.
        s.audio_anchor(Some(Anchor {
            rtp: 0,
            master_ns: 6_000_000_000,
            rtp_rate: 44_100,
        }));
        match rx.try_recv().unwrap() {
            ToAudio::Frames { at_us, frames } => {
                assert_eq!(at_us, 2_000_000);
                assert_eq!(frames.len(), 352);
            }
            other => panic!("{other:?}"),
        }
        s.audio_frame(&AudioFrame {
            samples: &samples,
            rtp: 44_100 + 352,
            sequence: Some(2),
        });
        assert!(matches!(
            rx.try_recv().unwrap(),
            ToAudio::Frames {
                at_us: 2_007_981,
                ..
            }
        ));
    }

    #[test]
    fn pause_flush_and_end_reach_the_audio_loop() {
        let (mut s, rx) = session(None);
        s.audio_frame(&AudioFrame {
            samples: &[0.0; 4],
            rtp: 0,
            sequence: None,
        });
        s.audio_anchor(None);
        s.audio_flush_range(&FlushRange::default());
        drop(s);
        let got: Vec<ToAudio> = rx.try_iter().collect();
        assert_eq!(got, vec![ToAudio::Paused, ToAudio::Flushed, ToAudio::Ended]);
    }

    #[test]
    fn pending_frames_are_bounded() {
        let (mut s, _rx) = session(None);
        let samples = vec![0.0f32; 2 * 48_000];
        for rtp in 0..20 {
            s.audio_frame(&AudioFrame {
                samples: &samples,
                rtp,
                sequence: None,
            });
        }
        assert!(s.pending_frames <= MAX_PENDING_FRAMES);
        assert_eq!(s.pending.len(), 10);
    }
}
