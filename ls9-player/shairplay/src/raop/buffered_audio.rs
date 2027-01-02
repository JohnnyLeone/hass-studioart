//! AirPlay 2 buffered audio processor (stream type 103).
//!
//! Receives encrypted AAC packets over TCP, decrypts with ChaCha20-Poly1305,
//! decodes via symphonia, resamples/mixes down, and delivers F32LE PCM through
//! a timed playout buffer.
//!
//! Three concurrent tasks:
//! - **Receiver** (tokio): accepts TCP, decrypts, decodes, buffers by RTP timestamp
//! - **Command handler** (tokio): processes SetRate/Flush/Stop from RTSP thread
//! - **Delivery** (std::thread): timed playout using anchor-based scheduling

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex};
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tracing::{debug, info, warn};

use crate::codec::aac::{AacDecoder, AudioSsrc};
use crate::error::{CodecError, NetworkError, ShairplayError};
use crate::raop::audio_pipeline::{NONCE_TRAIL_LEN, RTP_HEADER_LEN, decrypt_rtp_chacha};
use crate::raop::{AudioCodec, AudioFormat, AudioHandler};
use crate::util::now_ns;

#[derive(Debug, Clone)]
/// Output configuration passed from the server builder.
pub(crate) struct OutputConfig {
    /// Target sample rate, or None for source native rate.
    pub(crate) sample_rate: Option<u32>,
    /// Maximum output channels, or None to pass through.
    pub(crate) max_channels: Option<u8>,
    /// ALAC parameters from the SETUP `audioFormat`, used when the packets'
    /// SSRC is not one of Apple's codec markers (e.g. Music Assistant).
    pub(crate) alac: Option<AlacSetup>,
}

/// ALAC stream parameters announced in SETUP.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AlacSetup {
    pub(crate) sample_rate: u32,
    pub(crate) bit_depth: u8,
    pub(crate) channels: u8,
    pub(crate) samples_per_frame: u32,
}

/// Codec of a buffered stream: which decoder and with which parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Codec {
    Aac {
        sample_rate: u32,
        channels: u8,
    },
    Alac {
        sample_rate: u32,
        channels: u8,
        bit_depth: u8,
        samples_per_frame: u32,
    },
}

impl Codec {
    /// From the packet's SSRC if it is a known marker, else from SETUP.
    fn pick(ssrc: AudioSsrc, alac: Option<AlacSetup>) -> Option<Self> {
        if ssrc.is_aac() {
            return Some(Self::Aac {
                sample_rate: ssrc.sample_rate(),
                channels: ssrc.channels(),
            });
        }
        if ssrc.is_alac() {
            return Some(Self::Alac {
                sample_rate: ssrc.sample_rate(),
                channels: ssrc.channels(),
                bit_depth: ssrc.bit_depth().unwrap_or(16),
                samples_per_frame: alac.map_or(352, |a| a.samples_per_frame),
            });
        }
        alac.map(|a| Self::Alac {
            sample_rate: a.sample_rate,
            channels: a.channels,
            bit_depth: a.bit_depth,
            samples_per_frame: a.samples_per_frame,
        })
    }

    fn sample_rate(self) -> u32 {
        match self {
            Self::Aac { sample_rate, .. } | Self::Alac { sample_rate, .. } => sample_rate,
        }
    }

    fn channels(self) -> u8 {
        match self {
            Self::Aac { channels, .. } | Self::Alac { channels, .. } => channels,
        }
    }
}

/// Decoder for the current codec.
enum Decoder {
    Aac(AacDecoder),
    Alac(crate::codec::alac::AlacDecoder),
}

impl Decoder {
    fn new(codec: Codec) -> Option<Self> {
        match codec {
            Codec::Aac {
                sample_rate,
                channels,
            } => AacDecoder::new(sample_rate, channels).ok().map(Self::Aac),
            Codec::Alac {
                sample_rate,
                channels,
                bit_depth,
                samples_per_frame,
            } => {
                let mut alac =
                    crate::codec::alac::AlacDecoder::new(i32::from(bit_depth), i32::from(channels));
                alac.set_info(&crate::raop::realtime_audio::alac_info(
                    samples_per_frame,
                    bit_depth,
                    channels,
                    sample_rate,
                ));
                Some(Self::Alac(alac))
            }
        }
    }

