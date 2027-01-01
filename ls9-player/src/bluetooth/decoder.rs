//! SBC decoding, Bluetooth A2DP 1.4.1 Appendix B.6.

use super::{SbcConfig, SbcError, rate::Upsampler, synthesis::Synthesis};
use crate::playout::Playout;

/// One contiguous stream. Create a fresh decoder after a discontinuity.
/// The transport supplies the first output deadline in Playout microseconds.
pub struct SbcDecoder {
    config: SbcConfig,
    synthesis: Synthesis,
    pcm: PcmQueue,
}

/// Shared conversion from stereo samples in signed 16-bit units to LS9 PCM.
pub(super) struct PcmQueue {
    upsampler: Option<Upsampler>,
    first_us: i64,
    emitted: u64,
}

impl SbcDecoder {
    pub fn new(config: SbcConfig, first_us: i64) -> Self {
        Self {
            config,
            synthesis: Synthesis::new(config.subbands()),
            pcm: PcmQueue::new(config.sample_rate(), first_us),
        }
    }

    /// One SBC media payload after RTP removal. Check the entire packet
    /// before advancing either filter or queueing any samples.
    pub fn push(&mut self, payload: &[u8], output: &mut Playout) -> Result<(), SbcError> {
        self.decode(Self::validate(self.config, payload)?, output);
        Ok(())
    }

    pub(super) fn validate(config: SbcConfig, payload: &[u8]) -> Result<Vec<&[u8]>, SbcError> {
        let frames = config.frames(payload)?;
        let bands = config.subbands();
        let joint = config.header & 12 == 12;
        let protected = bands * (4 * config.channels() + usize::from(joint));
        for frame in &frames {
            if crc(frame, protected) != frame[3] {
                return Err(SbcError::Crc);
            }
        }
        Ok(frames)
    }

    pub(super) fn decode(&mut self, frames: Vec<&[u8]>, output: &mut Playout) {
        let mut pcm = Vec::with_capacity(frames.len() * self.config.samples_per_channel());
        for frame in frames {
            decode_frame(self.config, frame, &mut self.synthesis, &mut pcm);
        }
        self.pcm.queue(&pcm, false, output);
    }

    /// Flush the rate converter's lookahead once at a clean stream end.
    pub fn finish(mut self, output: &mut Playout) {
        self.pcm.queue(&[], true, output);
    }
}

impl PcmQueue {
    pub(super) fn new(rate: u32, first_us: i64) -> Self {
        Self {
            upsampler: (rate == 44_100).then(Upsampler::new),
            first_us,
            emitted: 0,
        }
    }

    pub(super) fn queue(&mut self, pcm: &[[f32; 2]], end: bool, output: &mut Playout) {
        let frames = match &mut self.upsampler {
            Some(rate) => rate.process(pcm, end),
            None => pcm.iter().copied().map(full_scale).collect(),
        };
        if !frames.is_empty() {
            // Count output samples, not rounded packet durations.
            let offset = (self.emitted * 1_000_000 + 24_000) / 48_000;
            self.emitted += frames.len() as u64;
            output.push_frames(self.first_us.saturating_add(offset as i64), frames);
        }
    }
}

// Synthesis produces signed 16-bit PCM units. Preserve fractional bits
// until the saturating conversion into the player's stereo format.
pub(super) fn full_scale(pair: [f32; 2]) -> [i32; 2] {
    pair.map(|s| (s * 65536.0) as i32)
}

fn crc(frame: &[u8], protected: usize) -> u8 {
    let mut crc = 0x0fu8;
    for i in (8..24).chain(32..32 + protected) {
        let input = frame[i / 8] >> (7 - i % 8);
        let feedback = (crc >> 7) ^ (input & 1);
        crc = (crc << 1) ^ (feedback * 0x1d);
    }
    crc
}

