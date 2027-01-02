//! Realtime ALAC audio receiver (stream type 96).
//!
//! Receives UDP packets with RTP headers, decrypts with ChaCha20-Poly1305,
//! decodes ALAC, resamples/mixes down, and delivers f32 PCM immediately.
//!
//! With timed delivery each frame carries its RTP timestamp and sequence
//! number, and the control socket stays open: the sender's sync packets give
//! the RTP <-> PTP master clock anchor, and FLUSH requests arrive as commands.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tracing::{debug, info, warn};

use chacha20poly1305::{ChaCha20Poly1305, KeyInit};

use crate::error::{NetworkError, ShairplayError};
use crate::raop::audio_pipeline::{NONCE_TRAIL_LEN, RTP_HEADER_LEN, decrypt_rtp_chacha};
use crate::raop::buffered_audio::PlayoutCommand;
use crate::raop::{Anchor, AudioCodec, AudioFormat, AudioFrame, AudioHandler, AudioSession};

use crate::codec::resample::StreamResampler;

/// Output configuration for resampling/mixdown.
pub(crate) struct OutputConfig {
    /// Source sample rate from the stream SETUP.
    pub(crate) source_sample_rate: u32,
    /// Source samples per ALAC frame from the stream SETUP.
    pub(crate) samples_per_frame: u32,
    /// Source channel count.
    pub(crate) channels: u8,
    /// Source bit depth.
    pub(crate) bit_depth: u8,
    /// Target sample rate, or None for source native rate.
    pub(crate) sample_rate: Option<u32>,
    /// Maximum output channels, or None to pass through.
    pub(crate) max_channels: Option<u8>,
}

fn alac_decoder_info(config: &OutputConfig) -> [u8; 48] {
    alac_info(
        config.samples_per_frame,
        config.bit_depth,
        config.channels,
        config.source_sample_rate,
    )
}

/// ALAC magic cookie for AirPlay's fixed encoder parameters.
pub(crate) fn alac_info(
    samples_per_frame: u32,
    bit_depth: u8,
    channels: u8,
    sample_rate: u32,
) -> [u8; 48] {
    let mut info = [0u8; 48];
    info[24..28].copy_from_slice(&samples_per_frame.to_be_bytes());
    info[29] = bit_depth;
    info[30] = 40; // pb
    info[31] = 10; // mb
    info[32] = 14; // kb
    info[33] = channels;
    info[34..36].copy_from_slice(&255u16.to_be_bytes());
    info[44..48].copy_from_slice(&sample_rate.to_be_bytes());
    info
}

/// Extra inputs for timed delivery.
pub(crate) struct Timed {
    /// Control socket (the advertised `controlPort`), kept open for sync packets.
    pub(crate) control: UdpSocket,
    /// FLUSH / SETRATEANCHORTI commands from the RTSP handler.
    pub(crate) commands: tokio::sync::mpsc::UnboundedReceiver<PlayoutCommand>,
    /// The sender's address: control packets from anyone else are ignored.
    pub(crate) peer: std::net::IpAddr,
}

/// AirPlay 2 realtime sync packet (payload type 0x57 with the marker bit: 0xD7).
///
/// Layout (checked live against an iPhone, 2026-12-27): bytes 4..8 the RTP
/// timestamp that plays at the master time in 8..16 (nanoseconds), 16..20 the
/// RTP timestamp being sent at that moment (the play timestamp plus the
/// sender's latency, 77175 frames = 1.75 s at 44.1 kHz), 20..28 the master
/// clock id. The master time matched the PTP clock's "now" within a few ms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SyncPacket {
    pub(crate) rtp_play: u32,
    pub(crate) master_ns: u64,
    pub(crate) rtp_sent: u32,
    pub(crate) clock_id: u64,
}

pub(crate) fn parse_sync_packet(buf: &[u8]) -> Option<SyncPacket> {
    if buf.len() < 28 || buf[1] != 0xD7 {
        return None;
    }
    let u32_at = |i: usize| u32::from_be_bytes(buf[i..i + 4].try_into().unwrap());
    let u64_at = |i: usize| u64::from_be_bytes(buf[i..i + 8].try_into().unwrap());
    Some(SyncPacket {
        rtp_play: u32_at(4),
        master_ns: u64_at(8),
        rtp_sent: u32_at(16),
        clock_id: u64_at(20),
    })
}