    /// Decode one packet to interleaved f32 samples.
    fn decode(&mut self, data: &[u8]) -> Option<Vec<f32>> {
        match self {
            Self::Aac(dec) => dec.decode(data).map(|pcm| {
                pcm.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect()
            }),
            Self::Alac(dec) => dec.decode_frame_f32(data),
        }
    }
}

#[derive(Debug)]
/// Commands sent from the RTSP handler thread to the playout engine.
pub enum PlayoutCommand {
    /// Set playback rate and anchor point. rate=0 means pause.
    SetRate {
        /// RTP timestamp at the anchor point.
        anchor_rtp: u32,
        /// Network time at the anchor point (ns).
        anchor_time_ns: u64,
        /// Playback rate (1 = playing, 0 = paused).
        rate: u32,
    },
    /// Flush buffered frames in the given RTP timestamp range.
    Flush {
        /// First timestamp to flush.
        from_seq: u32,
        /// Last timestamp to flush.
        until_seq: u32,
    },
    /// Drop audio in a range (timed delivery: forwarded to the session as-is).
    FlushRange(crate::raop::FlushRange),
    /// Stop playback and tear down.
    Stop,
}

/// Events for the timed-delivery thread, which owns the [`AudioSession`](crate::raop::AudioSession).
enum TimedEvent {
    Connected,
    Format {
        sample_rate: u32,
        channels: u8,
        /// Source sample rate, the unit of RTP timestamps.
        rtp_rate: u32,
    },
    Frame {
        rtp: u32,
        sequence: u32,
        samples: Vec<f32>,
    },
    Anchor(Option<crate::raop::Anchor>),
    Flush(crate::raop::FlushRange),
    Stop,
}

/// Where the receiver puts decoded frames.
enum FrameSink {
    /// The library's own paced playout buffer.
    Paced(Arc<(Mutex<PlayoutState>, Condvar)>),
    /// Straight to the session, with timing (no local pacing).
    Timed(std::sync::mpsc::Sender<TimedEvent>),
}

impl FrameSink {
    fn format(&self, sample_rate: u32, channels: u8, rtp_rate: u32) {
        match self {
            Self::Paced(state) => {
                let (lock, cvar) = &**state;
                let mut s = lock.lock().unwrap();
                s.sample_rate = sample_rate;
                s.channels = channels;
                s.format_changed = true;
                cvar.notify_all();
            }
            Self::Timed(tx) => {
                let _ = tx.send(TimedEvent::Format {
                    sample_rate,
                    channels,
                    rtp_rate,
                });
            }
        }
    }

    fn frame(&self, rtp: u32, sequence: u32, samples: Vec<f32>) {
        match self {
            Self::Paced(state) => {
                let (lock, cvar) = &**state;
                let mut s = lock.lock().unwrap();
                s.buffer.insert(rtp, samples);
                cvar.notify_all();
            }
            Self::Timed(tx) => {
                let _ = tx.send(TimedEvent::Frame {
                    rtp,
                    sequence,
                    samples,
                });
            }
        }
    }

    fn ended(&self) {
        match self {
            Self::Paced(state) => {
                let (lock, cvar) = &**state;
                if let Ok(mut s) = lock.lock() {
                    s.stopped = true;
                    s.buffer.clear();
                    cvar.notify_all();
                }
            }
            Self::Timed(tx) => {
                let _ = tx.send(TimedEvent::Stop);
            }
        }
    }
}

struct PlayoutState {
    buffer: BTreeMap<u32, Vec<f32>>, // rtp_timestamp → F32 PCM samples
    anchor_rtp: u32,
    anchor_local_ns: u64,
    rate: u32,
    sample_rate: u32,
    channels: u8,
    stopped: bool,
    format_changed: bool,
}

