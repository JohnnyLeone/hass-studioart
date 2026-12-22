//! Quiet test tone, as ssclient's `tone` mode plays it: a sine at −30 dBFS
//! with 50 ms fades, interleaved stereo `S32_LE` at 48 kHz.

use std::f64::consts::PI;

use crate::player::Format;

pub struct Tone {
    frequency: f64,
    amplitude: f64,
    rate: f64,
    fade: u64,
    total: u64,
    n: u64,
}

impl Tone {
    pub fn new(frequency: f64, dbfs: f64, seconds: f64, format: Format) -> Tone {
        let rate = f64::from(format.rate);
        Tone {
            frequency,
            amplitude: f64::from(i32::MAX) * 10f64.powf(dbfs / 20.0),
            rate,
            fade: (rate * 0.05) as u64,
            total: (seconds * rate) as u64,
            n: 0,
        }
    }

    /// Frames left to generate.
    pub fn remaining(&self) -> u64 {
        self.total - self.n
    }

    /// Fill `out` with up to `frames` stereo frames. Returns the frames
    /// written, 0 at the end.
    pub fn fill(&mut self, out: &mut Vec<u8>, frames: usize) -> usize {
        out.clear();
        let count = frames.min(self.remaining() as usize);
        for _ in 0..count {
            let n = self.n;
            let gain = (n.min(self.total - n) as f64 / self.fade as f64).min(1.0);
            let value =
                (self.amplitude * gain * (2.0 * PI * self.frequency * n as f64 / self.rate).sin())
                    as i32;
            out.extend_from_slice(&value.to_le_bytes());
            out.extend_from_slice(&value.to_le_bytes());
            self.n += 1;
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(bytes: &[u8]) -> Vec<i32> {
        bytes
            .chunks(4)
            .map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }

    #[test]
    fn tone_fades_in_and_out_and_stays_at_minus_30_dbfs() {
        let mut tone = Tone::new(440.0, -30.0, 1.0, Format::LS9);
        let mut buf = Vec::new();
        let mut all = Vec::new();
        while tone.fill(&mut buf, 1024) > 0 {
            all.extend(samples(&buf));
        }
        assert_eq!(all.len(), 48_000 * 2);
        assert_eq!((all[0], all[1]), (0, 0));
        assert!(all.chunks(2).all(|f| f[0] == f[1]));
        let peak = all.iter().map(|v| v.unsigned_abs()).max().unwrap();
        let limit = (f64::from(i32::MAX) * 10f64.powf(-30.0 / 20.0)) as u32;
        assert!(peak <= limit && peak > limit / 100 * 99);
        let tail = all[all.len() - 2].unsigned_abs();
        assert!(tail < limit / 1000);
    }
}
