//! Streaming 44.1 → 48 kHz. The exact ratio is 160/147, so integer
//! phase and a small shared table suffice. No AirPlay runtime required.

use super::decoder::full_scale;
use std::f64::consts::PI;
use std::sync::OnceLock;

const TAPS: usize = 96;
const PHASES: usize = 160;
type Kernel = [f32; TAPS];

fn kernels() -> &'static [Kernel] {
    static TABLE: OnceLock<Vec<Kernel>> = OnceLock::new();
    TABLE.get_or_init(|| {
        (0..PHASES)
            .map(|phase| {
                let fraction = phase as f64 / PHASES as f64;
                // Blackman-windowed sinc, normalised for unity DC gain per phase.
                let row: [f64; TAPS] = std::array::from_fn(|i| {
                    let x = PI * (i as f64 - (TAPS / 2 - 1) as f64 - fraction);
                    let angle = x / (TAPS / 2) as f64;
                    let window = 0.42 + 0.5 * angle.cos() + 0.08 * (2.0 * angle).cos();
                    if x == 0.0 {
                        0.95
                    } else {
                        window * (0.95 * x).sin() / x
                    }
                });
                let gain: f64 = row.iter().sum();
                row.map(|c| (c / gain) as f32)
            })
            .collect()
    })
}

pub(super) struct Upsampler {
    table: &'static [Kernel],
    input: Vec<[f32; 2]>,
    phase: usize,
}

impl Upsampler {
    pub fn new() -> Self {
        Self {
            table: kernels(),
            input: vec![[0.0; 2]; TAPS / 2 - 1],
            phase: 0,
        }
    }

    pub fn process(&mut self, pcm: &[[f32; 2]], end: bool) -> Vec<[i32; 2]> {
        self.input.extend_from_slice(pcm);
        if end {
            self.input.extend([[0.0; 2]; TAPS / 2]);
        }
        let mut output =
            Vec::with_capacity((self.input.len().saturating_sub(TAPS - 1) * PHASES).div_ceil(147));
        let mut pos = 0;
        while pos + TAPS <= self.input.len() {
            let mut pair = [0.0; 2];
            for (s, c) in self.input[pos..pos + TAPS]
                .iter()
                .zip(&self.table[self.phase])
            {
                pair[0] += s[0] * c;
                pair[1] += s[1] * c;
            }
            output.push(full_scale(pair));
            self.phase += 147;
            pos += self.phase / PHASES;
            self.phase %= PHASES;
        }
        self.input.drain(..pos);
        output
    }
}

#[test]
fn preserves_pitch_gain_and_channel_order_across_all_phases() {
    let tones = |t: f64| [1000.0, 19000.0].map(|hz| (10000.0 * (2.0 * PI * hz * t).sin()) as f32);
    let input: Vec<_> = (0..1470).map(|i| tones(i as f64 / 44100.0)).collect();
    let mut converter = Upsampler::new();
    let mut output = converter.process(&input[..32], false);
    assert!(output.is_empty());
    output.extend(converter.process(&input[32..], true));
    assert_eq!(output.len(), 1600);
    // Exclude the zero-padded boundaries.
    for (i, pair) in output.iter().enumerate().take(1540).skip(60) {
        for (&actual, expected) in pair.iter().zip(tones(i as f64 / 48000.0)) {
            assert!((actual as f32 / 65536.0 - expected).abs() < 3.0);
        }
    }
}