/// TCP listener for buffered audio. Binds a port and spawns the processing pipeline.
pub(crate) struct BufferedAudioProcessor {
    /// TCP listener waiting for the iPhone to connect.
    pub(crate) listener: TcpListener,
    pub(crate) control_peer: std::net::IpAddr,
}

impl BufferedAudioProcessor {
    /// Start the processing pipeline. Returns a command sender for playback control.
    pub(crate) fn start(
        self,
        shk: [u8; 32],
        output_config: OutputConfig,
        handler: Arc<dyn AudioHandler>,
        timed: bool,
    ) -> tokio::sync::mpsc::UnboundedSender<PlayoutCommand> {
        if timed {
            return self.start_timed(shk, output_config, handler);
        }
        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let default_sr = output_config.sample_rate.unwrap_or(44100);

        let state = Arc::new((
            Mutex::new(PlayoutState {
                buffer: BTreeMap::new(),
                anchor_rtp: 0,
                anchor_local_ns: 0,
                rate: 0,
                sample_rate: default_sr,
                channels: 2,
                stopped: false,
                format_changed: false,
            }),
            Condvar::new(),
        ));

        // Delivery thread
        let state2 = state.clone();
        let handler2 = handler.clone();
        let output_config2 = output_config.clone();
        std::thread::spawn(move || {
            delivery_loop(state2, handler2, output_config2);
        });

        // Command handler
        let state3 = state.clone();
        let mut cmd_rx = cmd_rx;
        tokio::spawn(async move {
            while let Some(cmd) = cmd_rx.recv().await {
                let (lock, cvar) = &*state3;
                let mut s = lock.lock().unwrap();
                match cmd {
                    PlayoutCommand::SetRate {
                        anchor_rtp,
                        anchor_time_ns: _,
                        rate,
                    } => {
                        s.anchor_rtp = anchor_rtp;
                        let was_paused = s.rate == 0;
                        s.rate = rate;
                        if rate == 0 {
                            info!("Playout paused");
                        } else {
                            // Set anchor so the earliest buffered frame is deliverable
                            // with a small lead time for smooth playback
                            if let Some(&first_ts) = s.buffer.keys().next() {
                                let lead_frames = s.sample_rate / 10; // 100ms lead
                                s.anchor_rtp = first_ts.wrapping_sub(lead_frames);
                            }
                            s.anchor_local_ns = now_ns();
                            let stale: Vec<u32> = s
                                .buffer
                                .keys()
                                .filter(|&&ts| (s.anchor_rtp.wrapping_sub(ts) as i32) > 0)
                                .copied()
                                .collect();
                            if !stale.is_empty() {
                                debug!(discarded = stale.len(), "Discarded stale frames");
                            }
                            for k in stale {
                                s.buffer.remove(&k);
                            }
                            if was_paused {
                                info!(anchor_rtp, "Playout started");
                            }
                        }
                        cvar.notify_all();
                    }
                    PlayoutCommand::Flush {
                        from_seq,
                        until_seq,
                    } => {
                        let keys: Vec<u32> = s
                            .buffer
                            .keys()
                            .filter(|&&ts| ts >= from_seq && ts <= until_seq)
                            .copied()
                            .collect();
                        for k in &keys {
                            s.buffer.remove(k);
                        }
                        debug!(flushed = keys.len(), "Flushed");
                    }
                    PlayoutCommand::FlushRange(_) => {}
                    PlayoutCommand::Stop => {
                        s.stopped = true;
                        s.buffer.clear();
                        cvar.notify_all();
                        break;
                    }
                }
            }
        });

        // Receiver task
        let state4 = state.clone();

        tokio::spawn(async move {
            let (stream, addr) = match self.listener.accept().await {
                Ok(s) => s,
                Err(e) => {
                    warn!("Buffered audio accept failed: {e}");
                    handler.on_error(&ShairplayError::Network(NetworkError::Io(e)));
                    return;
                }
            };
            info!(%addr, "Buffered audio client connected");
            receive_loop(
                stream,
                &shk,
                output_config,
                FrameSink::Paced(state4),
                &handler,
            )
            .await;
        });

        cmd_tx
    }

