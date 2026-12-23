//! Streaming WAV reader that converts to the LS9's output format.
//!
//! Accepts RIFF/WAVE files at 48 kHz, mono or stereo, as 16-, 24- or
//! 32-bit integer PCM or 32-bit float, including `WAVE_FORMAT_EXTENSIBLE`.
//! Produces interleaved stereo `S32_LE` (mono is copied to both channels).
//! There is no resampler: the LS9 output runs at 48 kHz only, so convert
//! other rates first (for example `ffmpeg -i in.flac -ar 48000 out.wav`).
//! Reads in chunks, so clips larger than memory work.

use std::io::Read;

use crate::player::Error;
use crate::session::Source;

const FORMAT_PCM: u16 = 1;
const FORMAT_FLOAT: u16 = 3;
const FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// What the file's `fmt ` chunk declares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WavInfo {
    pub rate: u32,
    pub channels: u16,
    pub bits: u16,
    pub float: bool,
    /// Frames in the `data` chunk, if its size is known.
    pub frames: Option<u64>,
}

impl WavInfo {
    fn block_align(&self) -> usize {
        usize::from(self.channels) * usize::from(self.bits / 8)
    }
}

pub struct WavReader<R: Read> {
    reader: R,
    info: WavInfo,
    /// Data bytes left, or `None` to read until the end of the stream.
    remaining: Option<u64>,
    raw: Vec<u8>,
}

fn bad(text: impl Into<String>) -> Error {
    Error(format!("wav: {}", text.into()))
}

fn read_exact<R: Read>(reader: &mut R, buf: &mut [u8], what: &str) -> Result<(), Error> {
    reader
        .read_exact(buf)
        .map_err(|e| bad(format!("{what}: {e}")))
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Skip `n` bytes of a chunk we don't use.
fn skip<R: Read>(reader: &mut R, n: u64) -> Result<(), Error> {
    let copied = std::io::copy(&mut reader.take(n), &mut std::io::sink())
        .map_err(|e| bad(format!("skipping chunk: {e}")))?;
    if copied != n {
        return Err(bad("file ends inside a chunk"));
    }
    Ok(())
}

impl<R: Read> WavReader<R> {
    /// Read the header up to the start of the audio.
    pub fn new(mut reader: R) -> Result<Self, Error> {
        let mut riff = [0u8; 12];
        read_exact(&mut reader, &mut riff, "header")?;
        if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
            return Err(bad("not a RIFF/WAVE file"));
        }
        let mut info = None;
        loop {
            let mut head = [0u8; 8];
            read_exact(&mut reader, &mut head, "chunk header")?;
            let size = u32_at(&head, 4);
            let padded = u64::from(size) + u64::from(size & 1);
            match &head[0..4] {
                b"fmt " => {
                    if !(16..=1024).contains(&size) {
                        return Err(bad(format!("fmt chunk of {size} bytes")));
                    }
                    let mut fmt = vec![0u8; padded as usize];
                    read_exact(&mut reader, &mut fmt, "fmt chunk")?;
                    info = Some(parse_fmt(&fmt)?);
                }
                b"data" => {
                    let info = info.ok_or_else(|| bad("data before fmt"))?;
                    // 0 and 0xFFFFFFFF mark a stream of unknown length.
                    let known = size != 0 && size != u32::MAX;
                    let remaining = known.then_some(u64::from(size));
                    let frames = remaining.map(|n| n / info.block_align() as u64);
                    return Ok(WavReader {
                        reader,
                        info: WavInfo { frames, ..info },
                        remaining,
                        raw: Vec::new(),
                    });
                }
                _ => skip(&mut reader, padded)?,
            }
        }
    }

    pub fn info(&self) -> WavInfo {
        self.info
    }
}

fn parse_fmt(fmt: &[u8]) -> Result<WavInfo, Error> {
    let mut tag = u16_at(fmt, 0);
    let channels = u16_at(fmt, 2);
    let rate = u32_at(fmt, 4);
    let bits = u16_at(fmt, 14);
    if tag == FORMAT_EXTENSIBLE {
        if fmt.len() < 26 {
            return Err(bad("short WAVE_FORMAT_EXTENSIBLE header"));
        }
        // The sub-format GUID starts with the plain format tag.
        tag = u16_at(fmt, 24);
    }
    let float = match (tag, bits) {
        (FORMAT_PCM, 16 | 24 | 32) => false,
        (FORMAT_FLOAT, 32) => true,
        _ => {
            return Err(bad(format!(
                "format {tag} with {bits} bits; need 16/24/32-bit PCM or 32-bit float"
            )));
        }
    };
    if !(1..=2).contains(&channels) {
        return Err(bad(format!("{channels} channels; need mono or stereo")));
    }
    if rate != 48_000 {
        return Err(bad(format!(
            "{rate} Hz; the LS9 plays 48000 Hz only, convert first (ffmpeg -ar 48000)"
        )));
    }
    Ok(WavInfo {
        rate,
        channels,
        bits,
        float,
        frames: None,
    })
}

