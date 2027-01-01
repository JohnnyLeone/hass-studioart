use super::{avdtp::Sink, rtp};

pub(super) const STEREO: &[u8] = include_bytes!("fixtures/stereo-44100.latm");
const NATIVE: &[u8] = include_bytes!("fixtures/stereo-48000.latm");
const MONO: &[u8] = include_bytes!("fixtures/mono-48000.latm");
pub(super) const SET: [u8; 16] = [0, 3, 8, 12, 1, 0, 7, 8, 0, 2, 0x40, 1, 4, 0x83, 0xe8, 0];

// FFmpeg writes a LOAS header before each LATM element. A2DP omits it.
pub(super) fn elements(mut bytes: &[u8]) -> Vec<&[u8]> {
    let mut frames = Vec::new();
    while !bytes.is_empty() {
        assert_eq!(bytes[0], 0x56);
        let len = usize::from(u16::from_be_bytes([bytes[1] & 31, bytes[2]]));
        frames.push(&bytes[3..3 + len]);
        bytes = &bytes[3 + len..];
    }
    frames
}

pub(super) fn packet(seq: u16, ts: u32, data: &[u8]) -> Vec<u8> {
    let mut p = rtp(seq, ts, data);
    p[1] |= 128;
    p
}

fn start(set: &[u8]) -> Sink {
    let mut s = Sink::default();
    assert_eq!(s.signal(set).unwrap(), [2, 3]);
    assert_eq!(s.signal(&[0, 6, 8]).unwrap(), [2, 6]);
    assert!(s.media_connected());
    assert_eq!(s.signal(&[0, 7, 8]).unwrap(), [2, 7]);
    s
}

#[test]
fn endpoints_are_separate_and_rejections_leave_sbc_available() {
    let mut s = Sink::default();
    for id in [2, 12] {
        assert_eq!(
            s.signal(&[0, id, 8]).unwrap(),
            [2, id, 1, 0, 7, 8, 0, 2, 0xc0, 1, 0x8c, 0x87, 0xd0, 0]
        );
    }
    for (i, value) in [
        (2, 4),
        (9, 0),
        (10, 0xc0),
        (10, 0x20),
        (11, 2),
        (12, 0x84),
        (12, 12),
        (12, 2),
        (13, 0x88),
    ] {
        let mut bad = SET;
        bad[i] = value;
        assert_eq!(s.signal(&bad).unwrap(), [3, 3, 7, 0x29]);
    }
    super::configure(&mut s);
    assert_eq!(s.signal(&[0, 10, 8]).unwrap(), [3, 10, 0x31]);
    assert_eq!(s.signal(&[0, 7, 4]).unwrap(), [2, 7]);
}

#[test]
fn latm_matches_reference_and_suspending_forgets_mux_config() {
    for (data, object, rate, ch, points) in [
        (
            STEREO,
            0x40,
            1,
            4,
            [[-7487, -1092], [3469, 3153], [6983, -1951]],
        ),
        (
            NATIVE,
            0x80,
            0,
            0x84,
            [[-7642, -1552], [7579, 2864], [2209, -2350]],
        ),
        (
            MONO,
            0x40,
            0,
            0x88,
            [[-6187, -6187], [5915, 5915], [1835, 1835]],
        ),
    ] {
        let mut set = SET;
        set[10..13].copy_from_slice(&[object, rate, ch]);
        let mut s = start(&set);
        let frames = elements(data);
        for (i, frame) in frames.iter().enumerate() {
            let ts = (i as u32 * 1024).wrapping_sub(1024);
            let p = packet((65534 + i) as u16, ts, frame);
            assert_eq!(s.media(&p, 123456), Ok(1));
            assert!(s.media(&p, 123456).is_err());
        }
        let mut pcm = Vec::new();
        s.output.render(4096, 123456, &mut pcm);
        assert_eq!(s.output.stats.silent_frames, 0);
        for (index, reference) in [1250, 2050, 3000].into_iter().zip(points) {
            for (channel, want) in reference.into_iter().enumerate() {
                let at = index * 8 + channel * 4;
                let got = i32::from_le_bytes(pcm[at..at + 4].try_into().unwrap()) / 65536;
                assert!(
                    (got - want).abs() < 32,
                    "{index} ch{channel} got {got} expected {want}"
                );
            }
        }
        assert_eq!(s.signal(&[0, 9, 8]).unwrap(), [2, 9]);
        assert_eq!(s.signal(&[0, 7, 8]).unwrap(), [2, 7]);
        assert!(s.media(&packet(0, 0, frames[1]), 0).is_err());
        assert_eq!(s.output.queued_frames(), 0);
        assert_eq!(s.media(&packet(1, 1024, frames[0]), 0), Ok(1));
    }
}

#[test]
fn reconfigure_stays_on_selected_endpoint_until_abort() {
    let mut s = start(&SET);
    assert_eq!(s.signal(&[0, 1]).unwrap(), [2, 1, 4, 8, 10, 8]);
    assert_eq!(s.signal(&[0, 9, 8]).unwrap(), [2, 9]);
    assert_eq!(
        s.signal(&[0, 5, 8, 7, 6, 0, 0, 0x21, 0x15, 2, 53]).unwrap(),
        [3, 5, 7, 0x29]
    );
    assert_eq!(s.signal(&[0, 4, 8]).unwrap()[2..], SET[4..]);
    let mut change = vec![0, 5, 8];
    change.extend(&SET[6..]);
    change[6..].copy_from_slice(&[2, 0x80, 0, 0x84, 0, 0, 0]);
    assert_eq!(s.signal(&change).unwrap(), [2, 5]);
    assert_eq!(s.signal(&[0, 7, 8]).unwrap(), [2, 7]);
    assert!(s.media(&packet(1, 0, elements(STEREO)[0]), 0).is_err());
    assert_eq!(s.media(&packet(2, 0, elements(NATIVE)[0]), 0), Ok(1));
    assert_eq!(s.signal(&[0, 10, 8]).unwrap(), [2, 10]);
    super::configure(&mut s);
}

