//! Phase 1 of docs/LS9_SOURCES.md: run shairplay as an AirPlay 2 receiver
//! on a desktop and measure what the LS9 player would get.
//!
//! Logs every event the library reports (format, volume, progress,
//! metadata, connects, errors, flushes) and, once a second while audio
//! flows, how the PCM is paced: frames delivered against the wall clock,
//! call sizes and gaps. Optionally writes the audio to a WAV file and, with
//! the `play` feature, plays it on the default output.
//!
//! ```text
//! cargo run --release -- --name "AirPlay 2 Eval" --wav /tmp/ap2.wav
//! cargo run --release --features play -- --play
//! ```
//!
//! The `timed` feature needs a shairplay with the timed-frame API (see
//! README.md). With `--timed` the library hands frames over unpaced with their
//! RTP timestamps; the harness logs each frame's lead against the sender's
//! anchor and, with `--play`, starts playout at the anchored time.

use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(feature = "play")]
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use shairplay::{
    AudioFormat, AudioHandler, AudioSession, RaopServer, ShairplayError, TrackMetadata,
};

#[cfg(feature = "timed")]
mod timed;

/// One clock for every log line.
fn since_start() -> f64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

macro_rules! log {
    ($($arg:tt)*) => { println!("{:9.3} {}", $crate::since_start(), format!($($arg)*)) };
}
#[cfg(feature = "timed")]
pub(crate) use log;

/// Output queue for `--play`. Without timing it plays as soon as samples
/// arrive; with timing it stays silent until `start_at_ns` (Unix ns).
#[cfg(feature = "play")]
#[derive(Default)]
struct Playout {
    queue: std::collections::VecDeque<f32>,
    start_at_ns: Option<u64>,
}

#[cfg(feature = "play")]
type Ring = Arc<Mutex<Playout>>;

struct Options {
    name: String,
    rate: u32,
    wav: Option<PathBuf>,
    pin: Option<String>,
    play: bool,
    timed: bool,
    model: Option<String>,
    /// TXT overrides: `Some` sets, `None` removes (`--txt k=v`, `--no-txt k`).
    txt: Vec<(String, Option<String>)>,
}

fn options() -> Result<Options, String> {
    let mut o = Options {
        name: "AirPlay 2 Eval".into(),
        rate: 48_000,
        wav: None,
        pin: None,
        play: false,
        timed: false,
        model: None,
        txt: Vec::new(),
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--name" => o.name = value()?,
            "--rate" => o.rate = value()?.parse().map_err(|_| "--rate needs a number")?,
            "--wav" => o.wav = Some(value()?.into()),
            "--pin" => o.pin = Some(value()?),
            "--play" => o.play = true,
            "--timed" => o.timed = true,
            "--model" => o.model = Some(value()?),
            "--txt" => {
                let kv = value()?;
                let (k, v) = kv.split_once('=').ok_or("--txt needs key=value")?;
                o.txt.push((k.into(), Some(v.into())));
            }
            "--no-txt" => o.txt.push((value()?, None)),
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(o)
}

/// A locally administered MAC kept across runs, so senders see the same
/// device each time (the library's default is random per run).
fn hwaddr() -> [u8; 6] {
    let dir = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(".config/airplay2-eval");
    let path = dir.join("hwaddr");
    if let Ok(bytes) = std::fs::read(&path)
        && let Ok(mac) = <[u8; 6]>::try_from(bytes.as_slice())
    {
        return mac;
    }
    let mut mac = [0u8; 6];
    if let Ok(mut f) = File::open("/dev/urandom") {
        use std::io::Read;
        let _ = f.read_exact(&mut mac);
    }
    mac[0] = (mac[0] & 0xFC) | 0x02; // locally administered, unicast
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(&path, mac);
    mac
}

/// 16-bit PCM WAV, sizes patched when the session ends.
struct Wav {
    file: File,
    frames: u32,
    channels: u16,
}

impl Wav {
    fn create(path: &PathBuf, channels: u16, rate: u32) -> std::io::Result<Wav> {
        let mut file = File::create(path)?;
        let block = channels * 2;
        let mut h = Vec::with_capacity(44);
        h.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
        h.extend_from_slice(&16u32.to_le_bytes());
        h.extend_from_slice(&1u16.to_le_bytes());
        h.extend_from_slice(&channels.to_le_bytes());
        h.extend_from_slice(&rate.to_le_bytes());
        h.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
        h.extend_from_slice(&block.to_le_bytes());
        h.extend_from_slice(&16u16.to_le_bytes());
        h.extend_from_slice(b"data\0\0\0\0");
        file.write_all(&h)?;
        Ok(Wav {
            file,
            frames: 0,
            channels,
        })
    }

    fn write(&mut self, samples: &[f32]) {
        let bytes: Vec<u8> = samples
            .iter()
            .flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes())
            .collect();
        if self.file.write_all(&bytes).is_ok() {
            self.frames += (samples.len() / usize::from(self.channels)) as u32;
        }
    }
}

