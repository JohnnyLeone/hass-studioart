//! Network timing of the Sendspin connection, and the timing parameters
//! derived from it.
//!
//! Every audio chunk carries `send_ahead`, the lead the server had when it
//! sent the chunk. Its arrival delay is `arrival - client_time(timestamp -
//! send_ahead)`: the one-way network delay plus queueing, as the spec's
//! "Measuring timing parameters" defines it. `min_buffer_ms` is sized from
//! the upper tail of that distribution plus the local pipeline (the ALSA
//! queue and one render block), and only changed after a shift persists.

use std::collections::VecDeque;

/// Samples older than this leave the windows.
pub const WINDOW_US: i64 = 60_000_000;
/// The policy waits for this much history before changing anything.
const SETTLE_US: i64 = 30_000_000;
const MIN_SAMPLES: usize = 200;
/// A higher proposal has to persist this long before it is reported.
const RAISE_AFTER_US: i64 = 5_000_000;
/// A lower proposal has to persist this long.
const LOWER_AFTER_US: i64 = 60_000_000;
/// Proposals within this share of the reported value change nothing.
const HYSTERESIS: f64 = 0.2;
/// Added on top of the tail of the delay distribution.
const MARGIN_US: i64 = 30_000;
pub const MAX_BUFFER_MS: i64 = 5000;

/// Timed samples over the last [`WINDOW_US`].
#[derive(Default)]
pub struct Window {
    samples: VecDeque<(i64, i64)>,
}

impl Window {
    pub fn push(&mut self, at: i64, value: i64) {
        self.samples.push_back((at, value));
        self.prune(at);
    }

    pub fn prune(&mut self, now: i64) {
        while self
            .samples
            .front()
            .is_some_and(|&(at, _)| now - at > WINDOW_US)
        {
            self.samples.pop_front();
        }
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Time covered by the samples.
    pub fn span(&self) -> i64 {
        match (self.samples.front(), self.samples.back()) {
            (Some(a), Some(b)) => b.0 - a.0,
            _ => 0,
        }
    }

    /// The `p`-th percentile (nearest rank), `p` in 0..=100.
    pub fn percentile(&self, p: u32) -> Option<i64> {
        if self.samples.is_empty() {
            return None;
        }
        let mut values: Vec<i64> = self.samples.iter().map(|&(_, v)| v).collect();
        values.sort_unstable();
        let rank = (u64::from(p.min(100)) * values.len() as u64).div_ceil(100);
        Some(values[(rank as usize).saturating_sub(1)])
    }

    pub fn min(&self) -> Option<i64> {
        self.samples.iter().map(|&(_, v)| v).min()
    }

    pub fn max(&self) -> Option<i64> {
        self.samples.iter().map(|&(_, v)| v).max()
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }
}

/// What the connection measured.
#[derive(Default)]
pub struct LinkStats {
    /// Arrival delay of audio chunks, µs.
    pub delay: Window,
    /// How long before its playback time each chunk arrived, µs (local).
    pub lead: Window,
    /// Round trip of the best `client/time` exchange of each burst, µs.
    pub round_trip: Window,
    pub chunks: u64,
    pub bytes: u64,
    /// Chunks whose `send_ahead` was saturated (no delay sample).
    pub unmeasured: u64,
    /// `(chunks, bytes, at)` at the previous summary, for rates.
    last: (u64, u64, i64),
}

/// One log line's worth of numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Summary {
    pub chunks_per_s: f64,
    pub kbit_per_s: f64,
    pub delay_p50_ms: f64,
    pub delay_p99_ms: f64,
    pub delay_max_ms: f64,
    pub lead_min_ms: f64,
    pub round_trip_p50_ms: f64,
    pub round_trip_max_ms: f64,
}

fn ms(us: Option<i64>) -> f64 {
    us.map_or(f64::NAN, |v| v as f64 / 1000.0)
}