    /// Timed delivery: decoded frames, anchors and flushes go straight to the
    /// session; the application schedules playout.
    fn start_timed(
        self,
        shk: [u8; 32],
        output_config: OutputConfig,
        handler: Arc<dyn AudioHandler>,
    ) -> tokio::sync::mpsc::UnboundedSender<PlayoutCommand> {
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let default_sr = output_config.sample_rate.unwrap_or(44100);

        let handler2 = handler.clone();
        std::thread::spawn(move || timed_delivery_loop(event_rx, handler2, default_sr));

        let events_for_receiver = event_tx.clone();
        let receiver = tokio::spawn(async move {
            let (stream, addr) = match self.listener.accept().await {
                Ok(s) => s,
                Err(e) => {
                    warn!("Buffered audio accept failed: {e}");
                    handler.on_error(&ShairplayError::Network(NetworkError::Io(e)));
                    return;
                }
            };
            info!(%addr, "Buffered audio client connected (timed delivery)");
            handler.on_playback_stage("buffered_tcp");
            if addr.ip() == self.control_peer
                && events_for_receiver.send(TimedEvent::Connected).is_err()
            {
                return;
            }
            receive_loop(
                stream,
                &shk,
                output_config,
                FrameSink::Timed(events_for_receiver),
                &handler,
            )
            .await;
        });

        let events = event_tx.clone();
        let receiver = receiver.abort_handle();
        tokio::spawn(async move {
            while let Some(cmd) = cmd_rx.recv().await {
                let event = match cmd {
                    PlayoutCommand::SetRate {
                        anchor_rtp,
                        anchor_time_ns,
                        rate,
                    } => TimedEvent::Anchor((rate & 1 != 0).then_some(crate::raop::Anchor {
                        rtp: anchor_rtp,
                        master_ns: anchor_time_ns,
                        // Filled in by the delivery loop, in order with the format.
                        rtp_rate: 0,
                    })),
                    PlayoutCommand::Flush {
                        from_seq,
                        until_seq,
                    } => TimedEvent::Flush(crate::raop::FlushRange {
                        from_sequence: Some(from_seq),
                        until_sequence: Some(until_seq),
                        ..Default::default()
                    }),
                    PlayoutCommand::FlushRange(range) => TimedEvent::Flush(range),
                    PlayoutCommand::Stop => {
                        let _ = events.send(TimedEvent::Stop);
                        break;
                    }
                };
                if events.send(event).is_err() {
                    break;
                }
            }
            // Stopped, or the connection that owned the stream is gone.
            receiver.abort();
        });

        cmd_tx
    }
}

/// Timed delivery thread: owns the session and applies events in arrival order.
fn timed_delivery_loop(
    events: std::sync::mpsc::Receiver<TimedEvent>,
    handler: Arc<dyn AudioHandler>,
    default_sample_rate: u32,
) {
    let mut session: Option<Box<dyn crate::raop::AudioSession>> = None;
    let mut format = AudioFormat {
        codec: AudioCodec::Pcm,
        bits: 32,
        channels: 2,
        sample_rate: default_sample_rate,
    };
    let mut format_changed = true;
    // The source sample rate. An anchor often precedes the first packet,
    // so its rate is applied here, once the format is known.
    let mut source_rate = 44100;
    // Latest anchor, replayed to a session created after it arrived.
    let mut anchor: Option<crate::raop::Anchor> = None;
    let mut active = Some(Arc::new(()));

    while let Ok(event) = events.recv() {
        match event {
            TimedEvent::Connected => {
                if let Some(token) = &active {
                    handler.on_buffered_connect(Arc::downgrade(token));
                }
            }
            TimedEvent::Format {
                sample_rate,
                channels,
                rtp_rate,
            } => {
                if rtp_rate != source_rate {
                    source_rate = rtp_rate;
                    anchor = anchor.map(|a| crate::raop::Anchor { rtp_rate, ..a });
                    if let (Some(sess), Some(_)) = (session.as_mut(), anchor) {
                        sess.audio_anchor(anchor);
                    }
                }
                if sample_rate != format.sample_rate || channels != format.channels {
                    format.sample_rate = sample_rate;
                    format.channels = channels;
                    format_changed = true;
                }
            }
            TimedEvent::Frame {
                rtp,
                sequence,
                samples,
            } => {
                if session.is_none() || format_changed {
                    format_changed = false;
                    info!(?format, "Audio session initialized (timed delivery)");
                    let mut sess = handler.audio_init(format);
                    if anchor.is_some() {
                        sess.audio_anchor(anchor);
                    }
                    session = Some(sess);
                }
                if let Some(sess) = session.as_mut() {
                    sess.audio_frame(&crate::raop::AudioFrame {
                        samples: &samples,
                        rtp,
                        sequence: Some(sequence),
                    });
                }
            }
            TimedEvent::Anchor(new) => {
                if new.is_none() {
                    active = None;
                }
                let new = new.map(|a| crate::raop::Anchor {
                    rtp_rate: source_rate,
                    ..a
                });
                anchor = new;
                if let Some(sess) = session.as_mut() {
                    sess.audio_anchor(new);
                }
            }
            TimedEvent::Flush(range) => {
                active = None;
                if let Some(sess) = session.as_mut() {
                    sess.audio_flush_range(&range);
                }
            }
            TimedEvent::Stop => break,
        }
    }
    info!("Timed delivery loop ended");
}