/// Receive statistics, logged every ten seconds.
struct RxStats {
    packets: u64,
    lost: u64,
    decrypt_failed: u64,
    decode_failed: u64,
    last_sequence: Option<u16>,
    since: std::time::Instant,
}

impl RxStats {
    fn new() -> Self {
        Self {
            packets: 0,
            lost: 0,
            decrypt_failed: 0,
            decode_failed: 0,
            last_sequence: None,
            since: std::time::Instant::now(),
        }
    }

    /// Count a received packet; sequence jumps of up to a second count as loss.
    fn packet(&mut self, sequence: u16) {
        self.packets += 1;
        if let Some(last) = self.last_sequence {
            let step = sequence.wrapping_sub(last);
            if (2..=500).contains(&step) {
                self.lost += u64::from(step - 1);
            }
        }
        self.last_sequence = Some(sequence);
    }

    fn maybe_log(&mut self, reorder: Option<&Reorder>) {
        if self.since.elapsed() < std::time::Duration::from_secs(10) {
            return;
        }
        let expected = self.packets + self.lost;
        let loss_pct = if expected == 0 {
            0.0
        } else {
            self.lost as f64 * 100.0 / expected as f64
        };
        if self.lost + self.decrypt_failed + self.decode_failed > 0 {
            info!(
                packets = self.packets,
                lost = self.lost,
                loss_pct = format!("{loss_pct:.1}"),
                decrypt_failed = self.decrypt_failed,
                decode_failed = self.decode_failed,
                recovered = reorder.map(|r| r.recovered),
                skipped = reorder.map(|r| r.skipped),
                late = reorder.map(|r| r.late),
                "Realtime receive stats (10 s)"
            );
        } else {
            debug!(packets = self.packets, "Realtime receive stats (10 s)");
        }
        let last = self.last_sequence;
        *self = Self::new();
        self.last_sequence = last;
    }
}

/// The session plus the anchor to replay once it exists.
struct Delivery {
    session: Option<Box<dyn AudioSession>>,
    anchor: Option<Anchor>,
}

impl Delivery {
    fn frame(&mut self, frame: AudioFrame<'_>, first: bool) {
        if let Some(sess) = self.session.as_mut() {
            if first && self.anchor.is_none() && !frame.samples.is_empty() {
                sess.audio_prepare();
            }
            sess.audio_frame(&frame);
        }
    }

    fn set_anchor(&mut self, anchor: Option<Anchor>) {
        if self.anchor == anchor {
            return;
        }
        self.anchor = anchor;
        if let Some(sess) = self.session.as_mut() {
            sess.audio_anchor(anchor);
        }
    }
}

/// How long a gap may hold back later packets while a resend is awaited.
/// Senders schedule realtime audio about 1.75 s ahead, so this leaves well over
/// a second for the application.
const REORDER_WINDOW: Duration = Duration::from_millis(500);
/// Ask once more for packets still missing after this long.
const RESEND_RETRY: Duration = Duration::from_millis(200);
/// Largest gap worth asking for (about 0.8 s of audio); larger jumps restart.
const MAX_GAP: u64 = 300;

/// Decoded (not yet resampled) packet waiting for its predecessors.
struct Held {
    rtp: u32,
    pcm: Vec<f32>,
    arrived: Instant,
}

/// Puts realtime packets back in sequence order, tracks which are missing so
/// they can be requested again, and skips gaps that stay open too long.
pub(crate) struct Reorder {
    held: BTreeMap<u64, Held>,
    /// Next sequence number to release (unwrapped).
    next: Option<u64>,
    highest: Option<u64>,
    /// Missing sequence numbers: when last requested and how often.
    missing: BTreeMap<u64, (Instant, u8)>,
    window: Duration,
    pub(crate) recovered: u64,
    pub(crate) skipped: u64,
    pub(crate) late: u64,
}

