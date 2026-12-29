//! Public types and traits for the AirPlay server.

use std::sync::Arc;

/// Runtime protocol mode selection.
///
/// When the `ap2` feature is enabled, this controls whether the server
/// advertises itself as an AirPlay 1 (classic) or AirPlay 2 receiver.
/// Both modes share the same RTSP listener — the difference is in mDNS
/// advertisement and feature negotiation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AirPlayMode {
    /// Classic AirPlay 1: ALAC/AAC over RTP, RSA encryption, NTP timing.
    AirPlay1,
    /// AirPlay 2: buffered audio, ChaCha20 encryption, SRP pairing, PTP timing.
    #[default]
    AirPlay2,
}

/// Audio codec type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    /// Decoded PCM (f32 interleaved). Always delivered regardless of AP1/AP2.
    Pcm,
}

/// AirPlay 1 wire codec advertised in the `_raop._tcp` `cn` TXT record.
///
/// The receiver auto-detects the actual codec per connection from the SDP
/// `rtpmap`; this only controls what is *advertised*. When several are
/// advertised, their order is preserved because sender selection policies vary.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ap1Codec {
    /// Raw linear PCM / `L16` (`cn=0`).
    Pcm,
    /// Apple Lossless (`cn=1`).
    Alac,
}

impl Ap1Codec {
    /// The `cn` TXT record digit for this codec.
    pub(crate) const fn txt_value(self) -> &'static str {
        match self {
            Ap1Codec::Pcm => "0",
            Ap1Codec::Alac => "1",
        }
    }
}

/// AirPlay 1 encryption / authentication mode advertised in the `et` TXT record.
///
/// The receiver auto-dispatches on what a sender actually negotiates (RSA
/// `rsaaeskey`, FairPlay `fpaeskey`, or no key at all); this only controls what
/// is *advertised*. Sender preference rules vary, so advertise only modes the
/// deployment intends to accept.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ap1Encryption {
    /// No encryption (`et=0`). Audio passes through undecrypted.
    None,
    /// RSA session-key exchange (`et=1`, `a=rsaaeskey`).
    Rsa,
    /// FairPlay DRM (`et=3`, `POST /fp-setup` + `a=fpaeskey`).
    ///
    /// Requires the `fairplay` feature, which is enabled by default. See
    /// `docs/fairplay-provenance.md` for its provenance.
    #[cfg(feature = "fairplay")]
    FairPlay,
}

impl Ap1Encryption {
    /// The `et` TXT record digit for this mode.
    pub(crate) const fn txt_value(self) -> &'static str {
        match self {
            Ap1Encryption::None => "0",
            Ap1Encryption::Rsa => "1",
            #[cfg(feature = "fairplay")]
            Ap1Encryption::FairPlay => "3",
        }
    }
}

/// Audio format descriptor passed to [`AudioHandler::audio_init`].
#[derive(Debug, Clone, Copy)]
pub struct AudioFormat {
    /// Audio codec (always PCM for decoded output).
    pub codec: AudioCodec,
    /// Bits per sample (always 32 — samples are delivered as `&[f32]`).
    pub bits: u8,
    /// Number of channels.
    pub channels: u8,
    /// Sample rate in Hz.
    pub sample_rate: u32,
}

