//! SBC RTP media on one AVDTP transport, A2DP §§4.3.3–4.3.4.
use super::{SbcConfig, SbcDecoder, SbcError};
use crate::playout::Playout;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaError {
    NotStreaming,
    Header,
    StreamChanged,
    Late,
    Fragment,
    Codec(SbcError),
    Aac,
}

struct Partial {
    remaining: u8,
    size: usize,
    timestamp: u32,
    deadline: i64,
    payload: Vec<u8>,
}

struct Run {
    decoder: SbcDecoder,
    timing: Timing,
}

pub(super) struct Timing {
    next_timestamp: u32,
    first_us: i64,
    samples: u64,
}

/// One sender between START and SUSPEND. The caller supplies the target
/// playout time for each arrival, used only to start or re-anchor a run.
pub struct SbcStream {
    config: SbcConfig,
    source: Option<([u8; 4], u8)>,
    next_seq: Option<u16>,
    partial: Option<Partial>,
    run: Option<Run>,
}

impl SbcStream {
    pub fn new(config: SbcConfig) -> Self {
        Self {
            config,
            source: None,
            next_seq: None,
            partial: None,
            run: None,
        }
    }

    /// Returns the number of complete SBC frames accepted. Zero means
    /// another fragment is needed. A late packet never replaces newer audio.
    pub fn push(
        &mut self,
        packet: &[u8],
        deadline: i64,
        output: &mut Playout,
    ) -> Result<usize, MediaError> {
        // Fixed RTP header, dynamic payload type, no extension or marker.
        let [
            0x80,
            pt @ 96..=127,
            a,
            b,
            c,
            d,
            e,
            f,
            g,
            h,
            i,
            j,
            header,
            body @ ..,
        ] = packet
        else {
            return Err(MediaError::Header);
        };
        let source = ([*g, *h, *i, *j], *pt);
        let seq = u16::from_be_bytes([*a, *b]);
        let ts = u32::from_be_bytes([*c, *d, *e, *f]);
        if self.source.is_some_and(|s| s != source) {
            return Err(MediaError::StreamChanged);
        }
        let skipped = seq.wrapping_sub(self.next_seq.unwrap_or(seq));
        if skipped >= 0x8000 {
            return Err(MediaError::Late);
        }
        let count = header & 15;
        if count == 0 || body.is_empty() || header & 0x10 != 0 {
            return Err(MediaError::Header);
        }
        // An SBC frame has at most 4 header, 8 scale, 1 join and
        // 512 sample bytes. Only retain one partial frame.
        let complete;
        let (payload, first_us) = if header & 0x80 == 0 {
            (&packet[12..], deadline)
        } else {
            let start = header & 0x40 != 0;
            let last = header & 0x20 != 0;
            if last != (count == 1) || (start && last) {
                return Err(MediaError::Fragment);
            }
            let mut part = if start {
                Partial {
                    remaining: count,
                    size: body.len(),
                    timestamp: ts,
                    deadline,
                    payload: vec![1],
                }
            } else {
                let p = self.partial.take().ok_or(MediaError::Fragment)?;
                if skipped != 0
                    || p.timestamp != ts
                    || p.remaining != count
                    || body.len() > p.size
                    || (!last && body.len() != p.size)
                {
                    return Err(MediaError::Fragment);
                }
                p
            };
            if part.payload.len() + body.len() > 526 {
                return Err(MediaError::Fragment);
            }
            part.payload.extend_from_slice(body);
            part.remaining -= 1;
            if !last {
                self.partial = Some(part);
                self.source = Some(source);
                self.next_seq = Some(seq.wrapping_add(1));
                return Ok(0);
            }
            complete = part;
            (complete.payload.as_slice(), complete.deadline)
        };
        let frames = SbcDecoder::validate(self.config, payload).map_err(MediaError::Codec)?;
        let n = frames.len();
        let samples = (n * self.config.samples_per_channel()) as u32;
        let rate = self.config.sample_rate();
        let next = Timing::plan(
            self.run.as_ref().map(|r| &r.timing),
            ts,
            rate,
            first_us,
            deadline,
            output,
        )?;
        if let Some((start, reset)) = next {
            if reset {
                output.reset();
            } else if let Some(previous) = self.run.take() {
                previous.decoder.finish(output);
            }
            self.run = Some(Run {
                decoder: SbcDecoder::new(self.config, start),
                timing: Timing::new(start),
            });
        }
        let run = self.run.as_mut().unwrap();
        run.decoder.decode(frames, output);
        run.timing.advance(ts, samples);
        self.source = Some(source);
        self.next_seq = Some(seq.wrapping_add(1));
        self.partial = None;
        Ok(n)
    }

    pub fn finish(self, output: &mut Playout) {
        if let Some(run) = self.run {
            run.decoder.finish(output);
        }
    }
}

impl Timing {
    pub(super) fn new(first_us: i64) -> Self {
        Self {
            first_us,
            samples: 0,
            next_timestamp: 0,
        }
    }

    pub(super) fn advance(&mut self, ts: u32, samples: u32) {
        self.samples += u64::from(samples);
        self.next_timestamp = ts.wrapping_add(samples);
    }

    /// None continues the current timeline. A new run either flushes the
    /// previous converter at a short gap or discards stale queued audio.
    pub(super) fn plan(
        previous: Option<&Self>,
        ts: u32,
        rate: u32,
        first_us: i64,
        deadline: i64,
        output: &Playout,
    ) -> Result<Option<(i64, bool)>, MediaError> {
        let gap = previous.map_or(0, |run| ts.wrapping_sub(run.next_timestamp));
        if gap > i32::MAX as u32 {
            return Err(MediaError::Late);
        }
        // A sender may pause without SUSPEND or an RTP timestamp jump.
        // Once the renderer runs past the next packet, preserving that old
        // timeline would make every following packet late as well.
        let expected = previous.map_or(first_us, |run| {
            let elapsed = ((run.samples + u64::from(gap)) * 1_000_000 + u64::from(rate) / 2)
                / u64::from(rate);
            run.first_us.saturating_add(elapsed as i64)
        });
        // Allow one millisecond of scheduling jitter. Never move a packet
        // into the past if its first fragment arrived before the pause.
        let drained = output.buffered_until().is_none()
            && output.rendered_until().is_some_and(|cursor| {
                expected as f64 + 1_000.0 < cursor && deadline as f64 > cursor
            });
        let start = if drained { deadline } else { first_us };
        if drained || gap > rate / 4 || output.queued_frames() >= 48_000 {
            Ok(Some((start, true)))
        } else if gap != 0 || previous.is_none() {
            Ok(Some((expected, false)))
        } else {
            Ok(None)
        }
    }
}
