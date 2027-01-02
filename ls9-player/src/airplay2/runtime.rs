//! The AirPlay 2 receiver on the speaker: the shairplay server on a small
//! tokio runtime, its mDNS records on the player's responder, and an audio
//! loop that claims the output and plays the timed frames.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use shairplay::RaopServer;

use super::dacp::{self, Command, Msg};
use super::identity::{FileStore, hardware_address};
use super::session::{BufferedStart, Handler, ToAudio};
use crate::control::Control;
use crate::mdns;
use crate::player::{DEFAULT_SOURCE, Error, Event, FocusEvents, Output, Player, State};
use crate::playout::{Playout, RATE};
use crate::speaker_api::{Speaker, Update};
use crate::time::unix_us;

const BLOCK_FRAMES: usize = 1024;
/// How long a sender's pause keeps the output claimed, as Sendspin's hold.
pub const HOLD_AFTER_PAUSE: Duration = Duration::from_secs(240);
/// A stream whose audio has drained and that sent nothing for this long
/// is treated as ended (the sender left without a teardown).
const STREAM_IDLE: Duration = if cfg!(test) {
    Duration::from_millis(600)
} else {
    Duration::from_secs(10)
};
/// Wake the speaker this long before claiming the output (measured for
/// Sendspin's starts: the controller needs it to unmute in time).
const WAKE_SETTLE: Duration = Duration::from_millis(400);

pub struct Options {
    /// Name shown to senders. `None`: the speaker's own name plus
    /// `name_suffix`, as the stock receiver already uses the plain name.
    pub name: Option<String>,
    pub name_suffix: String,
    /// RTSP port. The stock receiver holds 7000.
    pub port: u16,
    /// Where the hardware address and pairing identity are kept.
    pub state_dir: PathBuf,
    /// Libre source number to claim.
    pub source: u32,
    /// Host of the speaker's control API (port 50007), for its name,
    /// volume and wake.
    pub speaker_host: Option<String>,
    /// Hardware model and manufacturer advertised to senders.
    pub model: String,
    pub manufacturer: String,
    pub hold_after_pause: Duration,
    /// Opens the I2C bus of Apple's authentication coprocessor, for MFi
    /// authentication (the hi-fi icon). `None` or a failure: without MFi.
    pub mfi_bus: Option<super::mfi::OpenBus>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            name: None,
            name_suffix: " (ls9-player)".into(),
            port: 7100,
            state_dir: PathBuf::from("/tmp/ls9-airplay2"),
            source: DEFAULT_SOURCE,
            speaker_host: None,
            model: "RevoxA100".into(),
            manufacturer: "Revox".into(),
            hold_after_pause: HOLD_AFTER_PAUSE,
            mfi_bus: None,
        }
    }
}

/// AirPlay volume (dB: 0 max, -30 lowest step, -144 mute) on the speaker's
/// 0-100 scale. Senders move linearly in dB across their slider.
pub fn speaker_volume(db: f32) -> u8 {
    if db <= -100.0 {
        0
    } else {
        ((db + 30.0) / 30.0 * 100.0).round().clamp(0.0, 100.0) as u8
    }
}

/// The speaker's name from its control API, waiting up to `wait`.
fn speaker_name(updates: &Receiver<Update>, wait: Duration) -> Option<String> {
    let deadline = Instant::now() + wait;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match crate::time::recv_timeout(updates, left) {
            Ok(Update::Name(name)) => return Some(name),
            Ok(_) => {}
            Err(_) => return None,
        }
    }
}

/// Longest receiver name: the 13-byte RAOP prefix and the name share one
/// 63-byte DNS label.
const MAX_NAME: usize = 50;

/// The speaker's name plus `suffix`, the name shortened to fit.
fn suffixed_name(name: &str, suffix: &str) -> String {
    let room = MAX_NAME.saturating_sub(suffix.len());
    format!("{}{suffix}", &name[..name.floor_char_boundary(room)])
}

fn mdns_service(
    instance: &str,
    service: &str,
    host: &str,
    port: u16,
    txt: &[(String, String)],
    address: std::net::Ipv4Addr,
) -> mdns::Service {
    mdns::Service {
        instance: instance.into(),
        service: service.into(),
        host: host.into(),
        port,
        txt: txt.iter().map(|(k, v)| format!("{k}={v}")).collect(),
        address,
    }
}