/// Trait for receiving AirPlay events and creating audio sessions.
///
/// `AudioHandler` is `Send + Sync` — all callbacks can be called from any thread
/// without blocking audio delivery. Metadata, volume, and artwork callbacks are
/// called directly from the RTSP handler thread, never from the audio path.
///
/// A new [`AudioSession`] is created for each audio stream via
/// [`audio_init`](AudioHandler::audio_init). The session only receives PCM samples.
pub trait AudioHandler: Send + Sync + 'static {
    /// Called when a new audio stream starts. Return a session to receive PCM data.
    fn audio_init(&self, format: AudioFormat) -> Box<dyn AudioSession>;

    /// AirPlay stream format before decoding and resampling. The sender
    /// may have transcoded the original media.
    fn on_input_format(&self, _transport: &str, _codec: &str, _rate: u32, _channels: u8) {}

    /// Timing marker for AirPlay 2 setup and transport events. These can
    /// precede audio by seconds or occur without any subsequent playback.
    fn on_playback_stage(&self, _stage: &'static str) {}

    /// Optional warm-up for timed buffered audio. The token expires on
    /// pause, flush or stream end, including before the first decoded frame.
    fn on_buffered_connect(&self, _active: std::sync::Weak<()>) {}

    // --- Metadata events (called from RTSP thread, never blocks audio) ---

    /// Volume change in dB (0.0 = max, -144.0 = mute).
    fn on_volume(&self, _volume: f32) {}
    /// Track metadata (parsed from DMAP).
    fn on_metadata(&self, _metadata: &crate::proto::dmap::TrackMetadata) {}
    /// Album artwork (JPEG or PNG).
    fn on_coverart(&self, _coverart: &[u8]) {}
    /// Playback progress (start, current, end in RTP timestamps at 44100 Hz).
    fn on_progress(&self, _start: u32, _current: u32, _end: u32) {}
    /// A remote control interface is available (AP1 DACP).
    fn on_remote_control(&self, _remote: Arc<dyn RemoteControl>) {}
    /// An AirPlay 2 sender offered DACP remote control: its `DACP-ID`, the
    /// `Active-Remote` token its commands need, and its address. The sender
    /// announces the server as `iTunes_Ctrl_<DACP-ID>._dacp._tcp`.
    fn on_dacp(&self, _dacp_id: &str, _active_remote: &str, _sender: std::net::IpAddr) {}

    // --- Connection lifecycle ---

    /// Called when a client connects.
    fn on_client_connected(&self, _addr: &str) {}
    /// Called when a client disconnects.
    fn on_client_disconnected(&self, _addr: &str) {}
    /// A stream type for a scoped TEARDOWN, or None for the connection.
    fn on_teardown(&self, _stream_type: Option<u64>) {}
    /// The receiver prepared a hardware-backed MFi response. The sender
    /// still needs to accept it before a stream can start.
    fn on_mfi_response(&self, _elapsed: std::time::Duration) {}
    /// Called when the library hits a runtime error on a connection — e.g. a
    /// pairing/pair-verify failure, a FairPlay or session-key decrypt failure, a
    /// rejected stream format, or an audio-decoder init failure. Fired at most
    /// once per failure (never per audio packet). Default: log at warn level.
    fn on_error(&self, error: &crate::error::ShairplayError) {
        tracing::warn!(%error, "AirPlay error");
    }
}

/// Storage for paired device keys. Implement this to persist pairing across restarts.
///
/// Without persistence, iPhones that previously paired will send encrypted data
/// on connect and fail because the server has no cached keys.
pub trait PairingStore: Send + Sync + 'static {
    /// Look up a paired device's Ed25519 public key by device ID.
    fn get(&self, device_id: &str) -> Option<[u8; 32]>;
    /// Save a paired device's Ed25519 public key.
    fn put(&self, device_id: &str, public_key: [u8; 32]);
    /// Remove a paired device.
    fn remove(&self, device_id: &str);

    /// Returns `true` once at least one controller is paired.
    ///
    /// Used to advertise `OneTimePairingRequired` (statusFlags bit 9) only until
    /// the first successful pairing, so already-paired controllers reconnect via
    /// pair-verify instead of being nudged back into setup. The default returns
    /// `false` (always advertise setup-required when a PIN is configured); the
    /// built-in [`MemoryPairingStore`] overrides it, and persistent stores should
    /// too.
    fn has_any_pairing(&self) -> bool {
        false
    }

    /// Load the accessory's persistent Ed25519 **identity** seed, if one was saved.
    ///
    /// This is the server's *own* long-term secret (distinct from the paired peer
    /// keys handled by [`get`](Self::get)/[`put`](Self::put)). Returning `Some`
    /// keeps the accessory's identity — and therefore its advertised `pk` — stable
    /// across restarts so already-paired devices don't need to re-pair.
    ///
    /// The default returns `None`: the server then generates a fresh random
    /// identity on each start and offers it to [`save_identity`](Self::save_identity).
    /// Implement both methods to persist the identity. (To reproduce the legacy
    /// insecure behaviour, return the zero-padded device id as the seed.)
    fn load_identity(&self) -> Option<[u8; 32]> {
        None
    }

    /// Persist the accessory's Ed25519 identity seed generated at startup.
    ///
    /// The default is a no-op (identity is not persisted). Implement together with
    /// [`load_identity`](Self::load_identity) to keep a stable identity.
    fn save_identity(&self, _seed: [u8; 32]) {}
}