impl Reorder {
    pub(crate) fn new(window: Duration) -> Self {
        Self {
            held: BTreeMap::new(),
            next: None,
            highest: None,
            missing: BTreeMap::new(),
            window,
            recovered: 0,
            skipped: 0,
            late: 0,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.held.clear();
        self.missing.clear();
        self.next = None;
        self.highest = None;
    }

    /// Unwrap a 16-bit sequence number to the value nearest the highest seen.
    fn unwrap(&self, seq: u16) -> u64 {
        let Some(highest) = self.highest else {
            // Start one wrap up so slightly older packets stay representable.
            return 0x1_0000 + u64::from(seq);
        };
        let candidate = (highest & !0xFFFF) | u64::from(seq);
        if candidate + 0x8000 < highest {
            candidate + 0x1_0000
        } else if candidate > highest + 0x8000 && candidate >= 0x1_0000 {
            candidate - 0x1_0000
        } else {
            candidate
        }
    }

    /// Add a packet. Returns the sequence ranges `(first, count)` to request
    /// again when this packet reveals a gap.
    fn insert(&mut self, seq: u16, rtp: u32, pcm: Vec<f32>, now: Instant) -> Vec<(u16, u16)> {
        let mut seq_x = self.unwrap(seq);
        if let Some(highest) = self.highest
            && seq_x > highest + MAX_GAP
        {
            // A jump too big to repair (sender restarted or long outage).
            debug!(
                from = highest,
                to = seq_x,
                "Realtime sequence jump; restarting reorder"
            );
            self.reset();
            seq_x = self.unwrap(seq);
        }
        let next = *self.next.get_or_insert(seq_x);
        if seq_x < next || self.held.contains_key(&seq_x) {
            self.late += 1;
            return Vec::new();
        }
        if self.missing.remove(&seq_x).is_some() {
            self.recovered += 1;
        }
        let mut requests = Vec::new();
        match self.highest {
            Some(highest) if seq_x > highest + 1 => {
                for m in highest + 1..seq_x {
                    self.missing.insert(m, (now, 1));
                }
                requests.push(((highest + 1) as u16, (seq_x - highest - 1) as u16));
                self.highest = Some(seq_x);
            }
            Some(highest) if seq_x <= highest => {}
            _ => self.highest = Some(seq_x),
        }
        self.held.insert(
            seq_x,
            Held {
                rtp,
                pcm,
                arrived: now,
            },
        );
        requests
    }

    /// Ranges still missing after `RESEND_RETRY` that were asked for once.
    fn retries(&mut self, now: Instant) -> Vec<(u16, u16)> {
        let mut due: Vec<u64> = Vec::new();
        for (&seq, (asked, tries)) in &mut self.missing {
            if *tries == 1 && now.duration_since(*asked) >= RESEND_RETRY {
                *asked = now;
                *tries = 2;
                due.push(seq);
            }
        }
        ranges(&due)
    }

    /// Packets ready in order: everything contiguous from `next`, and past a
    /// gap once the packet after it has waited `window`.
    fn release(&mut self, now: Instant) -> Vec<(u16, u32, Vec<f32>)> {
        let mut out = Vec::new();
        let Some(mut next) = self.next else {
            return out;
        };
        while let Some((&seq, held)) = self.held.first_key_value() {
            if seq != next {
                if now.duration_since(held.arrived) < self.window {
                    break;
                }
                self.skipped += seq - next;
                self.missing.retain(|&m, _| m >= seq);
                next = seq;
            }
            let held = self.held.remove(&seq).expect("first key exists");
            out.push((seq as u16, held.rtp, held.pcm));
            next += 1;
        }
        self.next = Some(next);
        out
    }
}

/// Group sorted sequence numbers into `(first, count)` runs.
fn ranges(seqs: &[u64]) -> Vec<(u16, u16)> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    for &s in seqs {
        match out.last_mut() {
            Some((first, count)) if *first + *count == s => *count += 1,
            _ => out.push((s, 1)),
        }
    }
    out.into_iter()
        .map(|(first, count)| (first as u16, count as u16))
        .collect()
}

/// Resend request (payload type 0x55 with the marker bit): our request number,
/// the first missing sequence number and how many.
fn resend_request(request: u16, first: u16, count: u16) -> [u8; 8] {
    let mut r = [0x80, 0xD5, 0, 0, 0, 0, 0, 0];
    r[2..4].copy_from_slice(&request.to_be_bytes());
    r[4..6].copy_from_slice(&first.to_be_bytes());
    r[6..8].copy_from_slice(&count.to_be_bytes());
    r
}

