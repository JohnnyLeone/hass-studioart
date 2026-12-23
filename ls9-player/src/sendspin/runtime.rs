//! Runs a Sendspin player: advertises `_sendspin._tcp` over mDNS, accepts
//! Music Assistant's WebSocket connection, runs the session, and plays the
//! stream through the player (focus service plus PCM output) on an audio
//! thread.
//!
//! Threads: the accept loop (caller's thread), per connection a reader and
//! a ticker (clock sync, notifications), the mDNS responder, and one audio
//! thread that owns the focus client and the output for the whole run.

use std::io::{self, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU16, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::clock::TimeFilter;
use super::noise::Identity;
use super::playout::{Playout, RATE};
use super::session::{Audio, Command, Config, Out, Session};
use super::volume::VolumeControl;
use crate::control::Control;
use crate::mdns;
use crate::player::{DEFAULT_SOURCE, Error, Event, FocusEvents, Output, Player, State};
use crate::speaker_api::{Speaker, Update};
use crate::websocket::{self, Event as WsEvent};

const BLOCK_FRAMES: usize = 1024;
const TICK: Duration = Duration::from_millis(20);
/// The server answers a `client/time` burst every 5 s, so a connection
/// that stays silent this long is dead (Wi-Fi gone, server hung) even if
/// TCP has not noticed yet.
const READ_IDLE: Duration = Duration::from_secs(30);
/// A send that blocks this long means the server stopped reading.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Socket read buffer for the WebSocket reader: a whole chunk per syscall.
const READ_BUFFER: usize = 64 * 1024;
/// DSCP EF: Wi-Fi (WMM) sends our time requests in the voice queue, which
/// keeps their delay and the clock estimate tighter on a busy network.
const TOS_LOW_DELAY: u32 = 0xB8;
/// After the server ends the stream for a pause the speaker asked for, the
/// claim is held this long so the speaker's Resume still reaches us.
const HOLD_PAUSED: Duration = Duration::from_secs(600);
/// A resumed claim waits this long for the server to start streaming.
const WAIT_FOR_STREAM: Duration = Duration::from_secs(15);
/// File next to the identity that keeps `output_delay_ms`.
const OUTPUT_DELAY_FILE: &str = "output_delay_ms";

/// Microseconds on the local monotonic clock since the first call.
pub fn now_us() -> i64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as i64
}

pub struct Options {
    pub config: Config,
    pub port: u16,
    pub path: String,
    /// Where the Curve25519 identity is kept.
    pub identity_path: PathBuf,
    /// Libre source number to claim.
    pub source: u32,
    /// Host of the speaker's control API (port 50007), `127.0.0.1` on the
    /// LS9. With it the player reads the speaker's name and volume and
    /// offers Music Assistant volume and mute.
    pub speaker_host: Option<String>,
    /// Use the speaker's own name (from its control API) instead of
    /// `config.name` when it can be read.
    pub name_from_speaker: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            config: Config::default(),
            port: 8928,
            path: "/sendspin".into(),
            identity_path: PathBuf::from("/tmp/ls9-sendspin/identity"),
            source: DEFAULT_SOURCE,
            speaker_host: None,
            name_from_speaker: false,
        }
    }
}

enum ToAudio {
    Event(Audio),
    /// Delay after the speaker's output changed, ms.
    OutputDelay(u16),
    Shutdown,
}

enum FromAudio {
    VolumeState(u8, bool),
    Leave,
    /// The output started or stopped playing.
    Running(bool),
    /// A play control on the speaker (touch, app) for the server's queue.
    SpeakerControl(Control),
    /// The speaker stopped playback: stop the queue, or leave the group.
    SpeakerStopped,
}

/// Messages for the control thread, which owns the speaker's volume.
enum ControlMsg {
    Speaker(Update),
    /// Volume from the focus service's callback.
    Observed(u8),
    Command(Command),
    Shutdown,
}

/// Interface whose MAC names the device. Libre uses the Ethernet MAC as the
/// LS9's device id, also on Wi-Fi: it is the AirPlay `deviceid` and the
/// prefix of the RAOP name, so Music Assistant files the speaker's AirPlay
/// player under it.
const DEVICE_ID_INTERFACE: &str = "eth0";

