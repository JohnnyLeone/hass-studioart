//! Sendspin's time filter: a 2-D Kalman filter over clock offset and drift,
//! as specified in messaging.md "Time filter" (Sendspin 1.0.0-rc2). All
//! times in microseconds.

/// Parameters from the spec's table.
const PROCESS_STD_DEV: f64 = 0.0;
const DRIFT_PROCESS_STD_DEV: f64 = 1e-11;
const FORGET_FACTOR: f64 = 2.0;
const ADAPTIVE_CUTOFF: f64 = 3.0;
const MIN_SAMPLES: u32 = 100;
const DRIFT_SIGNIFICANCE_THRESHOLD: f64 = 2.0;
const MAX_ERROR_SCALE: f64 = 0.5;

/// One `client/time` → `server/time` exchange.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exchange {
    /// T1, `client_transmitted`.
    pub client_transmitted: i64,
    /// T2, `server_received`.
    pub server_received: i64,
    /// T3, `server_transmitted`.
    pub server_transmitted: i64,
    /// T4, the client's receive time.
    pub client_received: i64,
}

impl Exchange {
    /// Offset this exchange observed (server minus client).
    pub fn measurement(&self) -> i64 {
        ((self.server_received - self.client_transmitted)
            + (self.server_transmitted - self.client_received))
            / 2
    }

    /// Half the round trip: worst-case error of the measurement.
    pub fn max_error(&self) -> i64 {
        ((self.client_received - self.client_transmitted)
            - (self.server_transmitted - self.server_received))
            / 2
    }
}

#[derive(Clone, Debug)]
pub struct TimeFilter {
    pub offset: f64,
    pub drift: f64,
    p_oo: f64,
    p_od: f64,
    p_dd: f64,
    pub last_update: i64,
    pub count: u32,
    pub use_drift: bool,
}

impl Default for TimeFilter {
    fn default() -> Self {
        TimeFilter {
            offset: 0.0,
            drift: 0.0,
            p_oo: f64::INFINITY,
            p_od: 0.0,
            p_dd: 0.0,
            last_update: 0,
            count: 0,
            use_drift: false,
        }
    }
}

/// `round` as the spec defines it: halves away from zero.
fn round(x: f64) -> i64 {
    x.round() as i64
}

impl TimeFilter {
    /// Feed one measurement (the spec's update steps 1-8).
    pub fn update(&mut self, e: Exchange) {
        let measurement = e.measurement() as f64;
        let max_error = e.max_error();
        let time_added = e.client_received;
        if time_added <= self.last_update || max_error <= 0 {
            return;
        }
        let dt = (time_added - self.last_update) as f64;
        self.last_update = time_added;
        let r = (MAX_ERROR_SCALE * max_error as f64).powi(2);
        if self.count == 0 {
            self.offset = measurement;
            self.p_oo = r;
            self.drift = 0.0;
            self.count = 1;
            return;
        }
        if self.count == 1 {
            self.drift = (measurement - self.offset) / dt;
            self.p_dd = (self.p_oo + r) / (dt * dt);
            self.offset = measurement;
            self.p_oo = r;
            self.count = 2;
            return;
        }
        let offset_p = self.offset + self.drift * dt;
        let mut p_oo_p = self.p_oo
            + 2.0 * self.p_od * dt
            + self.p_dd * dt * dt
            + PROCESS_STD_DEV * PROCESS_STD_DEV * dt;
        let mut p_od_p = self.p_od + self.p_dd * dt;
        let mut p_dd_p = self.p_dd + DRIFT_PROCESS_STD_DEV * DRIFT_PROCESS_STD_DEV * dt;
        let y = measurement - offset_p;
        if self.count < MIN_SAMPLES {
            self.count += 1;
        } else if y.abs() > ADAPTIVE_CUTOFF * max_error as f64 {
            let f = FORGET_FACTOR * FORGET_FACTOR;
            p_oo_p *= f;
            p_od_p *= f;
            p_dd_p *= f;
        }
        let s = p_oo_p + r;
        let k_o = p_oo_p / s;
        let k_d = p_od_p / s;
        self.offset = offset_p + k_o * y;
        self.drift += k_d * y;
        self.p_oo = p_oo_p - k_o * p_oo_p;
        self.p_od = p_od_p - k_d * p_oo_p;
        self.p_dd = p_dd_p - k_d * p_od_p;
        self.use_drift = self.drift * self.drift
            > DRIFT_SIGNIFICANCE_THRESHOLD * DRIFT_SIGNIFICANCE_THRESHOLD * self.p_dd;
    }

    fn d(&self) -> f64 {
        if self.use_drift {
            self.drift
        } else {
            0.0
        }
    }

    pub fn compute_server_time(&self, t_client: i64) -> i64 {
        t_client + round(self.offset + self.d() * (t_client - self.last_update) as f64)
    }

