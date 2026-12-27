//! The Sendspin protocol state machine for one connection (1.0.0-rc2),
//! without sockets or threads: feed it WebSocket messages and clock ticks,
//! collect what to send and the audio events for the player.
//!
//! Supported: the `player@v1` role with PCM at 48 kHz (24- and 16-bit),
//! unpaired access (playback once the server's operator approves this
//! client), clock synchronization with the spec's time filter, fragmented
//! messages, `stream/start`/`clear`/`end`, `group/update`, and read-only
//! volume reporting. Not yet: pairing (answered with `pair/abort`),
//! re-handshake, other roles and remote volume commands.

use std::sync::{Arc, Mutex};

use super::clock::{Burst, Exchange, TimeFilter};
use super::noise::{self, Identity, Transport};
use super::stats::{BufferPolicy, LinkStats};
use crate::b64;
use crate::json::{self, Value, obj, strings};

/// Binary message types.
const KIND_JSON: u8 = 0;
const KIND_FRAGMENT: u8 = 1;
const KIND_AUDIO: u8 = 4;
/// Largest reassembled message we accept.
const MAX_REASSEMBLED: usize = 1 << 20;
/// Interval between time-sync burst starts (the spec allows up to 10 s).
const BURST_INTERVAL_US: i64 = 5_000_000;
/// A `server/time` reply later than this ends the burst.
const TIME_REPLY_TIMEOUT_US: i64 = 1_000_000;
/// Playback is in steady state this long after a start from empty or a
/// full clear (the spec's definition), and delay samples wait as long after
/// a clear from a time on, whose resend arrives as a burst.
const STEADY_AFTER_US: i64 = 10_000_000;

/// Formats we offer, in priority order: (bit depth). All PCM, 48 kHz,
/// stereo, the LS9 output's own rate.
pub const BIT_DEPTHS: [i64; 2] = [24, 16];

/// What the player tells servers about itself.
#[derive(Clone, Debug)]
pub struct Config {
    pub name: String,
    pub product_name: String,
    pub manufacturer: String,
    pub software_version: String,
    /// Bytes of outstanding audio chunks the player can hold.
    pub buffer_capacity: i64,
    /// Lead the player needs to start a stream from idle (claim, PCM
    /// open, controller unmute).
    pub required_lead_time_ms: i64,
    /// Lead it needs while its output runs: a `stream/clear` then only
    /// waits for the ALSA queue.
    pub running_lead_time_ms: i64,
    /// Lead it needs while it holds a paused output (claimed, PCM open):
    /// a resume skips the claim and only waits for the controller to
    /// unmute.
    pub held_lead_time_ms: i64,
    /// `min_buffer_ms` until the arrival delays have been measured.
    pub min_buffer_ms: i64,
    /// Lowest `min_buffer_ms` ever reported.
    pub min_buffer_floor_ms: i64,
    /// Audio queued locally ahead of playback (ALSA queue plus one render
    /// block); part of every buffer the player needs.
    pub pipeline_ms: i64,
    /// Delay after the speaker's output, persisted by the caller.
    pub output_delay_ms: u16,
    /// Offer `set_output_delay` (the caller can persist it).
    pub output_delay_settable: bool,
    /// MAC address of the interface the connection uses, as
    /// `aa:bb:cc:dd:ee:ff`. Music Assistant links the player to the other
    /// protocols of the same device (AirPlay) by it.
    pub mac_address: Option<String>,
    /// Offer the `volume` and `mute` commands (the speaker's volume can be
    /// set).
    pub controls: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            name: "Revox STUDIOART A100".into(),
            product_name: "STUDIOART A100".into(),
            manufacturer: "Revox".into(),
            software_version: format!("ls9-player {}", env!("CARGO_PKG_VERSION")),
            // About 10 s of 24-bit stereo at 48 kHz.
            buffer_capacity: 3_000_000,
            // Focus claim, PCM open and the controller's unmute. With the
            // wake sent 400 ms before the claim, 1,250 ms left 111-517 ms
            // of margin in every A100 start (ls9-player/README.md).
            required_lead_time_ms: 1250,
            // ALSA queue (4 x 1024 frames, 85 ms), a block, scheduling.
            running_lead_time_ms: 250,
            // V44 re-runs its unmute after Paused -> Playing: the A100 radio
            // unmuted 539-552 ms after a held resume, 704 ms when V44 had
            // dropped into standby (ls9-player/README.md, 2026-12-27).
            held_lead_time_ms: 900,
            min_buffer_ms: 300,
            min_buffer_floor_ms: 150,
            pipeline_ms: 110,
            output_delay_ms: 0,
            output_delay_settable: false,
            mac_address: None,
            controls: false,
        }
    }
}