pub fn run<F, O, C, M>(
    options: Options,
    connect_focus: C,
    prepare_focus: Option<crate::source::ConnectFocus<F>>,
    make_output: M,
    should_stop: fn() -> bool,
    log: fn(&str),
) -> Result<(), String>
where
    F: FocusEvents,
    O: Output,
    C: Fn() -> Result<F, Error>,
    M: Fn() -> O,
{
    let address = mdns::local_ipv4().map_err(|e| format!("network: {e}"))?;
    // Only the speaker's name is read from its updates; the channel is
    // dropped after, so later pushes are discarded instead of queued.
    let (update_tx, updates) = mpsc::channel();
    let speaker = options.speaker_host.as_deref().map(|host| {
        let tx = update_tx.clone();
        Speaker::start(host, move |u| drop(tx.send(u)), log)
    });
    drop(update_tx);
    let name = match (&options.name, &speaker) {
        (Some(name), _) => name.clone(),
        (None, Some(_)) => speaker_name(&updates, Duration::from_secs(3)).map_or_else(
            || "LS9 AirPlay".into(),
            |n| suffixed_name(&n, &options.name_suffix),
        ),
        (None, None) => "LS9 AirPlay".into(),
    };
    drop(updates);
    if name.is_empty() || name.len() > MAX_NAME {
        return Err(format!("name must be 1-50 bytes: {name:?}"));
    }

    let mac = hardware_address(&options.state_dir.join("airplay_hwaddr"))
        .map_err(|e| format!("hardware address: {e}"))?;
    let store = Arc::new(FileStore::new(options.state_dir.join("airplay_identity")));
    let (tx, audio_rx) = mpsc::channel();
    let clock = Arc::new(OnceLock::new());
    let remote = dacp::start(log);
    let handler = Arc::new(Handler {
        tx,
        clock: Arc::clone(&clock),
        dacp: remote.clone(),
        log,
        current: Arc::default(),
    });
    let signer = options
        .mfi_bus
        .and_then(|open| match open().and_then(super::mfi::Signer::open) {
            Ok((signer, major)) => {
                log(&format!(
                    "airplay2: MFi coprocessor {major}.0, certificate {} bytes",
                    signer.certificate_len()
                ));
                Some(Arc::new(signer))
            }
            Err(e) => {
                log(&format!("airplay2: no MFi coprocessor ({e}); plain icon"));
                None
            }
        });
    let mut builder = RaopServer::builder()
        .name(name.clone())
        .hwaddr(mac.to_vec())
        .port(options.port)
        .pairing_store(store)
        .output_sample_rate(RATE as u32)
        .output_max_channels(2)
        .timed_delivery(true)
        .model(options.model.clone())
        .txt_record("manufacturer", options.manufacturer.clone())
        // Apple OS fields would make senders treat it as an Apple device.
        .without_txt_record("osvers")
        .without_txt_record("ov")
        .without_txt_record("vv")
        .without_txt_record("igl")
        .without_txt_record("btaddr");
    if let Some(signer) = signer {
        builder = builder.mfi_signer(signer);
    }
    let mut server = builder
        .build(handler)
        .map_err(|e| format!("airplay2: {e}"))?;
    let _ = clock.set(server.ptp_clock());

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("airplay2")
        .enable_all()
        .build()
        .map_err(|e| format!("airplay2 runtime: {e}"))?;
    runtime
        .block_on(server.start())
        .map_err(|e| format!("airplay2: {e}"))?;

    let info = server.service_info();
    let host = format!(
        "ls9-airplay-{:02x}{:02x}{:02x}.local",
        mac[3], mac[4], mac[5]
    );
    let responders = [
        mdns_service(
            &info.raop_name,
            "_raop._tcp.local",
            &host,
            info.port,
            &info.raop_txt,
            address,
        ),
        mdns_service(
            &info.airplay_name,
            "_airplay._tcp.local",
            &host,
            info.port,
            &info.airplay_txt,
            address,
        ),
    ]
    .into_iter()
    .map(|s| mdns::Responder::start(s, log))
    .collect::<Result<Vec<_>, _>>()
    .map_err(|e| format!("mdns: {e}"))?;
    log(&format!(
        "airplay2: \"{name}\" on port {}, state {}",
        info.port,
        options.state_dir.display()
    ));

    audio_loop(
        &audio_rx,
        &connect_focus,
        prepare_focus.as_deref(),
        &make_output,
        speaker.as_ref(),
        &remote,
        options.source,
        options.hold_after_pause,
        should_stop,
        log,
    );

    drop(responders);
    runtime.block_on(server.stop());
    runtime.shutdown_timeout(Duration::from_secs(2));
    log("airplay2: stopped");
    Ok(())
}

/// Claim the output and open the PCM.
fn claim<F, O, M>(focus: F, make_output: &M, source: u32, log: fn(&str)) -> Option<Player<F, O>>
where
    F: FocusEvents,
    O: Output,
    M: Fn() -> O,
{
    let mut player = Player::new(focus, make_output()).with_source(source);
    match player.start() {
        Ok(()) if player.state() == State::Playing => {
            log("airplay2: output claimed");
            Some(player)
        }
        Ok(()) => {
            log(&format!(
                "airplay2: output not granted ({:?})",
                player.last_end()
            ));
            None
        }
        Err(e) => {
            log(&format!("airplay2: cannot start output: {e}"));
            None
        }
    }
}

/// The sender can flush immediately after startup and resume with little
/// lead. Keep a successful wake across this pause for one short startup
/// window. A pause still cancels the claim and clears the queued audio.
fn wake_deadline(
    woke: &mut Option<Instant>,
    now: Instant,
    wake: impl FnOnce() -> Option<Instant>,
) -> Instant {
    if woke.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(3)) {
        *woke = wake();
    }
    woke.unwrap_or(now) + WAKE_SETTLE
}

/// The host grants the local lease only after the previous renderer
/// disconnects. V44 can interpret a Wake as Resume on a held source.
fn reserve<F>(
    connect: impl FnOnce() -> Result<F, Error>,
    wake: impl FnOnce(Instant) -> Instant,
    log: fn(&str),
) -> Result<(F, Instant), Error> {
    let before = Instant::now();
    let focus = connect()?;
    log(&format!(
        "airplay2: local output reserved in {} ms",
        before.elapsed().as_millis()
    ));
    let ready = wake(Instant::now());
    Ok((focus, ready))
}

/// Keep the sender clock through ordinary late pre-roll. If no audio
/// has played and newly decoded chunks keep missing the DAC deadline,
/// shift subsequent frames together once, preserving their spacing.
#[derive(Default)]
struct StartTiming {
    first_target_us: Option<i64>,
    first_block_margin_us: Option<i64>,
    nonzero: bool,
    signal: bool,
    newest_end: Option<i64>,
    late_since: Option<(i64, i64)>,
    played: bool,
    shift_us: i64,
}

impl StartTiming {
    /// Measure before queuing so even expired PCM contributes. Record only
    /// scheduled times, distinguishing digital silence from low-level noise.
    fn trace_signal(&mut self, at: i64, frames: &[[i32; 2]], log: fn(&str)) {
        if self.signal || self.first_target_us.is_some_and(|t| at - t >= 10_000_000) {
            return;
        }
        for (i, &[l, r]) in frames.iter().enumerate() {
            let peak = l.unsigned_abs().max(r.unsigned_abs());
            if peak == 0 {
                continue;
            }
            let due = at + i as i64 * 1_000_000 / RATE as i64;
            if !self.nonzero {
                self.nonzero = true;
                log(&format!("airplay2: stage=nonzero_due unix_us={due}"));
            }
            if peak > i32::MAX as u32 / 1000 {
                self.signal = true;
                log(&format!("airplay2: stage=signal_due unix_us={due}"));
                break;
            }
        }
    }