impl Drop for Wav {
    fn drop(&mut self) {
        let data = self.frames * u32::from(self.channels) * 2;
        let _ = self.file.seek(SeekFrom::Start(4));
        let _ = self.file.write_all(&(36 + data).to_le_bytes());
        let _ = self.file.seek(SeekFrom::Start(40));
        let _ = self.file.write_all(&data.to_le_bytes());
    }
}

/// Pacing of the PCM the library hands over.
struct Pacing {
    rate: u32,
    channels: usize,
    started: Option<Instant>,
    frames: u64,
    window_start: Instant,
    window_frames: u64,
    calls: u64,
    min_gap_ms: f64,
    max_gap_ms: f64,
    last_call: Option<Instant>,
    min_call: usize,
    max_call: usize,
}

impl Pacing {
    fn new(format: &AudioFormat) -> Pacing {
        Pacing {
            rate: format.sample_rate,
            channels: usize::from(format.channels.max(1)),
            started: None,
            frames: 0,
            window_start: Instant::now(),
            window_frames: 0,
            calls: 0,
            min_gap_ms: f64::MAX,
            max_gap_ms: 0.0,
            last_call: None,
            min_call: usize::MAX,
            max_call: 0,
        }
    }

    fn record(&mut self, samples: usize) {
        let now = Instant::now();
        let frames = samples / self.channels;
        if self.started.is_none() {
            self.started = Some(now);
            log!("first PCM: {frames} frames");
        }
        if let Some(last) = self.last_call {
            let gap = now.duration_since(last).as_secs_f64() * 1000.0;
            self.min_gap_ms = self.min_gap_ms.min(gap);
            self.max_gap_ms = self.max_gap_ms.max(gap);
        }
        self.last_call = Some(now);
        self.frames += frames as u64;
        self.window_frames += frames as u64;
        self.calls += 1;
        self.min_call = self.min_call.min(frames);
        self.max_call = self.max_call.max(frames);
        if now.duration_since(self.window_start).as_secs_f64() >= 1.0 {
            self.report(now);
        }
    }

    /// Like `record`, but tells the caller when a report was written so it can
    /// add its own line for the same window.
    #[cfg(feature = "timed")]
    fn record_quiet(&mut self, samples: usize) -> bool {
        let before = self.window_start;
        self.record(samples);
        self.window_start != before
    }

    fn report(&mut self, now: Instant) {
        let window = now.duration_since(self.window_start).as_secs_f64();
        let elapsed = self
            .started
            .map_or(0.0, |s| now.duration_since(s).as_secs_f64());
        // Delivered audio minus wall time since the first PCM: positive means
        // the library runs ahead of real time (buffering is ours), negative
        // behind (an underrun risk).
        let ahead_ms = (self.frames as f64 / f64::from(self.rate) - elapsed) * 1000.0;
        log!(
            "pacing: {:.0} frames/s over {:.2} s, {} calls ({}-{} frames, gaps {:.1}-{:.1} ms), \
             delivered {:.3} s in {:.3} s (ahead {:+.1} ms)",
            self.window_frames as f64 / window,
            window,
            self.calls,
            self.min_call,
            self.max_call,
            self.min_gap_ms,
            self.max_gap_ms,
            self.frames as f64 / f64::from(self.rate),
            elapsed,
            ahead_ms
        );
        self.window_start = now;
        self.window_frames = 0;
        self.calls = 0;
        self.min_gap_ms = f64::MAX;
        self.max_gap_ms = 0.0;
        self.min_call = usize::MAX;
        self.max_call = 0;
    }
}

/// AirPlay volume in dB (0 max, -30 lowest audible step, -144 mute) as a
/// linear gain the sessions apply. In the player this maps to the speaker's
/// own volume instead.
fn gain_from_db(db: f32) -> f32 {
    if db <= -100.0 {
        0.0
    } else {
        10f32.powf(db / 20.0)
    }
}

struct Session {
    gain: Arc<AtomicU32>,
    scratch: Vec<f32>,
    pacing: Pacing,
    wav: Option<Wav>,
    #[cfg(feature = "play")]
    ring: Option<Ring>,
    #[cfg(feature = "timed")]
    timing: Option<timed::Timing>,
}