impl<R: Read> Source for WavReader<R> {
    fn fill(&mut self, out: &mut Vec<u8>, frames: usize) -> Result<usize, Error> {
        out.clear();
        let block = self.info.block_align();
        let mut want = frames * block;
        if let Some(remaining) = self.remaining {
            want = want.min(remaining as usize);
        }
        self.raw.resize(want, 0);
        let mut got = 0;
        while got < want {
            match self.reader.read(&mut self.raw[got..want]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(bad(format!("reading audio: {e}"))),
            }
        }
        if let Some(remaining) = self.remaining.as_mut() {
            *remaining -= got as u64;
            if got < want {
                // Truncated file: play what is there.
                *remaining = 0;
            }
        }
        let count = got / block;
        let width = usize::from(self.info.bits / 8);
        for frame in self.raw[..count * block].chunks_exact(block) {
            let left = sample(&frame[..width], self.info.float);
            let right = if self.info.channels == 2 {
                sample(&frame[width..], self.info.float)
            } else {
                left
            };
            out.extend_from_slice(&left.to_le_bytes());
            out.extend_from_slice(&right.to_le_bytes());
        }
        Ok(count)
    }
}

/// One sample, scaled to the full `i32` range.
fn sample(b: &[u8], float: bool) -> i32 {
    match (b.len(), float) {
        (2, _) => i32::from(i16::from_le_bytes([b[0], b[1]])) << 16,
        (3, _) => i32::from_le_bytes([0, b[0], b[1], b[2]]),
        (4, false) => i32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        (4, true) => {
            let v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            (f64::from(v.clamp(-1.0, 1.0)) * f64::from(i32::MAX)) as i32
        }
        _ => 0,
    }
}

/// A WAV file in memory, for tests and test clips: 48 kHz, `channels`,
/// `bits` (16, 24 or 32 integer), from samples given as `i32` full scale.
pub fn encode(channels: u16, bits: u16, samples: &[i32]) -> Vec<u8> {
    let width = usize::from(bits / 8);
    let data_len = samples.len() * width;
    let mut out = Vec::with_capacity(44 + data_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&FORMAT_PCM.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&48_000u32.to_le_bytes());
    let block = u32::from(channels) * width as u32;
    out.extend_from_slice(&(48_000 * block).to_le_bytes());
    out.extend_from_slice(&(block as u16).to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes()[4 - width..]);
    }
    out
}