    fn push(&mut self, playout: &mut Playout, at: i64, frames: Vec<[i32; 2]>) {
        self.first_target_us.get_or_insert(at);
        if !self.played && self.shift_us == 0 {
            let end = at + frames.len() as i64 * 1_000_000 / RATE as i64;
            self.newest_end = Some(self.newest_end.map_or(end, |last| last.max(end)));
        }
        playout.push_frames(at + self.shift_us, frames);
    }

    /// End one uninterrupted run, even if the AirPlay route stays open.
    fn finish(&mut self, playout: &mut Playout, reason: &str, log: fn(&str)) {
        if self.first_target_us.is_some() {
            log(&format!(
                "airplay2: {reason}, startup_skipped_frames={} {:?}",
                playout.startup_skipped_frames, playout.stats
            ));
        }
        playout.reset();
        playout.stats = Default::default();
        *self = Self::default();
    }

    fn observe(&mut self, play_at: i64, onset: bool, log: fn(&str)) {
        // Measure the first DAC deadline, even when that block is all
        // silence. Waiting for the first source sample hides positive lead.
        if self.first_block_margin_us.is_none()
            && let Some(target) = self.first_target_us
        {
            let margin = target - play_at;
            self.first_block_margin_us = Some(margin);
            log(&format!(
                "airplay2: first_block_margin_us={margin} dac_us={play_at}"
            ));
        }
        if onset {
            self.played = true;
        }
        let Some(end) = self.newest_end.take() else {
            return;
        };
        let late = play_at - end;
        if self.played || !(0..=2_000_000).contains(&late) {
            self.late_since = None;
            return;
        }
        let (since, first) = *self.late_since.get_or_insert((play_at, end));
        // Require progression on both clocks. A delayed burst or a lone
        // stale packet cannot justify abandoning sender sync.
        if play_at - since >= 500_000 && end - first >= 250_000 {
            self.shift_us = late + 200_000;
            log(&format!(
                "airplay2: late startup, newest audio {} ms behind DAC, local shift +{} ms",
                late / 1000,
                self.shift_us / 1000
            ));
        }
    }
}