impl Session {
    /// Apply the volume, write the WAV and queue for playback.
    fn output(&mut self, samples: &[f32], _fill_samples: usize, _start_at_ns: Option<u64>) {
        let gain = f32::from_bits(self.gain.load(Ordering::Relaxed));
        self.scratch.clear();
        self.scratch.extend(samples.iter().map(|s| s * gain));
        let samples = self.scratch.as_slice();
        if let Some(wav) = &mut self.wav {
            wav.write(samples);
        }
        #[cfg(feature = "play")]
        if let Some(ring) = &self.ring {
            let mut ring = ring.lock().unwrap();
            if ring.queue.is_empty() && _start_at_ns.is_some() {
                ring.start_at_ns = _start_at_ns;
            }
            ring.queue.extend(std::iter::repeat_n(0.0, _fill_samples));
            ring.queue.extend(samples);
        }
    }

    #[cfg(feature = "timed")]
    fn clear_output(&mut self) {
        #[cfg(feature = "play")]
        if let Some(ring) = &self.ring {
            let mut ring = ring.lock().unwrap();
            ring.queue.clear();
            ring.start_at_ns = None;
        }
    }
}

impl AudioSession for Session {
    fn audio_process(&mut self, samples: &[f32]) {
        self.pacing.record(samples.len());
        self.output(samples, 0, None);
    }

    fn audio_flush(&mut self) {
        log!("flush (seek or skip)");
        self.pacing.started = None;
        self.pacing.frames = 0;
    }

    #[cfg(feature = "timed")]
    fn audio_frame(&mut self, frame: &shairplay::AudioFrame<'_>) {
        let Some(timing) = self.timing.as_mut() else {
            self.audio_process(frame.samples);
            return;
        };
        let placement = timing.frame(frame);
        let report = self.pacing.record_quiet(frame.samples.len());
        if report && let Some(t) = self.timing.as_mut() {
            t.report();
        }
        if placement.drop {
            return;
        }
        // Without an anchor, fall back to a fixed one-second buffer.
        let start_at = placement
            .play_at_ns
            .or_else(|| Some(timed::now_ns() + 1_000_000_000));
        let fill = placement.fill_frames * self.pacing.channels;
        self.output(frame.samples, fill, start_at);
    }

    #[cfg(feature = "timed")]
    fn audio_anchor(&mut self, anchor: Option<shairplay::Anchor>) {
        if let Some(t) = self.timing.as_mut() {
            t.anchor(anchor);
        }
        if anchor.is_none() {
            if let Some(t) = self.timing.as_mut() {
                t.reset();
            }
            self.clear_output();
        }
    }

    #[cfg(feature = "timed")]
    fn audio_flush_range(&mut self, range: &shairplay::FlushRange) {
        if let Some(t) = self.timing.as_mut() {
            t.flush(range);
        }
        self.pacing.started = None;
        self.pacing.frames = 0;
        self.clear_output();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.pacing.report(Instant::now());
        #[cfg(feature = "timed")]
        if let Some(t) = self.timing.as_mut() {
            t.report();
        }
        log!("stream ended");
    }
}

struct Handler {
    gain: Arc<AtomicU32>,
    wav: Option<PathBuf>,
    #[cfg(feature = "play")]
    ring: Option<Ring>,
    /// Set once the server is built; shared with every timed session.
    #[cfg(feature = "timed")]
    clock: Option<Arc<std::sync::OnceLock<shairplay::PtpClock>>>,
}

impl AudioHandler for Handler {
    fn audio_init(&self, format: AudioFormat) -> Box<dyn AudioSession> {
        log!(
            "stream: {:?}, {} ch, {} bit, {} Hz",
            format.codec,
            format.channels,
            format.bits,
            format.sample_rate
        );
        let wav = self.wav.as_ref().and_then(|p| {
            Wav::create(p, u16::from(format.channels), format.sample_rate)
                .map_err(|e| log!("wav: {e}"))
                .ok()
        });
        #[cfg(feature = "play")]
        if let Some(ring) = &self.ring {
            let mut ring = ring.lock().unwrap();
            ring.queue.clear();
            ring.start_at_ns = None;
        }
        Box::new(Session {
            gain: Arc::clone(&self.gain),
            scratch: Vec::new(),
            pacing: Pacing::new(&format),
            wav,
            #[cfg(feature = "play")]
            ring: self.ring.clone(),
            #[cfg(feature = "timed")]
            timing: self.clock.as_ref().map(|clock| {
                timed::Timing::new(
                    Arc::clone(clock),
                    format.sample_rate,
                    usize::from(format.channels),
                )
            }),
        })
    }