/// Decoder, resampler and session state for one realtime stream.
struct Receiver {
    handler: Arc<dyn AudioHandler>,
    output_config: OutputConfig,
    cipher: ChaCha20Poly1305,
    decoder: Option<crate::codec::alac::AlacDecoder>,
    resampler: Option<StreamResampler>,
    src_ch: u8,
    out_ch: u8,
    delivery: Delivery,
    /// Timed delivery: put packets back in order and request missing ones.
    reorder: Option<Reorder>,
    stats: RxStats,
    last_rtp: Option<u32>,
}

impl Receiver {
    fn ensure_session(&mut self) {
        if self.delivery.session.is_some() {
            return;
        }
        let src_sr = self.output_config.source_sample_rate;
        self.src_ch = self.output_config.channels;
        let target_sr = self.output_config.sample_rate.unwrap_or(src_sr);
        self.out_ch = self
            .output_config
            .max_channels
            .map(|m| self.src_ch.min(m))
            .unwrap_or(self.src_ch);

        let mut alac = crate::codec::alac::AlacDecoder::new(
            self.output_config.bit_depth as i32,
            self.src_ch as i32,
        );
        alac.set_info(&alac_decoder_info(&self.output_config));
        self.decoder = Some(alac);
        if target_sr != src_sr {
            self.resampler = StreamResampler::new(src_sr, target_sr, self.out_ch as usize);
        }

        let format = AudioFormat {
            codec: AudioCodec::Pcm,
            bits: 32,
            channels: self.out_ch,
            sample_rate: target_sr,
        };
        info!(?format, "Realtime audio session initialized");
        self.handler
            .on_input_format("realtime", "ALAC", src_sr, self.src_ch);
        let mut sess = self.handler.audio_init(format);
        if self.delivery.anchor.is_some() {
            sess.audio_anchor(self.delivery.anchor);
        }
        self.delivery.session = Some(sess);
    }

    /// Decrypt and decode one RTP packet. Returns the resend requests it causes.
    fn ingest(&mut self, packet: &[u8], resent: bool, now: Instant) -> Vec<(u16, u16)> {
        if packet.len() <= RTP_HEADER_LEN + NONCE_TRAIL_LEN {
            return Vec::new();
        }
        let seq = u16::from_be_bytes([packet[2], packet[3]]);
        let rtp = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
        if !resent {
            self.stats.packet(seq);
            self.stats.maybe_log(self.reorder.as_ref());
        }
        // Authenticate first: a stray datagram must not open a session.
        let Some(alac_data) = decrypt_rtp_chacha(&self.cipher, packet) else {
            debug!("Realtime audio decrypt failed");
            self.stats.decrypt_failed += 1;
            return Vec::new();
        };
        self.ensure_session();
        let Some(pcm) = self
            .decoder
            .as_mut()
            .and_then(|d| d.decode_frame_f32(&alac_data))
        else {
            self.stats.decode_failed += 1;
            return Vec::new();
        };

        match self.reorder.as_mut() {
            Some(reorder) => reorder.insert(seq, rtp, pcm, now),
            None => {
                self.deliver(seq, rtp, pcm);
                Vec::new()
            }
        }
    }

    /// Release reordered packets that are ready.
    fn release(&mut self, now: Instant) {
        let ready = match self.reorder.as_mut() {
            Some(reorder) => reorder.release(now),
            None => return,
        };
        for (seq, rtp, pcm) in ready {
            self.deliver(seq, rtp, pcm);
        }
    }

    /// Mix down, resample and hand one packet to the session.
    fn deliver(&mut self, seq: u16, rtp: u32, pcm: Vec<f32>) {
        #[allow(unused_mut)]
        let mut samples = pcm;
        {
            samples = crate::codec::resample::mixdown_and_resample(
                samples,
                self.src_ch,
                self.out_ch,
                &mut self.resampler,
            );
        }
        let first = self.last_rtp.replace(rtp).is_none();
        self.delivery.frame(
            AudioFrame {
                samples: &samples,
                rtp,
                sequence: Some(u32::from(seq)),
            },
            first,
        );
    }
}