fn hardware_mac(mac: &str) -> Option<String> {
    let mac = mac.trim().to_lowercase();
    let first = u8::from_str_radix(mac.get(..2)?, 16).ok()?;
    let valid = mac.len() == 17
        && first & 0b11 == 0
        && mac != "00:00:00:00:00:00"
        && mac
            .split(':')
            .all(|p| p.len() == 2 && u8::from_str_radix(p, 16).is_ok());
    valid.then_some(mac)
}

/// The MAC address that identifies the speaker to Music Assistant: the
/// Ethernet interface's hardware address, which AirPlay reports as the
/// device id, whether or not a cable is plugged in. Without one, the first
/// interface that is up with a hardware (globally administered, unicast)
/// address. Entries are `(name, operstate, address)` as in `/sys/class/net`.
///
/// The Sendspin spec describes `device_info.mac_address` as the MAC of the
/// interface the connection uses. Music Assistant uses it to tie the client
/// to the device's other protocols, which the device id does reliably; the
/// Wi-Fi MAC only matches when Music Assistant's ARP lookup sees the speaker.
pub fn pick_mac(entries: &[(String, String, String)]) -> Option<String> {
    if let Some(mac) = entries
        .iter()
        .find(|(name, _, _)| name == DEVICE_ID_INTERFACE)
        .and_then(|(_, _, mac)| hardware_mac(mac))
    {
        return Some(mac);
    }
    let mut sorted: Vec<&(String, String, String)> = entries.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    sorted.into_iter().find_map(|(name, state, mac)| {
        if name != "lo" && state.trim() == "up" {
            hardware_mac(mac)
        } else {
            None
        }
    })
}

/// The speaker's identifying MAC address (see [`pick_mac`]), from
/// `/sys/class/net`.
pub fn detect_mac() -> Option<String> {
    let entries: Vec<(String, String, String)> = std::fs::read_dir("/sys/class/net")
        .ok()?
        .filter_map(Result::ok)
        .map(|e| {
            let path = e.path();
            let read = |f: &str| std::fs::read_to_string(path.join(f)).unwrap_or_default();
            (
                e.file_name().to_string_lossy().into_owned(),
                read("operstate"),
                read("address"),
            )
        })
        .collect();
    pick_mac(&entries)
}

/// Read the persisted output delay, if any.
pub fn load_output_delay(path: &Path) -> Option<u16> {
    let text = std::fs::read_to_string(path).ok()?;
    text.trim().parse::<u16>().ok().filter(|&ms| ms <= 5000)
}

/// Persist the output delay (write a temporary file, then rename).
pub fn store_output_delay(path: &Path, ms: u16) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, format!("{ms}\n"))?;
    std::fs::rename(&tmp, path)
}

/// Socket options for an admitted connection: dead-peer detection,
/// bounded writes, low-delay marking.
fn tune_socket(stream: &TcpStream) -> io::Result<()> {
    stream.set_read_timeout(Some(READ_IDLE))?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    stream.set_nodelay(true)?;
    let socket = socket2::SockRef::from(stream);
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(10))
        .with_interval(Duration::from_secs(3))
        .with_retries(3);
    socket.set_tcp_keepalive(&keepalive)?;
    // Marking is best effort: some stacks refuse it.
    let _ = socket.set_tos_v4(TOS_LOW_DELAY);
    Ok(())
}

/// Why a read ended, in words for the log.
fn read_failure(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => format!(
            "no message from the server for {} s (connection dead)",
            READ_IDLE.as_secs()
        ),
        io::ErrorKind::UnexpectedEof => "the server closed TCP without a WebSocket close".into(),
        io::ErrorKind::ConnectionReset => "connection reset by the server or network".into(),
        _ => format!("read: {e}"),
    }
}

