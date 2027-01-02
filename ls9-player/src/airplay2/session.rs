//! shairplay's audio callbacks: each decoded frame gets its local play time
//! and goes to the audio loop as a playout chunk.

use std::collections::VecDeque;
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use shairplay::{
    Anchor, AudioFormat, AudioFrame, AudioHandler, AudioSession, FlushRange, PtpClock,
};

use crate::playout::RATE;

#[derive(Debug)]
pub struct BufferedStart(pub(super) std::sync::Weak<()>);

impl BufferedStart {
    pub fn active(&self) -> bool {
        self.0.strong_count() != 0
    }
}

impl PartialEq for BufferedStart {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

/// Messages from the receiver to the audio loop.
#[derive(Debug, PartialEq)]
pub enum ToAudio {
    /// Buffered transport only. Requires a separate paused-owner grant.
    Buffered(BufferedStart),
    /// Wake the speaker without claiming audio focus or starting playback.
    Prepare,
    /// Stereo frames whose first frame plays at `at_us` (local Unix µs).
    Frames { at_us: i64, frames: Vec<[i32; 2]> },
    /// The sender paused, or its timing restarts (after a flush).
    Paused,
    /// The sender dropped buffered audio (seek, skip).
    Flushed,
    /// A newer stream took over before the previous one ended.
    Replaced,
    /// The stream ended (teardown or a newer stream took over).
    Ended,
    /// Sender volume in dB (0 max, -30 lowest, -144 mute).
    Volume(f32),
}

/// Frames held while no anchor is known yet: about 10 s at 48 kHz.
const MAX_PENDING_FRAMES: usize = 480_000;
/// The resampler consumes groups of 128 input frames. Allow a partial
/// group plus filter delay at 44.1 kHz before correcting clock drift.
const TOLERANCE_US: f64 = 4_000.0;
/// Start over from the RTP time after a jump (lost packets, seek).
const RESYNC_US: f64 = 20_000.0;

/// Marks in [`Handler::current`] that the newest session has ended.
const ENDED: u64 = 1 << 63;

/// Creates a [`Session`] per stream and forwards the sender's volume.
pub struct Handler {
    pub tx: Sender<ToAudio>,
    /// Set once the server exists; shared with every session.
    pub clock: Arc<OnceLock<PtpClock>>,
    /// The DACP worker, told about each sender's control server.
    pub dacp: Sender<super::dacp::Msg>,
    pub log: fn(&str),
    /// The newest session's number. An older session ending (a format
    /// change, a replaced connection) must not release the output.
    /// [`ENDED`] is set once that session ended.
    pub current: Arc<std::sync::atomic::AtomicU64>,
}

impl AudioHandler for Handler {
    fn on_buffered_connect(&self, active: std::sync::Weak<()>) {
        let _ = self.tx.send(ToAudio::Buffered(BufferedStart(active)));
    }

    fn on_playback_stage(&self, stage: &'static str) {
        (self.log)(&format!(
            "airplay2: stage={stage} unix_us={}",
            crate::time::unix_us()
        ));
    }

    fn on_input_format(&self, transport: &str, codec: &str, rate: u32, channels: u8) {
        (self.log)(&format!(
            "airplay2: input {transport} {codec} {rate} Hz, {channels} channel(s)"
        ));
    }

    fn audio_init(&self, format: AudioFormat) -> Box<dyn AudioSession> {
        (self.log)(&format!(
            "airplay2: stream {} Hz, {} channel(s)",
            format.sample_rate, format.channels
        ));
        use std::sync::atomic::Ordering::SeqCst;
        let next = |c: u64| (c & !ENDED) + 1;
        let before = self.current.try_update(SeqCst, SeqCst, |c| Some(next(c)));
        let before = before.unwrap_or_else(|c| c);
        let id = next(before);
        if before != 0 && before & ENDED == 0 {
            let _ = self.tx.send(ToAudio::Replaced);
        }
        Box::new(Session {
            id,
            current: Arc::clone(&self.current),
            tx: self.tx.clone(),
            clock: self.clock.get().cloned(),
            channels: usize::from(format.channels.max(1)),
            anchor: None,
            pending: VecDeque::new(),
            pending_frames: 0,
            timeline: None,
            log: self.log,
            last_timing: None,
        })
    }