/// Run the realtime audio receiver loop.
pub(crate) async fn run(
    socket: UdpSocket,
    shk: [u8; 32],
    handler: Arc<dyn AudioHandler>,
    output_config: OutputConfig,
    timed: Option<Timed>,
) {
    let (control, mut commands, peer) = match timed {
        Some(t) => (Some(t.control), Some(t.commands), Some(t.peer)),
        None => (None, None, None),
    };
    let rtp_rate = output_config.source_sample_rate;
    let mut rx = Receiver {
        handler,
        output_config,
        cipher: ChaCha20Poly1305::new((&shk).into()),
        decoder: None,
        resampler: None,
        src_ch: 2,
        out_ch: 2,
        delivery: Delivery {
            session: None,
            anchor: None,
        },
        reorder: control.as_ref().map(|_| Reorder::new(REORDER_WINDOW)),
        stats: RxStats::new(),
        last_rtp: None,
    };
    let mut control_buf = vec![0u8; 4096];
    let mut buf = vec![0u8; 4096];
    let mut sync_count: u64 = 0;
    // Where the sender's control packets come from: resend requests go there.
    let mut sender_control: Option<SocketAddr> = None;
    let mut request_number: u16 = 0;
    let mut tick = tokio::time::interval(Duration::from_millis(20));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    info!("Realtime ALAC receiver started");

    loop {
        let requests = tokio::select! {
            r = socket.recv(&mut buf) => match r {
                // An empty datagram is valid UDP, not the end of the stream.
                Ok(0) => Vec::new(),
                Ok(n) => rx.ingest(&buf[..n], false, Instant::now()),
                Err(e) => {
                    warn!("Realtime audio recv error: {e}");
                    rx.handler.on_error(&ShairplayError::Network(NetworkError::Io(e)));
                    break;
                }
            },
            r = recv_control(control.as_ref(), &mut control_buf) => {
                let Ok((len, from)) = r else { continue };
                if peer.is_some_and(|p| p.to_canonical() != from.ip().to_canonical()) {
                    continue;
                }
                let packet = &control_buf[..len];
                if packet.len() > 4 && packet[1] == 0xD6 {
                    // Resent audio: the original RTP packet after a 4-byte header.
                    rx.ingest(&packet[4..], true, Instant::now())
                } else {
                    if parse_sync_packet(packet).is_some() {
                        sender_control = Some(from);
                    }
                    on_control_packet(packet, rtp_rate, rx.last_rtp, &mut sync_count, &mut rx.delivery);
                    Vec::new()
                }
            }
            cmd = next_command(commands.as_mut()) => {
                match cmd {
                    // TEARDOWN, or the RTSP connection is gone: the stream
                    // ends and the session is dropped.
                    Some(PlayoutCommand::Stop) | None => {
                        info!("Realtime stream stopped");
                        break;
                    }
                    Some(cmd) => {
                        if matches!(cmd, PlayoutCommand::FlushRange(_))
                            && let Some(reorder) = rx.reorder.as_mut()
                        {
                            reorder.reset();
                        }
                        on_command(cmd, rtp_rate, &mut rx.delivery);
                    }
                }
                continue;
            }
            _ = tick.tick(), if rx.reorder.is_some() => {
                rx.reorder.as_mut().map(|r| r.retries(Instant::now())).unwrap_or_default()
            }
        };

        if let (Some(sock), Some(to)) = (control.as_ref(), sender_control) {
            for (first, count) in requests {
                request_number = request_number.wrapping_add(1);
                let req = resend_request(request_number, first, count);
                if let Err(e) = sock.send_to(&req, to).await {
                    debug!("Resend request failed: {e}");
                }
            }
        }
        rx.release(Instant::now());
    }

    debug!("Realtime ALAC receiver ended");
}

/// Receive on the control socket, or never complete without one.
async fn recv_control(
    control: Option<&UdpSocket>,
    buf: &mut [u8],
) -> std::io::Result<(usize, SocketAddr)> {
    match control {
        Some(sock) => sock.recv_from(buf).await,
        None => std::future::pending().await,
    }
}

