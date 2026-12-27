//! Optional startup measurements. Only the start ID uses wall time, for
//! comparison with USB. All durations use the player's monotonic clock.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use super::clock::TimeFilter;
use super::playout::{Playout, RATE};
use super::runtime::now_us;

pub fn unix_us() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as i64
}

pub(super) struct Startup {
    id: i64,
    start: i64,
    log: fn(&str),
    first_ts: Option<i64>,
    wrote: bool,
    pcm: bool,
    pub onset_done: bool,
    chunks: u64,
    last_chunk: i64,
    gaps: u64,
}

impl Startup {
    pub fn new(start: i64, mode: &str, log: fn(&str)) -> Self {
        let now = now_us();
        let trace = Self {
            id: unix_us() - (now - start),
            start,
            log,
            first_ts: None,
            wrote: false,
            pcm: false,
            onset_done: false,
            chunks: 0,
            last_chunk: 0,
            gaps: 0,
        };
        trace.emit(start, format_args!("begin mode={mode}"));
        trace.emit(now, format_args!("dispatch"));
        trace
    }

    fn emit(&self, at: i64, event: fmt::Arguments<'_>) {
        (self.log)(&format!(
            "startup id={} us={} {event}",
            self.id,
            at - self.start
        ));
    }

    pub fn mark(&self, event: &str) {
        self.emit(now_us(), format_args!("{event}"));
    }

    pub fn chunk(&mut self, received: i64, timestamp: i64, filter: &TimeFilter, delay: i64) {
        self.first_ts = Some(timestamp);
        if filter.count == 0 {
            self.emit(received, format_args!("chunk synced=0"));
            return;
        }
        let due = filter.compute_client_time(timestamp.saturating_sub(delay));
        self.emit(
            received,
            format_args!(
                "chunk synced=1 due_us={} lead_us={} clock_error_us={:.0} output_delay_us={delay}",
                due - self.start,
                due - received,
                filter.error_us()
            ),
        );
    }

    pub fn received_chunk(&mut self, received: i64) -> bool {
        self.chunks += 1;
        self.last_chunk = received - self.start;
        self.chunks == 1
    }

    /// Keep tracing after onset without scanning the audio again. Record
    /// the first empty frame, and the next source frame if one arrives.
    pub fn buffer(&mut self, playout: &Playout, block_at: i64) {
        let output =
            |index: usize| block_at - self.start + (index as f64 * 1e6 / RATE).round() as i64;
        if let Some(i) = playout.refill_at {
            self.emit(
                now_us(),
                format_args!(
                    "refill{} out_us={} chunks={}",
                    self.gaps,
                    output(i),
                    self.chunks
                ),
            );
        }
        if let Some(i) = playout.dry_at {
            self.gaps += 1;
            self.emit(
                now_us(),
                format_args!(
                    "dry{} out_us={} chunks={} last_chunk_us={}",
                    self.gaps,
                    output(i),
                    self.chunks,
                    self.last_chunk
                ),
            );
        }
    }

    pub fn end(&self, received: Option<i64>) {
        self.emit(
            received.unwrap_or_else(now_us),
            format_args!(
                "ended chunks={} last_chunk_us={} gaps={}",
                self.chunks, self.last_chunk, self.gaps
            ),
        );
    }