    fn on_dacp(&self, dacp_id: &str, active_remote: &str, sender: std::net::IpAddr) {
        let _ = self
            .dacp
            .send(super::dacp::Msg::Remote(super::dacp::Remote {
                id: dacp_id.into(),
                active_remote: active_remote.into(),
                host: sender,
            }));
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

    fn on_teardown(&self, stream_type: Option<u64>) {
        match stream_type {
            Some(kind) => (self.log)(&format!(
                "airplay2: teardown stream {kind}, keeping connection"
            )),
            None => (self.log)("airplay2: teardown session"),
        }
    }

    fn on_mfi_response(&self, elapsed: std::time::Duration) {
        (self.log)(&format!(
            "airplay2: MFi response ready in {} ms",
            elapsed.as_millis()
        ));
    }

    fn on_error(&self, error: &shairplay::ShairplayError) {
        (self.log)(&format!("airplay2: {error}"));
    }
}

/// One stream: converts frames and times them with the anchor.
pub struct Session {
    id: u64,
    current: Arc<std::sync::atomic::AtomicU64>,
    tx: Sender<ToAudio>,
    clock: Option<PtpClock>,
    channels: usize,
    anchor: Option<Anchor>,
    /// Frames received before the first anchor, with their RTP timestamps.
    pending: VecDeque<(u32, Vec<[i32; 2]>)>,
    pending_frames: usize,
    /// First timestamp (Unix µs) and frames queued since that anchor.
    timeline: Option<(i64, u64)>,
    log: fn(&str),
    last_timing: Option<Instant>,
}

impl Session {
    /// Local play time (Unix µs) of the frame at `rtp`.
    fn play_time(&self, rtp: u32) -> Option<f64> {
        let anchor = self.anchor?;
        let local_ns = self
            .clock
            .as_ref()?
            .local_time_for(anchor.master_time_of(rtp))?;
        Some(local_ns as f64 / 1000.0)
    }

    /// Derive every boundary from the frame count. Moving a chunk by
    /// even 20 µs can insert a zero or skip a sample at 48 kHz.
    fn place(&mut self, target: f64, frames: &mut Vec<[i32; 2]>) -> i64 {
        let (origin, count) = self.timeline.get_or_insert((target.round() as i64, 0));
        let mut at = *origin + (*count as f64 * 1_000_000.0 / RATE).round() as i64;
        let error = target - at as f64;
        if error.abs() > RESYNC_US {
            at = target.round() as i64;
            *origin = at;
            *count = 0;
        } else if frames.len() >= 2 && error.abs() > TOLERANCE_US {
            // Correct one frame inside the audio, keeping the next join
            // contiguous. Leave normal variation in packet size alone.
            let last = frames.len() - 1;
            let mid = std::array::from_fn(|i| frames[last - 1][i].midpoint(frames[last][i]));
            if error > 0.0 {
                frames.insert(last, mid);
            } else {
                frames[last - 1] = mid;
                frames.pop();
            }
        }
        *count += frames.len() as u64;
        at
    }

    /// Send held frames, oldest first, while they can be timed.
    fn send_pending(&mut self) {
        while let Some(&(rtp, _)) = self.pending.front() {
            let Some(target) = self.play_time(rtp) else {
                break;
            };
            let (_, mut frames) = self.pending.pop_front().expect("front exists");
            self.pending_frames -= frames.len();
            let at_us = self.place(target, &mut frames);
            if self
                .last_timing
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
            {
                self.last_timing = Some(Instant::now());
                let now = crate::time::unix_us();
                let anchor = self.anchor.expect("timed frame");
                let info = self.clock.as_ref().expect("timed frame").get_info();
                let age = now - (info.local_time / 1000) as i64;
                let anchor_us = (anchor.master_ns.wrapping_sub(info.offset) / 1000) as i64;
                let delta = rtp.wrapping_sub(anchor.rtp) as i32;
                (self.log)(&format!(
                    "airplay2: timing ptp_age_us={age} ptp_offset_us={} anchor_lead_us={} rtp_delta={delta} rate={} frame_lead_us={} pending_frames={}",
                    info.offset as i64 / 1000,
                    anchor_us - now,
                    anchor.rtp_rate,
                    at_us - now,
                    self.pending_frames
                ));
            }
            let _ = self.tx.send(ToAudio::Frames { at_us, frames });
        }
    }

