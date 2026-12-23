//! ALSA PCM ioctl layouts for the LS9, independent of the kernel.
//!
//! Mirrors `pcm_open` and `pcm_write` from AOSP tinyalsa (tools/ssclient/pcm.c),
//! which played audio on `hw:0,0` of build 3957. Structures are the 32-bit
//! layouts: `snd_pcm_hw_params` is 604 bytes, `snd_pcm_sw_params` 104 and
//! `snd_xferi` 12. [`crate::sys`] sends them.

use crate::transport::ioc;

pub const HW_PARAMS_BYTES: usize = 604;
pub const SW_PARAMS_BYTES: usize = 104;

pub const IOCTL_HW_PARAMS: u32 = ioc(3, b'A', 0x11, HW_PARAMS_BYTES as u32);
pub const IOCTL_SW_PARAMS: u32 = ioc(3, b'A', 0x13, SW_PARAMS_BYTES as u32);
pub const IOCTL_PREPARE: u32 = ioc(0, b'A', 0x40, 0);
pub const IOCTL_DROP: u32 = ioc(0, b'A', 0x43, 0);
pub const IOCTL_WRITEI_FRAMES: u32 = ioc(1, b'A', 0x50, 12);
/// `SNDRV_PCM_IOCTL_DELAY`, `_IOR('A', 0x21, snd_pcm_sframes_t)`: frames
/// between the application pointer and the DAC.
pub const IOCTL_DELAY: u32 = ioc(2, b'A', 0x21, 4);

/// The playback device for card 0, device 0.
pub const PLAYBACK_DEVICE: &str = "/dev/snd/pcmC0D0p";

// Parameter numbers from <sound/asound.h>.
const ACCESS: usize = 0;
const FORMAT: usize = 1;
const SUBFORMAT: usize = 2;
const LAST_MASK: usize = 2;
const SAMPLE_BITS: usize = 8;
const FRAME_BITS: usize = 9;
const CHANNELS: usize = 10;
const RATE: usize = 11;
const PERIOD_SIZE: usize = 13;
const PERIODS: usize = 15;
const FIRST_INTERVAL: usize = 8;
const LAST_INTERVAL: usize = 19;

const ACCESS_RW_INTERLEAVED: u32 = 3;
const FORMAT_S32_LE: u32 = 10;
const SUBFORMAT_STD: u32 = 0;
const TSTAMP_ENABLE: u32 = 1;

// Byte offsets in snd_pcm_hw_params: flags, 8 masks of 32 bytes, 21
// intervals of 12 bytes (min, max, flag bits).
const MASKS_AT: usize = 4;
const MASK_BYTES: usize = 32;
const INTERVALS_AT: usize = MASKS_AT + 8 * MASK_BYTES;
const INTERVAL_BYTES: usize = 12;
const INTERVAL_INTEGER: u32 = 1 << 2;

/// What `pcm_open` asks for. ssclient: 48 kHz, 2 ch, `S32_LE`, 4 × 1024.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmConfig {
    pub rate: u32,
    pub channels: u32,
    pub period_size: u32,
    pub period_count: u32,
}

impl PcmConfig {
    pub const LS9: PcmConfig = PcmConfig {
        rate: 48_000,
        channels: 2,
        period_size: 1024,
        period_count: 4,
    };
}

fn put(buf: &mut [u8], at: usize, value: u32) {
    buf[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn get(buf: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]])
}

fn mask_at(n: usize) -> usize {
    MASKS_AT + n * MASK_BYTES
}

fn interval_at(n: usize) -> usize {
    INTERVALS_AT + (n - FIRST_INTERVAL) * INTERVAL_BYTES
}

/// `param_set_mask`: only `bit` set.
fn set_mask(buf: &mut [u8], n: usize, bit: u32) {
    let at = mask_at(n);
    put(buf, at, 0);
    put(buf, at + 4, 0);
    let word = at + (bit as usize / 32) * 4;
    put(buf, word, get(buf, word) | 1 << (bit % 32));
}

/// `param_set_int`: min = max = value, integer.
fn set_int(buf: &mut [u8], n: usize, value: u32) {
    let at = interval_at(n);
    put(buf, at, value);
    put(buf, at + 4, value);
    put(buf, at + 8, get(buf, at + 8) | INTERVAL_INTEGER);
}

/// The `SNDRV_PCM_IOCTL_HW_PARAMS` request tinyalsa builds for `config`,
/// `S32_LE` with read/write interleaved access.
pub fn hw_params(config: PcmConfig) -> [u8; HW_PARAMS_BYTES] {
    let mut buf = [0u8; HW_PARAMS_BYTES];
    // param_init: masks 0..=2 all ones in their first 64 bits, intervals 0..~0.
    for n in 0..=LAST_MASK {
        put(&mut buf, mask_at(n), !0);
        put(&mut buf, mask_at(n) + 4, !0);
    }
    for n in FIRST_INTERVAL..=LAST_INTERVAL {
        put(&mut buf, interval_at(n) + 4, !0);
    }
    set_mask(&mut buf, FORMAT, FORMAT_S32_LE);
    set_mask(&mut buf, SUBFORMAT, SUBFORMAT_STD);
    put(&mut buf, interval_at(PERIOD_SIZE), config.period_size); // param_set_min
    set_int(&mut buf, SAMPLE_BITS, 32);
    set_int(&mut buf, FRAME_BITS, 32 * config.channels);
    set_int(&mut buf, CHANNELS, config.channels);
    set_int(&mut buf, PERIODS, config.period_count);
    set_int(&mut buf, RATE, config.rate);
    set_mask(&mut buf, ACCESS, ACCESS_RW_INTERLEAVED);
    buf
}