/// Run until `should_stop` turns true.
pub fn run<F, O, C, M>(
    mut options: Options,
    connect_focus: C,
    make_output: M,
    should_stop: fn() -> bool,
    log: fn(&str),
) -> Result<(), String>
where
    F: FocusEvents + 'static,
    O: Output + 'static,
    C: Fn() -> Result<F, Error> + Send + 'static,
    M: Fn() -> O + Send + 'static,
{
    let (identity, created) =
        Identity::load_or_create(&options.identity_path).map_err(|e| format!("identity: {e}"))?;
    log(&format!(
        "sendspin: client_id {} ({})",
        identity.client_id(),
        if created {
            "new identity"
        } else {
            "existing identity"
        }
    ));
    let address = mdns::local_ipv4().map_err(|e| format!("network: {e}"))?;
    if options.config.mac_address.is_none() {
        options.config.mac_address = detect_mac();
    }
    let delay_path = options.identity_path.parent().map_or_else(
        || PathBuf::from(OUTPUT_DELAY_FILE),
        |d| d.join(OUTPUT_DELAY_FILE),
    );
    if let Some(ms) = load_output_delay(&delay_path) {
        options.config.output_delay_ms = ms;
    }
    options.config.output_delay_settable = true;
    log(&format!(
        "sendspin: output delay {} ms, min_buffer {} ms, lead {} ms ({} ms while playing)",
        options.config.output_delay_ms,
        options.config.min_buffer_ms,
        options.config.required_lead_time_ms,
        options.config.running_lead_time_ms
    ));

    // The speaker's control API: name, volume, and volume commands.
    let (control_tx, control_rx) = mpsc::channel::<ControlMsg>();
    let mut volume = VolumeControl::default();
    let speaker = options.speaker_host.clone().map(|host| {
        let tx = control_tx.clone();
        Speaker::start(&host, move |u| drop(tx.send(ControlMsg::Speaker(u))), log)
    });
    if speaker.is_some() {
        // Wait briefly for the first status: it names the speaker and
        // carries its volume.
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut named = false;
        while !named || volume.state().is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            match control_rx.recv_timeout(left) {
                Ok(ControlMsg::Speaker(Update::Name(name))) => {
                    if options.name_from_speaker && name.len() <= 63 {
                        options.config.name = name;
                    }
                    named = true;
                }
                Ok(ControlMsg::Speaker(Update::Volume(v))) => {
                    volume.observed(v);
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        options.config.controls = true;
        log(&format!(
            "sendspin: speaker \"{}\", volume {:?}, MAC {}",
            options.config.name,
            volume.state(),
            if options.config.mac_address.is_some() {
                "found"
            } else {
                "unknown"
            }
        ));
    }
    let listener = TcpListener::bind(("0.0.0.0", options.port))
        .map_err(|e| format!("port {}: {e}", options.port))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;

    let host_id: String = identity
        .client_id()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(6)
        .collect::<String>()
        .to_lowercase();
    let service = mdns::Service {
        instance: options.config.name.clone(),
        service: "_sendspin._tcp.local".into(),
        host: format!("ls9-player-{host_id}.local"),
        port: options.port,
        txt: vec![
            format!("path={}", options.path),
            format!("name={}", options.config.name),
        ],
        address,
    };
    let mut responder = mdns::Responder::start(service, log).map_err(|e| format!("mdns: {e}"))?;

    let filter = Arc::new(Mutex::new(TimeFilter::default()));
    let (to_audio, audio_rx) = mpsc::channel();
    let (audio_tx, from_audio) = mpsc::channel();
    let from_audio = Arc::new(Mutex::new(from_audio));
    let audio_filter = Arc::clone(&filter);
    let source = options.source;
    let initial_delay = options.config.output_delay_ms;
    let audio_notes = audio_tx.clone();
    let audio_control = control_tx.clone();
    let audio = thread::spawn(move || {
        audio_thread(
            audio_rx,
            audio_notes,
            audio_control,
            audio_filter,
            connect_focus,
            make_output,
            source,
            initial_delay,
            log,
        )
    });
    let volume_state = Arc::new(Mutex::new(volume.state()));
    let control = {
        let (state, notes) = (Arc::clone(&volume_state), audio_tx);
        thread::spawn(move || control_thread(control_rx, speaker, volume, state, notes, log))
    };

    let shared = Arc::new(Shared {
        output_delay: AtomicU16::new(initial_delay),
        delay_path,
        options,
        identity,
        filter,
        to_audio: Mutex::new(to_audio.clone()),
        from_audio,
        to_control: Mutex::new(control_tx.clone()),
        volume_state,
        should_stop,
        log,
        admitted: Mutex::new(None),
    });
    // Every accepted socket gets a thread. One that completes the
    // WebSocket upgrade replaces the admitted connection; anything else
    // (probes, plain HTTP) ends on its own without disturbing it.
    let mut threads: Vec<(Arc<AtomicBool>, JoinHandle<()>)> = Vec::new();
    while !should_stop() {
        match listener.accept() {
            Ok((stream, peer)) => {
                log(&format!("sendspin: connection from {}", peer.ip()));
                let stop = Arc::new(AtomicBool::new(false));
                let flag = Arc::clone(&stop);
                let shared = Arc::clone(&shared);
                let thread = thread::spawn(move || {
                    if let Err(e) = connection(stream, &shared, &flag) {
                        (shared.log)(&format!("sendspin: connection ended: {e}"));
                    }
                });
                threads.push((stop, thread));
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(100))
            }
            Err(e) => log(&format!("sendspin: accept failed: {e}")),
        }
        threads.retain(|(_, t)| !t.is_finished());
    }
    log("sendspin: stopping");
    for (stop, thread) in threads {
        stop.store(true, Ordering::SeqCst);
        let _ = thread.join();
    }
    let _ = to_audio.send(ToAudio::Shutdown);
    let _ = audio.join();
    let _ = control_tx.send(ControlMsg::Shutdown);
    let _ = control.join();
    responder.stop();
    Ok(())
}

struct Shared {
    options: Options,
    identity: Identity,
    filter: Arc<Mutex<TimeFilter>>,
    to_audio: Mutex<Sender<ToAudio>>,
    from_audio: Arc<Mutex<Receiver<FromAudio>>>,
    to_control: Mutex<Sender<ControlMsg>>,
    /// Latest `(volume, muted)`, for sessions that start later.
    volume_state: Arc<Mutex<Option<(u8, bool)>>>,
    should_stop: fn() -> bool,
    log: fn(&str),
    /// Stop flag of the connection whose session is in use.
    admitted: Mutex<Option<Arc<AtomicBool>>>,
    /// Current output delay, for sessions that start later.
    output_delay: AtomicU16,
    delay_path: PathBuf,
}

/// Send what the session produced: frames to the socket, audio events to
/// the audio thread. Returns false once the session closed.
fn flush(session: &mut Session, writer: &Mutex<TcpStream>, shared: &Shared) -> io::Result<bool> {
    let mut open = true;
    {
        let mut w = writer.lock().expect("writer");
        for out in session.take_out() {
            match out {
                Out::Text(t) => websocket::write_text(&mut *w, &t)?,
                Out::Binary(b) => websocket::write_binary(&mut *w, &b)?,
                Out::Close => {
                    let _ = websocket::write_close(&mut *w);
                    let _ = w.flush();
                    let _ = w.shutdown(Shutdown::Both);
                    open = false;
                }
            }
        }
    }
    let to_audio = shared.to_audio.lock().expect("to_audio");
    for event in session.take_audio() {
        let _ = to_audio.send(ToAudio::Event(event));
    }
    let to_control = shared.to_control.lock().expect("to_control");
    for command in session.take_commands() {
        if let Command::OutputDelay(ms) = command {
            let before = shared.output_delay.swap(ms, Ordering::SeqCst);
            if before != ms {
                (shared.log)(&format!("sendspin: output delay {before} -> {ms} ms"));
                if let Err(e) = store_output_delay(&shared.delay_path, ms) {
                    (shared.log)(&format!("sendspin: cannot store the output delay: {e}"));
                }
                let _ = to_audio.send(ToAudio::OutputDelay(ms));
            }
            continue;
        }
        let _ = to_control.send(ControlMsg::Command(command));
    }
    Ok(open)
}

fn connection(
    mut stream: TcpStream,
    shared: &Arc<Shared>,
    stop: &Arc<AtomicBool>,
) -> Result<(), String> {
    stream.set_nonblocking(false).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|e| e.to_string())?;
    websocket::accept(&mut stream, &shared.options.path).map_err(|e| format!("upgrade: {e}"))?;
    if let Some(previous) = shared
        .admitted
        .lock()
        .expect("admitted")
        .replace(Arc::clone(stop))
    {
        (shared.log)("sendspin: a new session replaces the previous one");
        previous.store(true, Ordering::SeqCst);
    }
    if let Err(e) = tune_socket(&stream) {
        (shared.log)(&format!("sendspin: socket options: {e}"));
    }
    let started = now_us();
    let last_rx = Arc::new(AtomicI64::new(started));
    let writer = Arc::new(Mutex::new(stream.try_clone().map_err(|e| e.to_string())?));
    let mut config = shared.options.config.clone();
    config.output_delay_ms = shared.output_delay.load(Ordering::SeqCst);
    let session = Arc::new(Mutex::new(Session::new(
        config,
        shared.identity.clone(),
        Arc::clone(&shared.filter),
        shared.log,
    )));
    {
        let mut s = session.lock().expect("session");
        // Start with the current volume, so the first state carries it.
        if let Some((v, m)) = *shared.volume_state.lock().expect("volume state") {
            let _ = s.set_volume_state(v, m);
        }
        s.start();
        flush(&mut s, &writer, shared).map_err(|e| e.to_string())?;
    }

    let closed = Arc::new(AtomicBool::new(false));
    let ticker = {
        let (session, writer, shared, closed, stop) = (
            Arc::clone(&session),
            Arc::clone(&writer),
            Arc::clone(shared),
            Arc::clone(&closed),
            Arc::clone(stop),
        );
        thread::spawn(move || {
            while !closed.load(Ordering::SeqCst) {
                thread::sleep(TICK);
                let mut s = session.lock().expect("session");
                if stop.load(Ordering::SeqCst) || (shared.should_stop)() {
                    let reason = if (shared.should_stop)() {
                        "shutdown"
                    } else {
                        "another_server"
                    };
                    s.goodbye(reason);
                    let _ = flush(&mut s, &writer, &shared);
                    break;
                }
                for note in shared.from_audio.lock().expect("from_audio").try_iter() {
                    let _ = match note {
                        FromAudio::VolumeState(v, m) => s.set_volume_state(v, m),
                        FromAudio::Leave => s.leave(),
                        FromAudio::Running(r) => s.set_running(r),
                        FromAudio::SpeakerControl(c) => {
                            let command = match c {
                                Control::Pause => "pause",
                                Control::Resume => "play",
                                Control::Stop => "stop",
                                Control::Next => "next",
                                Control::Previous => "previous",
                            };
                            let sent = s.controller_command(command);
                            (shared.log)(&format!(
                                "control: speaker {c:?} -> server {command}{}",
                                if matches!(sent, Ok(true)) {
                                    ""
                                } else {
                                    " (not accepted now)"
                                }
                            ));
                            sent.map(drop)
                        }
                        FromAudio::SpeakerStopped => match s.controller_command("stop") {
                            Ok(true) => {
                                (shared.log)("control: speaker stop -> server stop");
                                Ok(())
                            }
                            // Without the controller role: leave, or the
                            // server streams into silence.
                            _ => {
                                (shared.log)("control: speaker stop; leaving the group");
                                s.leave()
                            }
                        },
                    };
                }
                let _ = s.tick(now_us());
                match flush(&mut s, &writer, &shared) {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(e) => {
                        // The server stopped reading: end the reader too
                        // instead of waiting for the read timeout.
                        (shared.log)(&format!("sendspin: send failed: {e}"));
                        if let Ok(w) = writer.lock() {
                            let _ = w.shutdown(Shutdown::Both);
                        }
                        break;
                    }
                }
            }
        })
    };

    let mut reader = websocket::Reader::new(BufReader::with_capacity(READ_BUFFER, stream));
    let result = loop {
        let event = match reader.read_event() {
            Ok(event) => event,
            // Our own goodbye (shutdown, replaced) also ends the read.
            Err(_) if stop.load(Ordering::SeqCst) || (shared.should_stop)() => {
                break Err("closed by the player (shutdown or a newer session)".into());
            }
            Err(e) => break Err(read_failure(&e)),
        };
        let now = now_us();
        last_rx.store(now, Ordering::Relaxed);
        let mut s = session.lock().expect("session");
        let handled = match event {
            WsEvent::Text(bytes) => s.on_text(&bytes, now).map_err(|e| e.0),
            WsEvent::Binary(bytes) => s.on_binary(&bytes, now).map_err(|e| e.0),
            WsEvent::Ping(data) => {
                let mut w = writer.lock().expect("writer");
                websocket::write_pong(&mut *w, &data).map_err(|e| e.to_string())
            }
            WsEvent::Pong => Ok(()),
            WsEvent::Close(code, reason) => {
                (shared.log)(&format!(
                    "sendspin: the server closed the session (code {}, reason {reason:?})",
                    code.map_or_else(|| "none".to_string(), |c| c.to_string())
                ));
                break Ok(());
            }
        };
        let open = flush(&mut s, &writer, shared);
        if let Err(e) = handled {
            break Err(e);
        }
        match open {
            Ok(true) => {}
            Ok(false) => break Ok(()),
            Err(e) => break Err(format!("send failed: {e}")),
        }
    };
    closed.store(true, Ordering::SeqCst);
    let _ = ticker.join();
    {
        let now = now_us();
        let mut s = session.lock().expect("session");
        let summary = s.stats.summary(now);
        (shared.log)(&format!(
            "sendspin: session ended after {:.0} s, last message {} ms before; \
             {} chunks, delay p99 {:.1} max {:.1} ms, rtt max {:.1} ms, min_buffer {} ms",
            (now - started) as f64 / 1e6,
            (now - last_rx.load(Ordering::Relaxed)) / 1000,
            s.stats.chunks,
            summary.delay_p99_ms,
            summary.delay_max_ms,
            summary.round_trip_max_ms,
            s.min_buffer_ms()
        ));
    }
    // Unless a newer session took over, the stream can't continue without
    // a server.
    let still_admitted = {
        let mut admitted = shared.admitted.lock().expect("admitted");
        let ours = admitted.as_ref().is_some_and(|a| Arc::ptr_eq(a, stop));
        if ours {
            *admitted = None;
        }
        ours
    };
    if still_admitted {
        let to_audio = shared.to_audio.lock().expect("to_audio");
        let _ = to_audio.send(ToAudio::Event(Audio::End));
    }
    if let Ok(w) = writer.lock() {
        let _ = w.shutdown(Shutdown::Both);
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn audio_thread<F, O, C, M>(
    rx: Receiver<ToAudio>,
    tx: Sender<FromAudio>,
    control: Sender<ControlMsg>,
    filter: Arc<Mutex<TimeFilter>>,
    connect_focus: C,
    make_output: M,
    source: u32,
    initial_delay: u16,
    log: fn(&str),
) where
    F: FocusEvents,
    O: Output,
    C: Fn() -> Result<F, Error>,
    M: Fn() -> O,
{
    let mut player: Option<Player<F, O>> = None;
    let mut playout = Playout::default();
    let mut streaming = false;
    let mut buf = Vec::with_capacity(BLOCK_FRAMES * 8);
    let mut last_stats = Instant::now();
    let mut delay_us = i64::from(initial_delay) * 1000;
    let mut running = false;
    let mut underruns = 0;
    // Since when a claim is held without a stream (paused, or resumed and
    // waiting for the server).
    let mut held_since: Option<Instant> = None;
    loop {
        let playing = player.as_ref().is_some_and(|p| p.state() == State::Playing);
        let mut messages = Vec::new();
        if playing {
            messages.extend(rx.try_iter());
        } else {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(m) => {
                    messages.push(m);
                    messages.extend(rx.try_iter());
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        for message in messages {
            match message {
                ToAudio::Shutdown => {
                    if let Some(mut p) = player.take() {
                        p.stop();
                    }
                    return;
                }
                ToAudio::Event(Audio::Start(format)) => {
                    if !streaming {
                        playout.reset();
                        log(&format!("audio: stream starts, {} bit", format.bit_depth));
                    }
                    streaming = true;
                    held_since = None;
                    if let Some(p) = player.as_mut().filter(|p| p.state() == State::Paused) {
                        // Playing again after a pause: from the speaker's
                        // Resume (via the server) or the server's own play.
                        p.resume();
                    }
                    if player.as_ref().is_none_or(|p| p.state() == State::Idle) {
                        player = claim(&connect_focus, &make_output, source, log);
                    }
                }
                ToAudio::Event(Audio::Chunk {
                    timestamp,
                    format,
                    data,
                }) => {
                    if streaming {
                        playout.push(timestamp, format, &data);
                    }
                }
                ToAudio::Event(Audio::Clear { from }) => playout.clear(from),
                ToAudio::OutputDelay(ms) => delay_us = i64::from(ms) * 1000,
                ToAudio::Event(Audio::End) => {
                    if streaming {
                        log(&format!("audio: stream ends, {:?}", playout.stats));
                    }
                    streaming = false;
                    playout.reset();
                    if player.as_ref().is_some_and(|p| p.state() == State::Paused) {
                        // Paused on the speaker: keep the claim, so its
                        // Resume comes to us and resumes the queue.
                        log("audio: holding the paused claim for the speaker's Resume");
                        held_since = Some(Instant::now());
                    } else if let Some(mut p) = player.take() {
                        p.stop();
                    }
                }
            }
        }
        let Some(p) = player.as_mut() else {
            if running {
                running = false;
                let _ = tx.send(FromAudio::Running(false));
            }
            continue;
        };
        match p.state() {
            State::Playing => {
                let delay = i64::from(p.output_delay_frames().unwrap_or(0));
                let local = now_us() + delay * 1_000_000 / RATE as i64;
                // Audio leaves the speaker `delay_us` before whatever comes
                // after it plays: play that much further along the timeline.
                let play_at = filter.lock().expect("filter").compute_server_time(local) + delay_us;
                playout.render(BLOCK_FRAMES, play_at, &mut buf);
                p.write(&buf);
                let _ = p.focus_mut().serve(0);
            }
            State::Paused => {
                // Touch pause: keep the claim, stay silent, keep up with
                // the timeline so resume is in sync.
                let _ = p.focus_mut().serve(100);
                let now = filter.lock().expect("filter").compute_server_time(now_us());
                playout.discard_before(now);
                if held_since.is_some_and(|t| t.elapsed() > HOLD_PAUSED) {
                    log("audio: paused too long; releasing the output");
                    held_since = None;
                    p.stop();
                }
            }
            State::Idle => {}
        }
        if p.state() == State::Playing && !streaming {
            // Resumed on the speaker; the server should start streaming.
            let since = *held_since.get_or_insert_with(Instant::now);
            if since.elapsed() > WAIT_FOR_STREAM {
                log("audio: no stream after the resume; releasing the output");
                held_since = None;
                p.stop();
            }
        }
        for event in p.focus_mut().take_events() {
            match &event {
                Event::Volume(v) => {
                    let _ = control.send(ControlMsg::Observed(*v));
                }
                // The speaker's play controls also steer the server's
                // queue (stop is handled below, once the claim is gone).
                Event::Control(c) if *c != Control::Stop => {
                    let _ = tx.send(FromAudio::SpeakerControl(*c));
                }
                Event::FocusLost => {
                    log("audio: another renderer took the output; leaving the group");
                    let _ = tx.send(FromAudio::Leave);
                    streaming = false;
                    playout.reset();
                }
                _ => {}
            }
            p.handle(event);
        }
        if playout.stats.underruns > underruns {
            underruns = playout.stats.underruns;
            log(&format!(
                "audio: underrun, the buffer ran dry ({underruns} since start)"
            ));
        }
        let now_running = p.state() == State::Playing;
        if now_running != running {
            running = now_running;
            let _ = tx.send(FromAudio::Running(running));
        }
        if p.state() == State::Idle {
            log(&format!("audio: playback ended ({:?})", p.last_end()));
            player = None;
            held_since = None;
            if streaming {
                // The speaker stopped us (touch, app, standby): stop the
                // queue, or the server streams into silence.
                log("audio: stopped on the speaker");
                let _ = tx.send(FromAudio::SpeakerStopped);
                streaming = false;
                playout.reset();
            }
        }
        if last_stats.elapsed() > Duration::from_secs(10) && streaming {
            log(&format!(
                "audio: buffered {} ms, {:?}",
                playout.queued_frames() * 1000 / RATE as usize,
                playout.stats
            ));
            last_stats = Instant::now();
        }
    }
}

/// Claim the output and open the PCM.
fn claim<F, O, C, M>(
    connect_focus: &C,
    make_output: &M,
    source: u32,
    log: fn(&str),
) -> Option<Player<F, O>>
where
    F: FocusEvents,
    O: Output,
    C: Fn() -> Result<F, Error>,
    M: Fn() -> O,
{
    let focus = match connect_focus() {
        Ok(focus) => focus,
        Err(e) => {
            log(&format!("audio: focus service unavailable: {e}"));
            return None;
        }
    };
    let mut player = Player::new(focus, make_output()).with_source(source);
    match player.start() {
        Ok(()) if player.state() == State::Playing => {
            log("audio: output claimed");
            Some(player)
        }
        Ok(()) => {
            log(&format!(
                "audio: output not granted ({:?})",
                player.last_end()
            ));
            None
        }
        Err(e) => {
            log(&format!("audio: cannot start output: {e}"));
            None
        }
    }
}

/// Owns the speaker connection and the volume/mute state: applies
/// Music Assistant's commands and reports every change to the sessions.
fn control_thread(
    rx: Receiver<ControlMsg>,
    mut speaker: Option<Speaker>,
    mut volume: VolumeControl,
    latest: Arc<Mutex<Option<(u8, bool)>>>,
    notes: Sender<FromAudio>,
    log: fn(&str),
) {
    let publish = |volume: &VolumeControl| {
        let state = volume.state();
        *latest.lock().expect("volume state") = state;
        if let Some((v, m)) = state {
            let _ = notes.send(FromAudio::VolumeState(v, m));
        }
    };
    let apply = |speaker: &Option<Speaker>, value: Option<u8>| {
        if let (Some(speaker), Some(value)) = (speaker, value)
            && let Err(e) = speaker.set_volume(value)
        {
            log(&format!("speaker: cannot set volume: {e}"));
        }
    };
    while let Ok(message) = rx.recv() {
        match message {
            ControlMsg::Speaker(Update::Volume(v)) | ControlMsg::Observed(v) => {
                if volume.observed(v) {
                    log(&format!("control: speaker volume now {:?}", volume.state()));
                    publish(&volume);
                }
            }
            // Handled by the connection, never sent here.
            ControlMsg::Speaker(Update::Name(_)) | ControlMsg::Command(Command::OutputDelay(_)) => {
            }
            ControlMsg::Command(Command::Volume(v)) => {
                let set = volume.command_volume(v);
                log(&format!(
                    "control: volume {v} from the server, speaker gets {set:?}"
                ));
                apply(&speaker, set);
                publish(&volume);
            }
            ControlMsg::Command(Command::Mute(m)) => {
                let set = volume.command_mute(m);
                log(&format!(
                    "control: mute {m} from the server, speaker gets {set:?}"
                ));
                apply(&speaker, set);
                publish(&volume);
            }
            ControlMsg::Shutdown => break,
        }
    }
    if let Some(mut speaker) = speaker.take() {
        speaker.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, state: &str, mac: &str) -> (String, String, String) {
        (name.into(), format!("{state}\n"), format!("{mac}\n"))
    }

    #[test]
    fn prefers_the_ethernet_device_id_even_when_the_cable_is_out() {
        let entries = [
            entry("lo", "unknown", "00:00:00:00:00:00"),
            entry("eth0", "down", "00:11:22:33:44:55"),
            entry("p2p0", "down", "02:11:22:33:44:66"),
            entry("wlan0", "up", "00:AA:BB:CC:DD:EE"),
        ];
        assert_eq!(pick_mac(&entries), Some("00:11:22:33:44:55".into()));
    }

    #[test]
    fn falls_back_to_the_hardware_mac_of_an_interface_that_is_up() {
        let entries = [
            entry("lo", "unknown", "00:00:00:00:00:00"),
            entry("eth0", "down", "02:11:22:33:44:55"), // locally administered
            entry("wlan0", "up", "00:AA:BB:CC:DD:EE"),
        ];
        assert_eq!(pick_mac(&entries), Some("00:aa:bb:cc:dd:ee".into()));
        // Locally administered and multicast addresses don't identify a device.
        assert_eq!(pick_mac(&[entry("wlan0", "up", "02:aa:bb:cc:dd:ee")]), None);
        assert_eq!(pick_mac(&[entry("wlan0", "up", "01:aa:bb:cc:dd:ee")]), None);
        assert_eq!(pick_mac(&[entry("wlan0", "up", "nonsense")]), None);
    }

    #[test]
    fn output_delay_survives_a_restart_and_bad_files_are_ignored() {
        let dir = std::env::temp_dir().join(format!("ls9-delay-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(OUTPUT_DELAY_FILE);
        assert_eq!(load_output_delay(&path), None);
        store_output_delay(&path, 120).unwrap();
        assert_eq!(load_output_delay(&path), Some(120));
        store_output_delay(&path, 0).unwrap();
        assert_eq!(load_output_delay(&path), Some(0));
        std::fs::write(&path, "9000\n").unwrap();
        assert_eq!(load_output_delay(&path), None, "out of range");
        std::fs::write(&path, "soon").unwrap();
        assert_eq!(load_output_delay(&path), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn read_failures_name_the_cause() {
        let timeout = io::Error::from(io::ErrorKind::WouldBlock);
        assert!(read_failure(&timeout).contains("no message from the server for 30 s"));
        let eof = io::Error::from(io::ErrorKind::UnexpectedEof);
        assert!(read_failure(&eof).contains("without a WebSocket close"));
    }
}