    fn restart(&mut self) {
        self.pending.clear();
        self.pending_frames = 0;
        self.timeline = None;
        self.last_timing = None;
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
    fn audio_prepare(&mut self) {
        let _ = self.tx.send(ToAudio::Prepare);
    }

    // With timed delivery every frame arrives through `audio_frame`.
    fn audio_process(&mut self, _samples: &[f32]) {}

    fn audio_frame(&mut self, frame: &AudioFrame<'_>) {
        let frames = to_frames(frame.samples, self.channels);
        // Queue, then send everything that can be timed (all of it once an
        // anchor is known), oldest first.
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
            self.restart();
            let _ = self.tx.send(ToAudio::Paused);
        }
    }

    fn audio_flush_range(&mut self, _range: &FlushRange) {
        self.restart();
        let _ = self.tx.send(ToAudio::Flushed);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::SeqCst;
        if self
            .current
            .compare_exchange(self.id, self.id | ENDED, SeqCst, SeqCst)
            .is_ok()
        {
            let _ = self.tx.send(ToAudio::Ended);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn setup_markers_do_not_wake_or_claim_the_speaker() {
        let (tx, rx) = mpsc::channel();
        let handler = Handler {
            tx,
            clock: Arc::default(),
            dacp: mpsc::channel().0,
            log: |line| {
                let (_, at) = line.split_once(" unix_us=").unwrap();
                assert!(at.parse::<i64>().unwrap() > 0);
            },
            current: Arc::default(),
        };
        for stage in ["setup", "record", "buffered_setup", "buffered_tcp", "play"] {
            handler.on_playback_stage(stage);
        }
        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Empty));
    }

    fn session(clock: Option<PtpClock>) -> (Session, mpsc::Receiver<ToAudio>) {
        let (tx, rx) = mpsc::channel();
        let s = Session {
            id: 1,
            current: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            tx,
            clock,
            channels: 2,
            anchor: None,
            pending: VecDeque::new(),
            pending_frames: 0,
            timeline: None,
            log: |_| {},
            last_timing: None,
        };
        (s, rx)
    }

    #[test]
    fn only_the_newest_session_ending_releases_the_output() {
        let (old, rx) = session(None);
        // A newer session started (format change, replaced connection).
        old.current.store(2, std::sync::atomic::Ordering::SeqCst);
        drop(old);
        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        let (newest, rx) = session(None);
        drop(newest);
        assert_eq!(rx.try_recv(), Ok(ToAudio::Ended));
    }

    #[test]
    fn a_session_replacing_a_live_one_says_so() {
        let (tx, rx) = mpsc::channel();
        let handler = Handler {
            tx,
            clock: Arc::default(),
            dacp: mpsc::channel().0,
            log: |_| {},
            current: Arc::default(),
        };
        let format = AudioFormat {
            codec: shairplay::AudioCodec::Pcm,
            bits: 32,
            channels: 2,
            sample_rate: 48_000,
        };
        drop(handler.audio_init(format));
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [ToAudio::Ended]);
        let old = handler.audio_init(format);
        assert!(rx.try_recv().is_err(), "the previous session had ended");
        let new = handler.audio_init(format);
        drop(old);
        drop(new);
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [ToAudio::Replaced, ToAudio::Ended]
        );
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
    fn preparing_before_the_anchor_never_sends_untimed_audio() {
        let (mut s, rx) = session(Some(clock(0)));
        s.audio_prepare();
        s.audio_frame(&AudioFrame {
            samples: &[0.2; 704],
            rtp: 0,
            sequence: Some(1),
        });
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [ToAudio::Prepare]);
        s.audio_anchor(Some(Anchor {
            rtp: 0,
            master_ns: 2_000_000_000,
            rtp_rate: 44_100,
        }));
        assert!(matches!(
            rx.try_recv(),
            Ok(ToAudio::Frames {
                at_us: 2_000_000,
                ..
            })
        ));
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
        // The next chunk follows the first (352 frames at 48 kHz = 7,333 µs),
        // even though its RTP time is 7,982 µs later.
        s.audio_frame(&AudioFrame {
            samples: &samples,
            rtp: 44_100 + 352,
            sequence: Some(2),
        });
        assert!(matches!(
            rx.try_recv().unwrap(),
            ToAudio::Frames {
                at_us: 2_007_333,
                ..
            }
        ));
    }