impl LinkStats {
    /// An audio chunk arrived at local time `arrival`. `transmitted` and
    /// `play_at` are the server's transmit time and the chunk's timestamp,
    /// both already converted to local time; `transmitted` is None when
    /// `send_ahead` was saturated. Chunks outside steady state (the burst
    /// that fills the buffer after a start) give no delay sample: the spec
    /// notes they do not represent steady-state delay.
    pub fn chunk(
        &mut self,
        arrival: i64,
        transmitted: Option<i64>,
        play_at: i64,
        bytes: usize,
        steady: bool,
    ) {
        self.chunks += 1;
        self.bytes += bytes as u64;
        match transmitted {
            Some(t) if steady => self.delay.push(arrival, arrival - t),
            Some(_) => {}
            None => self.unmeasured += 1,
        }
        self.lead.push(arrival, play_at - arrival);
    }

    pub fn time_exchange(&mut self, at: i64, round_trip: i64) {
        self.round_trip.push(at, round_trip);
    }

    /// A new stream starts from empty: its burst is no steady state.
    pub fn stream_started(&mut self) {
        self.lead.clear();
    }

    pub fn summary(&mut self, now: i64) -> Summary {
        self.delay.prune(now);
        self.lead.prune(now);
        self.round_trip.prune(now);
        let (chunks, bytes, at) = self.last;
        let seconds = (now - at) as f64 / 1e6;
        let (chunks_per_s, kbit_per_s) = if at > 0 && seconds > 0.0 {
            (
                (self.chunks - chunks) as f64 / seconds,
                (self.bytes - bytes) as f64 * 8.0 / 1000.0 / seconds,
            )
        } else {
            (0.0, 0.0)
        };
        self.last = (self.chunks, self.bytes, now);
        Summary {
            chunks_per_s,
            kbit_per_s,
            delay_p50_ms: ms(self.delay.percentile(50)),
            delay_p99_ms: ms(self.delay.percentile(99)),
            delay_max_ms: ms(self.delay.max()),
            lead_min_ms: ms(self.lead.min()),
            round_trip_p50_ms: ms(self.round_trip.percentile(50)),
            round_trip_max_ms: ms(self.round_trip.max()),
        }
    }
}

/// Chooses the `min_buffer_ms` to report.
pub struct BufferPolicy {
    reported_ms: i64,
    floor_ms: i64,
    /// Local audio queued ahead of playback (ALSA queue plus one block).
    pipeline_us: i64,
    /// A proposal that differs from the reported value, and since when.
    pending: Option<(i64, i64)>,
}

impl BufferPolicy {
    pub fn new(initial_ms: i64, floor_ms: i64, pipeline_us: i64) -> Self {
        BufferPolicy {
            reported_ms: initial_ms.clamp(floor_ms, MAX_BUFFER_MS),
            floor_ms,
            pipeline_us,
            pending: None,
        }
    }

    pub fn reported_ms(&self) -> i64 {
        self.reported_ms
    }

    /// The buffer the delay distribution asks for, in whole 10 ms.
    pub fn propose(&self, delay: &Window) -> Option<i64> {
        let tail = delay.percentile(99)?.max(0);
        let us = self.pipeline_us + tail + MARGIN_US;
        Some(((us + 9_999) / 10_000 * 10).clamp(self.floor_ms, MAX_BUFFER_MS))
    }