/// TCP receive loop: reads length-prefixed packets, decrypts, decodes, buffers.
async fn receive_loop(
    mut stream: TcpStream,
    shk: &[u8; 32],
    output_config: OutputConfig,
    sink: FrameSink,
    handler: &Arc<dyn AudioHandler>,
) {
    use chacha20poly1305::{ChaCha20Poly1305, KeyInit};

    let cipher = ChaCha20Poly1305::new(shk.into());
    let mut len_buf = [0u8; 2];
    let mut decoder: Option<Decoder> = None;
    let mut current: Option<Codec> = None;
    let mut logged_ssrc = false;
    let mut stream_resampler: Option<crate::codec::resample::StreamResampler> = None;
    let mut source_channels: u8 = 2;
    let mut output_channels: u8 = 2;

    loop {
        if stream.read_exact(&mut len_buf).await.is_err() {
            break;
        }
        let total_len = u16::from_be_bytes(len_buf) as usize;
        if total_len < 2 {
            break;
        }

        let mut packet = vec![0u8; total_len - 2];
        if stream.read_exact(&mut packet).await.is_err() {
            break;
        }
        if packet.len() <= RTP_HEADER_LEN + NONCE_TRAIL_LEN {
            continue;
        }

        // Decrypt the ChaCha20-Poly1305 RTP frame first: the SSRC that
        // selects the codec is authenticated with it.
        let Some(plaintext) = decrypt_rtp_chacha(&cipher, &packet) else {
            debug!("Audio decrypt failed");
            continue;
        };

        // Buffered packets carry a 24-bit sequence number in bytes 1..4.
        let sequence = u32::from_be_bytes([0, packet[1], packet[2], packet[3]]);
        let timestamp = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
        let ssrc_val = u32::from_be_bytes([packet[8], packet[9], packet[10], packet[11]]);
        let ssrc = AudioSsrc::from_u32(ssrc_val);
        let codec = Codec::pick(ssrc, output_config.alac);
        if !logged_ssrc {
            logged_ssrc = true;
            info!(ssrc = format!("{ssrc_val:08x}"), known = ?ssrc, ?codec, "Buffered audio first packet");
        }

        // Detect format change
        if let Some(codec) = codec
            && current != Some(codec)
        {
            current = Some(codec);
            let src_sr = codec.sample_rate();
            let src_ch = codec.channels();
            info!(?codec, "Audio format detected");
            let name = match codec {
                Codec::Aac { .. } => "AAC",
                Codec::Alac { .. } => "ALAC",
            };
            handler.on_input_format("buffered", name, src_sr, src_ch);

            decoder = Decoder::new(codec);
            if decoder.is_none() {
                warn!("Failed to create decoder for {:?}", codec);
                handler.on_error(&ShairplayError::Codec(CodecError::UnsupportedFormat(
                    format!("decoder init failed ({codec:?})"),
                )));
            }

            let target_sr = output_config.sample_rate.unwrap_or(src_sr);
            let target_ch = output_config
                .max_channels
                .map(|max| src_ch.min(max))
                .unwrap_or(src_ch);

            stream_resampler =
                crate::codec::resample::StreamResampler::new(src_sr, target_sr, target_ch as usize);
            if stream_resampler.is_some() {
                debug!(from = src_sr, to = target_sr, "Resampler initialized");
            }

            source_channels = src_ch;
            output_channels = target_ch;
            // Signal format change to the delivery side.
            sink.format(target_sr, target_ch, src_sr);
        }

        // Decode
        let pcm = decoder.as_mut().and_then(|dec| dec.decode(&plaintext));

        if let Some(samples) = pcm {
            // Mix down + resample to the output format.
            let samples = crate::codec::resample::mixdown_and_resample(
                samples,
                source_channels,
                output_channels,
                &mut stream_resampler,
            );

            sink.frame(timestamp, sequence, samples);
        }
    }
    debug!("Buffered audio receive loop ended");
    sink.ended();
}