/// A player command from the server, for the speaker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// `set_output_delay`, already applied to the reported state; the
    /// caller persists it and moves playback.
    OutputDelay(u16),
    Volume(u8),
    Mute(bool),
}

/// Something to send on the WebSocket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Out {
    Text(Vec<u8>),
    Binary(Vec<u8>),
    /// Close the connection (after sending what came before).
    Close,
}

/// PCM stream format from `stream/start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub bit_depth: u16,
}

impl PcmFormat {
    pub fn frame_bytes(&self) -> usize {
        usize::from(self.channels) * usize::from(self.bit_depth / 8)
    }
}

/// Events for the audio side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Audio {
    /// A stream starts, or its format changes.
    Start(PcmFormat),
    /// Interleaved little-endian PCM; `timestamp` is server time in µs of
    /// the first frame.
    Chunk {
        timestamp: i64,
        format: PcmFormat,
        data: Vec<u8>,
    },
    /// Drop buffered audio, all of it or from this server time on.
    Clear { from: Option<i64> },
    /// The stream ended: stop output and drop buffers.
    End,
    /// The player role or its connection is gone. Release even a paused claim.
    Deactivate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// `client/init` sent, waiting for `server/init`.
    AwaitInit,
    /// Waiting for Noise message 1.
    AwaitNoise,
    /// Encrypted, waiting for `server/hello`.
    AwaitHello,
    /// `client/hello` sent, waiting for the first `server/activate`.
    AwaitActivate,
    Active,
    Closed,
}

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<noise::Error> for Error {
    fn from(e: noise::Error) -> Self {
        Error(e.0)
    }
}

fn err<T>(text: impl Into<String>) -> Result<T, Error> {
    Err(Error(text.into()))
}

struct TimeSync {
    burst: Burst,
    burst_started: i64,
    /// `client_transmitted` of the request awaiting a reply.
    pending: Option<i64>,
    next_burst: i64,
}

pub struct Session {
    config: Config,
    identity: Identity,
    phase: Phase,
    client_init: Vec<u8>,
    server_id: String,
    prologue: Vec<u8>,
    transport: Option<Transport>,
    fragment: Option<(u8, Vec<u8>)>,
    activities: Vec<String>,
    active_roles: Vec<String>,
    format: Option<PcmFormat>,
    stream_active: bool,
    sync: TimeSync,
    filter: Arc<Mutex<TimeFilter>>,
    state_sent: bool,
    /// `(volume, muted)` as last reported by the speaker side.
    volume: Option<(u8, bool)>,
    commands: Vec<Command>,
    pub server_name: String,
    /// Network timing of this connection.
    pub stats: LinkStats,
    buffer: BufferPolicy,
    /// The output is claimed and playing (lower lead time).
    running: bool,
    /// The output is claimed but paused (held after a pause).
    held: bool,
    /// Controller commands the server accepts from us (latest
    /// `server/state`), empty while the controller role is inactive.
    controller_commands: Vec<String>,
    /// Activities of the latest `server/activate`, until the caller took
    /// them for admission (see `take_activation`).
    activation: Option<Vec<String>>,
    /// Local time from which chunks count as steady state (10 s after a
    /// start or restart from empty, as the spec defines it).
    steady_from: i64,
    /// Server transmit time of the previous chunk, to tell bursts.
    last_transmit: Option<i64>,
    next_policy: i64,
    next_summary: i64,
    out: Vec<Out>,
    audio: Vec<Audio>,
    log: fn(&str),
}