/// Plays the timed frames until the process stops.
#[allow(clippy::too_many_arguments)]
fn audio_loop<F, O, C, M>(
    rx: &Receiver<ToAudio>,
    connect_focus: &C,
    prepare_focus: Option<&(dyn Fn() -> Result<F, Error> + Send + Sync)>,
    make_output: &M,
    speaker: Option<&Speaker>,
    remote: &mpsc::Sender<Msg>,
    source: u32,
    hold_after_pause: Duration,
    should_stop: fn() -> bool,
    log: fn(&str),
) where
    F: FocusEvents,
    O: Output,
    C: Fn() -> Result<F, Error>,
    M: Fn() -> O,
{
    let mut player: Option<Player<F, O>> = None;
    let mut playout = Playout::default();
    let mut buf = Vec::with_capacity(BLOCK_FRAMES * 8);
    // Receiving a stream since the last pause or end.
    let mut streaming = false;
    // Reserve the local output before waking. Claim Libre only after
    // settling, so a Wake cannot resume the previous receiver.
    let mut pending: Option<(F, Instant)> = None;
    let mut priming: Option<(BufferedStart, Instant)> = None;
    let mut preempted: Option<BufferedStart> = None;
    let mut timing = StartTiming::default();
    let mut woke = None;
    let mut paused_since: Option<Instant> = None;
    // When the last frames arrived, for the idle watchdog.
    let mut last_frames = Instant::now();
    // Who paused: a sender's pause ends with its next frames; the
    // speaker's own pause (touch, app, Home Assistant) only with its resume.
    let mut paused_by_speaker = false;
    // The volume the sender last set, so the speaker's echo of it is not
    // sent back.
    let mut sender_volume: Option<u8> = None;
    let send = |command: Command| drop(remote.send(Msg::Command(command)));
    // Another renderer took the output: ignore this stream's frames until
    // the sender pauses, flushes or ends.
    let mut yielded = false;
    let mut last_stats = Instant::now();
    while !should_stop() {
        let playing = player.as_ref().is_some_and(|p| p.state() == State::Playing);
        let mut messages: Vec<ToAudio> = Vec::new();
        if playing {
            messages.extend(rx.try_iter());
        } else {
            let poll = Duration::from_millis(100);
            let wait = pending.as_ref().map_or(poll, |(_, ready)| {
                ready.saturating_duration_since(Instant::now()).min(poll)
            });
            match crate::time::recv_timeout(rx, wait) {
                Ok(m) => {
                    messages.push(m);
                    messages.extend(rx.try_iter());
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        // A setup may never produce audio. A normal handoff also takes
        // priority during the wake interval, before Binder is claimed.
        if let Some((token, deadline)) = &priming {
            let requested = pending.as_mut().is_some_and(|(f, _)| f.handoff_requested());
            if requested || !token.active() || Instant::now() >= *deadline {
                log("airplay2: cancelling buffered preparation");
                if requested {
                    preempted = priming.take().map(|(token, _)| token);
                }
                priming = None;
                pending = None;
                woke = None;
                if let Some(mut p) = player.take() {
                    p.stop();
                }
            }
        }
        for message in messages {
            match message {
                ToAudio::Buffered(token) => {
                    if yielded
                        || streaming
                        || player.is_some()
                        || pending.is_some()
                        || !token.active()
                    {
                        continue;
                    }
                    let Some(connect) = prepare_focus else {
                        continue;
                    };
                    // This connector cannot evict an active renderer.
                    let Ok(focus) = connect() else {
                        log("airplay2: no paused handoff, waiting for timed audio");
                        continue;
                    };
                    if !token.active() || speaker.is_some_and(|s| s.wake().is_err()) {
                        continue;
                    }
                    let now = Instant::now();
                    log(&format!("airplay2: stage=early_wake unix_us={}", unix_us()));
                    pending = Some((focus, now + WAKE_SETTLE));
                    priming = Some((token, now + Duration::from_secs(5)));
                }
                ToAudio::Prepare => {
                    // Decoded realtime audio can precede its first sync
                    // packet by over a second. Only timed frames may claim.
                    if !yielded
                        && player.is_none()
                        && pending.is_none()
                        && let Some(s) = speaker
                    {
                        let dir = std::path::Path::new(crate::transport::OUTPUT_DIR);
                        match crate::handoff::Lease::when_idle(dir, || s.wake()) {
                            Ok(Some(Ok(()))) => {
                                woke = Some(Instant::now());
                                log("airplay2: woke speaker while waiting for timing");
                            }
                            Ok(None) => log("airplay2: delaying wake until local handoff"),
                            _ => log("airplay2: early wake failed, retrying on timed audio"),
                        }
                    }
                }
                ToAudio::Frames { at_us, frames } => {
                    last_frames = Instant::now();
                    if yielded
                        || frames.is_empty()
                        || preempted.as_ref().is_some_and(BufferedStart::active)
                    {
                        continue;
                    }
                    if priming.take().is_some() {
                        log("airplay2: timed audio took over buffered preparation");
                    }
                    timing.trace_signal(at_us, &frames, log);
                    timing.push(&mut playout, at_us, frames);
                    if !streaming {
                        streaming = true;
                        log(&format!(
                            "airplay2: audio starts, {} ms ahead",
                            (at_us - unix_us()) / 1000
                        ));
                    }
                    match player.as_mut() {
                        None if pending.is_none() => {
                            let wake = |now| match speaker {
                                Some(s) => wake_deadline(&mut woke, now, || {
                                    s.wake().ok().map(|()| Instant::now())
                                }),
                                None => now,
                            };
                            match reserve(connect_focus, wake, log) {
                                Ok(reservation) => pending = Some(reservation),
                                Err(e) => {
                                    log(&format!("airplay2: focus unavailable before wake: {e}"));
                                    yielded = true;
                                    streaming = false;
                                    timing.finish(&mut playout, "reservation failed", log);
                                }
                            }
                        }
                        Some(p) if p.state() == State::Paused && !paused_by_speaker => {
                            p.resume();
                            paused_since = None;
                        }
                        _ => {}
                    }
                }
                ToAudio::Paused => {
                    if priming.take().is_some()
                        && let Some(mut p) = player.take()
                    {
                        p.stop();
                    }
                    timing.finish(&mut playout, "sender paused", log);
                    yielded = false;
                    pending = None;
                    streaming = false;
                    // The sender confirmed the pause (perhaps the speaker's,
                    // sent over DACP): its next frames are a resume.
                    paused_by_speaker = false;
                    if let Some(p) = player.as_mut().filter(|p| p.state() == State::Playing) {
                        p.handle(Event::Control(Control::Pause));
                        paused_since = Some(Instant::now());
                    }
                }
                ToAudio::Flushed => {
                    timing.finish(&mut playout, "flushed", log);
                }
                ToAudio::Replaced => {
                    // Keep the output, but start the new stream afresh.
                    timing.finish(&mut playout, "stream replaced", log);
                    yielded = false;
                    if priming.is_none() {
                        pending = None;
                    }
                    // A playing output stays up for the new frames; without
                    // them the idle watchdog releases it.
                    streaming = player.as_ref().is_some_and(|p| p.state() == State::Playing);
                    last_frames = Instant::now();
                }
                ToAudio::Ended => {
                    priming = None;
                    timing.finish(&mut playout, "stream ends", log);
                    woke = None;
                    yielded = false;
                    pending = None;
                    streaming = false;
                    paused_since = None;
                    paused_by_speaker = false;
                    if let Some(mut p) = player.take() {
                        log("airplay2: stream ended; releasing the output");
                        p.stop();
                    }
                }
                ToAudio::Volume(db) => {
                    let volume = speaker_volume(db);
                    sender_volume = Some(volume);
                    log(&format!("airplay2: volume {db:.1} dB -> {volume}"));
                    if let Some(s) = speaker {
                        let _ = s.set_volume(volume);
                    }
                }
            }
        }
        if pending.as_ref().is_some_and(|(_, t)| Instant::now() >= *t) {
            let (focus, _) = pending.take().unwrap();
            woke = None;
            log(&format!("airplay2: stage=claim unix_us={}", unix_us()));
            player = claim(focus, make_output, source, log);
            if player.is_none() {
                if priming.take().is_some() {
                    log("airplay2: early claim failed, waiting for timed audio");
                    continue;
                }
                log("airplay2: cannot claim the output; ignoring this stream");
                yielded = true;
                streaming = false;
                timing.finish(&mut playout, "claim failed", log);
            }
        }
        let Some(p) = player.as_mut() else {
            continue;
        };
        let underruns = playout.stats.underruns;
        let served = match p.state() {
            State::Playing => {
                let delay = i64::from(p.output_delay_frames().unwrap_or(0));
                let play_at = unix_us() + delay * 1_000_000 / RATE as i64;
                let first = playout.render(BLOCK_FRAMES, play_at, &mut buf);
                timing.observe(play_at, first.is_some(), log);
                if let Some((offset, _, skipped)) = first {
                    log(&format!(
                        "airplay2: first audio, DAC queue {delay} frames, block offset {offset}, skipped {skipped} in chunk, startup_skipped_frames={} shift_us={}",
                        playout.startup_skipped_frames, timing.shift_us
                    ));
                }
                p.write(&buf);
                p.focus_mut().serve(0)
            }
            State::Paused => {
                let result = p.focus_mut().serve(0);
                playout.discard_before(unix_us());
                if paused_since.is_some_and(|t| t.elapsed() > hold_after_pause) {
                    log("airplay2: paused too long; releasing the output");
                    paused_since = None;
                    // A sender that ignored the pause must not reclaim the
                    // output with its next frames.
                    yielded = streaming;
                    streaming = false;
                    timing.finish(&mut playout, "hold expired", log);
                    p.stop();
                }
                result
            }
            State::Idle => Ok(()),
        };
        // A sender that vanished without a teardown (out of Wi-Fi range)
        // leaves no Ended: release once its audio has drained and nothing
        // new arrived for a while.
        if streaming
            && p.state() == State::Playing
            && playout.queued_frames() == 0
            && last_frames.elapsed() > STREAM_IDLE
        {
            log("airplay2: the sender stopped sending; releasing the output");
            streaming = false;
            timing.finish(&mut playout, "stream dried up", log);
            p.stop();
        }
        for event in p.focus_mut().take_events() {
            if priming.is_some() {
                // Wake echoes must not issue transport commands to either queue.
                match event {
                    Event::Control(Control::Pause | Control::Stop)
                    | Event::Handoff
                    | Event::FocusLost
                    | Event::Disconnected => {
                        preempted = priming.take().map(|(token, _)| token);
                        p.handle(event);
                        p.stop();
                        break;
                    }
                    _ => continue,
                }
            }
            match &event {
                Event::FocusLost | Event::Handoff => {
                    log("airplay2: another renderer took the output");
                    yielded = streaming;
                    streaming = false;
                    timing.finish(&mut playout, "handoff", log);
                    if p.state() == State::Playing {
                        send(Command::Pause);
                    }
                }
                // The speaker's controls steer the sender (DACP).
                Event::Control(Control::Pause) => {
                    if p.state() == State::Playing {
                        paused_by_speaker = true;
                        paused_since = Some(Instant::now());
                    }
                    send(Command::Pause);
                }
                Event::Control(Control::Stop) => {
                    // Stopped on the speaker: ignore this stream's frames
                    // until the sender pauses, ends or starts anew.
                    yielded = streaming;
                    streaming = false;
                    timing.finish(&mut playout, "stopped on the speaker", log);
                    send(Command::Pause);
                }
                Event::Control(Control::Resume) => {
                    paused_by_speaker = false;
                    paused_since = None;
                    send(Command::Play);
                }
                Event::Control(Control::Next) => send(Command::Next),
                Event::Control(Control::Previous) => send(Command::Previous),
                Event::Volume(v) => {
                    // Changed on the speaker (knob, app, Home Assistant), not
                    // the speaker repeating what the sender set.
                    if sender_volume.is_none_or(|s| s.abs_diff(*v) > 1) {
                        sender_volume = Some(*v);
                        send(Command::Volume(dacp::airplay_db(*v)));
                    }
                }
                Event::Disconnected => {}
            }
            p.handle(event);
        }
        if let Err(e) = served {
            log(&format!("airplay2: focus service failed: {e}"));
            p.handle(Event::Disconnected);
        }
        if playout.stats.underruns > underruns {
            log(&format!(
                "airplay2: underrun ({} this run)",
                playout.stats.underruns
            ));
        }
        if p.state() == State::Idle {
            priming = None;
            log(&format!("airplay2: playback ended ({:?})", p.last_end()));
            if streaming {
                // The output or the focus service failed. Every other end
                // has cleared `streaming`; reclaiming on the next frames
                // would repeat the failure for each of them.
                yielded = true;
                streaming = false;
                timing.finish(&mut playout, "output failed", log);
            }
            player = None;
            paused_since = None;
            paused_by_speaker = false;
        }
        if streaming && last_stats.elapsed() > Duration::from_secs(10) {
            log(&format!(
                "airplay2: buffered {} ms, {:?}",
                playout.queued_frames() * 1000 / RATE as usize,
                playout.stats
            ));
            last_stats = Instant::now();
        }
    }
    if let Some(mut p) = player.take() {
        p.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{self, FakeFocus, FakeOutput};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn signal_markers_use_original_frame_times_even_for_expired_audio() {
        let mut timing = StartTiming::default();
        let mut playout = Playout::default();
        timing.push(&mut playout, 1_000_000, vec![[0, 0]; 480]);
        let mut frames = vec![[0, 0]; 480];
        frames[48][1] = -1;
        frames[96][0] = i32::MIN;
        timing.trace_signal(1_010_000, &frames, |line| {
            assert!(matches!(
                line,
                "airplay2: stage=nonzero_due unix_us=1011000"
                    | "airplay2: stage=signal_due unix_us=1012000"
            ));
        });
        assert!(timing.nonzero && timing.signal);
        timing.trace_signal(1_020_000, &frames, |_| panic!("duplicate"));
        timing.finish(&mut playout, "pause", quiet);
        assert!(!timing.nonzero && !timing.signal);
    }

    #[test]
    fn first_margin_includes_queued_silence_and_excludes_later_recovery() {
        for margin in [1_000_000, -65_000] {
            let mut timing = StartTiming::default();
            let mut playout = Playout::default();
            timing.push(&mut playout, 2_000_000 + margin, vec![[1, 1]; 480]);
            timing.observe(2_000_000, false, quiet);
            timing.observe(3_000_000, true, quiet);
            assert_eq!(timing.first_block_margin_us, Some(margin));
        }
    }

    #[test]
    fn a_new_airplay_run_does_not_inherit_the_previous_counters_or_shift() {
        let mut timing = StartTiming::default();
        let mut playout = Playout::default();
        let mut buf = vec![];
        timing.push(&mut playout, 0, vec![[1, 1]; 480]);
        playout.render(960, 0, &mut buf);
        assert_eq!(playout.stats.underruns, 1);
        timing.shift_us = 600_000;
        timing.finish(&mut playout, "pause", |line| {
            assert!(line.contains("underruns: 1"));
        });
        assert_eq!(playout.stats, Default::default());
        timing.push(&mut playout, 1_000_000, vec![[1, 1]; 480]);
        assert_eq!(
            playout.render(480, 1_000_000, &mut buf),
            Some((0, 1_000_000, 0))
        );
        assert_eq!(playout.stats.audio_frames, 480);
        assert_eq!(playout.stats.underruns, 0);
    }

    #[test]
    fn wake_follows_local_release_and_a_failed_handoff_never_wakes() {
        let held = std::cell::Cell::new(true);
        let release = || {
            held.set(false);
            Ok(())
        };
        let wake = |now| {
            assert!(!held.get(), "Wake would resume the previous renderer");
            now
        };
        assert!(reserve(|| Err::<(), _>(Error("busy".into())), wake, quiet).is_err());
        reserve(release, wake, quiet).unwrap();
    }

    #[test]
    fn buffered_transfer_can_prime_silence_without_moving_the_first_sample() {
        // Two Music Assistant transfers. Move setup from decoded PCM arrival
        // to TCP accept, keeping each measured setup cost and sender deadline.
        let due = 4_000_000;
        for (tcp_lead, pcm_lead, late, lost) in [
            (3_021_060, 380_000, 159_922, 7676),
            (3_086_038, 381_000, 117_149, 5623),
        ] {
            let arrival = due - pcm_lead;
            let setup_us = pcm_lead + late;
            for (trigger, skipped) in [(arrival, lost), (due - tcp_lead, 0)] {
                let mut timing = StartTiming::default();
                let mut playout = Playout::default();
                let mut buf = vec![];
                for block in 0..150 {
                    let at = trigger + setup_us + block * BLOCK_FRAMES as i64 * 1_000_000 / 48_000;
                    if at >= arrival && timing.first_target_us.is_none() {
                        timing.push(&mut playout, due, vec![[42, 42]; 24_000]);
                    }
                    let first = playout.render(BLOCK_FRAMES, at, &mut buf);
                    timing.observe(at, first.is_some(), quiet);
                    if let Some((offset, timestamp, index)) = first {
                        assert_eq!((timestamp, index), (due, skipped));
                        let output = at + offset as i64 * 1_000_000 / 48_000;
                        let expected = due + skipped as i64 * 1_000_000 / 48_000;
                        assert!((output - expected).abs() <= 11); // half a frame
                        break;
                    }
                    assert!(buf.iter().all(|&b| b == 0));
                }
                assert!(timing.played);
                assert_eq!(timing.shift_us, 0);
                assert_eq!(playout.startup_skipped_frames, skipped as u64);
                assert_eq!(playout.stats.underruns, 0);
            }
        }
    }

    #[test]
    fn persistently_late_start_recovers_once_on_the_same_sample_timeline() {
        let mut start = StartTiming::default();
        let mut playout = Playout::default();
        let mut buf = vec![];
        let mut first = None;
        for i in 0..100 {
            let now = 2_000_000 + i * 10_000;
            // Measured transfer: already 503 ms late, then the ALSA queue.
            start.push(&mut playout, now - 503_000, vec![[42, 42]; 480]);
            let play_at = now + 80_000;
            let onset = playout.render(480, play_at, &mut buf);
            start.observe(play_at, onset.is_some(), quiet);
            if onset.is_some() {
                first = Some(i);
            }
        }
        assert!(matches!(first, Some(60..=85)), "{first:?}");
        assert_eq!(playout.stats.underruns, 0);
        assert!(playout.stats.audio_frames > 0);
        assert!((750_000..800_000).contains(&start.shift_us));
    }

    #[test]
    fn a_stale_burst_or_implausible_clock_does_not_trigger_a_shift() {
        for step in [0, 10_000] {
            let mut start = StartTiming::default();
            let mut p = Playout::default();
            for i in 0..100 {
                let timestamp = if step == 0 { 2_500_000 } else { i * step };
                start.push(&mut p, timestamp, vec![[1, 1]; 480]);
                start.observe(3_000_000 + i * 10_000, false, quiet);
            }
            assert_eq!(start.shift_us, 0);
        }
    }

    #[test]
    fn late_preroll_or_a_stall_after_onset_keeps_the_sender_clock() {
        let mut start = StartTiming::default();
        let mut playout = Playout::default();
        let mut buf = vec![];
        for i in 0..150 {
            let now = 2_000_000 + i * 10_000;
            let at = if (20..40).contains(&i) {
                now
            } else {
                now - 503_000
            };
            start.push(&mut playout, at, vec![[1, 1]; 480]);
            let onset = playout.render(480, now, &mut buf);
            start.observe(now, onset.is_some(), quiet);
        }
        assert!(playout.stats.audio_frames > 0);
        assert_eq!(start.shift_us, 0);
    }

    #[test]
    fn volume_maps_the_sender_slider_onto_0_to_100() {
        assert_eq!(speaker_volume(0.0), 100);
        assert_eq!(speaker_volume(-15.0), 50);
        assert_eq!(speaker_volume(-30.0), 0);
        assert_eq!(speaker_volume(-144.0), 0);
        assert_eq!(speaker_volume(-21.6), 28);
    }

    static STOP: AtomicBool = AtomicBool::new(false);
    fn stop_requested() -> bool {
        STOP.load(Ordering::SeqCst)
    }
    fn quiet(_: &str) {}

    #[test]
    fn short_startup_pause_keeps_the_first_wake_deadline() {
        let start = Instant::now();
        let mut woke = None;
        let ready = wake_deadline(&mut woke, start, || Some(start));
        assert!(ready > start);
        // The Mac paused during startup, then resumed 1.618 s after
        // the first frames with only 180 ms of lead.
        let resume = start + Duration::from_millis(1618);
        let deadline = wake_deadline(&mut woke, resume, || Some(resume));
        assert!(deadline <= resume, "second wake delayed the output");
        assert_eq!(deadline, ready);
    }

    #[test]
    fn a_rapid_resume_waits_only_for_the_remaining_wake_time() {
        let start = Instant::now();
        let mut woke = None;
        let ready = wake_deadline(&mut woke, start, || Some(start));
        let resume = start + Duration::from_millis(80);
        assert_eq!(
            wake_deadline(&mut woke, resume, || panic!("duplicate wake")),
            ready
        );
        assert!(ready > resume);
    }

    #[test]
    fn failed_and_stale_wakes_do_not_skip_the_next_settle_time() {
        let start = Instant::now();
        let mut woke = None;
        wake_deadline(&mut woke, start, || None);
        let retry = start + Duration::from_secs(1);
        assert!(wake_deadline(&mut woke, retry, || Some(retry)) > retry);
        let later = start + Duration::from_secs(10);
        assert!(wake_deadline(&mut woke, later, || Some(later)) > later);
    }

    /// The fake focus with callbacks: none arrive; `serve` paces the loop
    /// like a blocking ALSA write would.
    struct Serving(FakeFocus);

    impl crate::player::Focus for Serving {
        fn request(&mut self, source: u32) -> Result<bool, Error> {
            self.0.request(source)
        }
        fn report(&mut self, state: crate::player::Reported) -> Result<(), Error> {
            self.0.report(state)
        }
        fn release(&mut self) {
            self.0.release();
        }
        fn notify_stopped(&mut self) {
            self.0.notify_stopped();
        }
    }

    impl FocusEvents for Serving {
        fn serve(&mut self, _timeout_ms: i32) -> Result<(), Error> {
            std::thread::sleep(Duration::from_millis(5));
            Ok(())
        }
        fn take_events(&mut self) -> Vec<Event> {
            Vec::new()
        }
    }

    #[test]
    fn prepared_output_is_reused_or_released_when_buffered_sender_leaves() {
        use crate::fake::Call;
        thread_local! {
            static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
            static LIMIT: std::cell::Cell<Instant> = std::cell::Cell::new(Instant::now());
        }
        for cancel in [false, true] {
            DONE.set(false);
            let log = fake::log();
            let (tx, rx) = mpsc::channel();
            let (remote, commands) = mpsc::channel();
            let token = Arc::new(());
            tx.send(ToAudio::Buffered(BufferedStart(Arc::downgrade(&token))))
                .unwrap();
            let owner = std::cell::RefCell::new(Some(token));
            let start = Instant::now();
            LIMIT.set(start + Duration::from_secs(3));
            audio_loop(
                &rx,
                &|| panic!("second claim"),
                Some(&|| Ok(Serving(FakeFocus::granting(&fake::log())))),
                &|| {
                    assert!(start.elapsed() >= WAKE_SETTLE);
                    if cancel {
                        owner.borrow_mut().take();
                    } else {
                        tx.send(ToAudio::Frames {
                            at_us: unix_us() + 150_000,
                            frames: vec![[42, 42]; 4800],
                        })
                        .unwrap();
                    }
                    FakeOutput::new(&log)
                },
                None,
                &remote,
                DEFAULT_SOURCE,
                HOLD_AFTER_PAUSE,
                || DONE.get() || Instant::now() > LIMIT.get(),
                |line| {
                    if line.contains("first audio,") {
                        assert!(
                            line.contains("startup_skipped_frames=0 shift_us=0"),
                            "{line}"
                        );
                        DONE.set(true);
                    } else if line.contains("cancelling buffered preparation") {
                        DONE.set(true);
                    }
                },
            );
            let calls = log.borrow();
            assert!(DONE.get());
            assert_eq!(calls.last(), Some(&Call::Close));
            assert_eq!(
                calls.iter().filter(|c| matches!(c, Call::Write(_))).count() > 1,
                !cancel
            );
            assert!(commands.try_iter().next().is_none());
        }
    }

    #[test]
    fn plays_timed_frames_pauses_and_releases_on_end() {
        let log = fake::log();
        let (tx, rx) = mpsc::channel();
        let sender = std::thread::spawn(move || {
            tx.send(ToAudio::Frames {
                at_us: unix_us() + 50_000,
                frames: vec![[1, 1]; 4800],
            })
            .unwrap();
            std::thread::sleep(Duration::from_millis(300));
            tx.send(ToAudio::Paused).unwrap();
            std::thread::sleep(Duration::from_millis(200));
            tx.send(ToAudio::Ended).unwrap();
            std::thread::sleep(Duration::from_millis(200));
            STOP.store(true, Ordering::SeqCst);
        });
        let l = log.clone();
        let connect = move || Ok(Serving(FakeFocus::granting(&l)));
        let l = log.clone();
        let output = move || FakeOutput::new(&l);
        let (remote, _commands) = mpsc::channel();
        audio_loop(
            &rx,
            &connect,
            None,
            &output,
            None,
            &remote,
            DEFAULT_SOURCE,
            HOLD_AFTER_PAUSE,
            stop_requested,
            quiet,
        );
        sender.join().unwrap();
        let calls = log.borrow().clone();
        use crate::fake::Call;
        use crate::player::Reported;
        assert!(calls.contains(&Call::Request(DEFAULT_SOURCE)), "{calls:?}");
        assert!(
            calls.iter().any(|c| matches!(c, Call::Write(_))),
            "{calls:?}"
        );
        assert!(calls.contains(&Call::Report(Reported::Paused)), "{calls:?}");
        assert!(calls.contains(&Call::Release), "{calls:?}");
    }

    /// A focus service whose speaker controls the test injects.
    struct Scripted(FakeFocus, Arc<Mutex<Vec<Event>>>);

    impl crate::player::Focus for Scripted {
        fn request(&mut self, source: u32) -> Result<bool, Error> {
            self.0.request(source)
        }
        fn report(&mut self, state: crate::player::Reported) -> Result<(), Error> {
            self.0.report(state)
        }
        fn release(&mut self) {
            self.0.release();
        }
        fn notify_stopped(&mut self) {
            self.0.notify_stopped();
        }
    }

    impl FocusEvents for Scripted {
        fn serve(&mut self, _timeout_ms: i32) -> Result<(), Error> {
            std::thread::sleep(Duration::from_millis(5));
            Ok(())
        }
        fn take_events(&mut self) -> Vec<Event> {
            std::mem::take(&mut *self.1.lock().unwrap())
        }
    }

    fn audio(ms: usize) -> ToAudio {
        ToAudio::Frames {
            at_us: unix_us() + 50_000,
            frames: vec![[1, 1]; 48 * ms],
        }
    }

    /// Run the loop while `script` feeds it, and return the backend calls.
    fn scripted(
        stop: &'static AtomicBool,
        should_stop: fn() -> bool,
        log_line: fn(&str),
        script: impl FnOnce(&mpsc::Sender<ToAudio>, &Mutex<Vec<Event>>) + Send + 'static,
    ) -> Vec<crate::fake::Call> {
        let log = fake::log();
        let events = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = mpsc::channel();
        let injected = Arc::clone(&events);
        let sender = std::thread::spawn(move || {
            // Stop the loop even when the script's assertion fails.
            struct StopOnExit(&'static AtomicBool);
            impl Drop for StopOnExit {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::SeqCst);
                }
            }
            let _stop = StopOnExit(stop);
            script(&tx, &injected);
        });
        let l = log.clone();
        let connect = move || Ok(Scripted(FakeFocus::granting(&l), Arc::clone(&events)));
        let l = log.clone();
        let output = move || FakeOutput::new(&l);
        let (remote, _commands) = mpsc::channel();
        audio_loop(
            &rx,
            &connect,
            None,
            &output,
            None,
            &remote,
            DEFAULT_SOURCE,
            HOLD_AFTER_PAUSE,
            should_stop,
            log_line,
        );
        sender.join().unwrap();
        log.borrow().clone()
    }

    fn sleep(ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    /// Stream like a sender: 100 ms of audio every 100 ms.
    fn stream(tx: &mpsc::Sender<ToAudio>, ms: u64) {
        for _ in 0..ms / 100 {
            tx.send(audio(100)).unwrap();
            sleep(100);
        }
    }

    #[test]
    fn the_sender_resumes_after_confirming_a_speaker_pause() {
        use crate::fake::Call;
        use crate::player::Reported;
        static STOP_RESUME: AtomicBool = AtomicBool::new(false);
        let calls = scripted(
            &STOP_RESUME,
            || STOP_RESUME.load(Ordering::SeqCst),
            quiet,
            |tx, events| {
                stream(tx, 600);
                events.lock().unwrap().push(Event::Control(Control::Pause));
                sleep(100);
                tx.send(ToAudio::Paused).unwrap(); // the sender confirms (DACP)
                sleep(100);
                stream(tx, 400); // resumed on the phone
            },
        );
        let paused = calls
            .iter()
            .position(|c| *c == Call::Report(Reported::Paused))
            .expect("paused");
        assert!(
            calls[paused..].contains(&Call::Report(Reported::Playing)),
            "{calls:?}"
        );
    }

    #[test]
    fn a_speaker_stop_does_not_reclaim_for_the_same_stream() {
        use crate::fake::Call;
        static STOP_STOP: AtomicBool = AtomicBool::new(false);
        let calls = scripted(
            &STOP_STOP,
            || STOP_STOP.load(Ordering::SeqCst),
            quiet,
            |tx, events| {
                stream(tx, 600);
                events.lock().unwrap().push(Event::Control(Control::Stop));
                stream(tx, 500); // the sender ignored the pause
                sleep(300);
            },
        );
        let claims = calls
            .iter()
            .filter(|c| matches!(c, Call::Request(_)))
            .count();
        assert_eq!(claims, 1, "{calls:?}");
    }

    #[test]
    fn a_vanished_sender_releases_the_output_after_its_audio_drains() {
        static STOP_IDLE: AtomicBool = AtomicBool::new(false);
        static RELEASED: AtomicBool = AtomicBool::new(false);
        scripted(
            &STOP_IDLE,
            || STOP_IDLE.load(Ordering::SeqCst),
            |line| {
                if line.contains("the sender stopped sending") {
                    RELEASED.store(true, Ordering::SeqCst);
                }
            },
            |tx, _| {
                tx.send(audio(100)).unwrap();
                sleep(1500); // no teardown, no more frames
                // Released by the watchdog while the loop still runs.
                assert!(RELEASED.load(Ordering::SeqCst));
            },
        );
    }

    #[test]
    fn a_long_speaker_name_is_shortened_to_fit() {
        let suffix = " (ls9-player)";
        assert_eq!(suffixed_name("Kitchen", suffix), "Kitchen (ls9-player)");
        let name = suffixed_name(&"ü".repeat(30), suffix);
        assert!(name.len() <= 50, "{} bytes", name.len());
        assert!(name.starts_with("üü") && name.ends_with(suffix));
    }

    #[test]
    fn a_failed_output_does_not_reclaim_for_the_same_stream() {
        use crate::fake::Call;
        static STOP_FAIL: AtomicBool = AtomicBool::new(false);
        let log = fake::log();
        let (tx, rx) = mpsc::channel();
        let (remote, _commands) = mpsc::channel();
        let sender = std::thread::spawn(move || {
            stream(&tx, 600);
            STOP_FAIL.store(true, Ordering::SeqCst);
        });
        audio_loop(
            &rx,
            &|| Ok(Serving(FakeFocus::granting(&log))),
            None,
            &|| {
                let mut output = FakeOutput::new(&log);
                output.fail_write = true;
                output
            },
            None,
            &remote,
            DEFAULT_SOURCE,
            HOLD_AFTER_PAUSE,
            || STOP_FAIL.load(Ordering::SeqCst),
            quiet,
        );
        sender.join().unwrap();
        let calls = log.borrow();
        let claims = calls.iter().filter(|c| matches!(c, Call::Request(_)));
        assert_eq!(claims.count(), 1, "{calls:?}");
    }

    #[test]
    fn a_replacing_stream_does_not_inherit_a_takeover() {
        use crate::fake::Call;
        static STOP_REPLACED: AtomicBool = AtomicBool::new(false);
        let calls = scripted(
            &STOP_REPLACED,
            || STOP_REPLACED.load(Ordering::SeqCst),
            quiet,
            |tx, events| {
                stream(tx, 300);
                events.lock().unwrap().push(Event::FocusLost);
                stream(tx, 200);
                tx.send(ToAudio::Replaced).unwrap();
                stream(tx, 300);
            },
        );
        let claims = calls.iter().filter(|c| matches!(c, Call::Request(_)));
        assert_eq!(claims.count(), 2, "{calls:?}");
    }
}