/// In-memory pairing store (lost on restart). Use for testing or wrap with file I/O.
#[derive(Default)]
pub struct MemoryPairingStore {
    keys: std::sync::Mutex<std::collections::HashMap<String, [u8; 32]>>,
}

impl PairingStore for MemoryPairingStore {
    fn get(&self, device_id: &str) -> Option<[u8; 32]> {
        self.keys.lock().ok()?.get(device_id).copied()
    }
    fn put(&self, device_id: &str, public_key: [u8; 32]) {
        if let Ok(mut keys) = self.keys.lock() {
            keys.insert(device_id.to_string(), public_key);
        }
    }
    fn has_any_pairing(&self) -> bool {
        self.keys.lock().map(|k| !k.is_empty()).unwrap_or(false)
    }
    fn remove(&self, device_id: &str) {
        if let Ok(mut keys) = self.keys.lock() {
            keys.remove(device_id);
        }
    }
}

/// An Apple authentication coprocessor (MFi), for `POST /auth-setup`.
///
/// With a signer the receiver advertises MFi authentication (feature bit
/// 26), which senders show as a certified speaker. The signer keeps its
/// chip's details: `sign` gets the data to sign and hashes it as the chip
/// requires (SHA-1 for 2.0 chips, SHA-256 for 3.0).
pub trait MfiSigner: Send + Sync {
    /// The accessory certificate (PKCS #7 DER) stored in the chip.
    fn certificate(&self) -> Result<Vec<u8>, String>;
    /// The chip's signature over `data`.
    fn sign(&self, data: &[u8]) -> Result<Vec<u8>, String>;
}

/// Per-connection audio session — hot path only.
///
/// Created by [`AudioHandler::audio_init`]. Dropped when the client disconnects.
/// Only receives decoded PCM samples and flush events. All metadata, volume,
/// and artwork events go to [`AudioHandler`] instead.
pub trait AudioSession: Send + Sync {
    /// First decoded realtime audio arrived before the timing anchor.
    /// The output can warm up, but playback must still wait for timing.
    fn audio_prepare(&mut self) {}

    /// Receive decoded f32 interleaved PCM audio samples.
    fn audio_process(&mut self, samples: &[f32]);
    /// Flush the audio buffer (e.g. on seek).
    fn audio_flush(&mut self) {}

    /// Receive one decoded frame together with its stream position.
    ///
    /// AirPlay 2 streams call this instead of [`audio_process`](Self::audio_process).
    /// The default forwards the samples to `audio_process`, so sessions that do
    /// not care about timing keep working unchanged.
    ///
    /// With `RaopServerBuilder::timed_delivery` enabled, frames arrive as soon
    /// as they are decoded — not paced — and the session schedules them itself
    /// using [`audio_anchor`](Self::audio_anchor).
    fn audio_frame(&mut self, frame: &AudioFrame<'_>) {
        self.audio_process(frame.samples);
    }

    /// The sender's timing reference changed (timed delivery only).
    ///
    /// `Some(anchor)` maps RTP timestamps to the sender's PTP master clock;
    /// convert with [`Anchor::master_time_of`] and then `PtpClock::local_time_for`.
    /// `None` means playback is paused or the old reference is no longer valid
    /// (after a flush): hold output until the next anchor arrives.
    fn audio_anchor(&mut self, _anchor: Option<Anchor>) {}

    /// The sender asked to drop buffered audio (timed delivery only).
    ///
    /// The default calls [`audio_flush`](Self::audio_flush).
    fn audio_flush_range(&mut self, _range: &FlushRange) {
        self.audio_flush();
    }
}

/// One decoded audio frame and its position in the stream.
#[derive(Debug, Clone, Copy)]
pub struct AudioFrame<'a> {
    /// Decoded f32 interleaved PCM in the session's output format.
    pub samples: &'a [f32],
    /// RTP timestamp of the frame's first sample, in units of the source
    /// sample rate (see [`Anchor::rtp_rate`]), even when the output is resampled.
    pub rtp: u32,
    /// RTP sequence number: 16 bits for realtime streams, 24 bits for buffered
    /// streams. `None` when the transport carries none.
    pub sequence: Option<u32>,
}