    pub fn compute_client_time(&self, t_server: i64) -> i64 {
        let d = self.d();
        round((t_server as f64 - self.offset + d * self.last_update as f64) / (1.0 + d))
    }

    /// Standard deviation of the offset estimate.
    pub fn error_us(&self) -> f64 {
        self.p_oo.sqrt()
    }
}

/// A burst of `client/time` exchanges: valid with at least 8 replies and no
/// timeout. Only the best (lowest positive `max_error`) feeds the filter.
#[derive(Debug, Default)]
pub struct Burst {
    best: Option<Exchange>,
    replies: usize,
    timed_out: bool,
}

pub const BURST_SIZE: usize = 8;

impl Burst {
    pub fn add(&mut self, e: Exchange) {
        self.replies += 1;
        if e.max_error() > 0 && self.best.is_none_or(|b| e.max_error() < b.max_error()) {
            self.best = Some(e);
        }
    }

    pub fn time_out(&mut self) {
        self.timed_out = true;
    }

    pub fn done(&self) -> bool {
        self.timed_out || self.replies >= BURST_SIZE
    }

    /// The exchange to feed, if the burst is valid.
    pub fn result(&self) -> Option<Exchange> {
        if self.timed_out || self.replies < BURST_SIZE {
            None
        } else {
            self.best
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An exchange at client time `t1` against a server clock running at
    /// `offset + drift * t`, with a symmetric one-way delay.
    fn exchange(t1: i64, offset: f64, drift: f64, delay: i64) -> Exchange {
        let server = |t: i64| t + (offset + drift * t as f64).round() as i64;
        Exchange {
            client_transmitted: t1,
            server_received: server(t1 + delay),
            server_transmitted: server(t1 + delay + 50),
            client_received: t1 + 2 * delay + 50,
        }
    }

    #[test]
    fn measurement_and_error_use_integer_division() {
        let e = Exchange {
            client_transmitted: 0,
            server_received: 1003,
            server_transmitted: 1004,
            client_received: 10,
        };
        assert_eq!(e.measurement(), (1003 + (1004 - 10)) / 2);
        assert_eq!(e.max_error(), (10 - 1) / 2);
    }

    #[test]
    fn first_two_samples_initialise_offset_and_drift() {
        let mut f = TimeFilter::default();
        f.update(exchange(1_000_000, 5_000_000.0, 0.0, 500));
        assert_eq!((f.count, f.offset.round() as i64), (1, 5_000_000));
        f.update(exchange(2_000_000, 5_000_000.0, 0.0, 500));
        assert_eq!(f.count, 2);
        assert!(f.drift.abs() < 1e-6);
    }

    #[test]
    fn stale_or_errorless_measurements_are_discarded() {
        let mut f = TimeFilter::default();
        f.update(exchange(1_000_000, 0.0, 0.0, 500));
        let before = f.count;
        f.update(exchange(500_000, 0.0, 0.0, 500)); // earlier receive time
        let mut zero = exchange(3_000_000, 0.0, 0.0, 0);
        zero.client_received = zero.client_transmitted + 50; // max_error 0
        f.update(zero);
        assert_eq!(f.count, before);
    }

    #[test]
    fn tracks_offset_and_drift_and_converts_both_ways() {
        let offset = 123_456_789.0;
        let drift = 20e-6; // 20 ppm
        let mut f = TimeFilter::default();
        for i in 1..=300 {
            let t = i * 1_000_000;
            // Alternate delays to add noise within max_error.
            f.update(exchange(t, offset, drift, 400 + (i % 5) * 60));
        }
        let t = 300_000_000;
        let expected = t + (offset + drift * t as f64) as i64;
        let server = f.compute_server_time(t);
        assert!((server - expected).abs() < 200, "{server} vs {expected}");
        assert!(f.use_drift);
        assert!((f.drift - drift).abs() < 2e-6, "{}", f.drift);
        let back = f.compute_client_time(server);
        assert!((back - t).abs() <= 1);
    }

    #[test]
    fn bursts_need_eight_replies_and_keep_the_best() {
        let mut b = Burst::default();
        for delay in [900, 300, 700, 500, 800, 600, 400] {
            b.add(exchange(1_000, 0.0, 0.0, delay));
        }
        assert!(!b.done() && b.result().is_none());
        b.add(exchange(1_000, 0.0, 0.0, 1000));
        assert!(b.done());
        assert_eq!(
            b.result().unwrap().max_error(),
            exchange(0, 0.0, 0.0, 300).max_error()
        );
        let mut t = Burst::default();
        t.add(exchange(1_000, 0.0, 0.0, 100));
        t.time_out();
        assert!(t.done() && t.result().is_none());
    }
}