impl Session {
    pub fn new(
        config: Config,
        identity: Identity,
        filter: Arc<Mutex<TimeFilter>>,
        log: fn(&str),
    ) -> Self {
        let buffer = BufferPolicy::new(
            config.min_buffer_ms,
            config.min_buffer_floor_ms,
            config.pipeline_ms * 1000,
        );
        Session {
            config,
            identity,
            phase: Phase::AwaitInit,
            client_init: Vec::new(),
            server_id: String::new(),
            prologue: Vec::new(),
            transport: None,
            fragment: None,
            activities: Vec::new(),
            active_roles: Vec::new(),
            format: None,
            stream_active: false,
            sync: TimeSync {
                burst: Burst::default(),
                burst_started: 0,
                pending: None,
                next_burst: 0,
            },
            filter,
            state_sent: false,
            volume: None,
            commands: Vec::new(),
            server_name: String::new(),
            stats: LinkStats::default(),
            buffer,
            running: false,
            held: false,
            controller_commands: Vec::new(),
            activation: None,
            steady_from: 0,
            last_transmit: None,
            next_policy: 0,
            next_summary: 0,
            out: Vec::new(),
            audio: Vec::new(),
            log,
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// The server's identity (its static key, base64url), once known.
    pub fn server_id(&self) -> &str {
        &self.server_id
    }

    /// Activities declared by a `server/activate` since the last call: the
    /// caller arbitrates every activation between connections.
    pub fn take_activation(&mut self) -> Option<Vec<String>> {
        self.activation.take()
    }

    /// Reject this connection (another one wins): `client/goodbye`
    /// `concurrent_attempt`, then close.
    pub fn reject(&mut self) {
        self.goodbye("concurrent_attempt");
    }

    /// Close without a goodbye (a newer connection of the same server
    /// supersedes this one; a goodbye would tell that server to stay away).
    pub fn close_quietly(&mut self) {
        self.phase = Phase::Closed;
        self.out.push(Out::Close);
    }

    pub fn playback(&self) -> bool {
        self.activities.iter().any(|a| a == "playback") && self.player_active()
    }

    fn player_active(&self) -> bool {
        self.active_roles.iter().any(|r| r == "player@v1")
    }

    pub(super) fn idle_player(&self) -> bool {
        self.phase == Phase::Active && self.player_active() && !self.stream_active && !self.running
    }

    fn controller_active(&self) -> bool {
        self.active_roles.iter().any(|r| r == "controller@v1")
    }

    /// Send a controller command (`play`, `pause`, `stop`, `next`,
    /// `previous`) for the speaker's own controls. Returns false, sending
    /// nothing, when the controller role is inactive or the server does
    /// not accept the command right now.
    pub fn controller_command(&mut self, command: &str) -> Result<bool, Error> {
        if self.phase != Phase::Active
            || !self.controller_active()
            || !self.controller_commands.iter().any(|c| c == command)
        {
            return Ok(false);
        }
        self.send_json(Self::message(
            "client/command",
            obj(vec![("controller", obj(vec![("command", command.into())]))]),
        ))?;
        Ok(true)
    }

    /// Begin: send `client/init`.
    pub fn start(&mut self) {
        let init = obj(vec![
            ("type", "client/init".into()),
            (
                "payload",
                obj(vec![
                    ("client_id", self.identity.client_id().into()),
                    ("version", 1i64.into()),
                    ("suite", noise::SUITE.into()),
                ]),
            ),
        ]);
        self.client_init = init.to_json().into_bytes();
        self.out.push(Out::Text(self.client_init.clone()));
    }

    pub fn take_out(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }

    /// Player commands received since the last call.
    pub fn take_commands(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.commands)
    }

    pub fn take_audio(&mut self) -> Vec<Audio> {
        std::mem::take(&mut self.audio)
    }

    fn fail(&mut self, why: &str) -> Result<(), Error> {
        self.phase = Phase::Closed;
        self.out.push(Out::Close);
        err(why)
    }

    /// A WebSocket text message (only valid during the handshake).
    pub fn on_text(&mut self, bytes: &[u8], _now: i64) -> Result<(), Error> {
        let Ok(text) = std::str::from_utf8(bytes) else {
            return self.fail("text message not UTF-8");
        };
        let Ok(msg) = json::parse(text) else {
            return self.fail("text message not JSON");
        };
        let kind = msg.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = msg.get("payload").cloned().unwrap_or(Value::Null);
        match (self.phase, kind) {
            (Phase::AwaitInit, "server/init") => {
                let server_id = payload
                    .get("server_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let version = payload.get("version").and_then(Value::as_i64);
                if version != Some(1) || server_id.len() != 43 {
                    return self.fail("bad server/init");
                }
                self.server_id = server_id.to_string();
                self.prologue = [self.client_init.as_slice(), bytes].concat();
                self.phase = Phase::AwaitNoise;
                Ok(())
            }
            (Phase::AwaitInit, "server/error") => {
                let reason = payload.get("reason").and_then(Value::as_str).unwrap_or("?");
                self.fail(&format!("server refused client/init: {reason}"))
            }
            (Phase::AwaitNoise, "noise/handshake") => {
                let data = payload.get("data").and_then(Value::as_str).unwrap_or("");
                let Some(message1) = b64::decode_url(data) else {
                    return self.fail("noise/handshake data not base64url");
                };
                let (message2, transport, choice) = match noise::respond(
                    &self.identity,
                    &self.server_id,
                    &self.prologue,
                    &message1,
                ) {
                    Ok(done) => done,
                    Err(e) => return self.fail(&e.0),
                };
                if choice.fallback {
                    (self.log)(
                        "sendspin: server referenced a PSK we don't hold; using the Sentinel",
                    );
                }
                let reply = obj(vec![
                    ("type", "noise/handshake".into()),
                    (
                        "payload",
                        obj(vec![("data", b64::encode_url(&message2).into())]),
                    ),
                ]);
                self.out.push(Out::Text(reply.to_json().into_bytes()));
                self.transport = Some(transport);
                self.phase = Phase::AwaitHello;
                Ok(())
            }
            _ => self.fail(&format!(
                "unexpected text message {kind:?} in {:?}",
                self.phase
            )),
        }
    }

    /// A WebSocket binary message: one Noise transport message.
    pub fn on_binary(&mut self, bytes: &[u8], now: i64) -> Result<(), Error> {
        let Some(transport) = self.transport.as_mut() else {
            return self.fail("binary message before encryption");
        };
        let plain = match transport.open(bytes) {
            Ok(p) => p,
            Err(e) => return self.fail(&e.0),
        };
        if plain.is_empty() {
            return self.fail("empty binary message");
        }
        let kind = plain[0];
        let body = &plain[1..];
        if kind == KIND_FRAGMENT {
            return self.on_fragment(body, now);
        }
        if self.fragment.is_some() {
            return self.fail("message inside a fragmented message");
        }
        self.dispatch(kind, body, now)
    }

    fn on_fragment(&mut self, body: &[u8], now: i64) -> Result<(), Error> {
        let Some(&flags) = body.first() else {
            return self.fail("fragment without flags");
        };
        if flags & 0xFC != 0 {
            return self.fail("fragment reserved flags set");
        }
        let first = flags & 0b10 != 0;
        let last = flags & 0b01 != 0;
        if first {
            if self.fragment.is_some() {
                return self.fail("first fragment while one is in flight");
            }
            let Some(&orig) = body.get(1) else {
                return self.fail("first fragment without type");
            };
            if orig == KIND_FRAGMENT {
                return self.fail("fragment of a fragment");
            }
            self.fragment = Some((orig, body[2..].to_vec()));
        } else {
            let Some((_, data)) = self.fragment.as_mut() else {
                return self.fail("fragment without a first fragment");
            };
            data.extend_from_slice(&body[1..]);
        }
        if self
            .fragment
            .as_ref()
            .is_some_and(|(_, d)| d.len() > MAX_REASSEMBLED)
        {
            return self.fail("reassembled message too large");
        }
        if last {
            let (orig, data) = self.fragment.take().expect("in flight");
            return self.dispatch(orig, &data, now);
        }
        Ok(())
    }

    fn dispatch(&mut self, kind: u8, body: &[u8], now: i64) -> Result<(), Error> {
        match kind {
            KIND_JSON => {
                let Ok(text) = std::str::from_utf8(body) else {
                    return self.fail("JSON message not UTF-8");
                };
                let msg = match json::parse(text) {
                    Ok(m)
                        if m.get("type").and_then(Value::as_str).is_some()
                            && m.get("payload").is_some_and(Value::is_object) =>
                    {
                        m
                    }
                    _ => return self.fail("binary JSON message malformed"),
                };
                self.on_message(&msg, now)
            }
            KIND_AUDIO => self.on_audio(body, now),
            // Binary types of roles we don't implement are ignored.
            _ => Ok(()),
        }
    }

    fn on_audio(&mut self, body: &[u8], now: i64) -> Result<(), Error> {
        if !self.playback() || !self.stream_active {
            return Ok(()); // discard outside an active playback stream
        }
        if body.len() < 12 {
            return self.fail("audio chunk shorter than 13 bytes");
        }
        let Some(format) = self.format else {
            return Ok(());
        };
        let timestamp = i64::from_be_bytes(body[..8].try_into().expect("8 bytes"));
        let send_ahead = u32::from_be_bytes(body[8..12].try_into().expect("4 bytes"));
        let data = &body[12..];
        if !data.len().is_multiple_of(format.frame_bytes()) {
            return self.fail("audio chunk with a partial frame");
        }
        {
            let filter = self.filter.lock().expect("filter");
            if filter.count >= 1 {
                // 0 and u32::MAX mean no lead was measured.
                let transmitted = (send_ahead != 0 && send_ahead != u32::MAX)
                    .then(|| filter.compute_client_time(timestamp - i64::from(send_ahead)));
                let delay_us = i64::from(self.config.output_delay_ms) * 1000;
                let play_at = filter.compute_client_time(timestamp - delay_us);
                // A chunk sent less than half its own length after the
                // previous one belongs to a burst (the server filling its
                // buffer after a start, a clear or an announcement): its
                // queueing is no steady-state delay.
                let frames = data.len() / format.frame_bytes();
                let rate = i64::from(format.sample_rate.max(1));
                let duration_us = frames as i64 * 1_000_000 / rate;
                let sent = (send_ahead != 0 && send_ahead != u32::MAX)
                    .then(|| timestamp - i64::from(send_ahead));
                let burst = matches!(
                    (sent, self.last_transmit),
                    (Some(t), Some(last)) if t - last < duration_us / 2
                );
                if sent.is_some() {
                    self.last_transmit = sent;
                }
                let steady = now >= self.steady_from && !burst;
                self.stats
                    .chunk(now, transmitted, play_at, data.len(), steady);
            }
        }
        self.audio.push(Audio::Chunk {
            timestamp,
            format,
            data: data.to_vec(),
        });
        Ok(())
    }

    fn send_json(&mut self, value: Value) -> Result<(), Error> {
        let Some(transport) = self.transport.as_mut() else {
            return err("no session");
        };
        let sealed = transport.seal(KIND_JSON, value.to_json().as_bytes())?;
        self.out.push(Out::Binary(sealed));
        Ok(())
    }

    fn message(kind: &str, payload: Value) -> Value {
        obj(vec![("type", kind.into()), ("payload", payload)])
    }

    fn on_message(&mut self, msg: &Value, now: i64) -> Result<(), Error> {
        let kind = msg.get("type").and_then(Value::as_str).unwrap_or("");
        let p = msg.get("payload").expect("checked");
        match (self.phase, kind) {
            (Phase::AwaitHello, "server/hello") => {
                self.server_name = p
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                (self.log)(&format!("sendspin: connected to \"{}\"", self.server_name));
                let hello = self.client_hello();
                self.send_json(Self::message("client/hello", hello))?;
                self.phase = Phase::AwaitActivate;
                Ok(())
            }
            (Phase::AwaitHello | Phase::AwaitActivate, _) if kind != "server/activate" => {
                self.fail(&format!("unexpected {kind} before activation"))
            }
            (Phase::AwaitActivate | Phase::Active, "server/activate") => self.on_activate(p, now),
            (Phase::Active, "server/time") => {
                self.on_time(p, now);
                Ok(())
            }
            (Phase::Active, "stream/start") => self.on_stream_start(p, now),
            (Phase::Active, "stream/clear") => {
                if self.stream_active && roles_include(p, "player") {
                    let from = p.get("from_timestamp").and_then(Value::as_i64);
                    // A full clear restarts from empty, and a clear from a
                    // time on makes the server resend what it had sent
                    // ahead (an announcement mixed in): either way a burst
                    // follows that is no steady-state delay.
                    self.steady_from = now + STEADY_AFTER_US;
                    self.audio.push(Audio::Clear { from });
                }
                Ok(())
            }
            (Phase::Active, "stream/end") => {
                if self.stream_active && roles_include(p, "player") {
                    self.stream_active = false;
                    self.audio.push(Audio::End);
                    // The output stops: the next stream starts from idle,
                    // so the full lead time goes out before it can start.
                    self.set_running(false)?;
                }
                Ok(())
            }
            (Phase::Active, "group/update") => {
                let id = p.get("group_id").and_then(Value::as_str).unwrap_or("");
                if id.len() != 43 || b64::decode_url(id).is_none() {
                    return self.fail("group/update with a bad group_id");
                }
                let state = p
                    .get("playback_state")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let name = p.get("group_name").and_then(Value::as_str).unwrap_or("");
                (self.log)(&format!("sendspin: group \"{name}\" {state}"));
                Ok(())
            }
            (Phase::Active, "server/command") => self.on_command(p),
            (Phase::Active, "server/state") => {
                if let Some(controller) = p.get("controller")
                    && self.controller_active()
                {
                    self.controller_commands = controller
                        .get("supported_commands")
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                }
                Ok(())
            }
            // Nothing to unpair, other roles inactive.
            (Phase::Active, _) => Ok(()),
            _ => self.fail(&format!("unexpected {kind} in {:?}", self.phase)),
        }
    }

    fn client_hello(&self) -> Value {
        let formats = BIT_DEPTHS
            .iter()
            .map(|&bits| {
                obj(vec![
                    ("codec", "pcm".into()),
                    ("channels", 2i64.into()),
                    ("sample_rate", 48_000i64.into()),
                    ("bit_depth", bits.into()),
                ])
            })
            .collect();
        obj(vec![
            ("name", self.config.name.as_str().into()),
            ("device_info", {
                let mut info = vec![
                    ("product_name", self.config.product_name.as_str().into()),
                    ("manufacturer", self.config.manufacturer.as_str().into()),
                    (
                        "software_version",
                        self.config.software_version.as_str().into(),
                    ),
                ];
                if let Some(mac) = &self.config.mac_address {
                    info.push(("mac_address", mac.as_str().into()));
                }
                obj(info)
            }),
            // The controller role carries the speaker's own play controls
            // (touch, app) to the server's queue.
            ("supported_roles", strings(&["player@v1", "controller@v1"])),
            (
                "player@v1_support",
                obj(vec![
                    ("supported_formats", Value::Array(formats)),
                    ("buffer_capacity", self.config.buffer_capacity.into()),
                ]),
            ),
            (
                "supported_pair_methods",
                obj(vec![(
                    "pairing_psk",
                    obj(vec![("locations", strings(&["operator"]))]),
                )]),
            ),
            ("unpaired_access", obj(vec![("enabled", true.into())])),
        ])
    }

    fn on_activate(&mut self, p: &Value, now: i64) -> Result<(), Error> {
        let names = |key: &str| -> Option<Vec<String>> {
            p.get(key).and_then(Value::as_array).map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
        };
        let activities = names("activities").unwrap_or_default();
        if activities.iter().any(|a| a != "playback" && a != "pairing") {
            return self.fail("server/activate with an unknown activity");
        }
        let first = self.phase == Phase::AwaitActivate;
        let was_player = self.player_active();
        let was_playback = self.playback();
        if let Some(roles) = names("active_roles") {
            self.active_roles = roles;
        } else if first {
            self.active_roles.clear();
        }
        if !self.controller_active() {
            // A removed role's state is discarded.
            self.controller_commands.clear();
        }
        self.activities = activities;
        self.activation = Some(self.activities.clone());
        self.phase = Phase::Active;
        (self.log)(&format!(
            "sendspin: activated, activities {:?}, roles {:?}",
            self.activities, self.active_roles
        ));
        if self.activities.iter().any(|a| a == "pairing") {
            // Pairing is not implemented yet.
            self.send_json(Self::message(
                "pair/abort",
                obj(vec![("reason", "method_not_supported".into())]),
            ))?;
        }
        if was_player && !self.player_active() {
            self.stream_active = false;
            self.running = false;
            self.audio.push(Audio::Deactivate);
        } else if was_playback && !self.playback() && self.stream_active {
            self.stream_active = false;
            self.running = false;
            self.audio.push(Audio::End);
        }
        if first {
            self.sync.next_burst = now;
            self.tick(now)?;
        } else if self.player_active() {
            // A role (re)activation requires a fresh player state, at once
            // once the clock is synchronized.
            let synced = self.filter.lock().expect("filter").count >= 1;
            if self.state_sent || synced {
                self.send_state()?;
            }
        }
        Ok(())
    }

    fn on_stream_start(&mut self, p: &Value, now: i64) -> Result<(), Error> {
        let Some(player) = p.get("player") else {
            return Ok(());
        };
        if !self.playback() {
            return Ok(()); // ignored without 'playback'
        }
        let int = |k: &str| player.get(k).and_then(Value::as_i64).unwrap_or(0);
        let codec = player.get("codec").and_then(Value::as_str).unwrap_or("");
        let format = PcmFormat {
            sample_rate: int("sample_rate") as u32,
            channels: int("channels") as u16,
            bit_depth: int("bit_depth") as u16,
        };
        let offered = codec == "pcm"
            && format.sample_rate == 48_000
            && format.channels == 2
            && BIT_DEPTHS.contains(&i64::from(format.bit_depth));
        if !offered {
            return self.fail(&format!(
                "stream/start with a format we did not offer: {codec} {format:?}"
            ));
        }
        self.format = Some(format);
        if !self.stream_active {
            self.stats.stream_started();
            self.steady_from = now + STEADY_AFTER_US;
        }
        self.stream_active = true;
        self.audio.push(Audio::Start(format));
        Ok(())
    }

    fn on_time(&mut self, p: &Value, now: i64) {
        let field = |k: &str| p.get(k).and_then(Value::as_i64);
        let (Some(t1), Some(t2), Some(t3)) = (
            field("client_transmitted"),
            field("server_received"),
            field("server_transmitted"),
        ) else {
            return;
        };
        if self.sync.pending != Some(t1) {
            return; // stale or unsolicited
        }
        self.sync.pending = None;
        self.sync.burst.add(Exchange {
            client_transmitted: t1,
            server_received: t2,
            server_transmitted: t3,
            client_received: now,
        });
        // The next request goes out on the next tick, stamped just before
        // it is sent: stamping it with this reply's receive time would put
        // the decrypt, parse and filter work between T1 and the send.
    }

    /// Drive clock synchronization and timing reports; call regularly
    /// (every 10-50 ms).
    pub fn tick(&mut self, now: i64) -> Result<(), Error> {
        if self.phase != Phase::Active {
            return Ok(());
        }
        self.timing(now)?;
        if let Some(sent) = self.sync.pending {
            if now - sent > TIME_REPLY_TIMEOUT_US {
                self.sync.pending = None;
                self.sync.burst.time_out();
            } else {
                return Ok(());
            }
        }
        if self.sync.burst.done() {
            if let Some(best) = self.sync.burst.result() {
                self.filter.lock().expect("filter").update(best);
                self.stats.time_exchange(now, 2 * best.max_error());
            }
            self.sync.burst = Burst::default();
            self.sync.next_burst = self.sync.burst_started + BURST_INTERVAL_US;
            self.sync.burst_started = 0;
            self.after_sync()?;
        }
        let in_burst = self.sync.burst_started != 0;
        if in_burst || now >= self.sync.next_burst {
            if !in_burst {
                self.sync.burst_started = now.max(1);
            }
            self.sync.pending = Some(now);
            self.send_json(Self::message(
                "client/time",
                obj(vec![("client_transmitted", now.into())]),
            ))?;
        }
        Ok(())
    }

    /// Once a second: adapt `min_buffer_ms`. Every 10 s while a stream
    /// runs: log the network numbers.
    fn timing(&mut self, now: i64) -> Result<(), Error> {
        if now >= self.next_policy {
            self.next_policy = now + 1_000_000;
            self.stats.delay.prune(now);
            let before = self.buffer.reported_ms();
            if let Some(ms) = self.buffer.update(now, &self.stats.delay) {
                (self.log)(&format!(
                    "net: min_buffer {before} -> {ms} ms (arrival delay p99 {:.1} ms)",
                    self.stats.delay.percentile(99).unwrap_or(0) as f64 / 1000.0
                ));
                if self.state_sent && self.player_active() {
                    self.send_state()?;
                }
            }
        }
        if self.stream_active && now >= self.next_summary {
            if self.next_summary != 0 {
                let s = self.stats.summary(now);
                let error = self.filter.lock().expect("filter").error_us();
                (self.log)(&format!(
                    "net: {:.0} chunks/s {:.0} kbit/s, delay p50 {:.1} p99 {:.1} max {:.1} ms, \
                     lead min {:.0} ms, rtt p50 {:.1} max {:.1} ms, clock ±{:.0} µs, \
                     min_buffer {} ms",
                    s.chunks_per_s,
                    s.kbit_per_s,
                    s.delay_p50_ms,
                    s.delay_p99_ms,
                    s.delay_max_ms,
                    s.lead_min_ms,
                    s.round_trip_p50_ms,
                    s.round_trip_max_ms,
                    error,
                    self.buffer.reported_ms()
                ));
            } else {
                self.stats.summary(now);
            }
            self.next_summary = now + 10_000_000;
        } else if !self.stream_active {
            self.next_summary = 0;
        }
        Ok(())
    }

    /// The output is claimed and playing, or not any more. While it runs,
    /// a restart only waits for the ALSA queue, so the lead time reported
    /// drops; it goes back up before the next stream starts from idle.
    pub fn set_running(&mut self, running: bool) -> Result<(), Error> {
        // A queued notification may arrive just after the role was revoked.
        let running = running && self.playback();
        if self.running == running {
            return Ok(());
        }
        self.running = running;
        if self.state_sent && self.player_active() {
            self.send_state()?;
        }
        Ok(())
    }

    /// The output is held paused (claimed, PCM open) for a quick resume, or
    /// not any more. While held, the lead covers only the controller's
    /// unmute.
    pub fn set_held(&mut self, held: bool) -> Result<(), Error> {
        // Not tied to the playback activity: Music Assistant removes it on a
        // pause before it ends the stream, and the output stays held anyway.
        // The state goes out with the next report once playback returns.
        if self.held == held {
            return Ok(());
        }
        self.held = held;
        if self.state_sent && self.player_active() {
            self.send_state()?;
        }
        Ok(())
    }

    /// Change only this connection's idle lead during a local timing trial.
    /// Never change the schedule of a stream already in progress.
    pub fn trial_lead(&mut self, ms: i64) -> Result<bool, Error> {
        if !self.idle_player()
            || !self.state_sent
            || !(self.config.running_lead_time_ms..=2000).contains(&ms)
        {
            return Ok(false);
        }
        self.config.required_lead_time_ms = ms;
        self.send_state()?;
        Ok(true)
    }

    /// Current `min_buffer_ms` report.
    pub fn min_buffer_ms(&self) -> i64 {
        self.buffer.reported_ms()
    }

    fn after_sync(&mut self) -> Result<(), Error> {
        let synced = self.filter.lock().expect("filter").count >= 1;
        if synced && !self.state_sent && self.player_active() {
            self.send_state()?;
        }
        Ok(())
    }

    fn send_state(&mut self) -> Result<(), Error> {
        let mut player = Vec::new();
        if let Some((volume, muted)) = self.volume {
            player.push(("volume", i64::from(volume).into()));
            if self.config.controls {
                player.push(("muted", muted.into()));
            }
        }
        player.extend([
            (
                "output_delay_ms",
                i64::from(self.config.output_delay_ms).into(),
            ),
            ("required_lead_time_ms", self.lead_time_ms().into()),
            ("min_buffer_ms", self.buffer.reported_ms().into()),
            ("supported_commands", strings(self.offered_commands())),
        ]);
        let state = obj(vec![("available", true.into()), ("player", obj(player))]);
        self.send_json(Self::message("client/state", state))?;
        self.state_sent = true;
        Ok(())
    }

    /// Commands the server may send: `volume` and `mute` once the
    /// speaker's volume is known and can be set (the spec requires `volume`
    /// and `muted` in the state whenever they are offered).
    fn offered_commands(&self) -> &'static [&'static str] {
        match (
            self.config.controls && self.volume.is_some(),
            self.config.output_delay_settable,
        ) {
            (true, true) => &["volume", "mute", "set_output_delay"],
            (true, false) => &["volume", "mute"],
            (false, true) => &["set_output_delay"],
            (false, false) => &[],
        }
    }

    fn lead_time_ms(&self) -> i64 {
        let idle = self.config.required_lead_time_ms;
        if self.running {
            self.config.running_lead_time_ms.min(idle)
        } else if self.held {
            self.config.held_lead_time_ms.min(idle)
        } else {
            idle
        }
    }

    /// The speaker's volume or mute changed (a command applied, the knob,
    /// the app, AirPlay).
    pub fn set_volume_state(&mut self, volume: u8, muted: bool) -> Result<(), Error> {
        let state = Some((volume.min(100), muted));
        if self.volume == state {
            return Ok(());
        }
        self.volume = state;
        if self.state_sent && self.player_active() {
            self.send_state()?;
        }
        Ok(())
    }

    /// Read-only volume report, for a speaker whose volume can't be set.
    pub fn set_volume(&mut self, volume: u8) -> Result<(), Error> {
        let muted = self.volume.is_some_and(|(_, m)| m);
        self.set_volume_state(volume, muted)
    }

    fn on_command(&mut self, p: &Value) -> Result<(), Error> {
        let Some(player) = p.get("player") else {
            return Ok(());
        };
        if !self.player_active() {
            return Ok(()); // inactive-role objects are ignored
        }
        let command = player.get("command").and_then(Value::as_str).unwrap_or("");
        if !self.offered_commands().contains(&command) {
            return Ok(()); // commands we don't offer are ignored
        }
        match command {
            "volume" => match player.get("volume").and_then(Value::as_i64) {
                Some(v @ 0..=100) => self.commands.push(Command::Volume(v as u8)),
                _ => return self.fail("server/command volume out of range"),
            },
            "mute" => match player.get("mute").and_then(Value::as_bool) {
                Some(m) => self.commands.push(Command::Mute(m)),
                None => return self.fail("server/command mute without a boolean"),
            },
            "set_output_delay" => match player.get("output_delay_ms").and_then(Value::as_i64) {
                Some(ms @ 0..=5000) => {
                    let ms = ms as u16;
                    self.commands.push(Command::OutputDelay(ms));
                    if ms != self.config.output_delay_ms {
                        self.config.output_delay_ms = ms;
                        self.send_state()?;
                    }
                }
                _ => return self.fail("server/command set_output_delay out of range"),
            },
            _ => {}
        }
        Ok(())
    }

    /// Another renderer took the output: leave the group.
    pub fn leave(&mut self) -> Result<(), Error> {
        if self.phase == Phase::Active {
            self.send_json(Self::message("client/leave", obj(vec![])))?;
        }
        Ok(())
    }

    /// Say goodbye and close.
    pub fn goodbye(&mut self, reason: &str) {
        if self.transport.is_some() && self.phase != Phase::Closed {
            let _ = self.send_json(Self::message(
                "client/goodbye",
                obj(vec![("reason", reason.into())]),
            ));
        }
        self.phase = Phase::Closed;
        self.out.push(Out::Close);
    }
}

/// Whether a `roles` list is absent (all roles) or names `role`.
fn roles_include(p: &Value, role: &str) -> bool {
    match p.get("roles").and_then(Value::as_array) {
        None => true,
        Some(roles) => roles.iter().any(|r| r.as_str() == Some(role)),
    }
}
