//! Independent Bluetooth receiver. Only explicit LS9 commands can claim
//! the radio. Tests use synthetic controller events and in-memory audio.

mod aac;
mod audio;
pub mod avdtp;
mod avrcp;
pub mod controller;
mod decoder;
pub mod host;
mod l2cap;
mod media;
mod pairing;
mod rate;
pub mod runtime;
mod sdp;
mod synthesis;
pub use decoder::SbcDecoder;
pub use media::{MediaError, SbcStream};

/// Media Codec service value (audio, SBC, four codec-specific bytes).
/// Matches the A100's reported capabilities, including 44.1 and 48 kHz.
pub const SBC_CAPABILITIES: [u8; 6] = [0, 0, 0x3f, 0xff, 2, 250];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SbcError {
    Configuration,
    Bitpool,
    Fragmented,
    Payload,
    FrameHeader,
    Bitrate,
    Crc,
}

/// A single negotiated configuration. Only the bitpool may vary per frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SbcConfig {
    header: u8,
    min: u8,
    max: u8,
}

impl SbcConfig {
    /// Validate the Media Codec value from SetConfiguration. Capability
    /// masks may list several choices, a configuration must select one.
    pub fn parse(codec: &[u8]) -> Result<Self, SbcError> {
        let &[0, 0, rate_mode, params, min, max] = codec else {
            return Err(SbcError::Configuration);
        };
        if rate_mode & !SBC_CAPABILITIES[2] != 0 || !(params & 3).is_power_of_two() {
            return Err(SbcError::Configuration);
        }
        // A2DP fields list choices from the high bit down. The SBC
        // frame header stores the index of the selected choice instead.
        // Allocation is the exception: bit 1 already means SNR.
        let index = |bits: u8, top: u8| {
            if !bits.is_power_of_two() {
                return Err(SbcError::Configuration);
            }
            Ok(top - bits.trailing_zeros() as u8)
        };
        let header = index(rate_mode & 0xf0, 7)? << 6
            | index(params & 0xf0, 7)? << 4
            | index(rate_mode & 15, 3)? << 2
            | (params & 2)
            | index(params & 12, 3)?;
        if min < SBC_CAPABILITIES[4] || max > SBC_CAPABILITIES[5] || min > max {
            return Err(SbcError::Bitpool);
        }
        let config = Self { header, min, max };
        config.frame_len(min)?;
        Ok(config)
    }

    pub fn sample_rate(self) -> u32 {
        if self.header & 0x40 == 0 {
            44_100
        } else {
            48_000
        }
    }

    pub fn channels(self) -> usize {
        if self.header & 12 == 0 { 1 } else { 2 }
    }

    fn subbands(self) -> usize {
        if self.header & 1 == 0 { 4 } else { 8 }
    }

    fn blocks(self) -> usize {
        4 * (1 + usize::from((self.header >> 4) & 3))
    }

    pub fn samples_per_channel(self) -> usize {
        self.subbands() * self.blocks()
    }

    /// A2DP Appendix B.9. Dual channel allocates a bitpool per channel.
    pub fn frame_len(self, bitpool: u8) -> Result<usize, SbcError> {
        let bands = self.subbands();
        let mode = (self.header >> 2) & 3;
        if !(self.min..=self.max).contains(&bitpool)
            || usize::from(bitpool) > bands * if mode < 2 { 16 } else { 32 }
        {
            return Err(SbcError::Bitpool);
        }
        let join = if mode == 3 { bands } else { 0 };
        let bits = self.blocks() * usize::from(bitpool) * if mode == 1 { 2 } else { 1 };
        let bytes = 4 + bands * self.channels() / 2 + (join + bits).div_ceil(8);
        let limit = if mode == 0 { 320_000 } else { 512_000 };
        if bytes * 8 * self.sample_rate() as usize > limit * self.samples_per_channel() {
            return Err(SbcError::Bitrate);
        }
        Ok(bytes)
    }