#[test]
fn latm_version_one_with_explicit_asc_length() {
    let mut s = start(&SET);
    let frame = elements(STEREO)[0];
    // Replace v0's leading 16 bits with version 1, taraBufferFullness=0,
    // the same layout, and a 16-bit AudioSpecificConfig. Repack the payload.
    let mut bits = String::from("0100000000000");
    bits.push_str("10000000000000");
    bits.push_str("0000010000");
    for byte in &frame[2..] {
        bits.push_str(&format!("{byte:08b}"))
    }
    // v0 ended in three alignment bits.
    bits.truncate(bits.len() - 3);
    while !bits.len().is_multiple_of(8) {
        bits.push('0')
    }
    let bytes: Vec<_> = (0..bits.len())
        .step_by(8)
        .map(|i| u8::from_str_radix(&bits[i..i + 8], 2).unwrap())
        .collect();
    assert_eq!(s.media(&packet(1, 0, &bytes), 0), Ok(1));
}

#[test]
fn invalid_elements_and_missing_fragments_preserve_queued_audio() {
    use crate::bluetooth::MediaError;
    let frames = elements(STEREO);
    let mut s = start(&SET);
    assert_eq!(s.media(&packet(0, 0, frames[0]), 0), Ok(1));
    let before = s.output.queued_frames();
    for bad in [
        elements(NATIVE)[0],
        &frames[1][..10],
        &[0x80, 0xff, 0x80],
        &[0; 2049],
    ] {
        assert!(
            s.media(&packet(1, 1024, bad), 0).is_err(),
            "bad length {}",
            bad.len()
        );
        assert_eq!(s.output.queued_frames(), before);
    }
    let mut wrong = packet(1, 1024, frames[1]);
    wrong[8] ^= 1;
    assert_eq!(s.media(&wrong, 0), Err(MediaError::StreamChanged));
    assert_eq!(s.media(&rtp(1, 1024, &frames[1][..100]), 0), Ok(0));
    assert_eq!(
        s.media(&packet(3, 1024, &frames[1][100..]), 0),
        Err(MediaError::Fragment)
    );
    assert_eq!(s.output.queued_frames(), before);
    assert_eq!(s.media(&packet(4, 2048, frames[2]), 0), Ok(1));
    assert_eq!(
        s.media(&packet(5, 1024, frames[1]), 0),
        Err(MediaError::Late)
    );
    assert!(s.output.queued_frames() > before);
    assert_eq!(s.media(&packet(6, 44100, frames[3]), 1_000_000), Ok(1));
    assert_eq!(s.output.queued_frames(), before);
}

#[test]
#[ignore = "sustained synthetic AAC replay for on-device timing"]
fn sustained_aac_playout() {
    use super::audio::LEAD_US;
    use std::time::Instant;
    for (data, rate, blocks) in [(STEREO, 44100, 1279), (NATIVE, 48000, 1176)] {
        let mut set = SET;
        if rate == 48000 {
            set[11..13].copy_from_slice(&[0, 0x84])
        }
        let mut s = start(&set);
        let frames = elements(data);
        let mut timings = Vec::new();
        let mut peak = 0;
        let mut pcm = Vec::new();
        let mut rendered = 0;
        let mut seq = 65000u16;
        let play_at = |block: i64| LEAD_US + block * 1024 * 1_000_000 / 48000;
        let start = Instant::now();
        for i in 0..1176 {
            let arrival = i * 1024 * 1_000_000 / rate + [0, 8000, -8000][i as usize % 3];
            let ts = (i * 1024) as u32;
            let mut frame = frames[i as usize % frames.len()];
            let tick = Instant::now();
            while frame.len() > 660 {
                assert_eq!(
                    s.media(&rtp(seq, ts, &frame[..660]), arrival + LEAD_US),
                    Ok(0)
                );
                frame = &frame[660..];
                seq = seq.wrapping_add(1);
            }
            assert_eq!(s.media(&packet(seq, ts, frame), arrival + LEAD_US), Ok(1));
            seq = seq.wrapping_add(1);
            peak = peak.max(s.output.queued_frames());
            while play_at(rendered) <= arrival + 42_667 {
                s.output.render(1024, play_at(rendered), &mut pcm);
                rendered += 1;
            }
            timings.push(tick.elapsed().as_micros());
        }
        for i in rendered..blocks {
            s.output.render(1024, play_at(i), &mut pcm);
        }
        // The live converter retains 48 source samples of lookahead.
        let tail = if rate == 44100 { 972 } else { 0 };
        if tail > 0 {
            s.output.render(tail, play_at(blocks), &mut pcm);
        }
        let elapsed = start.elapsed();
        assert_eq!(
            s.output.stats.audio_frames,
            blocks as u64 * 1024 + tail as u64
        );
        assert_eq!(s.output.stats.silent_frames, 0);
        assert_eq!(s.output.stats.late_chunks, 0);
        assert_eq!(s.output.stats.underruns, 0);
        assert!(peak < 8192);
        timings.sort_unstable();
        println!(
            "{rate} Hz: {} frames in {elapsed:?}, peak {peak}, p99 {} us, max {} us",
            s.output.stats.audio_frames,
            timings[timings.len() * 99 / 100],
            timings.last().unwrap()
        );
    }
}