/// Next RTSP command, or never complete without a channel.
async fn next_command(
    commands: Option<&mut tokio::sync::mpsc::UnboundedReceiver<PlayoutCommand>>,
) -> Option<PlayoutCommand> {
    match commands {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

fn on_control_packet(
    packet: &[u8],
    rtp_rate: u32,
    last_rtp: Option<u32>,
    sync_count: &mut u64,
    delivery: &mut Delivery,
) {
    let Some(sync) = parse_sync_packet(packet) else {
        debug!(
            len = packet.len(),
            kind = packet.get(1).copied().unwrap_or(0),
            "Realtime control packet (not sync)"
        );
        return;
    };
    *sync_count += 1;
    // The first packets are logged in full so the layout can be checked against
    // the audio RTP timestamps and the PTP clock.
    // Newest audio relative to the frame now being sent: about 0 when the
    // layout is right.
    let behind_frames = last_rtp.map(|r| r.wrapping_sub(sync.rtp_sent) as i32);
    if *sync_count <= 5 {
        info!(
            raw = %hex(&packet[..packet.len().min(32)]),
            rtp_play = sync.rtp_play,
            rtp_sent = sync.rtp_sent,
            master_ns = sync.master_ns,
            clock_id = format!("{:016x}", sync.clock_id),
            last_audio_minus_rtp_sent = ?behind_frames,
            "Realtime sync packet"
        );
    } else {
        debug!(?sync, last_audio_minus_rtp_sent = ?behind_frames, "Realtime sync packet");
    }
    delivery.set_anchor(Some(Anchor {
        rtp: sync.rtp_play,
        master_ns: sync.master_ns,
        rtp_rate,
    }));
}

fn on_command(cmd: PlayoutCommand, rtp_rate: u32, delivery: &mut Delivery) {
    match cmd {
        PlayoutCommand::FlushRange(range) => {
            info!(?range, "Realtime flush");
            if let Some(sess) = delivery.session.as_mut() {
                sess.audio_flush_range(&range);
            }
            // Timing restarts after a flush; wait for the next sync packet.
            delivery.set_anchor(None);
        }
        PlayoutCommand::SetRate {
            anchor_rtp,
            anchor_time_ns,
            rate,
        } => delivery.set_anchor((rate & 1 != 0).then_some(Anchor {
            rtp: anchor_rtp,
            master_ns: anchor_time_ns,
            rtp_rate,
        })),
        PlayoutCommand::Flush { .. } | PlayoutCommand::Stop => {}
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alac_decoder_info_uses_realtime_setup_values() {
        let info = alac_decoder_info(&OutputConfig {
            source_sample_rate: 48_000,
            samples_per_frame: 352,
            channels: 2,
            bit_depth: 16,
            sample_rate: None,
            max_channels: None,
        });

        assert_eq!(u32::from_be_bytes(info[24..28].try_into().unwrap()), 352);
        assert_eq!(info[29], 16);
        assert_eq!(info[30], 40);
        assert_eq!(info[31], 10);
        assert_eq!(info[32], 14);
        assert_eq!(info[33], 2);
        assert_eq!(u16::from_be_bytes(info[34..36].try_into().unwrap()), 255);
        assert_eq!(u32::from_be_bytes(info[44..48].try_into().unwrap()), 48_000);
    }

    #[derive(Default)]
    struct Recorded {
        prepares: usize,
        anchors: Vec<Option<Anchor>>,
        flushes: Vec<crate::raop::FlushRange>,
    }
    struct Rec(Arc<std::sync::Mutex<Recorded>>);
    impl AudioSession for Rec {
        fn audio_prepare(&mut self) {
            self.0.lock().unwrap().prepares += 1;
        }
        fn audio_process(&mut self, _samples: &[f32]) {}
        fn audio_anchor(&mut self, anchor: Option<Anchor>) {
            self.0.lock().unwrap().anchors.push(anchor);
        }
        fn audio_flush_range(&mut self, range: &crate::raop::FlushRange) {
            self.0.lock().unwrap().flushes.push(*range);
        }
    }

    fn sync_bytes() -> Vec<u8> {
        let mut p = vec![0x90, 0xD7, 0x00, 0x07];
        p.extend_from_slice(&1_000_000u32.to_be_bytes());
        p.extend_from_slice(&123_456_789_000u64.to_be_bytes());
        p.extend_from_slice(&1_077_175u32.to_be_bytes());
        p.extend_from_slice(&0x0011_2233_4455_6677u64.to_be_bytes());
        p
    }

    #[test]
    fn only_a_first_realtime_frame_waiting_for_sync_requests_warmup() {
        let frame = AudioFrame {
            samples: &[0.25; 704],
            rtp: 0,
            sequence: Some(1),
        };
        let rec = Arc::new(std::sync::Mutex::new(Recorded::default()));
        let mut delivery = Delivery {
            session: Some(Box::new(Rec(rec.clone()))),
            anchor: None,
        };
        delivery.frame(frame, true);
        delivery.frame(frame, false);
        assert_eq!(rec.lock().unwrap().prepares, 1);
        delivery.set_anchor(Some(Anchor {
            rtp: 0,
            master_ns: 1_000_000_000,
            rtp_rate: 44_100,
        }));
        delivery.frame(frame, true);
        delivery.set_anchor(None);
        delivery.frame(frame, false);
        delivery.frame(
            AudioFrame {
                samples: &[],
                ..frame
            },
            true,
        );
        assert_eq!(rec.lock().unwrap().prepares, 1);
    }

    #[test]
    fn parses_sync_packet_fields() {
        let sync = parse_sync_packet(&sync_bytes()).unwrap();
        assert_eq!(sync.rtp_play, 1_000_000);
        assert_eq!(sync.master_ns, 123_456_789_000);
        assert_eq!(sync.rtp_sent, 1_077_175);
        assert_eq!(sync.clock_id, 0x0011_2233_4455_6677);
    }

    fn seqs(out: &[(u16, u32, Vec<f32>)]) -> Vec<u16> {
        out.iter().map(|(s, _, _)| *s).collect()
    }

    #[test]
    fn reorder_passes_in_order_packets_straight_through() {
        let mut r = Reorder::new(REORDER_WINDOW);
        let t = Instant::now();
        for s in 10..13u16 {
            assert_eq!(r.insert(s, u32::from(s) * 352, vec![0.0], t), []);
        }
        assert_eq!(seqs(&r.release(t)), vec![10, 11, 12]);
    }

    #[test]
    fn reorder_requests_a_gap_and_fills_it_when_resent() {
        let mut r = Reorder::new(REORDER_WINDOW);
        let t = Instant::now();
        r.insert(1, 0, vec![], t);
        r.insert(2, 0, vec![], t);
        assert_eq!(r.insert(5, 0, vec![], t), vec![(3, 2)]);
        assert_eq!(seqs(&r.release(t)), vec![1, 2]);
        r.insert(4, 0, vec![], t);
        assert_eq!(r.release(t), []);
        r.insert(3, 0, vec![], t);
        assert_eq!(seqs(&r.release(t)), vec![3, 4, 5]);
        assert_eq!(r.recovered, 2);
        assert_eq!(r.skipped, 0);
    }

    #[test]
    fn reorder_skips_a_gap_after_the_window() {
        let mut r = Reorder::new(REORDER_WINDOW);
        let t = Instant::now();
        r.insert(1, 0, vec![], t);
        r.insert(3, 0, vec![], t);
        assert_eq!(seqs(&r.release(t)), vec![1]);
        let later = t + REORDER_WINDOW;
        assert_eq!(seqs(&r.release(later)), vec![3]);
        assert_eq!(r.skipped, 1);
        // The resend arriving after the skip is too late.
        r.insert(2, 0, vec![], later);
        assert_eq!(r.late, 1);
        assert_eq!(r.release(later), []);
    }

    #[test]
    fn reorder_handles_sequence_wraparound() {
        let mut r = Reorder::new(REORDER_WINDOW);
        let t = Instant::now();
        for s in [65_534u16, 65_535, 0, 1] {
            assert_eq!(r.insert(s, 0, vec![], t), []);
        }
        assert_eq!(seqs(&r.release(t)), vec![65_534, 65_535, 0, 1]);
        // A gap across the wrap is requested with the wrapped numbers.
        let mut r = Reorder::new(REORDER_WINDOW);
        r.insert(65_534, 0, vec![], t);
        assert_eq!(r.insert(1, 0, vec![], t), vec![(65_535, 2)]);
    }

    #[test]
    fn reorder_retries_once_and_restarts_on_big_jumps() {
        let mut r = Reorder::new(REORDER_WINDOW);
        let t = Instant::now();
        r.insert(1, 0, vec![], t);
        r.insert(4, 0, vec![], t);
        assert_eq!(r.retries(t), []);
        assert_eq!(r.retries(t + RESEND_RETRY), vec![(2, 2)]);
        assert_eq!(r.retries(t + RESEND_RETRY * 3), []);

        r.insert(4 + MAX_GAP as u16 + 10, 0, vec![], t);
        assert_eq!(seqs(&r.release(t)), vec![4 + MAX_GAP as u16 + 10]);
    }

    #[test]
    fn resend_request_layout() {
        assert_eq!(
            resend_request(7, 0x1234, 3),
            [0x80, 0xD5, 0, 7, 0x12, 0x34, 0, 3]
        );
    }

    #[test]
    fn counts_sequence_gaps_as_loss() {
        let mut st = RxStats::new();
        for seq in [65_533u16, 65_534, 1, 2, 2, 3] {
            st.packet(seq);
        }
        // 65535 and 0 missing across the wrap; the duplicate 2 is not loss.
        assert_eq!(st.lost, 2);
        assert_eq!(st.packets, 6);
    }

    #[test]
    fn ignores_other_control_packets() {
        let mut p = sync_bytes();
        p[1] = 0xD6; // resend reply
        assert!(parse_sync_packet(&p).is_none());
        assert!(parse_sync_packet(&sync_bytes()[..20]).is_none());
    }

    #[test]
    fn sync_sets_anchor_and_flush_clears_it() {
        let rec = Arc::new(std::sync::Mutex::new(Recorded::default()));
        let mut d = Delivery {
            session: Some(Box::new(Rec(rec.clone()))),
            anchor: None,
        };
        let mut count = 0;
        on_control_packet(&sync_bytes(), 44_100, Some(1_077_000), &mut count, &mut d);
        // A repeated identical anchor is not re-sent.
        on_control_packet(&sync_bytes(), 44_100, Some(1_077_000), &mut count, &mut d);
        let range = crate::raop::FlushRange {
            until_rtp: Some(2_000_000),
            ..Default::default()
        };
        on_command(PlayoutCommand::FlushRange(range), 44_100, &mut d);

        let r = rec.lock().unwrap();
        assert_eq!(count, 2);
        assert_eq!(
            r.anchors,
            vec![
                Some(Anchor {
                    rtp: 1_000_000,
                    master_ns: 123_456_789_000,
                    rtp_rate: 44_100
                }),
                None
            ]
        );
        assert_eq!(r.flushes, vec![range]);
    }

    #[test]
    fn rate_zero_pauses() {
        let rec = Arc::new(std::sync::Mutex::new(Recorded::default()));
        let mut d = Delivery {
            session: Some(Box::new(Rec(rec.clone()))),
            anchor: None,
        };
        let play = PlayoutCommand::SetRate {
            anchor_rtp: 5,
            anchor_time_ns: 10,
            rate: 1,
        };
        on_command(play, 48_000, &mut d);
        on_command(
            PlayoutCommand::SetRate {
                anchor_rtp: 0,
                anchor_time_ns: 0,
                rate: 0,
            },
            48_000,
            &mut d,
        );
        let r = rec.lock().unwrap();
        assert_eq!(r.anchors.len(), 2);
        assert_eq!(r.anchors[1], None);
    }

    #[test]
    fn unauthenticated_packets_do_not_open_a_session() {
        use crate::raop::audio_pipeline::{test_alac, test_packet};
        struct Count(Arc<std::sync::atomic::AtomicUsize>);
        impl AudioHandler for Count {
            fn audio_init(&self, _: AudioFormat) -> Box<dyn AudioSession> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Box::new(Rec(Arc::default()))
            }
        }
        let opened = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let key = [5u8; 32];
        let mut rx = Receiver {
            handler: Arc::new(Count(opened.clone())),
            output_config: OutputConfig {
                source_sample_rate: 44_100,
                samples_per_frame: 352,
                channels: 2,
                bit_depth: 16,
                sample_rate: None,
                max_channels: None,
            },
            cipher: ChaCha20Poly1305::new((&key).into()),
            decoder: None,
            resampler: None,
            src_ch: 2,
            out_ch: 2,
            delivery: Delivery {
                session: None,
                anchor: None,
            },
            reorder: None,
            stats: RxStats::new(),
            last_rtp: None,
        };
        let now = Instant::now();
        rx.ingest(&test_packet(&[9; 32], 0, 0, &test_alac(352)), false, now);
        assert_eq!(opened.load(std::sync::atomic::Ordering::SeqCst), 0);
        rx.ingest(&test_packet(&key, 0, 0, &test_alac(352)), false, now);
        assert_eq!(opened.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(rx.last_rtp, Some(0));
    }
}