    /// The output timestamp is an estimate based on ALSA's queued frames
    /// before the write. It cannot tell whether the amplifier was muted.
    pub fn written(
        &mut self,
        first: Option<(usize, i64, usize)>,
        block_at: i64,
        queued: i64,
        data: &[u8],
        accepted: usize,
    ) -> bool {
        let now = now_us();
        if accepted != data.len() {
            self.emit(
                now,
                format_args!("incomplete accepted={accepted} expected={}", data.len()),
            );
            return true;
        }
        if !self.wrote {
            self.emit(now, format_args!("write queued_frames={queued}"));
            self.wrote = true;
        }
        let output =
            |index: usize| block_at - self.start + (index as f64 * 1e6 / RATE).round() as i64;
        if let Some((offset, timestamp, index)) = first {
            let origin = self.first_ts.unwrap_or(timestamp);
            let skipped = ((timestamp - origin) as f64 * RATE / 1e6).round() as i64 + index as i64;
            self.emit(
                now,
                format_args!(
                    "pcm out_us={} skipped_frames={skipped} queued_frames={queued}",
                    output(offset)
                ),
            );
            self.pcm = true;
        }
        if self.pcm
            && let Some(i) = data.as_chunks::<8>().0.iter().position(|f| *f != [0; 8])
        {
            self.emit(now, format_args!("signal out_us={}", output(i)));
            return true;
        }
        if now - self.start >= 10_000_000 {
            self.mark("timeout");
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sendspin::playout::Playout;
    use crate::sendspin::session::PcmFormat;
    use std::cell::RefCell;

    thread_local! {
        static LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }
    fn log(line: &str) {
        LOG.with_borrow_mut(|lines| lines.push(line.to_owned()));
    }
    fn lines() -> String {
        LOG.take().join("\n")
    }

    const PCM: PcmFormat = PcmFormat {
        sample_rate: 48000,
        bit_depth: 16,
        channels: 2,
    };

    #[test]
    fn a_drain_and_a_refill_have_distinct_output_times() {
        let start = now_us();
        let mut t = Startup::new(start, "idle", log);
        let mut p = Playout::default();
        let mut out = vec![];
        assert!(t.received_chunk(start + 1));
        p.push(0, PCM, &[1; 192]);
        p.render(96, 0, &mut out);
        t.buffer(&p, start);
        assert!(!t.received_chunk(start + 500));
        p.push(2000, PCM, &[1; 192]);
        p.render(96, 2000, &mut out);
        t.buffer(&p, start + 2000);
        t.end(Some(start + 4000));
        let log = lines();
        assert!(log.contains("dry1 out_us=1000 chunks=1 last_chunk_us=1"));
        assert!(log.contains("refill1 out_us=2000 chunks=2"));
        assert!(log.contains("dry2 out_us=3000 chunks=2"));
        assert!(log.contains("us=4000 ended chunks=2 last_chunk_us=500 gaps=2"));
    }

    #[test]
    fn distinguishes_preroll_encoded_silence_and_first_signal() {
        let start = now_us();
        let mut t = Startup::new(start, "idle", log);
        let mut p = Playout::default();
        let mut out = vec![];
        let first = p.render(1024, 0, &mut out);
        assert!(first.is_none());
        assert!(!t.written(first, start, 0, &out, out.len()));
        t.chunk(start, 25_000, &TimeFilter::default(), 0);
        let mut data = vec![0; 4800];
        data[4 * 48] = 1;
        p.push(25_000, PCM, &data);
        let first = p.render(1024, 21_333, &mut out);
        assert_eq!(first, Some((176, 25_000, 0)));
        assert!(t.written(first, start + 21_333, 1024, &out, out.len()));
        let log = lines();
        assert!(log.contains("pcm out_us=25000 skipped_frames=0"));
        assert!(log.contains("signal out_us=26000"));
        assert!(p.render(1024, 42_667, &mut out).is_none());
    }

    #[test]
    fn counts_partial_and_whole_missing_first_chunks() {
        for late in [0, 10_000, 20_000, 26_000] {
            let at = now_us();
            let mut t = Startup::new(at, "idle", log);
            let mut p = Playout::default();
            let mut out = vec![];
            p.render(1024, late - 21_333, &mut out);
            t.chunk(at, 0, &TimeFilter::default(), 0);
            p.push(0, PCM, &[1; 4800]);
            p.push(25_000, PCM, &[1; 4800]);
            let first = p.render(1024, late, &mut out);
            assert!(t.written(first, at + late, 0, &out, out.len()));
            assert!(lines().contains(&format!("skipped_frames={} ", late * 48 / 1000)));
        }
    }

    #[test]
    fn a_partial_write_does_not_claim_success() {
        let start = now_us();
        let mut t = Startup::new(start, "resume", log);
        assert!(t.written(Some((0, 0, 0)), start, 0, &[1; 16], 8));
        let log = lines();
        assert!(log.contains("incomplete accepted=8 expected=16"));
        assert!(!log.contains("signal"));
    }
}