/// Interleaved stereo samples of a channel check, 9 s at 48 kHz: 440 Hz
/// on the left only (0.5–2.5 s), 660 Hz on the right only (3–5 s), then an
/// A major chord on both (5.5–8.5 s). Each tone at −24 dBFS with 20 ms
/// fades.
pub fn channel_check() -> Vec<i32> {
    const RATE: f64 = 48_000.0;
    let amp = f64::from(i32::MAX) * 10f64.powf(-24.0 / 20.0);
    let total = (9.0 * RATE) as usize;
    let mut out = vec![0i32; total * 2];
    // (start s, end s, frequencies, left, right)
    let parts: [(f64, f64, &[f64], bool, bool); 3] = [
        (0.5, 2.5, &[440.0], true, false),
        (3.0, 5.0, &[660.0], false, true),
        (5.5, 8.5, &[440.0, 554.37, 659.25], true, true),
    ];
    for (start, end, freqs, left, right) in parts {
        let (a, b) = ((start * RATE) as usize, (end * RATE) as usize);
        let fade = 0.02 * RATE;
        for n in a..b {
            let t = (n - a) as f64;
            let gain = (t.min((b - n) as f64) / fade).min(1.0) / freqs.len() as f64;
            let v: f64 = freqs
                .iter()
                .map(|f| (2.0 * std::f64::consts::PI * f * n as f64 / RATE).sin())
                .sum();
            let s = (amp * gain * v) as i32;
            if left {
                out[2 * n] = s;
            }
            if right {
                out[2 * n + 1] = s;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_all(bytes: &[u8]) -> Result<(WavInfo, Vec<i32>), Error> {
        let mut reader = WavReader::new(bytes)?;
        let info = reader.info();
        let mut all = Vec::new();
        let mut buf = Vec::new();
        while reader.fill(&mut buf, 3)? > 0 {
            all.extend(
                buf.chunks(4)
                    .map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]])),
            );
        }
        Ok((info, all))
    }

    #[test]
    fn sixteen_bit_stereo_scales_to_32_bits() {
        let wav = encode(2, 16, &[0x1234 << 16, -1 << 16, i32::MIN, 0x7fff << 16]);
        let (info, all) = read_all(&wav).unwrap();
        assert_eq!((info.channels, info.bits, info.frames), (2, 16, Some(2)));
        assert_eq!(all, [0x1234 << 16, -1 << 16, i32::MIN, 0x7fff << 16]);
    }

    #[test]
    fn twenty_four_bit_mono_is_copied_to_both_channels() {
        let wav = encode(1, 24, &[0x0012_3400, -256, i32::MAX & !0xff]);
        let (info, all) = read_all(&wav).unwrap();
        assert_eq!((info.channels, info.frames), (1, Some(3)));
        assert_eq!(
            all,
            [
                0x0012_3400,
                0x0012_3400,
                -256,
                -256,
                i32::MAX & !0xff,
                i32::MAX & !0xff
            ]
        );
    }

    #[test]
    fn float_and_extensible_headers_are_accepted() {
        // WAVE_FORMAT_EXTENSIBLE, float sub-format, plus an odd-sized LIST
        // chunk before the data.
        let mut wav = b"RIFF\0\0\0\0WAVE".to_vec();
        wav.extend_from_slice(b"LIST\x03\0\0\0abc\0");
        wav.extend_from_slice(b"fmt \x28\0\0\0");
        let mut fmt = vec![0u8; 40];
        fmt[0..2].copy_from_slice(&FORMAT_EXTENSIBLE.to_le_bytes());
        fmt[2..4].copy_from_slice(&2u16.to_le_bytes());
        fmt[4..8].copy_from_slice(&48_000u32.to_le_bytes());
        fmt[12..14].copy_from_slice(&8u16.to_le_bytes());
        fmt[14..16].copy_from_slice(&32u16.to_le_bytes());
        fmt[24..26].copy_from_slice(&FORMAT_FLOAT.to_le_bytes());
        wav.extend_from_slice(&fmt);
        wav.extend_from_slice(b"data\x10\0\0\0");
        for v in [0.5f32, -1.0, 2.0, 0.0] {
            wav.extend_from_slice(&v.to_le_bytes());
        }
        let (info, all) = read_all(&wav).unwrap();
        assert!(info.float);
        assert_eq!(all[0], i32::MAX / 2);
        assert_eq!(all[1], -i32::MAX);
        assert_eq!(all[2], i32::MAX); // clamped
        assert_eq!(all[3], 0);
    }

    #[test]
    fn unsupported_files_are_rejected_with_a_reason() {
        let mut wav = encode(2, 16, &[0, 0]);
        wav[24..28].copy_from_slice(&44_100u32.to_le_bytes());
        let error = WavReader::new(&wav[..]).err().unwrap();
        assert!(error.0.contains("44100 Hz"), "{error}");
        let mut wav = encode(2, 16, &[0, 0]);
        wav[22..24].copy_from_slice(&6u16.to_le_bytes());
        assert!(
            WavReader::new(&wav[..])
                .err()
                .unwrap()
                .0
                .contains("6 channels")
        );
        let mut wav = encode(2, 16, &[0, 0]);
        wav[34..36].copy_from_slice(&8u16.to_le_bytes());
        assert!(WavReader::new(&wav[..]).is_err());
        assert!(WavReader::new(&b"OggS not a wav file"[..]).is_err());
    }

    #[test]
    fn truncated_data_plays_the_whole_frames_present() {
        let wav = encode(2, 16, &[1 << 16, 2 << 16, 3 << 16, 4 << 16]);
        let cut = &wav[..wav.len() - 3]; // half of the last frame missing
        let (_, all) = read_all(cut).unwrap();
        assert_eq!(all, [1 << 16, 2 << 16]);
    }

    #[test]
    fn channel_check_separates_left_and_right() {
        let s = channel_check();
        assert_eq!(s.len(), 9 * 48_000 * 2);
        let at = |sec: f64| ((sec * 48_000.0) as usize) * 2;
        let peak = |from: f64, to: f64, ch: usize| {
            (at(from)..at(to))
                .step_by(2)
                .map(|i| s[i + ch].unsigned_abs())
                .max()
                .unwrap()
        };
        let limit = (f64::from(i32::MAX) * 10f64.powf(-24.0 / 20.0)) as u32;
        assert!(peak(0.6, 2.4, 0) > limit / 100 * 99 && peak(0.6, 2.4, 1) == 0);
        assert!(peak(3.1, 4.9, 1) > limit / 100 * 99 && peak(3.1, 4.9, 0) == 0);
        assert!(peak(5.6, 8.4, 0) <= limit && peak(5.6, 8.4, 1) <= limit);
        assert_eq!((peak(0.0, 0.5, 0), peak(8.5, 9.0, 1)), (0, 0));
    }

    #[test]
    fn unknown_length_streams_read_to_the_end() {
        let mut wav = encode(1, 16, &[5 << 16, 6 << 16]);
        wav[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        let (info, all) = read_all(&wav).unwrap();
        assert_eq!(info.frames, None);
        assert_eq!(all, [5 << 16, 5 << 16, 6 << 16, 6 << 16]);
    }
}
