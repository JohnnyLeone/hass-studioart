//! Timed playout of audio chunks, shared by the sources.
//!
//! Chunks are converted to the LS9 output format (stereo `S32_LE`, 48 kHz)
//! on arrival and kept in timestamp order. `render` produces the frames
//! that should be heard when the rendered block reaches the speaker: the
//! caller passes the server time at which its first frame will play
//! (local now plus the ALSA queue, through the time filter).
//!
//! A cursor tracks the server time of the next frame to write. Small
//! errors are corrected by dropping or repeating one frame per block
//! (about 0.1 % at 1024-frame blocks, inside the spec's ±0.5 % speed cap),
//! the spec's suggested sample deletion and insertion. Large errors, a new
//! stream and a clear snap the cursor in one step.

use std::collections::VecDeque;

/// Little-endian PCM layout of incoming audio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub bit_depth: u16,
}

impl PcmFormat {
    pub fn frame_bytes(&self) -> usize {
        usize::from(self.channels) * usize::from(self.bit_depth / 8)
    }
}

pub const RATE: f64 = 48_000.0;
const US_PER_FRAME: f64 = 1_000_000.0 / RATE;
/// Errors within this are left alone (the spec's ~100 µs dead band).
const DEAD_BAND_US: f64 = 100.0;
/// Weight of each new error measurement in the moving average the
/// correction acts on. ALSA delay readings jitter by a few hundred µs
/// with scheduling; acting on raw readings alternates drops and repeats.
/// 0.1 averages over about 10 blocks (200 ms).
const SMOOTHING: f64 = 0.1;
/// Errors beyond this snap instead of soft-correcting.
const SNAP_US: f64 = 20_000.0;
/// Errors beyond this are corrected with [`FAST_FRAMES`] per block.
const FAST_US: f64 = 2_000.0;
/// 5 frames per 1024-frame block: 0.49 %, inside the spec's 0.5 % cap. A
/// 15 ms error then settles in about 3 s instead of 15.
const FAST_FRAMES: usize = 5;

struct Chunk {
    /// Server time of the first frame.
    timestamp: i64,
    /// Stereo frames as (left, right) full-scale i32.
    frames: Vec<[i32; 2]>,
}

impl Chunk {
    fn end(&self) -> f64 {
        self.timestamp as f64 + self.frames.len() as f64 * US_PER_FRAME
    }
}

/// Counters for logs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub snaps: u64,
    pub dropped_frames: u64,
    pub repeated_frames: u64,
    /// Frames rendered as silence because no audio covered them.
    pub silent_frames: u64,
    pub audio_frames: u64,
    /// Chunks that ended before the cursor when they arrived.
    pub late_chunks: u64,
    /// Times the buffer ran dry after audio had played.
    pub underruns: u64,
}

#[derive(Default)]
pub struct Playout {
    queue: VecDeque<Chunk>,
    /// Previous block's target timestamp and the next frame's offset in µs.
    /// Keep sub-frame increments separate from large Unix timestamps.
    cursor: Option<(i64, f64)>,
    /// Moving average of cursor minus target, µs.
    smoothed: Option<f64>,
    /// Audio has played since the last reset or full clear.
    started: bool,
    /// Decoded frames discarded before the first rendered sample of this run.
    pub(crate) startup_skipped_frames: u64,
    /// Rendering silence because the buffer ran dry.
    starved: bool,
    /// Frame offsets in the latest render. A refill and a new drain can
    /// occur in the same block if a late chunk is short.
    pub(crate) dry_at: Option<usize>,
    pub(crate) refill_at: Option<usize>,
    pub stats: Stats,
}

