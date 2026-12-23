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
    pub required_lead_time_ms: i64,
    pub min_buffer_ms: i64,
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
            // Focus claim, controller unmute (0.6-0.9 s) and ALSA buffer.
            required_lead_time_ms: 1500,
            min_buffer_ms: 300,
            mac_address: None,
            controls: false,
        }
    }
}

/// A player command from the server, for the speaker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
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
            out: Vec::new(),
            audio: Vec::new(),
            log,
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn playback(&self) -> bool {
        self.activities.iter().any(|a| a == "playback") && self.player_active()
    }

    fn player_active(&self) -> bool {
        self.active_roles.iter().any(|r| r == "player@v1")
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
            KIND_AUDIO => self.on_audio(body),
            // Binary types of roles we don't implement are ignored.
            _ => Ok(()),
        }
    }

    fn on_audio(&mut self, body: &[u8]) -> Result<(), Error> {
        if body.len() < 12 {
            return self.fail("audio chunk shorter than 13 bytes");
        }
        if !self.playback() || !self.stream_active {
            return Ok(()); // discard outside an active playback stream
        }
        let Some(format) = self.format else {
            return Ok(());
        };
        let timestamp = i64::from_be_bytes(body[..8].try_into().expect("8 bytes"));
        let data = &body[12..];
        if !data.len().is_multiple_of(format.frame_bytes()) {
            return self.fail("audio chunk with a partial frame");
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
            (Phase::Active, "stream/start") => self.on_stream_start(p),
            (Phase::Active, "stream/clear") => {
                if self.stream_active && roles_include(p, "player") {
                    let from = p.get("from_timestamp").and_then(Value::as_i64);
                    self.audio.push(Audio::Clear { from });
                }
                Ok(())
            }
            (Phase::Active, "stream/end") => {
                if self.stream_active && roles_include(p, "player") {
                    self.stream_active = false;
                    self.audio.push(Audio::End);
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
            ("supported_roles", strings(&["player@v1"])),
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
        if let Some(roles) = names("active_roles") {
            self.active_roles = roles;
        } else if first {
            self.active_roles.clear();
        }
        let was_playback = self.playback();
        self.activities = activities;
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
        if was_playback && !self.playback() && self.stream_active {
            self.stream_active = false;
            self.audio.push(Audio::End);
        }
        if first {
            self.sync.next_burst = now;
            self.tick(now)?;
        } else if self.player_active() && self.state_sent {
            // A role (re)activation requires a fresh player state.
            self.send_state()?;
        }
        Ok(())
    }

    fn on_stream_start(&mut self, p: &Value) -> Result<(), Error> {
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
        let _ = self.tick(now);
    }

    /// Drive clock synchronization; call regularly (every 10-50 ms).
    pub fn tick(&mut self, now: i64) -> Result<(), Error> {
        if self.phase != Phase::Active {
            return Ok(());
        }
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
            ("output_delay_ms", 0i64.into()),
            (
                "required_lead_time_ms",
                self.config.required_lead_time_ms.into(),
            ),
            ("min_buffer_ms", self.config.min_buffer_ms.into()),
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
        if self.config.controls && self.volume.is_some() {
            &["volume", "mute"]
        } else {
            &[]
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