    /// Split one complete SBC media payload after removing the RTP header.
    /// Check all frame boundaries before handing anything to the decoder.
    /// The decoder must still verify CRC and encoded audio data.
    pub fn frames(self, payload: &[u8]) -> Result<Vec<&[u8]>, SbcError> {
        let Some((&count, mut rest)) = payload.split_first() else {
            return Err(SbcError::Payload);
        };
        if count & 0x80 != 0 {
            return Err(SbcError::Fragmented);
        }
        if !(1..=15).contains(&count) {
            return Err(SbcError::Payload);
        }
        let mut frames = Vec::with_capacity(count.into());
        for _ in 0..count {
            let [0x9c, header, bitpool, _, ..] = rest else {
                return Err(SbcError::FrameHeader);
            };
            if *header != self.header {
                return Err(SbcError::FrameHeader);
            }
            let len = self.frame_len(*bitpool)?;
            let (frame, remaining) = rest.split_at_checked(len).ok_or(SbcError::Payload)?;
            frames.push(frame);
            rest = remaining;
        }
        if !rest.is_empty() {
            return Err(SbcError::Payload);
        }
        Ok(frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    mod aac;
    mod runtime;
    mod session;
    use crate::playout::Playout;

    const IPHONE: [u8; 6] = [0, 0, 0x21, 0x15, 2, 53];

    fn render(mut output: Playout, n: usize) -> Vec<u8> {
        assert_eq!(output.queued_frames(), n);
        let mut bytes = vec![];
        output.render(n, 123_456, &mut bytes);
        assert_eq!(output.stats.silent_frames, 0);
        bytes
    }

    #[test]
    fn native_rate_matches_reference_pcm() {
        // Synthetic frames with repeating scale factors and sample bits.
        // Reference points from FFmpeg's SBC decoder (s16le). Allow for
        // fixed-point rounding in its synthesis filter.
        for (mode, header, pool, crc, at_37, at_125) in [
            (0x18, 0xf1, 28, 0x89, [632, 632], [6414, 6414]),
            (0x14, 0xf5, 17, 0xee, [255, 3807], [4080, 7864]),
            (0x12, 0xf9, 49, 0xba, [3147, 1913], [4343, 1840]),
        ] {
            let config = SbcConfig::parse(&[0, 0, mode, 0x15, 2, 53]).unwrap();
            let mut packet = vec![1, 0x9c, header, pool, crc];
            packet.extend([0xb7, 0xa8].repeat(2 * config.channels()));
            packet.resize(1 + config.frame_len(pool).unwrap(), 0xb6);
            let mut decoder = SbcDecoder::new(config, 123_456);
            let mut output = Playout::default();
            decoder.push(&packet, &mut output).unwrap();
            check_pcm(&render(output, 128), &[(37, at_37), (125, at_125)]);
        }
    }

    fn check_pcm(bytes: &[u8], points: &[(usize, [i32; 2])]) {
        for &(i, pair) in points {
            for (ch, sample) in pair.into_iter().enumerate() {
                let offset = 8 * i + 4 * ch;
                let actual = i32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
                assert!(
                    (actual / 65536 - sample).abs() <= 3,
                    "frame {i} channel {ch}"
                );
            }
        }
    }

    #[test]
    fn four_band_joint_snr_crosses_frame_boundary() {
        // Join flags and scale factors end on a half-byte.
        let cfg = SbcConfig::parse(&[0, 0, 0x11, 0x1a, 2, 53]).unwrap();
        let mut frame = vec![0x9c, 0xfe, 25, 0x8a, 0xab, 0x7a, 0x8b, 0x7a, 0x8b];
        frame.resize(58, 0x6b);
        frame.push(0x60);
        let mut decoder = SbcDecoder::new(cfg, 123_456);
        let mut output = Playout::default();
        decoder
            .push(&[&[2][..], &frame, &frame].concat(), &mut output)
            .unwrap();
        check_pcm(
            &render(output, 128),
            &[
                (37, [-4195, -1126]),
                (79, [3695, -1315]),
                (125, [-1241, 5115]),
            ],
        );
    }

    fn iphone_packet(count: u8) -> Vec<u8> {
        let mut frame = vec![0x9c, 0xbd, 53, 0xce, 0xaa];
        frame.extend([0xb7, 0xa8].repeat(4));
        frame.resize(119, 0xb6);
        let mut packet = vec![count];
        packet.extend(frame.repeat(count.into()));
        packet
    }

    fn rtp(seq: u16, ts: u32, payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0x80, 96];
        bytes.extend(seq.to_be_bytes());
        bytes.extend(ts.to_be_bytes());
        bytes.extend([1, 2, 3, 4]);
        bytes.extend(payload);
        bytes
    }

    fn configure(sink: &mut avdtp::Sink) {
        let mut set = vec![0x20, 3, 4, 8, 1, 0, 7, 6];
        set.extend(IPHONE);
        assert_eq!(sink.signal(&set), Some(vec![0x22, 3]));
        assert_eq!(sink.signal(&set), Some(vec![0x23, 3, 0, 0x13]));
        assert_eq!(sink.signal(&[0x30, 4, 4]).unwrap()[2..], set[4..]);
        assert_eq!(sink.signal(&[0x40, 6, 4]), Some(vec![0x42, 6]));
        assert_eq!(sink.signal(&[0x50, 7, 4]), Some(vec![0x53, 7, 4, 0x31]));
        assert!(sink.media_connected());
        assert!(!sink.media_connected());
    }

    #[test]
    fn independent_sink_negotiates_plays_suspends_and_reopens() {
        use avdtp::{Sink, State};
        let mut sink = Sink::default();
        assert_eq!(sink.signal(&[0, 1]), Some(vec![2, 1, 4, 8, 8, 8]));
        for id in [2, 12] {
            assert_eq!(
                sink.signal(&[0x10, id, 4]),
                Some(vec![0x12, id, 1, 0, 7, 6, 0, 0, 0x3f, 0xff, 2, 250])
            );
        }
        configure(&mut sink);
        assert_eq!(sink.signal(&[0, 1]), Some(vec![2, 1, 6, 8, 8, 8]));
        let packet = rtp(42, 123, &iphone_packet(8));
        for _ in 0..2 {
            assert_eq!(sink.media(&packet, 0), Err(MediaError::NotStreaming));
            assert_eq!(sink.signal(&[0x60, 7, 4]), Some(vec![0x62, 7]));
            assert_eq!(sink.media(&packet, 0), Ok(8));
            assert!(sink.output.queued_frames() > 1000);
            assert_eq!(sink.signal(&[0x70, 9, 4]), Some(vec![0x72, 9]));
            assert_eq!(sink.output.queued_frames(), 0);
        }
        assert_eq!(sink.signal(&[0x80, 8, 4]), Some(vec![0x82, 8]));
        assert_eq!(sink.state(), State::Closing);
        sink.disconnected();
        configure(&mut sink);
        assert_eq!(sink.signal(&[0x90, 10, 4]), Some(vec![0x92, 10]));
        assert_eq!(sink.state(), State::Idle);
    }

    #[test]
    fn invalid_signalling_never_partially_commits_a_codec() {
        let mut sink = avdtp::Sink::default();
        assert_eq!(sink.signal(&[0xb0, 0x3f]), Some(vec![0xb1, 0x3f]));
        assert_eq!(sink.signal(&[0xc0, 2, 12]), Some(vec![0xc3, 2, 0x12]));
        assert_eq!(sink.signal(&[0xd2, 7, 4]), None);
        assert_eq!(
            sink.signal(&[0xe0, 3, 4, 8, 1, 0, 7, 6, 0]),
            Some(vec![0xe3, 3, 7, 0x11])
        );
        configure(&mut sink);
        let config = sink.signal(&[0, 4, 4]);
        assert_eq!(
            sink.signal(&[0, 5, 4, 7, 6, 0, 0, 0x31, 0x15, 2, 53]),
            Some(vec![3, 5, 7, 0x29])
        );
        assert_eq!(sink.signal(&[0, 4, 4]), config);
        assert_eq!(
            sink.signal(&[0, 5, 4, 7, 6, 0, 0, 0x11, 0x15, 2, 51]),
            Some(vec![2, 5])
        );
        assert_ne!(sink.signal(&[0, 4, 4]), config);
    }

    #[test]
    fn rtp_wrap_fragmentation_and_arrival_jitter_preserve_pcm() {
        let decode = |fragmented| {
            let mut stream = SbcStream::new(SbcConfig::parse(&IPHONE).unwrap());
            let mut out = Playout::default();
            let packet = iphone_packet(1);
            let mut seq = u16::MAX;
            let ts = u32::MAX - 127;
            if fragmented {
                for (i, body) in packet[1..].chunks(40).enumerate() {
                    let mut part = vec![[0xc3, 0x82, 0xa1][i]];
                    part.extend(body);
                    assert_eq!(
                        stream.push(&rtp(seq, ts, &part), 123_456 + i as i64 * 100, &mut out),
                        Ok(usize::from(i == 2))
                    );
                    seq = seq.wrapping_add(1);
                }
            } else {
                stream
                    .push(&rtp(seq, ts, &packet), 123_456, &mut out)
                    .unwrap();
                seq = seq.wrapping_add(1);
            }
            let next = rtp(seq, 0, &packet);
            assert_eq!(stream.push(&next, 500_000, &mut out), Ok(1));
            assert_eq!(stream.push(&next, 500_000, &mut out), Err(MediaError::Late));
            stream.finish(&mut out);
            render(out, (256usize * 160).div_ceil(147))
        };
        assert_eq!(decode(false), decode(true));
    }

    #[test]
    fn lost_fragment_leaves_a_timed_gap_and_the_next_packet_recovers() {
        let mut stream = SbcStream::new(SbcConfig::parse(&IPHONE).unwrap());
        let mut out = Playout::default();
        let packet = iphone_packet(1);
        stream.push(&rtp(0, 0, &packet), 0, &mut out).unwrap();
        let mut first = vec![0xc3];
        first.extend(&packet[1..41]);
        assert_eq!(stream.push(&rtp(1, 128, &first), 2000, &mut out), Ok(0));
        assert_eq!(
            stream.push(&rtp(3, 128, &[0xa1, 1]), 3000, &mut out),
            Err(MediaError::Fragment)
        );
        assert_eq!(stream.push(&rtp(4, 256, &packet), 4000, &mut out), Ok(1));
        stream.finish(&mut out);
        let mut bytes = Vec::new();
        out.render(418, 0, &mut bytes);
        assert_eq!(out.stats.silent_frames, 139);
        assert_eq!(out.stats.audio_frames, 279);
    }

    #[test]
    #[ignore = "timed in-memory SBC and playout replay for release builds"]
    fn sustained_sbc_playout() {
        use std::time::Instant;

        // Match the native-rate reference fixture above. At both rates
        // 1176 packets produce a whole number of 1024-frame output blocks.
        let mut native = vec![0x9c, 0xf9, 49, 0xba];
        native.extend([0xb7, 0xa8].repeat(4));
        native.resize(110, 0xb6);
        for (codec, payload, blocks) in [
            (IPHONE, iphone_packet(8), 1280),
            (
                [0, 0, 0x12, 0x15, 2, 53],
                [vec![8], native.repeat(8)].concat(),
                1176,
            ),
        ] {
            let config = SbcConfig::parse(&codec).unwrap();
            let rate = i64::from(config.sample_rate());
            let mut stream = SbcStream::new(config);
            let mut out = Playout::default();
            let mut pcm = Vec::new();
            let mut rendered = 0;
            let mut peak = 0;
            let mut timings = Vec::new();
            let start = Instant::now();
            let play_at = |block: i64| audio::LEAD_US + block * 1024 * 1_000_000 / 48_000;
            for i in 0..1176 {
                // Alternate early and late packets. Render two periods ahead.
                let arrival = i * 1024 * 1_000_000 / rate + [0, 8000, -8000][i as usize % 3];
                let packet = rtp((65000 + i) as u16, (i * 1024) as u32, &payload);
                let packet_start = Instant::now();
                assert_eq!(
                    stream.push(&packet, arrival + audio::LEAD_US, &mut out),
                    Ok(8)
                );
                peak = peak.max(out.queued_frames());
                while play_at(rendered) <= arrival + 42_667 {
                    out.render(1024, play_at(rendered), &mut pcm);
                    rendered += 1;
                }
                timings.push(packet_start.elapsed().as_micros());
            }
            stream.finish(&mut out);
            for i in rendered..blocks {
                out.render(1024, play_at(i), &mut pcm);
            }
            let elapsed = start.elapsed();
            assert_eq!(out.stats.audio_frames, blocks as u64 * 1024);
            assert_eq!(out.stats.silent_frames, 0);
            assert_eq!(out.stats.late_chunks, 0);
            assert_eq!(out.stats.underruns, 0);
            assert!(peak < 8192);
            timings.sort_unstable();
            println!(
                "{rate} Hz: {} frames in {elapsed:?}, peak {peak}, p99 {} us, max {} us",
                out.stats.audio_frames,
                timings[timings.len() * 99 / 100],
                timings.last().unwrap()
            );
        }
    }

    #[test]
    fn malformed_packet_cannot_reset_or_switch_a_stream() {
        let mut stream = SbcStream::new(SbcConfig::parse(&IPHONE).unwrap());
        let mut out = Playout::default();
        let packet = rtp(0, 0, &iphone_packet(1));
        for n in 0..packet.len() {
            assert!(stream.push(&packet[..n], 0, &mut out).is_err());
        }
        assert_eq!(stream.push(&packet, 0, &mut out), Ok(1));
        let mut next = rtp(1, 44100, &iphone_packet(1));
        next[8] ^= 1;
        assert_eq!(
            stream.push(&next, 0, &mut out),
            Err(MediaError::StreamChanged)
        );
        next[8] ^= 1;
        next[16] ^= 1;
        assert_eq!(
            stream.push(&next, 0, &mut out),
            Err(MediaError::Codec(SbcError::Crc))
        );
        assert!(out.queued_frames() > 0);
        next[16] ^= 1;
        assert_eq!(stream.push(&next, 123_456, &mut out), Ok(1));
        stream.finish(&mut out);
        render(out, 140);
    }

    #[test]
    fn iphone_stream_resamples_without_packet_rounding_or_gaps() {
        let decode = |group: u8| {
            let mut decoder = SbcDecoder::new(SbcConfig::parse(&IPHONE).unwrap(), 123_456);
            let mut output = Playout::default();
            let mut remaining = 147;
            while remaining > 0 {
                let n = group.min(remaining);
                decoder.push(&iphone_packet(n), &mut output).unwrap();
                remaining -= n;
            }
            decoder.finish(&mut output);
            let n = 128 * 160;
            let end = 123_456.0 + n as f64 * 1e6 / 48_000.0;
            assert!((output.buffered_until().unwrap() - end).abs() <= 0.5);
            render(output, n)
        };
        let bytes = decode(8);
        assert!(bytes.iter().any(|&v| v != 0));
        assert_eq!(bytes, decode(1));
    }

    #[test]
    fn bad_second_crc_leaves_both_filters_and_queue_untouched() {
        let decode = |inject| {
            let mut decoder = SbcDecoder::new(SbcConfig::parse(&IPHONE).unwrap(), 123_456);
            let mut output = Playout::default();
            decoder.push(&iphone_packet(1), &mut output).unwrap();
            if inject {
                let mut packet = iphone_packet(2);
                packet[1 + 119 + 4] ^= 0x80;
                assert_eq!(decoder.push(&packet, &mut output), Err(SbcError::Crc));
            }
            decoder.push(&iphone_packet(1), &mut output).unwrap();
            decoder.finish(&mut output);
            render(output, (256usize * 160).div_ceil(147))
        };
        assert_eq!(decode(true), decode(false));
    }

    #[test]
    fn iphone_joint_stereo_matches_the_a100_capture() {
        let config = SbcConfig::parse(&IPHONE).unwrap();
        assert_eq!((config.sample_rate(), config.channels()), (44_100, 2));
        assert_eq!(config.samples_per_channel(), 128);
        assert_eq!(config.frame_len(53), Ok(119));
        // Only statistics and header fields were retained, no recorded audio.
        let mut payload = vec![8];
        for _ in 0..8 {
            payload.extend([0x9c, 0xbd, 53]);
            payload.extend([0; 116]);
        }
        assert_eq!(payload.len(), 953);
        let frames = config.frames(&payload).unwrap();
        assert_eq!(frames.len(), 8);
        assert!(frames.iter().all(|frame| frame.len() == 119));
    }

    #[test]
    fn variable_bitpool_and_other_modes() {
        let config = SbcConfig::parse(&IPHONE).unwrap();
        let mut payload = [0; 1 + 119 + 17];
        payload[0..4].copy_from_slice(&[2, 0x9c, 0xbd, 53]);
        payload[120..123].copy_from_slice(&[0x9c, 0xbd, 2]);
        let frames = config.frames(&payload).unwrap();
        assert_eq!(frames[1].len(), 17);
        for (rate_mode, params, header, pool, bytes) in [
            (0x18, 0x15, 0xf1, 23, 54),  // 48 kHz mono
            (0x12, 0x15, 0xf9, 47, 106), // stereo
            (0x14, 0x8a, 0xc6, 8, 16),   // dual channel, 4 blocks, SNR
            (0x11, 0x89, 0xcc, 3, 10),   // joint stereo, 4 subbands
        ] {
            let config = SbcConfig::parse(&[0, 0, rate_mode, params, 2, 53]).unwrap();
            assert_eq!(config.sample_rate(), 48_000);
            assert_eq!(config.header, header);
            assert_eq!(config.frame_len(pool), Ok(bytes));
        }
    }

    #[test]
    fn rejects_ambiguous_or_impossible_selections() {
        assert!(SbcConfig::parse(&SBC_CAPABILITIES).is_err());
        assert!(SbcConfig::parse(&IPHONE[..5]).is_err());
        for (i, value) in [
            (0, 1),
            (1, 2),
            (2, 0x41),
            (2, 0x31),
            (2, 0x23),
            (3, 0x35),
            (3, 0x1d),
            (3, 0x17),
            (3, 0x14),
            (4, 1),
            (4, 54),
            (5, 251),
        ] {
            let mut codec = IPHONE;
            codec[i] = value;
            assert!(SbcConfig::parse(&codec).is_err(), "{codec:x?}");
        }
        let mono = SbcConfig::parse(&[0, 0, 0x18, 0x15, 2, 250]).unwrap();
        assert_eq!(mono.frame_len(129), Err(SbcError::Bitpool));
        assert_eq!(mono.frame_len(53), Err(SbcError::Bitrate));
        let stereo = SbcConfig::parse(&[0, 0, 0x11, 0x15, 2, 250]).unwrap();
        assert_eq!(stereo.frame_len(80), Err(SbcError::Bitrate));
    }

    #[test]
    fn rejects_malformed_packets_before_decoding() {
        let config = SbcConfig::parse(&IPHONE).unwrap();
        let mut payload = [0; 18];
        payload[..4].copy_from_slice(&[1, 0x9c, 0xbd, 2]);
        assert!(config.frames(&payload).is_ok());
        for n in 0..payload.len() {
            assert!(config.frames(&payload[..n]).is_err());
        }
        for (offset, bad) in [(0, 0), (0, 2), (0, 0x41), (1, 0), (2, 0xfd), (3, 54)] {
            let mut copy = payload;
            copy[offset] = bad;
            assert!(config.frames(&copy).is_err());
        }
        assert_eq!(config.frames(&[0xc2]), Err(SbcError::Fragmented));
        assert_eq!(
            config.frames(&[payload.as_slice(), &[0]].concat()),
            Err(SbcError::Payload)
        );
    }
}