/// Convert little-endian PCM of `format` to stereo i32 frames.
pub fn convert(format: PcmFormat, data: &[u8]) -> Vec<[i32; 2]> {
    let width = usize::from(format.bit_depth / 8);
    let channels = usize::from(format.channels);
    let sample = |b: &[u8]| -> i32 {
        match width {
            2 => i32::from(i16::from_le_bytes([b[0], b[1]])) << 16,
            3 => i32::from_le_bytes([0, b[0], b[1], b[2]]),
            _ => i32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        }
    };
    data.chunks_exact(width * channels)
        .map(|frame| {
            let left = sample(&frame[..width]);
            let right = if channels > 1 {
                sample(&frame[width..2 * width])
            } else {
                left
            };
            [left, right]
        })
        .collect()
}

impl Playout {
    /// Queue a chunk. Chunks are kept sorted by timestamp.
    pub fn push(&mut self, timestamp: i64, format: PcmFormat, data: &[u8]) {
        self.push_frames(timestamp, convert(format, data));
    }

    /// Queue stereo frames (full-scale i32) whose first frame plays at
    /// `timestamp` on the playout's timeline.
    pub fn push_frames(&mut self, timestamp: i64, frames: Vec<[i32; 2]>) {
        if frames.is_empty() {
            return;
        }
        let chunk = Chunk { timestamp, frames };
        if self
            .cursor
            .is_some_and(|(base, offset)| chunk.end() <= base as f64 + offset)
        {
            if !self.started {
                self.startup_skipped_frames += chunk.frames.len() as u64;
            }
            self.stats.late_chunks += 1;
            return;
        }
        let at = self.queue.partition_point(|c| c.timestamp <= timestamp);
        self.queue.insert(at, chunk);
    }

    /// `stream/clear`: all buffered audio, or chunks at or after `from`.
    /// A full clear snaps the next block, as a seek needs.
    pub fn clear(&mut self, from: Option<i64>) {
        match from {
            Some(t) => self.queue.retain_mut(|chunk| {
                // Match render's nearest frame, even when the timestamp
                // rounded up to a whole µs. Overlapping chunks all end here.
                let delta = t.saturating_sub(chunk.timestamp);
                let keep = (delta as f64 / US_PER_FRAME).round() as usize;
                chunk.frames.truncate(keep);
                !chunk.frames.is_empty()
            }),
            None => self.reset(),
        }
    }

    /// `stream/end` or a new stream: drop everything.
    pub fn reset(&mut self) {
        self.queue.clear();
        self.cursor = None;
        self.smoothed = None;
        self.started = false;
        self.startup_skipped_frames = 0;
        self.starved = false;
    }

    pub fn queued_frames(&self) -> usize {
        self.queue.iter().map(|c| c.frames.len()).sum()
    }

    /// Server time of the end of the buffered audio.
    pub fn buffered_until(&self) -> Option<f64> {
        self.queue.back().map(Chunk::end)
    }

    /// Timestamp of the next frame to render, including queued output.
    pub fn rendered_until(&self) -> Option<f64> {
        self.cursor.map(|(base, offset)| base as f64 + offset)
    }

    /// Drop audio that should already have played, while not rendering
    /// (paused). Snaps the next block.
    pub fn discard_before(&mut self, server_time: i64) {
        self.queue.retain(|c| c.end() > server_time as f64);
        self.cursor = None;
        self.smoothed = None;
    }