struct Bits<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    // Frame length and the bitpool bound all reads, up to 16 bits each.
    fn take(&mut self, width: usize) -> u32 {
        let mut value = 0;
        let end = self.pos + width;
        while self.pos < end {
            let available = 8 - self.pos % 8;
            let n = available.min(end - self.pos);
            let byte = self.bytes[self.pos / 8] >> (available - n);
            value = (value << n) | (u32::from(byte) & ((1 << n) - 1));
            self.pos += n;
        }
        value
    }
}

// Find the lowest whole allocation slice that fits. Giving a silent
// band its first two bits costs two at once. Ties use band then channel.
fn allocate(need: &[i32], widths: &mut [usize], pool: usize) {
    let mut slice = *need.iter().max().unwrap();
    let mut remaining = pool;
    loop {
        let cost: usize = need
            .iter()
            .map(|&n| match n - slice {
                1 => 2,
                2..=15 => 1,
                _ => 0,
            })
            .sum();
        if cost > remaining || remaining == 0 {
            break;
        }
        remaining -= cost;
        slice -= 1;
    }
    for (&n, w) in need.iter().zip(widths.iter_mut()) {
        *w = match n - slice {
            2.. => (n - slice).min(16) as usize,
            _ => 0,
        };
        if remaining > 0 && (2..16).contains(w) {
            *w += 1;
            remaining -= 1;
        } else if remaining >= 2 && n == slice + 1 {
            *w = 2;
            remaining -= 2;
        }
    }
    for w in widths.iter_mut().filter(|w| **w < 16).take(remaining) {
        *w += 1;
    }
    debug_assert_eq!(widths.iter().sum::<usize>(), pool);
}

fn decode_frame(
    config: SbcConfig,
    frame: &[u8],
    synthesis: &mut Synthesis,
    pcm: &mut Vec<[f32; 2]>,
) {
    let bands = config.subbands();
    let channels = config.channels();
    let mode = (config.header >> 2) & 3;
    let offsets: &[i32] = if bands == 8 {
        &[-4, 0, 0, 0, 0, 0, 1, 2]
    } else {
        &[-2, 0, 0, 1]
    };
    let mut bits = Bits {
        bytes: &frame[4..],
        pos: 0,
    };
    let joint = if mode == 3 { bits.take(bands) & !1 } else { 0 };
    // Wire order is channel-major. Stereo shares one pool in band-major
    // order, while mono and dual-channel allocate independently.
    let index = |ch, band| {
        if mode < 2 {
            ch * bands + band
        } else {
            2 * band + ch
        }
    };
    let mut need = [0; 16];
    let mut scale = [0.0; 16];
    for ch in 0..channels {
        for (band, &offset) in offsets.iter().enumerate() {
            let i = index(ch, band);
            let exponent = bits.take(4) as i32;
            scale[i] = (2u32 << exponent) as f32;
            need[i] = if config.header & 2 != 0 {
                exponent
            } else if exponent == 0 {
                -5
            } else {
                let loudness = exponent - offset;
                if loudness > 0 { loudness / 2 } else { loudness }
            };
        }
    }
    let mut widths = [0; 16];
    let count = bands * channels;
    let group = if mode < 2 { bands } else { count };
    for (n, w) in need[..count]
        .chunks(group)
        .zip(widths[..count].chunks_mut(group))
    {
        allocate(n, w, frame[2].into());
    }
    let mut step = [0.0; 16];
    for i in 0..count {
        if widths[i] > 0 {
            step[i] = scale[i] / ((1u32 << widths[i]) - 1) as f32;
        }
    }
    for _ in 0..config.blocks() {
        let mut samples = [[0.0; 2]; 8];
        for ch in 0..channels {
            for (band, sample) in samples[..bands].iter_mut().enumerate() {
                let i = index(ch, band);
                if widths[i] > 0 {
                    sample[ch] = (2 * bits.take(widths[i]) + 1) as f32 * step[i] - scale[i];
                }
            }
        }
        for (band, s) in samples[..bands].iter_mut().enumerate() {
            if channels == 1 {
                s[1] = s[0];
            } else if joint & (1 << (bands - 1 - band)) != 0 {
                *s = [s[0] + s[1], s[0] - s[1]];
            }
        }
        synthesis.block(&samples[..bands], pcm);
    }
}