/// Mapping from RTP timestamps to the sender's PTP master clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Anchor {
    /// RTP timestamp that plays at `master_ns`.
    pub rtp: u32,
    /// Sender PTP master clock time, in nanoseconds.
    pub master_ns: u64,
    /// RTP clock rate (the source sample rate), in Hz.
    pub rtp_rate: u32,
}

impl Anchor {
    /// Master clock time (ns) at which `rtp` plays. RTP wrap-around is handled
    /// by taking the signed 32-bit distance to the anchor.
    pub fn master_time_of(&self, rtp: u32) -> u64 {
        if self.rtp_rate == 0 {
            return self.master_ns;
        }
        let frames = i128::from(rtp.wrapping_sub(self.rtp) as i32);
        let offset = frames * 1_000_000_000 / i128::from(self.rtp_rate);
        (i128::from(self.master_ns) + offset).clamp(0, i128::from(u64::MAX)) as u64
    }
}

/// Range of audio the sender asked to drop. Fields the request did not carry
/// are `None`; with everything `None`, drop all buffered audio.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FlushRange {
    /// First RTP timestamp to drop.
    pub from_rtp: Option<u32>,
    /// Drop audio before this RTP timestamp; playback resumes from here.
    pub until_rtp: Option<u32>,
    /// First sequence number to drop.
    pub from_sequence: Option<u32>,
    /// Drop audio before this sequence number.
    pub until_sequence: Option<u32>,
}

/// Playback command to send to the source device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteCommand {
    /// Start playback.
    Play,
    /// Pause playback.
    Pause,
    /// Skip to next track.
    NextTrack,
    /// Skip to previous track.
    PreviousTrack,
    /// Set volume (0-100).
    SetVolume(u8),
    /// Toggle shuffle mode.
    ToggleShuffle,
    /// Toggle repeat mode.
    ToggleRepeat,
    /// Stop playback.
    Stop,
}

/// Unified remote control interface for AP1 (DACP) and AP2 (MediaRemote).
pub trait RemoteControl: Send + Sync {
    /// Send a playback command to the source device.
    fn send_command(&self, cmd: RemoteCommand) -> Result<(), crate::error::ShairplayError>;
    /// Commands the source device supports. AP1 returns all; AP2 returns advertised set.
    fn available_commands(&self) -> Vec<RemoteCommand>;
}

#[cfg(test)]
mod timed_tests {
    use super::*;

    #[derive(Default)]
    struct Plain {
        processed: usize,
        flushed: usize,
    }
    impl AudioSession for Plain {
        fn audio_process(&mut self, samples: &[f32]) {
            self.processed += samples.len();
        }
        fn audio_flush(&mut self) {
            self.flushed += 1;
        }
    }

    #[test]
    fn defaults_keep_untimed_sessions_working() {
        let mut s = Plain::default();
        s.audio_frame(&AudioFrame {
            samples: &[0.0; 8],
            rtp: 1,
            sequence: None,
        });
        s.audio_anchor(None);
        s.audio_flush_range(&FlushRange::default());
        assert_eq!(s.processed, 8);
        assert_eq!(s.flushed, 1);
    }

    #[test]
    fn anchor_maps_rtp_to_master_time() {
        let a = Anchor {
            rtp: 1000,
            master_ns: 5_000_000_000,
            rtp_rate: 44_100,
        };
        assert_eq!(a.master_time_of(1000), 5_000_000_000);
        assert_eq!(a.master_time_of(1000 + 44_100), 6_000_000_000);
        assert_eq!(a.master_time_of(1000 - 441), 4_990_000_000);
    }

    #[test]
    fn anchor_handles_rtp_wraparound() {
        let a = Anchor {
            rtp: u32::MAX - 99,
            master_ns: 1_000_000_000,
            rtp_rate: 48_000,
        };
        // 4800 frames after the anchor, across the wrap = +100 ms.
        assert_eq!(a.master_time_of(4700), 1_100_000_000);
    }

    #[test]
    fn anchor_saturates_instead_of_underflowing() {
        let a = Anchor {
            rtp: 48_000,
            master_ns: 0,
            rtp_rate: 48_000,
        };
        assert_eq!(a.master_time_of(0), 0);
    }
}
