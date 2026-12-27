//! Timed delivery checks (the `timed` feature, needs a shairplay with the
//! timed-frame API): where each frame lands against the sender's anchor, RTP
//! and sequence continuity, and the start time for scheduled playout.

use std::sync::{Arc, OnceLock};

use shairplay::{Anchor, AudioFrame, FlushRange, PtpClock};

use crate::log;

/// The library's local clock domain: Unix time in nanoseconds.
pub fn now_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}

/// Where a frame goes in the output.
pub struct Placement {
    /// Local time the frame should play, if an anchor and the clock are known.
    pub play_at_ns: Option<u64>,
    /// Output frames of silence to insert first (lost or skipped packets).
    pub fill_frames: usize,
    /// Drop the frame (already passed, or older than what was queued).
    pub drop: bool,
}

pub struct Timing {
    clock: Arc<OnceLock<PtpClock>>,
    out_rate: u32,
    channels: usize,
    anchor: Option<Anchor>,
    anchors: u64,
    /// RTP timestamp of the first queued frame since the last reset.
    base_rtp: Option<u32>,
    /// Output frames queued since `base_rtp` (audio plus filled silence).
    queued: i64,
    last_sequence: Option<u32>,
    // Per-second window.
    frames: u64,
    unanchored: u64,
    lead_min_ms: f64,
    lead_max_ms: f64,
    filled_frames: u64,
    dropped: u64,
    lost: u64,
    late: u64,
}

/// Position error (output frames) tolerated before filling or dropping: the
/// resampler's chunking moves samples between packets by up to this much.
const SLACK_FRAMES: i64 = 256;

impl Timing {
    pub fn new(clock: Arc<OnceLock<PtpClock>>, out_rate: u32, channels: usize) -> Timing {
        Timing {
            clock,
            out_rate,
            channels: channels.max(1),
            anchor: None,
            anchors: 0,
            base_rtp: None,
            queued: 0,
            last_sequence: None,
            frames: 0,
            unanchored: 0,
            lead_min_ms: f64::MAX,
            lead_max_ms: f64::MIN,
            filled_frames: 0,
            dropped: 0,
            lost: 0,
            late: 0,
        }
    }

    pub fn frame(&mut self, frame: &AudioFrame<'_>) -> Placement {
        self.frames += 1;
        let mut placement = Placement {
            play_at_ns: None,
            fill_frames: 0,
            drop: false,
        };

        if let (Some(last), Some(seq)) = (self.last_sequence, frame.sequence) {
            // Missing packets: 16-bit realtime or 24-bit buffered numbering.
            let modulus = if last <= 0xFFFF && seq <= 0xFFFF {
                0x1_0000
            } else {
                0x100_0000
            };
            let step = (seq + modulus - last) % modulus;
            if (2..=500).contains(&step) {
                self.lost += u64::from(step - 1);
            }
        }
        self.last_sequence = frame.sequence;

        // Place by RTP position: where this frame belongs in the output,
        // against how much has been queued so far.
        let rtp_rate = i64::from(self.anchor.map_or(44_100, |a| a.rtp_rate));
        let out_frames = (frame.samples.len() / self.channels) as i64;
        let base = *self.base_rtp.get_or_insert(frame.rtp);
        let expected =
            i64::from(frame.rtp.wrapping_sub(base) as i32) * i64::from(self.out_rate) / rtp_rate;
        let error = expected - self.queued;
        if error < -SLACK_FRAMES {
            // Duplicate or arrived after later audio was queued.
            self.dropped += 1;
            placement.drop = true;
            return placement;
        }
        if error > SLACK_FRAMES {
            placement.fill_frames = error as usize;
            self.filled_frames += error as u64;
            self.queued += error;
        }
        self.queued += out_frames;

        match (self.anchor, self.clock.get()) {
            (Some(anchor), Some(clock)) => {
                if let Some(local) = clock.local_time_for(anchor.master_time_of(frame.rtp)) {
                    let lead_ms = (local as i128 - now_ns() as i128) as f64 / 1e6;
                    self.lead_min_ms = self.lead_min_ms.min(lead_ms);
                    self.lead_max_ms = self.lead_max_ms.max(lead_ms);
                    if lead_ms < 0.0 {
                        self.late += 1;
                    }
                    placement.play_at_ns = Some(local);
                } else {
                    self.unanchored += 1;
                }
            }
            _ => self.unanchored += 1,
        }
        placement
    }

    pub fn anchor(&mut self, anchor: Option<Anchor>) {
        self.anchors += 1;
        match (self.anchor, anchor) {
            (_, None) => log!("anchor: none (paused or flushed)"),
            (Some(old), Some(new)) => {
                // How far the new anchor moves the old RTP -> time mapping.
                let shift_us = (new.master_ns as i128 - old.master_time_of(new.rtp) as i128) / 1000;
                if self.anchors <= 5 || shift_us.abs() > 1000 {
                    log!(
                        "anchor: rtp {} at master {} ns ({} Hz), mapping shift {:+} us",
                        new.rtp,
                        new.master_ns,
                        new.rtp_rate,
                        shift_us
                    );
                }
            }
            (None, Some(new)) => {
                let master_now = self.clock.get().and_then(PtpClock::master_time_now);
                log!(
                    "anchor: rtp {} at master {} ns ({} Hz); master clock now {:?} ns ({})",
                    new.rtp,
                    new.master_ns,
                    new.rtp_rate,
                    master_now,
                    match master_now {
                        Some(now) => format!(
                            "anchor time is {:+.3} s from now",
                            (new.master_ns as i128 - now as i128) as f64 / 1e9
                        ),
                        None => "no PTP lock yet".into(),
                    }
                );
            }
        }
        self.anchor = anchor;
    }

    pub fn flush(&mut self, range: &FlushRange) {
        log!("flush: {range:?}");
        self.reset();
    }

    /// Start placement afresh (after a flush or pause).
    pub fn reset(&mut self) {
        self.base_rtp = None;
        self.queued = 0;
        self.last_sequence = None;
    }

    pub fn report(&mut self) {
        if self.frames == 0 {
            return;
        }
        let lead = if self.lead_min_ms <= self.lead_max_ms {
            format!("lead {:.1}..{:.1} ms", self.lead_min_ms, self.lead_max_ms)
        } else {
            "no lead (unanchored)".into()
        };
        log!(
            "timing: {} frames, {lead}, late {}, unanchored {}, lost packets {}, silence filled {:.1} ms, dropped {}",
            self.frames,
            self.late,
            self.unanchored,
            self.lost,
            self.filled_frames as f64 * 1000.0 / f64::from(self.out_rate),
            self.dropped
        );
        self.frames = 0;
        self.unanchored = 0;
        self.lead_min_ms = f64::MAX;
        self.lead_max_ms = f64::MIN;
        self.filled_frames = 0;
        self.dropped = 0;
        self.lost = 0;
        self.late = 0;
    }
}