    /// Re-evaluate; returns the new value when it changes.
    pub fn update(&mut self, now: i64, delay: &Window) -> Option<i64> {
        if delay.span() < SETTLE_US || delay.len() < MIN_SAMPLES {
            self.pending = None;
            return None;
        }
        let proposal = self.propose(delay)?;
        let reported = self.reported_ms as f64;
        let raise = proposal as f64 > reported * (1.0 + HYSTERESIS);
        let lower = (proposal as f64) < reported * (1.0 - HYSTERESIS);
        if !raise && !lower {
            self.pending = None;
            return None;
        }
        let since = match self.pending {
            // Same direction as before: keep the start, follow the value.
            Some((previous, since)) if (previous > self.reported_ms) == raise => since,
            _ => now,
        };
        self.pending = Some((proposal, since));
        let hold = if raise {
            RAISE_AFTER_US
        } else {
            LOWER_AFTER_US
        };
        if now - since < hold {
            return None;
        }
        self.pending = None;
        self.reported_ms = proposal;
        Some(proposal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 1_000_000;

    fn filled(delay_us: impl Fn(i64) -> i64, seconds: i64) -> Window {
        let mut w = Window::default();
        // 50 chunks per second.
        for i in 0..seconds * 50 {
            let at = i * S / 50;
            w.push(at, delay_us(i));
        }
        w
    }

    #[test]
    fn percentiles_use_the_nearest_rank() {
        let mut w = Window::default();
        for v in 1..=100 {
            w.push(v, v);
        }
        assert_eq!(w.percentile(50), Some(50));
        assert_eq!(w.percentile(99), Some(99));
        assert_eq!(w.percentile(100), Some(100));
        assert_eq!(w.percentile(0), Some(1));
        assert_eq!(Window::default().percentile(50), None);
    }

    #[test]
    fn old_samples_leave_the_window() {
        let mut w = Window::default();
        w.push(0, 900);
        w.push(30 * S, 1);
        assert_eq!(w.max(), Some(900));
        w.push(61 * S, 2);
        assert_eq!(w.max(), Some(2));
        assert_eq!(w.len(), 2);
    }

    #[test]
    fn link_stats_measure_delay_lead_and_rates() {
        let mut s = LinkStats::default();
        s.summary(1);
        for i in 0..100 {
            let arrival = 1 + i * 20_000;
            // Sent 3 ms before arrival, plays 500 ms after.
            s.chunk(
                arrival,
                Some(arrival - 3_000),
                arrival + 500_000,
                6_000,
                true,
            );
        }
        s.chunk(2_000_001, None, 2_400_001, 6_000, true);
        // A burst chunk counts, but gives no delay sample.
        s.chunk(2_000_001, Some(1_000_001), 2_400_001, 0, false);
        let sum = s.summary(2_000_001);
        assert_eq!((s.unmeasured, s.chunks, s.delay.len()), (1, 102, 100));
        assert_eq!(sum.delay_p99_ms, 3.0);
        assert_eq!(sum.lead_min_ms, 400.0);
        assert!((sum.chunks_per_s - 51.0).abs() < 0.01, "{sum:?}");
        assert!((sum.kbit_per_s - 2424.0).abs() < 0.1, "{sum:?}");
    }

    #[test]
    fn proposal_covers_pipeline_tail_and_margin() {
        let policy = BufferPolicy::new(300, 150, 110_000);
        // Quiet LAN: 2 ms, a few 40 ms spikes (under 1 %).
        let w = filled(|i| if i % 250 == 0 { 40_000 } else { 2_000 }, 40);
        // 110 + 2 + 30 = 142 -> floor 150.
        assert_eq!(policy.propose(&w), Some(150));
        // Wi-Fi with a 120 ms tail.
        let w = filled(|i| if i % 50 == 0 { 120_000 } else { 5_000 }, 40);
        assert_eq!(policy.propose(&w), Some(260));
    }

    #[test]
    fn nothing_changes_before_the_window_settles() {
        let mut policy = BufferPolicy::new(300, 150, 110_000);
        let w = filled(|_| 2_000, 10);
        assert_eq!(policy.update(10 * S, &w), None);
        assert_eq!(policy.reported_ms(), 300);
    }

    #[test]
    fn lowering_waits_a_minute_raising_five_seconds() {
        let mut policy = BufferPolicy::new(300, 150, 110_000);
        let quiet = filled(|_| 2_000, 40);
        let mut now = 40 * S;
        assert_eq!(policy.update(now, &quiet), None);
        now += 59 * S;
        assert_eq!(policy.update(now, &quiet), None);
        now += S;
        assert_eq!(policy.update(now, &quiet), Some(150));

        let noisy = filled(|i| if i % 50 == 0 { 400_000 } else { 5_000 }, 40);
        assert_eq!(policy.update(now, &noisy), None);
        now += 5 * S;
        assert_eq!(policy.update(now, &noisy), Some(540));
        assert_eq!(policy.reported_ms(), 540);
    }

    #[test]
    fn a_transient_does_not_change_the_report() {
        let mut policy = BufferPolicy::new(300, 150, 110_000);
        let noisy = filled(|i| if i % 50 == 0 { 400_000 } else { 5_000 }, 40);
        let calm = filled(|i| if i % 50 == 0 { 150_000 } else { 5_000 }, 40);
        assert_eq!(policy.update(40 * S, &noisy), None);
        // Back inside the hysteresis band before the hold ran out.
        assert_eq!(policy.update(43 * S, &calm), None);
        assert_eq!(policy.update(50 * S, &noisy), None);
        assert_eq!(policy.reported_ms(), 300);
    }
}
