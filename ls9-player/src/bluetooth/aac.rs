//! A2DP §4.5, RFC 6416 §6. One LATM AudioMuxElement per RTP timestamp.
//! Only the raw access unit goes to Symphonia (no ADTS or LOAS header).
use super::{MediaError, decoder::PcmQueue, media::Timing};
use crate::playout::Playout;
use symphonia::core::{
    audio::{Channels, Position},
    codecs::audio::{
        AudioCodecParameters, AudioDecoder, AudioDecoderOptions, well_known::CODEC_ID_AAC,
    },
    packet::PacketRef,
    units::{Duration, Timestamp},
};

const MAX_ELEMENT: usize = 2048;
const SAMPLES: u32 = 1024;
// MPEG-2/4 AAC-LC, 44.1/48 kHz, mono/stereo, VBR, up to 512 kb/s.
pub(super) const CAPABILITIES: [u8; 8] = [0, 2, 0xc0, 1, 0x8c, 0x87, 0xd0, 0];

#[derive(Clone, Copy)]
pub(super) struct Config {
    rate: u32,
    channels: usize,
}

impl Config {
    pub(super) fn parse(codec: &[u8]) -> Option<Self> {
        let [0, 2, 0x80 | 0x40, r, c, b, x, y] = *codec else {
            return None;
        };
        let rate = match (r, c & 0xf0) {
            (1, 0) => 44_100,
            (0, 0x80) => 48_000,
            _ => return None,
        };
        let channels = match c & 15 {
            8 => 1,
            4 => 2,
            _ => return None,
        };
        (u32::from_be_bytes([0, b & 127, x, y]) <= 512_000).then_some(Self { rate, channels })
    }

    fn decoder(self) -> Result<Box<dyn AudioDecoder>, MediaError> {
        let positions = if self.channels == 1 {
            Position::FRONT_CENTER
        } else {
            Position::FRONT_LEFT | Position::FRONT_RIGHT
        };
        let mut params = AudioCodecParameters::new();
        params
            .for_codec(CODEC_ID_AAC)
            .with_sample_rate(self.rate)
            .with_channels(Channels::Positioned(positions));
        symphonia::default::get_codecs()
            .make_audio_decoder(&params, &AudioDecoderOptions::default())
            .map_err(|_| MediaError::Aac)
    }

    fn unpack(self, bytes: &[u8], configured: bool) -> Option<Vec<u8>> {
        let mut bits = Bits { bytes, pos: 0 };
        if bits.read(1)? == 0 {
            let version = bits.read(1)?;
            if version == 1 {
                if bits.read(1)? != 0 {
                    return None;
                }
                bits.value()?; // taraBufferFullness
            }
            // Same time framing, one subframe, program and layer.
            if bits.read(14)? != 1 << 13 {
                return None;
            }
            let asc_len = if version == 1 { bits.value()? } else { 16 };
            let index = if self.rate == 44_100 { 4 } else { 3 };
            // AAC-LC, indexed rate and channel layout, 1024 samples, no extensions.
            if !(16..=32).contains(&asc_len)
                || bits.read(5)? != 2
                || bits.read(4)? != index
                || bits.read(4)? != self.channels as u32
                || bits.read(asc_len - 13)? != 0
            {
                return None;
            }
            if bits.read(3)? != 0 {
                return None;
            } // variable length
            bits.read(8)?; // latmBufferFullness
            if bits.read(2)? != 0 {
                return None;
            } // no other data or CRC
        } else if !configured {
            return None;
        }
        let mut len = 0;
        loop {
            let n = bits.read(8)? as usize;
            len += n;
            if n != 255 {
                break;
            }
        }
        // Even a silent AAC-LC single-channel element needs at least four bytes.
        if len < 4 || len > 768 * self.channels {
            return None;
        }
        let mut raw = Vec::with_capacity(len);
        for _ in 0..len {
            raw.push(bits.read(8)? as u8)
        }
        let pad = bytes.len() * 8 - bits.pos;
        (pad < 8 && bits.read(pad as u32)? == 0).then_some(raw)
    }
}

struct Bits<'a> {
    bytes: &'a [u8],
    pos: usize,
}
impl Bits<'_> {
    fn read(&mut self, n: u32) -> Option<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | u32::from((self.bytes.get(self.pos / 8)? >> (7 - self.pos % 8)) & 1);
            self.pos += 1;
        }
        Some(v)
    }
    fn value(&mut self) -> Option<u32> {
        let bytes = self.read(2)? + 1;
        self.read(8 * bytes)
    }
}