    /// Render `frames` frames whose first frame plays at `play_at` (server
    /// time, µs). Returns interleaved `S32_LE` stereo bytes.
    /// On the first block containing source PCM, return its offset in the
    /// output block, the chunk's timestamp and the source frame index.
    pub fn render(
        &mut self,
        frames: usize,
        play_at: i64,
        out: &mut Vec<u8>,
    ) -> Option<(usize, i64, usize)> {
        out.clear();
        self.dry_at = None;
        self.refill_at = None;
        let mut first = None;
        let target = play_at as f64;
        let relative = self
            .cursor
            .map(|(base, ahead)| ahead - play_at.saturating_sub(base) as f64);
        let mut offset = match relative {
            Some(delta) if delta.abs() <= SNAP_US => delta,
            _ => {
                if self.cursor.is_some() {
                    self.stats.snaps += 1;
                }
                self.smoothed = None;
                0.0
            }
        };
        let error = offset;
        let mut smoothed = match self.smoothed {
            Some(s) => s + SMOOTHING * (error - s),
            None => error,
        };
        // Cursor ahead of what plays: repeat frames to wait. Behind: drop.
        // Each corrected frame moves the error by one frame; large errors
        // get several per block, spread over it.
        let count = if smoothed.abs() > FAST_US {
            FAST_FRAMES
        } else {
            1
        };
        let mut repeats = 0;
        let mut drops = 0;
        if smoothed > DEAD_BAND_US {
            repeats = count;
            smoothed -= count as f64 * US_PER_FRAME;
        } else if smoothed < -DEAD_BAND_US {
            drops = count;
            smoothed += count as f64 * US_PER_FRAME;
            self.stats.dropped_frames += count as u64;
        }
        self.smoothed = Some(smoothed);
        let spacing = frames / count.max(1);
        let mut written = 0;
        let mut align = true;
        // A chunk covers the cursor when the nearest frame index is inside
        // it: timestamps are whole µs, frame boundaries fall on fractions.
        let half = US_PER_FRAME / 2.0;
        while written < frames {
            let at_correction = spacing > 0 && written % spacing == 0;
            if drops > 0 && at_correction {
                offset += US_PER_FRAME;
                drops -= 1;
            }
            let cursor = target + offset;
            while self.queue.front().is_some_and(|c| c.end() - half <= cursor) {
                let expired = self.queue.pop_front().expect("front checked");
                if !self.started {
                    self.startup_skipped_frames += expired.frames.len() as u64;
                }
            }
            let frame = match self.queue.front() {
                Some(c) if c.timestamp as f64 - half <= cursor => {
                    let index = ((cursor - c.timestamp as f64) / US_PER_FRAME + 0.5).floor();
                    let index = (index.max(0.0) as usize).min(c.frames.len() - 1);
                    if align {
                        // Start on the chosen sample's centre. Otherwise
                        // rounding near a half-frame can alternate between
                        // neighbouring samples even on a perfect clock.
                        offset = c.timestamp.saturating_sub(play_at) as f64
                            + index as f64 * US_PER_FRAME;
                        align = false;
                    }
                    self.stats.audio_frames += 1;
                    if !self.started {
                        self.startup_skipped_frames += index as u64;
                        self.started = true;
                        first = Some((written, c.timestamp, index));
                    }
                    if self.starved {
                        self.refill_at = Some(written);
                        self.starved = false;
                    }
                    c.frames[index]
                }
                front => {
                    // Nothing buffered at all once audio has played: an
                    // underrun, counted once per gap.
                    if front.is_none() && self.started && !self.starved {
                        self.starved = true;
                        self.dry_at = Some(written);
                        self.stats.underruns += 1;
                    }
                    self.stats.silent_frames += 1;
                    align = true;
                    [0, 0]
                }
            };
            out.extend_from_slice(&frame[0].to_le_bytes());
            out.extend_from_slice(&frame[1].to_le_bytes());
            written += 1;
            if repeats > 0 && at_correction {
                repeats -= 1;
                self.stats.repeated_frames += 1;
            } else {
                offset += US_PER_FRAME;
            }
        }
        self.cursor = Some((play_at, offset));
        first
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S16: PcmFormat = PcmFormat {
        sample_rate: 48_000,
        channels: 2,
        bit_depth: 16,
    };
    const S24: PcmFormat = PcmFormat {
        sample_rate: 48_000,
        channels: 2,
        bit_depth: 24,
    };

    /// 16-bit stereo where frame n has left = n, right = -n.
    fn ramp(start: i16, frames: usize) -> Vec<u8> {
        (0..frames)
            .flat_map(|i| {
                let v = start + i as i16;
                [v.to_le_bytes(), (-v).to_le_bytes()].concat()
            })
            .collect()
    }

    fn lefts(bytes: &[u8]) -> Vec<i32> {
        bytes
            .chunks(8)
            .map(|f| i32::from_le_bytes([f[0], f[1], f[2], f[3]]) >> 16)
            .collect()
    }

    fn us(frames: f64) -> i64 {
        (frames * US_PER_FRAME).round() as i64
    }

    #[test]
    fn fractional_start_offsets_keep_samples_in_order_across_chunks() {
        let epoch = 1_798_400_000_000_000;
        // Six frames span exactly 125 µs. Sweep all whole-µs starting
        // phases, including positions almost halfway between samples.
        for phase in 0..125 {
            let mut p = Playout::default();
            for i in 0..8 {
                let first = i * 383;
                p.push(epoch + us(f64::from(first)), S16, &ramp(first + 1, 383));
            }
            let mut out = Vec::new();
            p.render(2048, epoch + phase, &mut out);
            let samples = lefts(&out);
            assert!(
                samples.windows(2).all(|w| w[1] == w[0] + 1),
                "phase {phase}"
            );
        }
    }

    #[test]
    fn unix_timestamps_do_not_accumulate_fractional_frame_error() {
        let epoch = 1_798_400_000_000_000;
        let mut p = Playout::default();
        let mut out = Vec::new();
        for i in 0..480 {
            let at = epoch + us(f64::from(i * 1024));
            let first = i * 1024;
            p.push_frames(at, (first..first + 1024).map(|k| [k + 1; 2]).collect());
            p.render(1024, at, &mut out);
        }
        assert_eq!(p.stats.dropped_frames, 0, "{:?}", p.stats);
        assert_eq!(p.stats.repeated_frames, 0);
        assert_eq!(p.stats.silent_frames, 0);
        assert_eq!(p.stats.underruns, 0);
    }

    #[test]
    fn converts_16_and_24_bit_to_full_scale() {
        assert_eq!(
            convert(S16, &[0x34, 0x12, 0xff, 0xff]),
            [[0x1234 << 16, -1 << 16]]
        );
        assert_eq!(
            convert(S24, &[0x56, 0x34, 0x12, 0x00, 0x00, 0x80]),
            [[0x1234_5600, i32::MIN]]
        );
    }

    #[test]
    fn plays_from_the_right_frame_with_silence_before() {
        let mut p = Playout::default();
        p.push(1_000_000, S16, &ramp(1, 100));
        let mut out = Vec::new();
        // First frame plays 10 frames before the chunk starts.
        p.render(20, 1_000_000 - us(10.0), &mut out);
        let l = lefts(&out);
        assert_eq!(&l[..10], &[0; 10]);
        assert_eq!(&l[10..], &(1..=10).collect::<Vec<i32>>()[..]);
        // The next block continues seamlessly.
        p.render(5, 1_000_000 + us(10.0), &mut out);
        assert_eq!(lefts(&out), [11, 12, 13, 14, 15]);
        assert_eq!(p.stats.snaps, 0);
    }

    #[test]
    fn joins_late_by_skipping_into_the_chunk() {
        let mut p = Playout::default();
        p.push(0, S16, &ramp(1, 100));
        let mut out = Vec::new();
        p.render(3, us(40.0), &mut out);
        assert_eq!(lefts(&out), [41, 42, 43]);
    }

    #[test]
    fn a_steady_offset_is_corrected_one_frame_at_a_time() {
        let mut p = Playout::default();
        p.push(0, S16, &ramp(1, 20_000));
        let mut out = Vec::new();
        p.render(10, 0, &mut out);
        // From now on the speaker plays 6 frames (125 µs) later in the
        // timeline than the cursor: the cursor must catch up by dropping.
        let mut at = 10.0;
        for _ in 0..40 {
            p.render(10, us(at + 6.0), &mut out);
            at += 10.0;
        }
        assert!(
            p.stats.dropped_frames >= 1 && p.stats.dropped_frames <= 6,
            "{:?}",
            p.stats
        );
        assert_eq!(p.stats.repeated_frames, 0);
    }

    #[test]
    fn measurement_noise_causes_no_corrections() {
        let mut p = Playout::default();
        p.push(0, S16, &ramp(1, 20_000));
        let mut out = Vec::new();
        // Start from an exact reading, so there is no bias to correct.
        p.render(10, 0, &mut out);
        let mut at = 10.0;
        for i in 0..200 {
            // ±150 µs of jitter around the true position.
            let noise = if i % 2 == 0 { 7.0 } else { -7.0 };
            p.render(10, us(at + noise), &mut out);
            at += 10.0;
        }
        assert_eq!(
            (p.stats.dropped_frames, p.stats.repeated_frames),
            (0, 0),
            "{:?}",
            p.stats
        );
    }

    #[test]
    fn a_steady_negative_offset_repeats_frames() {
        let mut p = Playout::default();
        p.push(0, S16, &ramp(1, 20_000));
        let mut out = Vec::new();
        p.render(10, us(10.0), &mut out);
        let mut at = 20.0;
        for _ in 0..40 {
            p.render(10, us(at - 16.0), &mut out);
            at += 10.0;
        }
        assert!(p.stats.repeated_frames >= 1, "{:?}", p.stats);
        assert_eq!(p.stats.dropped_frames, 0);
    }

    #[test]
    fn a_15_ms_error_settles_in_seconds_at_five_frames_per_block() {
        let mut p = Playout::default();
        for i in 0..10 {
            p.push(us(i as f64 * 30_000.0), S16, &ramp(0, 30_000));
        }
        let mut out = Vec::new();
        p.render(1024, 0, &mut out);
        // The output delay grew by 15 ms (720 frames): the timeline now
        // plays 720 frames further along than the cursor.
        let mut at = 1024.0;
        let mut blocks = 0;
        let mut last = p.stats.dropped_frames;
        while p.stats.dropped_frames < 700 {
            p.render(1024, us(at + 720.0), &mut out);
            at += 1024.0;
            blocks += 1;
            assert!(p.stats.dropped_frames - last <= 5, "at most 5 per block");
            last = p.stats.dropped_frames;
            assert!(blocks < 260, "{:?}", p.stats);
        }
        // About 200 blocks of 21 ms (4.3 s) once the average has caught up,
        // instead of 720 blocks (15 s) at one frame per block.
        assert!(blocks < 230, "{blocks} blocks");
        assert_eq!((p.stats.snaps, p.stats.underruns), (0, 0));
    }

    #[test]
    fn a_timed_clear_replaces_the_first_resent_frame_even_when_rounded_up() {
        let mut p = Playout::default();
        p.push(0, S16, &ramp(1, 20));
        // Two frames at 48 kHz are timestamped 42 µs.
        p.clear(Some(us(2.0)));
        p.push(us(2.0), S16, &ramp(101, 2));
        let mut out = Vec::new();
        p.render(4, 0, &mut out);
        assert_eq!(lefts(&out), [1, 2, 101, 102]);
    }

    #[test]
    fn a_timed_clear_trims_a_chunk_that_runs_past_the_cut() {
        let mut p = Playout::default();
        p.push(0, S16, &ramp(1, 20));
        // The cut falls 10 frames into the chunk; the resent audio follows.
        p.clear(Some(us(10.0)));
        p.push(us(10.0), S16, &ramp(101, 10));
        let mut out = Vec::new();
        p.render(20, 0, &mut out);
        let mut expected: Vec<i32> = (1..=10).collect();
        expected.extend(101..=110);
        assert_eq!(lefts(&out), expected);
    }

    #[test]
    fn large_errors_snap() {
        let mut p = Playout::default();
        p.push(0, S16, &ramp(1, 5000));
        let mut out = Vec::new();
        p.render(10, 0, &mut out);
        p.render(3, us(2000.0), &mut out);
        assert_eq!(lefts(&out), [2001, 2002, 2003]);
        assert_eq!(p.stats.snaps, 1);
    }

    #[test]
    fn chunks_are_ordered_late_ones_dropped_and_clears_honoured() {
        let mut p = Playout::default();
        p.push(us(10.0), S16, &ramp(11, 10));
        p.push(0, S16, &ramp(1, 10));
        let mut out = Vec::new();
        p.render(20, 0, &mut out);
        assert_eq!(lefts(&out), (1..=20).collect::<Vec<i32>>());
        p.push(0, S16, &ramp(1, 10)); // already played
        assert_eq!(p.stats.late_chunks, 1);

        p.push(us(20.0), S16, &ramp(21, 10));
        p.push(us(30.0), S16, &ramp(31, 10));
        p.clear(Some(us(30.0)));
        p.render(15, us(20.0), &mut out);
        assert_eq!(&lefts(&out)[..10], &(21..=30).collect::<Vec<i32>>()[..]);
        assert_eq!(&lefts(&out)[10..], &[0; 5]);

        p.push(us(100.0), S16, &ramp(1, 10));
        p.clear(None);
        assert_eq!(p.queued_frames(), 0);
    }

    #[test]
    fn a_dry_buffer_counts_one_underrun_per_gap() {
        let mut p = Playout::default();
        let mut out = Vec::new();
        // Silence before the first audio is a start, not an underrun.
        p.push(us(10.0), S16, &ramp(1, 10));
        p.render(30, 0, &mut out);
        assert_eq!(p.stats.underruns, 1, "ran dry after frame 20");
        assert_eq!((p.dry_at, p.refill_at), (Some(20), None));
        p.render(10, us(30.0), &mut out);
        assert_eq!((p.dry_at, p.refill_at), (None, None));
        assert_eq!(p.stats.underruns, 1, "still the same gap");
        p.push(us(40.0), S16, &ramp(1, 10));
        p.render(20, us(40.0), &mut out);
        assert_eq!(p.stats.underruns, 2);
        assert_eq!((p.dry_at, p.refill_at), (Some(10), Some(0)));
        p.reset();
        p.render(10, 0, &mut out);
        assert_eq!(p.stats.underruns, 2, "nothing played since the reset");
    }

    #[test]
    fn startup_counts_expired_chunks_and_the_partial_first_chunk() {
        let mut p = Playout::default();
        let mut out = vec![];
        // Two chunks are already in the queue when the output opens late.
        p.push(0, S16, &ramp(1, 480));
        p.push(10_000, S16, &ramp(1, 480));
        assert_eq!(p.render(480, 20_000, &mut out), None);
        // A third arrives behind the cursor. Only half the fourth can play.
        p.push(20_000, S16, &ramp(1, 240));
        p.push(25_000, S16, &ramp(1, 480));
        assert_eq!(p.render(120, 30_000, &mut out), Some((0, 25_000, 240)));
        assert_eq!(p.startup_skipped_frames, 2 * 480 + 240 + 240);
        p.push(0, S16, &ramp(1, 480));
        assert_eq!(
            p.startup_skipped_frames, 1440,
            "ignore late audio after onset"
        );
        p.clear(None);
        assert_eq!(p.startup_skipped_frames, 0);
        assert_eq!(p.stats.late_chunks, 2, "shared stats survive a clear");
    }

    #[test]
    fn discard_before_drops_what_already_played() {
        let mut p = Playout::default();
        p.push(0, S16, &ramp(1, 10));
        p.push(us(10.0), S16, &ramp(11, 10));
        p.discard_before(us(12.0));
        assert_eq!(p.queued_frames(), 10);
    }

    #[test]
    fn empty_chunks_are_not_queued() {
        let mut p = Playout::default();
        p.push(1_000_000, S16, &[]);
        assert_eq!(p.buffered_until(), None);
    }
}