    #[test]
    fn clock_correction_changes_one_frame_without_moving_the_join() {
        for (error, expected) in [(5000., 481), (-5000., 479), (2500., 480)] {
            let (mut s, _) = session(None);
            let mut chunk = vec![[1, -1]; 480];
            assert_eq!(s.place(0., &mut chunk), 0);
            assert_eq!(s.place(10_000. + error, &mut chunk), 10_000);
            assert_eq!(chunk.len(), expected);
            assert!(chunk.iter().all(|&f| f == [1, -1]));
            let next = 10_000 + (expected as f64 * 1e6 / RATE).round() as i64;
            assert_eq!(s.place(20_000., &mut chunk), next);
        }
    }

    #[test]
    fn resampler_packet_boundaries_do_not_insert_silence() {
        let (mut s, rx) = session(Some(clock(0)));
        s.audio_anchor(Some(Anchor {
            rtp: 0,
            master_ns: 10_000_000_000,
            rtp_rate: 44_100,
        }));
        // 352-frame source packets feed a resampler in units of 128.
        // Count complete units to model its variable output packet sizes.
        let mut previous = 0;
        for i in 0..1250 {
            let complete = (i + 1) * 352 / 128 * 128;
            let produced = (f64::from(complete) * RATE / 44_100.0).round() as usize;
            s.audio_frame(&AudioFrame {
                samples: &vec![0.25; (produced - previous) * 2],
                rtp: i * 352,
                sequence: None,
            });
            previous = produced;
        }
        let mut p = crate::playout::Playout::default();
        for message in rx.try_iter() {
            let ToAudio::Frames { at_us, frames } = message else {
                panic!()
            };
            p.push_frames(at_us, frames);
        }
        let mut block = Vec::new();
        for i in 0..460 {
            p.render(
                1024,
                10_000_000 + (f64::from(i * 1024) * 1e6 / RATE).round() as i64,
                &mut block,
            );
        }
        assert_eq!(p.stats.silent_frames, 0, "{:?}", p.stats);
        assert_eq!(p.stats.underruns, 0);
    }

    #[test]
    fn resampled_chunks_follow_each_other_without_gaps() {
        let (mut s, rx) = session(Some(clock(0)));
        s.audio_anchor(Some(Anchor {
            rtp: 0,
            master_ns: 10_000_000_000,
            rtp_rate: 44_100,
        }));
        // 352 source frames each, resampled into uneven chunks.
        for (i, len) in [418usize, 286, 383, 400, 366].into_iter().enumerate() {
            s.audio_frame(&AudioFrame {
                samples: &vec![0.0; len * 2],
                rtp: i as u32 * 352,
                sequence: None,
            });
        }
        let times: Vec<i64> = rx
            .try_iter()
            .map(|m| match m {
                ToAudio::Frames { at_us, .. } => at_us,
                other => panic!("{other:?}"),
            })
            .collect();
        // Each chunk starts where the previous one ended, rounded to µs.
        for (i, len) in [418, 286, 383, 400].iter().enumerate() {
            let chained = times[i] as f64 + f64::from(*len) * 1e6 / RATE;
            assert!((times[i + 1] as f64 - chained).abs() <= 1.0, "{times:?}");
        }
        // A jump (lost packets) starts over from the RTP time.
        s.audio_frame(&AudioFrame {
            samples: &[0.0; 704],
            rtp: 44_100,
            sequence: None,
        });
        assert!(matches!(
            rx.try_recv().unwrap(),
            ToAudio::Frames {
                at_us: 11_000_000,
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