/// `param_get_int` after the kernel refined the request: the max of an
/// integer interval, otherwise 0.
fn get_int(buf: &[u8], n: usize) -> u32 {
    let at = interval_at(n);
    if get(buf, at + 8) & INTERVAL_INTEGER != 0 {
        get(buf, at + 4)
    } else {
        0
    }
}

/// Period size and count the kernel chose.
pub fn refined(buf: &[u8; HW_PARAMS_BYTES]) -> (u32, u32) {
    (get_int(buf, PERIOD_SIZE), get_int(buf, PERIODS))
}

/// The `SNDRV_PCM_IOCTL_SW_PARAMS` request tinyalsa builds for a playback
/// stream: start at half the buffer, stop on underrun of the whole buffer.
pub fn sw_params(period_size: u32, period_count: u32) -> [u8; SW_PARAMS_BYTES] {
    let buffer = period_size * period_count;
    // LONG_MAX of the 32-bit target.
    let long_max = i32::MAX as u64;
    let mut boundary = u64::from(buffer.max(1));
    while boundary * 2 <= long_max - u64::from(buffer) {
        boundary *= 2;
    }
    let mut buf = [0u8; SW_PARAMS_BYTES];
    put(&mut buf, 0, TSTAMP_ENABLE); // tstamp_mode
    put(&mut buf, 4, 1); // period_step
    put(&mut buf, 12, 1); // avail_min
    put(&mut buf, 16, period_size / 2); // xfer_align, for old kernels
    put(&mut buf, 20, buffer / 2); // start_threshold
    put(&mut buf, 24, buffer); // stop_threshold
    put(&mut buf, 36, boundary as u32);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_the_32_bit_arm_kernel() {
        assert_eq!(IOCTL_HW_PARAMS, 0xC25C_4111);
        assert_eq!(IOCTL_SW_PARAMS, 0xC068_4113);
        assert_eq!(IOCTL_PREPARE, 0x4140);
        assert_eq!(IOCTL_DROP, 0x4143);
        assert_eq!(IOCTL_WRITEI_FRAMES, 0x400C_4150);
        assert_eq!(IOCTL_DELAY, 0x8004_4121);
    }

    #[test]
    fn hw_params_layout_matches_tinyalsa() {
        let p = hw_params(PcmConfig::LS9);
        assert_eq!(get(&p, 0), 0); // flags
        assert_eq!((get(&p, 4), get(&p, 8)), (1 << 3, 0)); // access
        assert_eq!((get(&p, 36), get(&p, 40)), (1 << 10, 0)); // format
        assert_eq!((get(&p, 68), get(&p, 72)), (1, 0)); // subformat
        assert_eq!(get(&p, 100), 0); // mask 3 untouched
                                     // intervals start at 260: sample bits 32, frame bits 64, 2 ch, 48 kHz
        assert_eq!([get(&p, 260), get(&p, 264), get(&p, 268)], [32, 32, 4]);
        assert_eq!([get(&p, 272), get(&p, 276)], [64, 64]);
        assert_eq!([get(&p, 284), get(&p, 288)], [2, 2]);
        assert_eq!([get(&p, 296), get(&p, 300)], [48_000, 48_000]);
        // period time open, period size at least 1024, periods exactly 4
        assert_eq!([get(&p, 308), get(&p, 312), get(&p, 316)], [0, !0, 0]);
        assert_eq!([get(&p, 320), get(&p, 324), get(&p, 328)], [1024, !0, 0]);
        assert_eq!([get(&p, 344), get(&p, 348), get(&p, 352)], [4, 4, 4]);
        // last interval (tick time) at 260 + 11 * 12; nothing after it
        assert_eq!(get(&p, 392 + 4), !0);
        assert!(p[404..].iter().all(|&b| b == 0));
    }

    #[test]
    fn refined_reads_integer_intervals_only() {
        let mut p = hw_params(PcmConfig::LS9);
        assert_eq!(refined(&p), (0, 4));
        set_int(&mut p, PERIOD_SIZE, 1024);
        assert_eq!(refined(&p), (1024, 4));
    }

    #[test]
    fn sw_params_match_tinyalsa_defaults() {
        let s = sw_params(1024, 4);
        let words: Vec<u32> = (0..10).map(|i| get(&s, i * 4)).collect();
        assert_eq!(words, [1, 1, 0, 1, 512, 2048, 4096, 0, 0, 0x4000_0000]);
        assert!(s[40..].iter().all(|&b| b == 0));
    }
}