    fn on_volume(&self, volume: f32) {
        let gain = gain_from_db(volume);
        self.gain.store(gain.to_bits(), Ordering::Relaxed);
        log!("volume: {volume:.1} dB (gain {gain:.3})");
    }

    fn on_metadata(&self, metadata: &TrackMetadata) {
        log!("metadata: {metadata:?}");
    }

    fn on_progress(&self, start: u32, current: u32, end: u32) {
        let s = |rtp: u32| f64::from(rtp.wrapping_sub(start)) / 44_100.0;
        log!("progress: {:.1} / {:.1} s", s(current), s(end));
    }

    fn on_client_connected(&self, addr: &str) {
        log!("connected: {addr}");
    }

    fn on_client_disconnected(&self, addr: &str) {
        log!("disconnected: {addr}");
    }

    fn on_error(&self, error: &ShairplayError) {
        log!("error: {error}");
    }
}

#[cfg(feature = "play")]
fn start_playback(rate: u32) -> Option<(Ring, cpal::Stream)> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let ring: Ring = Arc::new(Mutex::new(Playout::default()));
    let device = cpal::default_host().default_output_device()?;
    let config = cpal::StreamConfig {
        channels: 2,
        sample_rate: rate,
        buffer_size: cpal::BufferSize::Default,
    };
    let feed = Arc::clone(&ring);
    let stream = device
        .build_output_stream(
            config,
            move |out: &mut [f32], _| {
                let mut ring = feed.lock().unwrap();
                if let Some(start) = ring.start_at_ns {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos() as u64;
                    if now < start {
                        out.fill(0.0);
                        return;
                    }
                    ring.start_at_ns = None;
                    log!(
                        "playout started ({} ms after the anchored time)",
                        (now - start) / 1_000_000
                    );
                }
                for s in out.iter_mut() {
                    *s = ring.queue.pop_front().unwrap_or(0.0);
                }
            },
            |e| log!("playback: {e}"),
            None,
        )
        .ok()?;
    stream.play().ok()?;
    Some((ring, stream))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "shairplay=info".into()),
        )
        .init();
    let o = options().map_err(|e| format!("airplay2-eval: {e}"))?;
    let mac = hwaddr();

    #[cfg(feature = "play")]
    let playback = if o.play { start_playback(o.rate) } else { None };
    #[cfg(not(feature = "play"))]
    if o.play {
        return Err("--play needs the `play` feature".into());
    }
    #[cfg(not(feature = "timed"))]
    if o.timed {
        return Err("--timed needs the `timed` feature".into());
    }
    #[cfg(feature = "timed")]
    let clock = o.timed.then(|| Arc::new(std::sync::OnceLock::new()));

    let handler = Arc::new(Handler {
        gain: Arc::new(AtomicU32::new(1.0f32.to_bits())),
        wav: o.wav.clone(),
        #[cfg(feature = "play")]
        ring: playback.as_ref().map(|(ring, _)| Arc::clone(ring)),
        #[cfg(feature = "timed")]
        clock: clock.clone(),
    });
    let mut builder = RaopServer::builder()
        .name(o.name.clone())
        .hwaddr(mac.to_vec())
        .output_sample_rate(o.rate);
    if let Some(pin) = &o.pin {
        builder = builder.pin(pin.clone());
    }
    // The default model is an Apple TV, which iOS shows with a TV icon; a
    // non-Apple model shows a speaker.
    #[cfg(feature = "timed")]
    {
        builder = builder
            .timed_delivery(o.timed)
            .model(o.model.clone().unwrap_or_else(|| "Speaker1,1".into()));
        for (key, value) in &o.txt {
            builder = match value {
                Some(v) => builder.txt_record(key.clone(), v.clone()),
                None => builder.without_txt_record(key.clone()),
            };
        }
    }
    #[cfg(not(feature = "timed"))]
    if o.model.is_some() || !o.txt.is_empty() {
        return Err("--model and --txt need the `timed` feature".into());
    }
    let mut server = builder.build(handler)?;
    #[cfg(feature = "timed")]
    if let Some(clock) = &clock {
        let _ = clock.set(server.ptp_clock());
    }
    server.start().await?;
    log!(
        "AirPlay 2 receiver \"{}\" on port {}, output {} Hz, {} pairing, {} delivery. Ctrl+C to stop",
        o.name,
        server.service_info().port,
        o.rate,
        if o.pin.is_some() { "PIN" } else { "transient" },
        if o.timed { "timed" } else { "paced" }
    );
    tokio::signal::ctrl_c().await?;
    server.stop().await;
    #[cfg(feature = "play")]
    drop(playback);
    Ok(())
}