/// Timed playout delivery thread. Wakes on condvar, delivers due frames to AudioSession.
fn delivery_loop(
    state: Arc<(Mutex<PlayoutState>, Condvar)>,
    handler: Arc<dyn AudioHandler>,
    _output_config: OutputConfig,
) {
    let (lock, cvar) = &*state;
    let mut session: Option<Box<dyn crate::raop::AudioSession>> = None;

    loop {
        let mut s = lock.lock().unwrap();

        while !s.stopped && (s.rate == 0 || s.buffer.is_empty()) {
            s = cvar.wait(s).unwrap();
        }
        if s.stopped {
            break;
        }

        // Lazy init or reinit session on format change
        if session.is_none() || s.format_changed {
            s.format_changed = false;
            let format = AudioFormat {
                codec: AudioCodec::Pcm,
                bits: 32,
                channels: s.channels,
                sample_rate: s.sample_rate,
            };
            info!(?format, "Audio session initialized");
            session = Some(handler.audio_init(format));
        }

        let now = now_ns();
        let elapsed_ns = now.saturating_sub(s.anchor_local_ns);
        let elapsed_frames = (elapsed_ns as u128 * s.sample_rate as u128 / 1_000_000_000) as u32;
        let target_rtp = s.anchor_rtp.wrapping_add(elapsed_frames);

        let ready: Vec<(u32, Vec<f32>)> = s
            .buffer
            .iter()
            .filter(|(ts, _)| (target_rtp.wrapping_sub(**ts) as i32) >= 0)
            .map(|(&ts, data)| (ts, data.clone()))
            .collect();

        for (ts, _) in &ready {
            s.buffer.remove(ts);
        }
        drop(s);

        if let Some(ref mut sess) = session {
            for (rtp, frame) in &ready {
                sess.audio_frame(&crate::raop::AudioFrame {
                    samples: frame,
                    rtp: *rtp,
                    sequence: None,
                });
            }
        }

        if ready.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    info!("Delivery loop ended");
}

#[cfg(test)]
mod timed_tests {
    use super::*;
    use crate::raop::{Anchor, AudioFrame, AudioSession, FlushRange};

    #[derive(Default)]
    struct Log {
        inits: Vec<AudioFormat>,
        events: Vec<String>,
        preparation: Option<std::sync::Weak<()>>,
        rates: Vec<u32>,
        inputs: Vec<u32>,
    }

    struct Handler(Arc<Mutex<Log>>);
    struct Session(Arc<Mutex<Log>>);

    impl AudioHandler for Handler {
        fn on_input_format(&self, _: &str, _: &str, rate: u32, _: u8) {
            self.0.lock().unwrap().inputs.push(rate);
        }

        fn on_buffered_connect(&self, active: std::sync::Weak<()>) {
            assert!(active.upgrade().is_some());
            self.0.lock().unwrap().preparation = Some(active);
        }

        fn audio_init(&self, format: AudioFormat) -> Box<dyn AudioSession> {
            self.0.lock().unwrap().inits.push(format);
            Box::new(Session(self.0.clone()))
        }
    }
    impl AudioSession for Session {
        fn audio_process(&mut self, _samples: &[f32]) {
            self.0.lock().unwrap().events.push("process".into());
        }
        fn audio_frame(&mut self, f: &AudioFrame<'_>) {
            self.0.lock().unwrap().events.push(format!(
                "frame rtp={} seq={:?} n={}",
                f.rtp,
                f.sequence,
                f.samples.len()
            ));
        }
        fn audio_anchor(&mut self, a: Option<Anchor>) {
            if let Some(a) = a {
                self.0.lock().unwrap().rates.push(a.rtp_rate);
            }
            self.0
                .lock()
                .unwrap()
                .events
                .push(format!("anchor {:?}", a.map(|a| (a.rtp, a.master_ns))));
        }
        fn audio_flush_range(&mut self, r: &FlushRange) {
            self.0
                .lock()
                .unwrap()
                .events
                .push(format!("flush {:?}", r.until_rtp));
        }
    }

    #[test]
    fn setup_without_audio_expires_on_pause_flush_or_end() {
        for cancel in [
            TimedEvent::Anchor(None),
            TimedEvent::Flush(FlushRange::default()),
            TimedEvent::Stop,
        ] {
            let log = Arc::new(Mutex::new(Log::default()));
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(TimedEvent::Connected).unwrap();
            tx.send(cancel).unwrap();
            drop(tx);
            timed_delivery_loop(rx, Arc::new(Handler(log.clone())), 44_100);
            let log = log.lock().unwrap();
            assert!(log.inits.is_empty());
            assert!(log.preparation.as_ref().unwrap().upgrade().is_none());
        }
    }

    #[test]
    fn timed_loop_replays_anchor_and_forwards_in_order() {
        let log = Arc::new(Mutex::new(Log::default()));
        let (tx, rx) = std::sync::mpsc::channel();
        let anchor = Anchor {
            rtp: 100,
            master_ns: 7,
            rtp_rate: 44_100,
        };
        tx.send(TimedEvent::Anchor(Some(anchor))).unwrap();
        tx.send(TimedEvent::Format {
            sample_rate: 48_000,
            channels: 2,
            rtp_rate: 44_100,
        })
        .unwrap();
        tx.send(TimedEvent::Frame {
            rtp: 100,
            sequence: 9,
            samples: vec![0.0; 4],
        })
        .unwrap();
        tx.send(TimedEvent::Flush(FlushRange {
            until_rtp: Some(5000),
            ..Default::default()
        }))
        .unwrap();
        tx.send(TimedEvent::Anchor(None)).unwrap();
        tx.send(TimedEvent::Stop).unwrap();

        timed_delivery_loop(rx, Arc::new(Handler(log.clone())), 44_100);

        let log = log.lock().unwrap();
        assert_eq!(log.inits.len(), 1);
        assert_eq!(log.inits[0].sample_rate, 48_000);
        assert_eq!(
            log.events,
            vec![
                "anchor Some((100, 7))",
                "frame rtp=100 seq=Some(9) n=4",
                "flush Some(5000)",
                "anchor None",
            ]
        );
    }

    #[test]
    fn codec_from_ssrc_marker_or_setup() {
        let setup = Some(AlacSetup {
            sample_rate: 44_100,
            bit_depth: 16,
            channels: 2,
            samples_per_frame: 352,
        });
        // Apple's AAC marker wins over the SETUP format.
        assert!(matches!(
            Codec::pick(AudioSsrc::Aac48000F24Stereo, setup),
            Some(Codec::Aac {
                sample_rate: 48_000,
                channels: 2
            })
        ));
        // An unknown SSRC (Music Assistant) falls back to SETUP's ALAC.
        assert_eq!(
            Codec::pick(AudioSsrc::from_u32(0x1234_5678), setup),
            Some(Codec::Alac {
                sample_rate: 44_100,
                channels: 2,
                bit_depth: 16,
                samples_per_frame: 352
            })
        );
        // Apple's ALAC marker decodes as ALAC, not AAC.
        assert!(matches!(
            Codec::pick(AudioSsrc::Alac48000S24Stereo, None),
            Some(Codec::Alac { bit_depth: 24, .. })
        ));
        assert_eq!(Codec::pick(AudioSsrc::None, None), None);
        assert!(Decoder::new(Codec::pick(AudioSsrc::None, setup).unwrap()).is_some());
    }

    #[test]
    fn timed_loop_reinitialises_on_format_change() {
        let log = Arc::new(Mutex::new(Log::default()));
        let (tx, rx) = std::sync::mpsc::channel();
        for (sr, rtp) in [(44_100, 1), (44_100, 2), (48_000, 3)] {
            tx.send(TimedEvent::Format {
                sample_rate: sr,
                channels: 2,
                rtp_rate: sr,
            })
            .unwrap();
            tx.send(TimedEvent::Frame {
                rtp,
                sequence: rtp,
                samples: vec![0.0; 2],
            })
            .unwrap();
        }
        drop(tx);
        timed_delivery_loop(rx, Arc::new(Handler(log.clone())), 44_100);
        let log = log.lock().unwrap();
        assert_eq!(log.inits.len(), 2);
        assert_eq!(log.events.len(), 3);
    }

    const KEY: [u8; 32] = [5; 32];

    async fn connect(
        alac: Option<AlacSetup>,
    ) -> (
        tokio::sync::mpsc::UnboundedSender<PlayoutCommand>,
        TcpStream,
        Arc<Mutex<Log>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let log = Arc::new(Mutex::new(Log::default()));
        let config = OutputConfig {
            sample_rate: None,
            max_channels: Some(2),
            alac,
        };
        let processor = BufferedAudioProcessor {
            listener,
            control_peer: addr.ip(),
        };
        let cmd = processor.start(KEY, config, Arc::new(Handler(log.clone())), true);
        (cmd, TcpStream::connect(addr).await.unwrap(), log)
    }

    async fn send(stream: &mut TcpStream, packet: &[u8]) {
        use tokio::io::AsyncWriteExt;
        let len = (packet.len() + 2) as u16;
        stream.write_all(&len.to_be_bytes()).await.unwrap();
        stream.write_all(packet).await.unwrap();
    }

    async fn wait_for_frame(log: &Mutex<Log>) {
        for _ in 0..400 {
            if log
                .lock()
                .unwrap()
                .events
                .iter()
                .any(|e| e.starts_with("frame"))
            {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("no frame delivered");
    }

    #[tokio::test]
    async fn an_anchor_before_the_first_packet_takes_the_stream_rate() {
        use crate::raop::audio_pipeline::{test_alac, test_packet};
        let (cmd, mut stream, log) = connect(None).await;
        cmd.send(PlayoutCommand::SetRate {
            anchor_rtp: 0,
            anchor_time_ns: 1,
            rate: 1,
        })
        .unwrap();
        // Let the command task handle the anchor first.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let ssrc = AudioSsrc::Alac48000S24Stereo as u32;
        send(&mut stream, &test_packet(&KEY, 0, ssrc, &test_alac(600))).await;
        wait_for_frame(&log).await;
        assert_eq!(log.lock().unwrap().rates, [48_000]);
    }

    #[tokio::test]
    async fn unauthenticated_packets_do_not_choose_the_codec() {
        use crate::raop::audio_pipeline::{test_alac, test_packet};
        let (_cmd, mut stream, log) = connect(None).await;
        let forged = test_packet(&[9; 32], 0, AudioSsrc::Aac48000F24Stereo as u32, &[0; 16]);
        send(&mut stream, &forged).await;
        let ssrc = AudioSsrc::Alac44100S16Stereo as u32;
        send(&mut stream, &test_packet(&KEY, 0, ssrc, &test_alac(352))).await;
        wait_for_frame(&log).await;
        assert_eq!(log.lock().unwrap().inputs, [44_100]);
    }
}