struct Partial {
    ts: u32,
    deadline: i64,
    bytes: Vec<u8>,
}
struct Run {
    timing: Timing,
    pcm: PcmQueue,
    decoder: Box<dyn AudioDecoder>,
}

pub(super) struct AacStream {
    config: Config,
    configured: bool,
    source: Option<([u8; 4], u8)>,
    next_seq: Option<u16>,
    partial: Option<Partial>,
    run: Option<Run>,
}

impl AacStream {
    pub(super) fn new(config: Config) -> Self {
        Self {
            config,
            configured: false,
            source: None,
            next_seq: None,
            partial: None,
            run: None,
        }
    }

    pub(super) fn push(
        &mut self,
        packet: &[u8],
        deadline: i64,
        output: &mut Playout,
    ) -> Result<usize, MediaError> {
        let [0x80, flags, a, b, c, d, e, f, g, h, i, j, body @ ..] = packet else {
            return Err(MediaError::Header);
        };
        let pt = flags & 127;
        if pt < 96 || body.is_empty() {
            return Err(MediaError::Header);
        }
        let source = ([*g, *h, *i, *j], pt);
        if self.source.is_some_and(|s| s != source) {
            return Err(MediaError::StreamChanged);
        }
        let seq = u16::from_be_bytes([*a, *b]);
        let ts = u32::from_be_bytes([*c, *d, *e, *f]);
        let skipped = seq.wrapping_sub(self.next_seq.unwrap_or(seq));
        if skipped >= 0x8000 {
            return Err(MediaError::Late);
        }
        let mut part = self
            .partial
            .take()
            .filter(|p| p.ts == ts)
            .unwrap_or(Partial {
                ts,
                deadline,
                bytes: Vec::new(),
            });
        if (!part.bytes.is_empty() && skipped != 0) || part.bytes.len() + body.len() > MAX_ELEMENT {
            return Err(MediaError::Fragment);
        }
        part.bytes.extend_from_slice(body);
        let complete = flags & 128 != 0;
        if complete {
            let raw = self
                .config
                .unpack(&part.bytes, self.configured)
                .ok_or(MediaError::Aac)?;
            let plan = Timing::plan(
                self.run.as_ref().map(|r| &r.timing),
                ts,
                self.config.rate,
                part.deadline,
                deadline,
                output,
            )?;
            if let Some((start, reset)) = plan {
                let mut decoder = self.config.decoder()?;
                let frames = decode(&mut *decoder, self.config, &raw)?;
                if reset {
                    output.reset()
                } else if let Some(prev) = &mut self.run {
                    prev.pcm.queue(&[], true, output)
                }
                let mut pcm = PcmQueue::new(self.config.rate, start);
                pcm.queue(&frames, false, output);
                self.run = Some(Run {
                    timing: Timing::new(start),
                    pcm,
                    decoder,
                });
            } else {
                let run = self.run.as_mut().unwrap();
                let frames = decode(&mut *run.decoder, self.config, &raw)
                    .inspect_err(|_| run.decoder.reset())?;
                run.pcm.queue(&frames, false, output);
            }
            self.run.as_mut().unwrap().timing.advance(ts, SAMPLES);
            self.configured = true;
        } else {
            self.partial = Some(part);
        }
        self.source = Some(source);
        self.next_seq = Some(seq.wrapping_add(1));
        Ok(usize::from(complete))
    }
}

fn decode(
    decoder: &mut dyn AudioDecoder,
    config: Config,
    raw: &[u8],
) -> Result<Vec<[f32; 2]>, MediaError> {
    let packet = PacketRef::new(0, Timestamp::new(0), Duration::new(u64::from(SAMPLES)), raw);
    let frame = decoder.decode_ref(&packet).map_err(|_| MediaError::Aac)?;
    if frame.frames() != SAMPLES as usize || frame.spec().rate() != config.rate {
        return Err(MediaError::Aac);
    }
    let mut samples = Vec::<f32>::new();
    frame.copy_to_vec_interleaved(&mut samples);
    if samples.len() != SAMPLES as usize * config.channels {
        return Err(MediaError::Aac);
    }
    Ok(samples
        .chunks_exact(config.channels)
        .map(|p| [p[0] * 32768.0, p[config.channels - 1] * 32768.0])
        .collect())
}
