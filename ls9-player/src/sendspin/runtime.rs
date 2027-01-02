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
use super::session::{Audio, Command, Config, Out, Session};
use super::timing::Startup;
use super::volume::VolumeControl;
use crate::control::Control;
use crate::luci;
use crate::mdns;
use crate::player::{DEFAULT_SOURCE, Error, Event, FocusEvents, Output, Player, State};
use crate::playout::{Playout, RATE};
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
/// After the server ends a stream (a pause in Music Assistant or Home
/// Assistant), the output stays claimed and paused this long, so a resume
/// skips the claim and the PCM open. Shorter than V44's five-minute
/// inactivity standby.
pub const HOLD_AFTER_PAUSE: Duration = Duration::from_secs(240);
/// A resumed claim waits this long for the server to start streaming.
const WAIT_FOR_STREAM: Duration = Duration::from_secs(15);
// V44 can toggle playback if the new source is claimed during wake.
// The measured DSP wake cycle took ~300 ms. Buffer during this window.
const WAKE_SETTLE_US: i64 = 400_000;
/// After another source took the output, the queue is resumed when the
/// speaker is free again within this time; a longer takeover (someone
/// listening to AirPlay) leaves it paused.
const RESUME_WINDOW: Duration = Duration::from_secs(120);
/// File next to the identity that keeps `output_delay_ms`.
const OUTPUT_DELAY_FILE: &str = "output_delay_ms";
/// File next to the identity that keeps the last-playback server.
const LAST_PLAYBACK_FILE: &str = "last_playback_server";
/// A connection that has not sent `server/activate` by then is dropped.
const PROVISIONAL_TIMEOUT_US: i64 = 30_000_000;
/// Open sockets at most (admitted plus provisional plus probes).
const MAX_CONNECTIONS: usize = 4;
/// The whole upgrade request must arrive within this time.
const UPGRADE_TIMEOUT: Duration = Duration::from_secs(30);
/// Most audio queued: 60 s, nearly four times what the default
/// `buffer_capacity` holds at 16 bit. A server that ignores the capacity
/// cannot exhaust the LS9's memory.
const MAX_QUEUED_FRAMES: usize = 60 * 48_000;

/// Microseconds on the local monotonic clock since the first call.
pub fn now_us() -> i64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as i64
}

pub struct Options {
    pub config: Config,
    /// Log startup milestones with a common clock for USB correlation.
    pub trace_start: bool,
    /// Accept local play/pause and idle lead requests during a timing trial.
    pub trace_controls: bool,
    /// Ask the V44 controller to wake before local or server-initiated playback.
    pub wake_before_play: bool,
    /// Hold the output paused this long after the server ends a stream
    /// (zero: release at once).
    pub hold_after_pause: Duration,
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
            trace_start: false,
            trace_controls: false,
            // Measured: 1,250 ms starts need V44 woken before the claim.
            wake_before_play: true,
            hold_after_pause: HOLD_AFTER_PAUSE,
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
    /// Local timer tick while the controller wakes.
    WakeTimer,
    Event(Audio, Option<i64>),
    /// Keep the clock and return path specific to the admitted connection.
    Admit(Arc<Mutex<TimeFilter>>, Sender<FromAudio>, Arc<Conn>),
    /// Delay after the speaker's output changed, ms.
    OutputDelay(u16),
    /// What the speaker reports about its output (LUCI pushes).
    Speaker(luci::Push),
    Shutdown,
}

enum FromAudio {
    Leave,
    TrialLead(i64),
    /// The output started or stopped playing.
    Running(bool),
    /// The output is held paused for a quick resume, or not any more.
    Held(bool),
    /// A play control on the speaker (touch, app) for the server's queue.
    SpeakerControl(Control),
    /// The speaker stopped playback: stop the queue, or leave the group.
    SpeakerStopped,
    /// Another source took the output: pause the queue, or leave the group.
    Interrupted,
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

/// Follows a takeover of the output by another source, to resume the queue
/// once the speaker is free again.
#[derive(Default)]
pub struct Takeover {
    /// Since when, and whether the speaker has reported the other source
    /// yet (a stale "0" from before must not resume).
    since: Option<(Instant, bool)>,
}

impl Takeover {
    /// Another source took the output.
    pub fn started(&mut self, now: Instant) {
        self.since = Some((now, false));
    }

    /// Playback started again some other way.
    pub fn clear(&mut self) {
        self.since = None;
    }

    /// The speaker reports a source or play status. Returns true when the
    /// queue should resume: the other source came and then stopped (or the
    /// output went back to no source) within [`RESUME_WINDOW`], and the
    /// player is idle. A pause of the other source does not resume.
    pub fn push(&mut self, push: luci::Push, ours: u32, idle: bool, now: Instant) -> bool {
        let Some((since, seen_other)) = self.since else {
            return false;
        };
        if now.duration_since(since) > RESUME_WINDOW {
            self.since = None;
            return false;
        }
        let done = match push {
            luci::Push::Source(0) => true,
            luci::Push::Source(n) if n != ours => {
                self.since = Some((since, true));
                false
            }
            luci::Push::Source(_) => false,
            luci::Push::PlayStatus(status) => status == luci::STOPPED,
        };
        if done && seen_other && idle {
            self.since = None;
            return true;
        }
        false
    }
}

/// Rank of a connection by the highest activity it declares.
pub fn activity_rank(activities: &[String]) -> u8 {
    if activities.iter().any(|a| a == "playback") {
        2
    } else if activities.iter().any(|a| a == "pairing") {
        1
    } else {
        0
    }
}

/// Whether an activation on a provisional connection wins against the
/// admitted connection (spec: Multiple servers). Higher or equal rank wins;
/// between two empty activity sets only the last-playback server wins.
pub fn activation_wins(
    new_rank: u8,
    new_server: &str,
    old_rank: u8,
    old_server: &str,
    last_playback: Option<&str>,
) -> bool {
    if new_rank != old_rank {
        return new_rank > old_rank;
    }
    if new_rank == 0 {
        return last_playback == Some(new_server) && last_playback != Some(old_server);
    }
    true
}

/// One accepted connection.
#[derive(Default)]
struct Conn {
    /// Asked to end: displaced by another connection, or shutdown.
    stop: AtomicBool,
    /// End without a goodbye: a newer connection of the same server took
    /// over, and a goodbye would tell that server to stay away.
    quiet: AtomicBool,
    /// Admitted (won its first activation); only then does it reach the
    /// audio thread and the speaker.
    admitted: AtomicBool,
    /// A successful local Wake also covers its subsequent playback activation.
    play_wake_until: AtomicI64,
    claim_after: AtomicI64,
    /// Includes a held pause. Wake on such a claim can generate another Resume.
    claimed: AtomicBool,
}

impl Conn {
    fn wake(&self, activation: bool, now: i64, send: impl FnOnce() -> bool) {
        if !self.admitted.load(Ordering::SeqCst)
            || self.stop.load(Ordering::SeqCst)
            || self.claimed.load(Ordering::SeqCst)
        {
            return;
        }
        let until = self.play_wake_until.swap(0, Ordering::Relaxed);
        if activation && now < until {
            return;
        }
        if send() {
            self.claim_after
                .store(now + WAKE_SETTLE_US, Ordering::SeqCst);
            if !activation {
                self.play_wake_until
                    .store(now + 5_000_000, Ordering::Relaxed);
            }
        }
    }
}

struct Admitted {
    conn: Arc<Conn>,
    notes: Sender<FromAudio>,
    server_id: String,
    rank: u8,
}

enum Verdict {
    Admitted,
    Updated,
    Rejected,
}

/// Arbitrate an activation of `conn` (spec: Multiple servers).
fn arbitrate(
    shared: &Shared,
    conn: &Arc<Conn>,
    server_id: &str,
    activities: &[String],
    filter: &Arc<Mutex<TimeFilter>>,
    notes: &Sender<FromAudio>,
) -> Verdict {
    let rank = activity_rank(activities);
    let mut admitted = shared.admitted.lock().expect("admitted");
    // An activation already in flight cannot reclaim a displaced connection.
    if conn.stop.load(Ordering::SeqCst) {
        return Verdict::Rejected;
    }
    let verdict = match admitted.as_mut() {
        Some(current) if Arc::ptr_eq(&current.conn, conn) => {
            current.rank = rank;
            Verdict::Updated
        }
        Some(current) if !current.conn.stop.load(Ordering::SeqCst) => {
            let same_server = current.server_id == server_id;
            let last = shared.last_playback.lock().expect("last playback").clone();
            if same_server
                || activation_wins(
                    rank,
                    server_id,
                    current.rank,
                    &current.server_id,
                    last.as_deref(),
                )
            {
                (shared.log)(if same_server {
                    "sendspin: a newer connection of the same server takes over"
                } else {
                    "sendspin: another server takes over"
                });
                current.conn.quiet.store(same_server, Ordering::SeqCst);
                current.conn.stop.store(true, Ordering::SeqCst);
                // The old stream cannot go on without its server and clock.
                let _ = shared
                    .to_audio
                    .lock()
                    .expect("to_audio")
                    .send(ToAudio::Event(Audio::Deactivate, None));
                Verdict::Admitted
            } else {
                Verdict::Rejected
            }
        }
        _ => Verdict::Admitted,
    };
    if matches!(verdict, Verdict::Admitted) {
        conn.admitted.store(true, Ordering::SeqCst);
        *admitted = Some(Admitted {
            conn: Arc::clone(conn),
            notes: notes.clone(),
            server_id: server_id.to_string(),
            rank,
        });
        let _ = shared
            .to_audio
            .lock()
            .expect("to_audio")
            .send(ToAudio::Admit(
                Arc::clone(filter),
                notes.clone(),
                Arc::clone(conn),
            ));
    }
    // Keep the last-playback update in admission order on rapid reconnects.
    if rank == 2 && !matches!(verdict, Verdict::Rejected) {
        let mut last = shared.last_playback.lock().expect("last playback");
        if last.as_deref() != Some(server_id) {
            *last = Some(server_id.to_string());
            if let Err(e) = std::fs::write(&shared.last_playback_path, format!("{server_id}\n")) {
                (shared.log)(&format!(
                    "sendspin: cannot store the last-playback server: {e}"
                ));
            }
        }
    }
    verdict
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
    let last_playback_path = delay_path.with_file_name(LAST_PLAYBACK_FILE);
    let last_playback = std::fs::read_to_string(&last_playback_path)
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| t.len() == 43);
    if let Some(ms) = load_output_delay(&delay_path) {
        options.config.output_delay_ms = ms;
    }
    options.config.output_delay_settable = true;
    log(&format!(
        "sendspin: output delay {} ms, min_buffer {} ms, lead {} ms ({} ms while playing, \
         {} ms while held), hold after pause {} s, wake before play {}",
        options.config.output_delay_ms,
        options.config.min_buffer_ms,
        options.config.required_lead_time_ms,
        options.config.running_lead_time_ms,
        options.config.held_lead_time_ms,
        options.hold_after_pause.as_secs(),
        if options.wake_before_play {
            "on"
        } else {
            "off"
        }
    ));

    // The speaker's control API: name, volume, and volume commands.
    let (control_tx, control_rx) = mpsc::channel::<ControlMsg>();
    let mut volume = VolumeControl::default();
    let speaker = options.speaker_host.clone().map(|host| {
        let tx = control_tx.clone();
        Arc::new(Speaker::start(
            &host,
            move |u| drop(tx.send(ControlMsg::Speaker(u))),
            log,
        ))
    });
    if speaker.is_some() {
        // Wait briefly for the first status: it names the speaker and
        // carries its volume.
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut named = false;
        while !named || volume.state().is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            match crate::time::recv_timeout(&control_rx, left) {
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

    let (to_audio, audio_rx) = mpsc::channel();
    let source = options.source;
    let initial_delay = options.config.output_delay_ms;
    let hold_after_pause = options.hold_after_pause;
    let audio_control = control_tx.clone();
    let audio = thread::spawn(move || {
        audio_thread(
            audio_rx,
            audio_control,
            connect_focus,
            make_output,
            source,
            initial_delay,
            hold_after_pause,
            log,
        )
    });
    // Source changes from the LUCI port, to resume after a takeover.
    let luci = options.speaker_host.clone().map(|host| {
        let tx = to_audio.clone();
        luci::Events::start(&host, move |p| drop(tx.send(ToAudio::Speaker(p))), log)
    });
    let volume_state = Arc::new(Mutex::new(volume.state()));
    let wake_speaker = if options.wake_before_play {
        speaker.clone()
    } else {
        None
    };
    let control = {
        let state = Arc::clone(&volume_state);
        thread::spawn(move || control_thread(control_rx, speaker, volume, state, log))
    };

    let shared = Arc::new(Shared {
        wake_speaker,
        last_playback: Mutex::new(last_playback),
        last_playback_path,
        output_delay: AtomicU16::new(initial_delay),
        delay_path,
        options,
        identity,
        to_audio: Mutex::new(to_audio.clone()),
        to_control: Mutex::new(control_tx.clone()),
        volume_state,
        should_stop,
        log,
        admitted: Mutex::new(None),
    });
    if shared.options.trace_controls {
        // Use the same supported controller commands as touch events.
        // A request belongs to the current session only.
        let weak = Arc::downgrade(&shared);
        thread::spawn(move || {
            for line in io::stdin().lines().map_while(Result::ok) {
                let Some(shared) = weak.upgrade() else { break };
                let note = match line.trim() {
                    "play" => FromAudio::SpeakerControl(Control::Resume),
                    "pause" => FromAudio::SpeakerControl(Control::Pause),
                    s if let Some(value) = s.strip_prefix("lead ") => {
                        let Ok(ms) = value.parse() else { continue };
                        FromAudio::TrialLead(ms)
                    }
                    _ => continue,
                };
                if let Some(active) = &*shared.admitted.lock().expect("admitted") {
                    let _ = active.notes.send(note);
                }
            }
        });
    }
    // Every accepted socket gets a thread. Only a winning activation
    // replaces the admitted connection.
    let mut threads: Vec<(Arc<Conn>, JoinHandle<()>)> = Vec::new();
    while !should_stop() {
        match listener.accept() {
            Ok((stream, peer)) => {
                threads.retain(|(_, t)| !t.is_finished());
                if threads.len() >= MAX_CONNECTIONS {
                    log("sendspin: too many connections; refusing one");
                    drop(stream);
                    continue;
                }
                log(&format!("sendspin: connection from {}", peer.ip()));
                let conn = Arc::new(Conn::default());
                let ours = Arc::clone(&conn);
                let shared = Arc::clone(&shared);
                let thread = thread::spawn(move || {
                    if let Err(e) = connection(stream, &shared, &ours) {
                        (shared.log)(&format!("sendspin: connection ended: {e}"));
                    }
                });
                threads.push((conn, thread));
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(100))
            }
            Err(e) => {
                log(&format!("sendspin: accept failed: {e}"));
                // Out of descriptors the error repeats at once.
                thread::sleep(Duration::from_millis(100));
            }
        }
        threads.retain(|(_, t)| !t.is_finished());
    }
    log("sendspin: stopping");
    for (conn, thread) in threads {
        conn.stop.store(true, Ordering::SeqCst);
        let _ = thread.join();
    }
    let _ = to_audio.send(ToAudio::Shutdown);
    let _ = audio.join();
    let _ = control_tx.send(ControlMsg::Shutdown);
    let _ = control.join();
    drop(luci);
    responder.stop();
    Ok(())
}

struct Shared {
    wake_speaker: Option<Arc<Speaker>>,
    options: Options,
    identity: Identity,
    to_audio: Mutex<Sender<ToAudio>>,
    to_control: Mutex<Sender<ControlMsg>>,
    /// Latest `(volume, muted)`, for sessions that start later.
    volume_state: Arc<Mutex<Option<(u8, bool)>>>,
    should_stop: fn() -> bool,
    log: fn(&str),
    /// The admitted connection, its server and rank.
    admitted: Mutex<Option<Admitted>>,
    /// Server that last held an admitted connection with playback.
    last_playback: Mutex<Option<String>>,
    last_playback_path: PathBuf,
    /// Current output delay, for sessions that start later.
    output_delay: AtomicU16,
    delay_path: PathBuf,
}

impl Shared {
    /// Called with the connection's session locked, before flushing the
    /// command or opening the output. A failed Wake must not swallow Play.
    fn wake(&self, conn: &Conn, activation: bool) {
        let Some(speaker) = &self.wake_speaker else {
            return;
        };
        conn.wake(activation, now_us(), || {
            let result = speaker.wake();
            if self.options.trace_start {
                let trigger = if activation { "activation" } else { "play" };
                (self.log)(&format!(
                    "startup_wake unix_us={} trigger={trigger} sent={}",
                    super::timing::unix_us(),
                    result.is_ok()
                ));
            }
            if let Err(e) = result {
                (self.log)(&format!("speaker: wake failed: {e}"));
                return false;
            }
            true
        });
    }
}

/// Send what the session produced: frames to the socket, audio events to
/// the audio thread. Returns false once the session closed.
fn flush(
    session: &mut Session,
    writer: &Mutex<TcpStream>,
    shared: &Shared,
    conn: &Conn,
    received: Option<i64>,
) -> io::Result<bool> {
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
    if !conn.admitted.load(Ordering::SeqCst) || conn.stop.load(Ordering::SeqCst) {
        // Not (or no longer) the admitted connection: nothing of it may
        // reach the speaker.
        session.take_audio();
        session.take_commands();
        return Ok(open);
    }
    for event in session.take_audio() {
        let _ = to_audio.send(ToAudio::Event(event, received));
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

/// The socket while the upgrade request is read. The read timeout alone
/// restarts with every byte, so a slow peer could hold a connection slot
/// and delay shutdown indefinitely. The caller sets a short read timeout.
struct Upgrade<'a> {
    stream: &'a TcpStream,
    conn: &'a Conn,
    deadline: Instant,
}

impl io::Read for Upgrade<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if Instant::now() >= self.deadline || self.conn.stop.load(Ordering::SeqCst) {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "upgrade request not completed",
                ));
            }
            match self.stream.read(buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                result => return result,
            }
        }
    }
}

impl Write for Upgrade<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

fn connection(stream: TcpStream, shared: &Arc<Shared>, conn: &Arc<Conn>) -> Result<(), String> {
    stream.set_nonblocking(false).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_millis(200)))
        .and_then(|()| stream.set_write_timeout(Some(WRITE_TIMEOUT)))
        .map_err(|e| e.to_string())?;
    let mut upgrade = Upgrade {
        stream: &stream,
        conn,
        deadline: Instant::now() + UPGRADE_TIMEOUT,
    };
    websocket::accept(&mut upgrade, &shared.options.path).map_err(|e| format!("upgrade: {e}"))?;
    // Provisional until its first server/activate wins admission: the
    // admitted connection plays on undisturbed meanwhile.
    if let Err(e) = tune_socket(&stream) {
        (shared.log)(&format!("sendspin: socket options: {e}"));
    }
    let started = now_us();
    let last_rx = Arc::new(AtomicI64::new(started));
    let writer = Arc::new(Mutex::new(stream.try_clone().map_err(|e| e.to_string())?));
    let mut config = shared.options.config.clone();
    config.output_delay_ms = shared.output_delay.load(Ordering::SeqCst);
    // Each connection syncs its own clock; the audio thread follows it once
    // the connection is admitted.
    let filter = Arc::new(Mutex::new(TimeFilter::default()));
    let session = Arc::new(Mutex::new(Session::new(
        config,
        shared.identity.clone(),
        Arc::clone(&filter),
        shared.log,
    )));
    {
        let mut s = session.lock().expect("session");
        // Start with the current volume, so the first state carries it.
        if let Some((v, m)) = *shared.volume_state.lock().expect("volume state") {
            let _ = s.set_volume_state(v, m);
        }
        s.start();
        flush(&mut s, &writer, shared, conn, None).map_err(|e| e.to_string())?;
    }

    // A replacement session must never consume a previous server's
    // pending controls, even if the old ticker has already exited.
    let (notes, from_audio) = mpsc::channel();
    let closed = Arc::new(AtomicBool::new(false));
    let ticker = {
        let (session, writer, shared, closed, conn) = (
            Arc::clone(&session),
            Arc::clone(&writer),
            Arc::clone(shared),
            Arc::clone(&closed),
            Arc::clone(conn),
        );
        thread::spawn(move || {
            while !closed.load(Ordering::SeqCst) {
                thread::sleep(TICK);
                let mut s = session.lock().expect("session");
                if conn.stop.load(Ordering::SeqCst) || (shared.should_stop)() {
                    if (shared.should_stop)() {
                        s.goodbye("shutdown");
                    } else if conn.quiet.load(Ordering::SeqCst) {
                        s.close_quietly();
                    } else {
                        s.goodbye("another_server");
                    }
                    let _ = flush(&mut s, &writer, &shared, &conn, None);
                    break;
                }
                if !conn.admitted.load(Ordering::SeqCst)
                    && now_us() - started > PROVISIONAL_TIMEOUT_US
                {
                    (shared.log)(
                        "sendspin: no server/activate within 30 s; dropping the connection",
                    );
                    s.close_quietly();
                    let _ = flush(&mut s, &writer, &shared, &conn, None);
                    break;
                }
                if conn.admitted.load(Ordering::SeqCst)
                    && let Some((v, m)) = *shared.volume_state.lock().expect("volume state")
                {
                    let _ = s.set_volume_state(v, m);
                }
                for note in from_audio.try_iter() {
                    let _ = match note {
                        FromAudio::Leave => s.leave(),
                        FromAudio::Running(r) => s.set_running(r),
                        FromAudio::Held(h) => s.set_held(h),
                        FromAudio::TrialLead(ms) => {
                            let result = s.trial_lead(ms);
                            (shared.log)(&format!(
                                "startup_lead unix_us={} ms={ms} accepted={}",
                                super::timing::unix_us(),
                                matches!(result, Ok(true))
                            ));
                            result.map(drop)
                        }
                        FromAudio::SpeakerControl(c) => {
                            let command = match c {
                                Control::Pause => "pause",
                                Control::Resume => "play",
                                Control::Stop => "stop",
                                Control::Next => "next",
                                Control::Previous => "previous",
                            };
                            let sent = s.controller_command(command);
                            if command == "play" && matches!(sent, Ok(true)) && s.idle_player() {
                                shared.wake(&conn, false);
                            }
                            if shared.options.trace_start && matches!(sent, Ok(true)) {
                                (shared.log)(&format!(
                                    "startup_cmd unix_us={} command={command}",
                                    super::timing::unix_us()
                                ));
                            }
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
                        FromAudio::Interrupted => match s.controller_command("pause") {
                            Ok(true) => {
                                (shared.log)(
                                    "control: another source took the output -> server pause",
                                );
                                Ok(())
                            }
                            _ => {
                                (shared.log)(
                                    "control: another source took the output; leaving the group",
                                );
                                s.leave()
                            }
                        },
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
                match flush(&mut s, &writer, &shared, &conn, None) {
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
    let mut was_playback = false;
    let result = loop {
        let event = match reader.read_event() {
            Ok(event) => event,
            // Our own goodbye (shutdown, replaced) also ends the read.
            Err(_) if conn.stop.load(Ordering::SeqCst) || (shared.should_stop)() => {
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
        if let Some(activities) = s.take_activation() {
            let server_id = s.server_id().to_string();
            match arbitrate(shared, conn, &server_id, &activities, &filter, &notes) {
                verdict @ (Verdict::Admitted | Verdict::Updated) => {
                    if matches!(verdict, Verdict::Admitted) {
                        (shared.log)("sendspin: connection admitted");
                    }
                    if handled.is_ok() && !was_playback && s.playback() && s.idle_player() {
                        shared.wake(conn, true);
                    }
                    was_playback = s.playback();
                }
                Verdict::Rejected if conn.stop.load(Ordering::SeqCst) => break Ok(()),
                Verdict::Rejected => {
                    (shared.log)(
                        "sendspin: activation loses against the admitted server; rejecting",
                    );
                    s.reject();
                }
            }
        }
        let open = flush(
            &mut s,
            &writer,
            shared,
            conn,
            shared.options.trace_start.then_some(now),
        );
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
    {
        let mut admitted = shared.admitted.lock().expect("admitted");
        let ours = admitted
            .as_ref()
            .is_some_and(|a| Arc::ptr_eq(&a.conn, conn));
        if ours {
            // Queue the reset before another connection can start a stream.
            let to_audio = shared.to_audio.lock().expect("to_audio");
            let _ = to_audio.send(ToAudio::Event(Audio::Deactivate, None));
            *admitted = None;
        }
    }
    if let Ok(w) = writer.lock() {
        let _ = w.shutdown(Shutdown::Both);
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn audio_thread<F, O, C, M>(
    rx: Receiver<ToAudio>,
    control: Sender<ControlMsg>,
    connect_focus: C,
    make_output: M,
    source: u32,
    initial_delay: u16,
    hold_after_pause: Duration,
    log: fn(&str),
) where
    F: FocusEvents,
    O: Output,
    C: Fn() -> Result<F, Error>,
    M: Fn() -> O,
{
    // No recipient or server clock until the first admission.
    let (mut tx, _) = mpsc::channel();
    let mut filter = Arc::<Mutex<TimeFilter>>::default();
    let mut conn = Arc::<Conn>::default();
    let mut player: Option<Player<F, O>> = None;
    let mut playout = Playout::default();
    let mut streaming = false;
    let mut overflowing = false;
    let mut buf = Vec::with_capacity(BLOCK_FRAMES * 8);
    let mut last_stats = Instant::now();
    let mut delay_us = i64::from(initial_delay) * 1000;
    let mut running = false;
    let mut underruns = 0;
    // Since when a claim is held without a stream (paused, or resumed and
    // waiting for the server).
    let mut held_since: Option<Instant> = None;
    let mut offer_until = None;
    // How long the current hold may last (a speaker pause or a server's).
    let mut hold_limit = HOLD_PAUSED;
    let mut held = false;
    let mut takeover = Takeover::default();
    let mut trace: Option<Startup> = None;
    loop {
        let playing = player.as_ref().is_some_and(|p| p.state() == State::Playing);
        let mut messages = Vec::new();
        if playing {
            messages.extend(rx.try_iter());
        } else {
            let timeout = if streaming && player.is_none() {
                let left = conn.claim_after.load(Ordering::SeqCst) - now_us();
                Duration::from_micros(left.clamp(0, 100_000) as u64)
            } else {
                Duration::from_millis(100)
            };
            match crate::time::recv_timeout(&rx, timeout) {
                Ok(m) => {
                    messages.push(m);
                    messages.extend(rx.try_iter());
                }
                Err(RecvTimeoutError::Timeout) if streaming && player.is_none() => {
                    messages.push(ToAudio::WakeTimer);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        for message in messages {
            match message {
                ToAudio::WakeTimer => {}
                ToAudio::Shutdown => {
                    if let Some(mut p) = player.take() {
                        p.stop();
                    }
                    return;
                }
                ToAudio::Admit(f, notes, active) => {
                    if offer_until.take().is_some()
                        && let Some(p) = player.as_mut()
                    {
                        p.focus_mut().offer_preparation(false);
                    }
                    conn = active;
                    filter = f;
                    tx = notes;
                    running = false;
                }
                ToAudio::Event(Audio::Start(format), received) => {
                    let fresh = !streaming;
                    if fresh {
                        trace = received.map(|at| {
                            let mode = if player.is_some() { "resume" } else { "idle" };
                            Startup::new(at, mode, log)
                        });
                        playout.reset();
                        log(&format!("audio: stream starts, {} bit", format.bit_depth));
                    }
                    streaming = true;
                    held_since = None;
                    takeover.clear();
                    // Playing again after a pause (the speaker's Resume via
                    // the server, or the server's own play). An in-place
                    // update of a running stream leaves a local pause alone.
                    if fresh && let Some(p) = player.as_mut().filter(|p| p.state() == State::Paused)
                    {
                        p.resume();
                        if let Some(t) = &trace {
                            t.mark("resume");
                        }
                    }
                }
                ToAudio::Event(
                    Audio::Chunk {
                        timestamp,
                        format,
                        data,
                    },
                    received,
                ) => {
                    if streaming {
                        if !data.is_empty()
                            && let (Some(t), Some(at)) = (&mut trace, received)
                            && t.received_chunk(at)
                        {
                            t.chunk(at, timestamp, &filter.lock().expect("filter"), delay_us);
                        }
                        if playout.queued_frames() >= MAX_QUEUED_FRAMES {
                            if !overflowing {
                                log("audio: buffer full; dropping audio beyond 60 s");
                            }
                            overflowing = true;
                        } else {
                            overflowing = false;
                            playout.push(timestamp, format, &data);
                        }
                    }
                }
                ToAudio::Event(Audio::Clear { from }, received) => {
                    if from.is_none() && streaming {
                        if let Some(t) = trace.take() {
                            t.mark("cleared");
                        }
                        trace = received.map(|at| Startup::new(at, "clear", log));
                    }
                    playout.clear(from);
                }
                ToAudio::OutputDelay(ms) => delay_us = i64::from(ms) * 1000,
                ToAudio::Speaker(push) => {
                    let idle = player.is_none() && !streaming;
                    if takeover.push(push, source, idle, Instant::now()) {
                        log("audio: the speaker is free again; resuming the queue");
                        let _ = tx.send(FromAudio::SpeakerControl(Control::Resume));
                    }
                }
                ToAudio::Event(end @ (Audio::End | Audio::Deactivate), received) => {
                    if let Some(t) = trace.take() {
                        t.end(received);
                    }
                    if streaming {
                        log(&format!("audio: stream ends, {:?}", playout.stats));
                    }
                    streaming = false;
                    playout.reset();
                    if end == Audio::Deactivate {
                        takeover.clear();
                        held_since = None;
                    }
                    let state = player.as_ref().map(Player::state);
                    if end == Audio::End && state == Some(State::Paused) {
                        // Paused on the speaker: keep the claim, so its
                        // Resume comes to us and resumes the queue.
                        log("audio: holding the paused claim for the speaker's Resume");
                        held_since = Some(Instant::now());
                        hold_limit = HOLD_PAUSED;
                        held = true;
                        let _ = tx.send(FromAudio::Held(true));
                    } else if end == Audio::End
                        && state == Some(State::Playing)
                        && !hold_after_pause.is_zero()
                        && let Some(p) = player.as_mut()
                    {
                        // Paused in the app (the server ended the stream):
                        // report paused but keep the claim and the PCM, so
                        // a resume within the hold skips the cold start.
                        p.handle(Event::Control(Control::Pause));
                        if p.state() == State::Paused {
                            log("audio: holding the output paused for a quick resume");
                            // Music Assistant pauses us about 1.4 s before
                            // opening the buffered AirPlay connection.
                            if source == DEFAULT_SOURCE {
                                offer_until = Some(Instant::now() + Duration::from_secs(4));
                                p.focus_mut().offer_preparation(true);
                            }
                            held_since = Some(Instant::now());
                            hold_limit = hold_after_pause;
                            // Tell the session now, so the shorter lead goes
                            // out before the server's next start.
                            held = true;
                            let _ = tx.send(FromAudio::Held(true));
                        } else if let Some(mut p) = player.take() {
                            p.stop();
                            conn.claimed.store(false, Ordering::SeqCst);
                        }
                    } else if let Some(mut p) = player.take() {
                        p.stop();
                        conn.claimed.store(false, Ordering::SeqCst);
                    }
                }
            }
            // Keep accepting chunks, cancellations and replacement connections
            // during wake. The server's playout timestamps never move.
            if streaming && player.is_none() && now_us() >= conn.claim_after.load(Ordering::SeqCst)
            {
                player = claim(&connect_focus, &make_output, source, log, trace.as_ref());
                conn.claimed.store(player.is_some(), Ordering::SeqCst);
                if player.is_none() {
                    if let Some(t) = trace.take() {
                        t.mark("denied");
                    }
                    log("audio: cannot claim the output; leaving the group");
                    let _ = tx.send(FromAudio::Leave);
                    streaming = false;
                    playout.reset();
                }
            }
        }
        let Some(p) = player.as_mut() else {
            if running {
                running = false;
                let _ = tx.send(FromAudio::Running(false));
            }
            if held {
                held = false;
                let _ = tx.send(FromAudio::Held(false));
            }
            continue;
        };
        let served = match p.state() {
            State::Playing => {
                let delay = i64::from(p.output_delay_frames().unwrap_or(0));
                let local = now_us() + delay * 1_000_000 / RATE as i64;
                // Audio leaves the speaker `delay_us` before whatever comes
                // after it plays: play that much further along the timeline.
                let play_at = filter.lock().expect("filter").compute_server_time(local) + delay_us;
                let first = playout.render(BLOCK_FRAMES, play_at, &mut buf);
                let written = p.write(&buf);
                if let Some(t) = &mut trace {
                    if !t.onset_done {
                        t.onset_done = t.written(first, local, delay, &buf, written);
                    }
                    t.buffer(&playout, local);
                }
                p.focus_mut().serve(0)
            }
            State::Paused => {
                // Touch pause: keep the claim, stay silent, keep up with
                // the timeline so resume is in sync.
                let result = p.focus_mut().serve(0);
                let now = filter.lock().expect("filter").compute_server_time(now_us());
                playout.discard_before(now);
                if held_since.is_some_and(|t| t.elapsed() > hold_limit) {
                    log("audio: paused too long; releasing the output");
                    held_since = None;
                    p.stop();
                }
                result
            }
            State::Idle => Ok(()),
        };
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
                    if *c == Control::Pause
                        && let Some(t) = &trace
                    {
                        t.mark("controller_pause");
                    }
                    let _ = tx.send(FromAudio::SpeakerControl(*c));
                }
                Event::FocusLost | Event::Handoff => {
                    log("audio: another renderer took the output");
                    // A takeover must never undo a user's pause.
                    if streaming && p.state() == State::Playing {
                        let _ = tx.send(FromAudio::Interrupted);
                        // A local switch is intentional. A later source
                        // change must not restart the old queue.
                        if event == Event::FocusLost {
                            takeover.started(Instant::now());
                        }
                    }
                    streaming = false;
                    playout.reset();
                }
                _ => {}
            }
            p.handle(event);
        }
        if let Err(e) = served {
            log(&format!("audio: focus service failed: {e}"));
            p.handle(Event::Disconnected);
        }
        if playout.stats.underruns > underruns {
            underruns = playout.stats.underruns;
            log(&format!(
                "audio: underrun, the buffer ran dry ({underruns} since start)"
            ));
        }
        // Check after serving the controller so a pending Resume wins.
        if let Some(until) = offer_until {
            if streaming || p.state() != State::Paused || Instant::now() >= until {
                p.focus_mut().offer_preparation(false);
                offer_until = None;
            } else if p.focus_mut().grant_preparation() {
                log("handoff: releasing paused Sendspin for buffered AirPlay");
                offer_until = None;
                p.stop();
            }
        }
        let now_held = p.state() == State::Paused && held_since.is_some();
        if now_held != held {
            held = now_held;
            let _ = tx.send(FromAudio::Held(held));
        }
        let now_running = p.state() == State::Playing;
        if now_running != running {
            running = now_running;
            if running && let Some(t) = &trace {
                t.mark("running");
            }
            let _ = tx.send(FromAudio::Running(running));
        }
        if p.state() == State::Idle {
            log(&format!("audio: playback ended ({:?})", p.last_end()));
            player = None;
            conn.claimed.store(false, Ordering::SeqCst);
            if let Some(t) = trace.take() {
                t.mark("stopped");
            }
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
    trace: Option<&Startup>,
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
    if let Some(t) = trace {
        t.mark("request");
    }
    match player.start_with(|_| {
        if let Some(t) = trace {
            t.mark("reported");
        }
    }) {
        Ok(()) if player.state() == State::Playing => {
            if let Some(t) = trace {
                t.mark("opened");
            }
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
/// Music Assistant's commands and publishes the latest state for the ticker.
fn control_thread(
    rx: Receiver<ControlMsg>,
    speaker: Option<Arc<Speaker>>,
    mut volume: VolumeControl,
    latest: Arc<Mutex<Option<(u8, bool)>>>,
    log: fn(&str),
) {
    let publish = |volume: &VolumeControl| {
        *latest.lock().expect("volume state") = volume.state();
    };
    let apply = |speaker: &Option<Arc<Speaker>>, value: Option<u8>| {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binder::{focus_code, listener_code};
    use crate::fake::{self, Call, FakeOutput};
    use crate::fake_binder::{FakeBinder, Kernel, Scheduled, When};
    use crate::sendspin::session::PcmFormat;
    use crate::transport::BinderFocus;

    const PCM: PcmFormat = PcmFormat {
        sample_rate: 48_000,
        channels: 2,
        bit_depth: 16,
    };

    fn pause() -> Scheduled {
        Scheduled {
            when: When::During(focus_code::UPDATE_PLAYER_STATE),
            code: listener_code::PLAY_CONTROL,
            data: b"PAUSE\0\0\0".to_vec(),
            one_way: false,
        }
    }

    fn takeover() -> Scheduled {
        Scheduled {
            when: When::Idle { after_waits: 0 },
            code: listener_code::STOP,
            data: vec![],
            one_way: false,
        }
    }

    // Queue the second batch during the first claim. The actual audio loop
    // handles the Binder callbacks between batches, without timing sleeps.
    fn run_audio(
        init: impl FnOnce(&mut Kernel),
        next: Vec<ToAudio>,
    ) -> (Vec<FromAudio>, fake::Log) {
        run_audio_holding(Duration::ZERO, init, next)
    }

    fn run_audio_holding(
        hold: Duration,
        init: impl FnOnce(&mut Kernel),
        next: Vec<ToAudio>,
    ) -> (Vec<FromAudio>, fake::Log) {
        let log = fake::log();
        let (send, rx) = mpsc::channel();
        let (tx, notes) = mpsc::channel();
        let (control, _) = mpsc::channel();
        let script = std::cell::Cell::new(Some((init, next)));
        send.send(ToAudio::Admit(Arc::default(), tx, Arc::default()))
            .unwrap();
        send.send(ToAudio::Event(Audio::Start(PCM), None)).unwrap();
        audio_thread(
            rx,
            control,
            || {
                let (driver, kernel) = FakeBinder::new(true, true);
                if let Some((init, next)) = script.take() {
                    init(&mut kernel.borrow_mut());
                    for message in next {
                        send.send(message).unwrap();
                    }
                    send.send(ToAudio::Shutdown).unwrap();
                }
                BinderFocus::connect(driver, 0x42000, None)
            },
            || FakeOutput::new(&log),
            DEFAULT_SOURCE,
            0,
            hold,
            |_| {},
        );
        (notes.try_iter().collect(), log)
    }

    #[test]
    fn a_fully_buffered_clip_starts_without_another_packet_after_wake() {
        thread_local! {
            static SIGNAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        let log = fake::log();
        let (send, rx) = mpsc::channel();
        let (tx, notes) = mpsc::channel();
        let (control, _) = mpsc::channel();
        let conn = Arc::<Conn>::default();
        let start = now_us();
        let deadline = start + 10_000;
        conn.claim_after.store(deadline, Ordering::SeqCst);
        send.send(ToAudio::Admit(Arc::default(), tx, conn)).unwrap();
        let clip = Audio::Chunk {
            timestamp: deadline,
            format: PCM,
            data: vec![1; 48_000 * 4],
        };
        for event in [Audio::Start(PCM), clip] {
            send.send(ToAudio::Event(event, Some(start))).unwrap();
        }
        // No other input should be needed to trigger the claim. Bound the
        // test even if the timer breaks and the player never reports running.
        let stop = thread::spawn(move || {
            let running = notes.recv_timeout(Duration::from_secs(2));
            let _ = send.send(ToAudio::Shutdown);
            assert!(matches!(running, Ok(FromAudio::Running(true))));
        });
        audio_thread(
            rx,
            control,
            || {
                assert!(now_us() >= deadline);
                let (driver, _) = FakeBinder::new(true, true);
                BinderFocus::connect(driver, 0x42000, None)
            },
            || FakeOutput::new(&log),
            DEFAULT_SOURCE,
            0,
            Duration::ZERO,
            |line| {
                if line.contains(" signal out_us=") {
                    SIGNAL.set(true);
                }
            },
        );
        stop.join().unwrap();
        assert!(SIGNAL.take());
    }

    #[test]
    fn a_stalled_upgrade_ends_at_its_deadline_or_on_stop() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        peer.write_all(b"GET /sendspin").unwrap();
        let conn = Conn::default();
        for stop in [false, true] {
            conn.stop.store(stop, Ordering::SeqCst);
            let start = Instant::now();
            let wait = Duration::from_millis(if stop { 60_000 } else { 200 });
            let mut upgrade = Upgrade {
                stream: &stream,
                conn: &conn,
                deadline: start + wait,
            };
            assert!(websocket::accept(&mut upgrade, "/sendspin").is_err());
            assert!(start.elapsed() < Duration::from_secs(2), "stop={stop}");
        }
    }

    #[test]
    fn audio_far_beyond_the_offered_capacity_is_dropped() {
        thread_local! {
            static FULL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        // The default capacity holds 15.6 s of 16-bit audio.
        for (seconds, full) in [(20, false), (70, true)] {
            let log = fake::log();
            let (send, rx) = mpsc::channel();
            let (tx, _) = mpsc::channel();
            let (control, _) = mpsc::channel();
            let conn = Arc::<Conn>::default();
            conn.claim_after.store(i64::MAX, Ordering::SeqCst);
            send.send(ToAudio::Admit(Arc::default(), tx, conn)).unwrap();
            send.send(ToAudio::Event(Audio::Start(PCM), None)).unwrap();
            for second in 0..seconds {
                let event = Audio::Chunk {
                    timestamp: second * 1_000_000,
                    format: PCM,
                    data: vec![0; 48_000 * 4],
                };
                send.send(ToAudio::Event(event, None)).unwrap();
            }
            send.send(ToAudio::Shutdown).unwrap();
            audio_thread(
                rx,
                control,
                || -> Result<BinderFocus<FakeBinder>, Error> { panic!("premature focus claim") },
                || FakeOutput::new(&log),
                DEFAULT_SOURCE,
                0,
                Duration::ZERO,
                |line| {
                    if line.contains("buffer full") {
                        FULL.set(true);
                    }
                },
            );
            assert_eq!(FULL.take(), full, "{seconds} s");
        }
    }

    #[test]
    fn ending_a_stream_while_waking_never_claims_the_output() {
        let log = fake::log();
        let (send, rx) = mpsc::channel();
        let (tx, _) = mpsc::channel();
        let (control, _) = mpsc::channel();
        let conn = Arc::<Conn>::default();
        conn.claim_after.store(i64::MAX, Ordering::SeqCst);
        send.send(ToAudio::Admit(Arc::default(), tx, conn)).unwrap();
        send.send(ToAudio::Event(Audio::Start(PCM), None)).unwrap();
        send.send(ToAudio::Event(Audio::End, None)).unwrap();
        send.send(ToAudio::Shutdown).unwrap();
        audio_thread(
            rx,
            control,
            || -> Result<BinderFocus<FakeBinder>, Error> { panic!("premature focus claim") },
            || FakeOutput::new(&log),
            DEFAULT_SOURCE,
            0,
            Duration::ZERO,
            |_| {},
        );
        assert!(log.borrow().is_empty());
    }

    #[test]
    fn wake_covers_one_activation_of_the_admitted_server_only() {
        let conn = Conn::default();
        conn.wake(false, 1, || panic!("unadmitted connection"));
        conn.admitted.store(true, Ordering::SeqCst);
        let mut sends = 0;
        conn.wake(false, 10, || {
            sends += 1;
            true
        });
        assert_eq!(conn.claim_after.load(Ordering::SeqCst), 10 + WAKE_SETTLE_US);
        conn.wake(true, 1_000_010, || panic!("duplicate wake"));
        conn.wake(true, 2_000_010, || {
            sends += 1;
            true
        });
        conn.wake(false, 3_000_010, || false);
        conn.wake(true, 3_100_010, || {
            sends += 1;
            true
        });
        conn.wake(false, 4_000_010, || true);
        conn.wake(true, 10_000_010, || {
            sends += 1;
            true
        });
        conn.claimed.store(true, Ordering::SeqCst);
        conn.wake(false, 10_500_010, || panic!("wake while paused"));
        conn.claimed.store(false, Ordering::SeqCst);
        conn.stop.store(true, Ordering::SeqCst);
        conn.wake(true, 11_000_010, || panic!("displaced connection"));
        assert_eq!(sends, 4);
    }

    #[test]
    fn a_takeover_resumes_only_music_that_was_playing() {
        for paused in [true, false] {
            let (notes, _) = run_audio(
                |k| {
                    if paused {
                        k.scheduled.push(pause());
                    }
                    k.scheduled.push(takeover());
                },
                vec![
                    ToAudio::Speaker(luci::Push::Source(1)),
                    ToAudio::Speaker(luci::Push::Source(0)),
                ],
            );
            assert_eq!(
                notes.iter().any(|n| matches!(n, FromAudio::Interrupted)),
                !paused
            );
            assert_eq!(
                notes
                    .iter()
                    .any(|n| matches!(n, FromAudio::SpeakerControl(Control::Resume))),
                !paused
            );
        }
    }

    #[test]
    fn a_replacement_server_never_resumes_the_old_queue() {
        let (new_tx, new_notes) = mpsc::channel();
        let (old_notes, _) = run_audio(
            |k| k.scheduled.push(takeover()),
            vec![
                ToAudio::Speaker(luci::Push::Source(1)),
                ToAudio::Event(Audio::Deactivate, None),
                ToAudio::Admit(Arc::default(), new_tx, Arc::default()),
                ToAudio::Speaker(luci::Push::Source(0)),
            ],
        );
        assert!(matches!(old_notes.as_slice(), [FromAudio::Interrupted]));
        assert!(new_notes.try_iter().next().is_none());
    }

    #[test]
    fn a_failed_binder_wait_stops_playback() {
        let (notes, log) = run_audio(|k| k.fail_wait = true, vec![]);
        assert!(matches!(notes.as_slice(), [FromAudio::SpeakerStopped]));
        assert_eq!(log.borrow().last(), Some(&Call::Close));
    }

    #[test]
    fn a_paused_claim_is_reused_only_by_the_same_player() {
        for (end, opens) in [(Audio::End, 1), (Audio::Deactivate, 2)] {
            let (_, log) = run_audio(
                |k| k.scheduled.push(pause()),
                vec![
                    ToAudio::Event(end, None),
                    ToAudio::Event(Audio::Start(PCM), None),
                ],
            );
            assert_eq!(
                log.borrow()
                    .iter()
                    .filter(|c| matches!(c, Call::Open(_)))
                    .count(),
                opens
            );
        }
    }

    #[test]
    fn only_a_server_pause_can_grant_buffered_preparation() {
        for touch in [false, true] {
            let dir = std::env::temp_dir().join(format!("sendspin-offer-{}", std::process::id()));
            let (send, rx) = mpsc::channel();
            let (tx, notes) = mpsc::channel();
            let (control, _) = mpsc::channel();
            send.send(ToAudio::Admit(Arc::default(), tx, Arc::default()))
                .unwrap();
            send.send(ToAudio::Event(Audio::Start(PCM), None)).unwrap();
            let output = fake::log();
            let peer = dir.clone();
            let other = thread::spawn(move || {
                let mut granted = None;
                while let Ok(note) = notes.recv_timeout(Duration::from_secs(2)) {
                    if matches!(
                        note,
                        FromAudio::Running(true) | FromAudio::SpeakerControl(Control::Pause)
                    ) {
                        send.send(ToAudio::Event(Audio::End, None)).unwrap();
                    }
                    if matches!(note, FromAudio::Held(true)) {
                        granted = Some(
                            crate::handoff::Lease::prepare(&peer, Duration::from_secs(1)).is_ok(),
                        );
                        break;
                    }
                    assert!(!matches!(
                        note,
                        FromAudio::Interrupted | FromAudio::SpeakerControl(Control::Resume)
                    ));
                }
                send.send(ToAudio::Shutdown).unwrap();
                granted
            });
            audio_thread(
                rx,
                control,
                || {
                    let (driver, kernel) = FakeBinder::new(true, true);
                    if touch {
                        kernel.borrow_mut().scheduled.push(pause());
                    }
                    BinderFocus::connect(driver, 0x42000, None)?.with_handoff(&dir)
                },
                || FakeOutput::new(&output),
                DEFAULT_SOURCE,
                0,
                HOLD_AFTER_PAUSE,
                |_| {},
            );
            assert_eq!(other.join().unwrap(), Some(!touch));
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn an_app_pause_holds_the_output_for_a_quick_resume() {
        let opens = |log: &fake::Log| {
            log.borrow()
                .iter()
                .filter(|c| matches!(c, Call::Open(_)))
                .count()
        };
        let closes = |log: &fake::Log| log.borrow().iter().filter(|c| **c == Call::Close).count();
        // The server ends the stream (an app pause): the output stays open
        // and paused, and the session hears it is held.
        let (notes, log) = run_audio_holding(
            HOLD_AFTER_PAUSE,
            |_| {},
            vec![ToAudio::Event(Audio::End, None)],
        );
        assert!(notes.iter().any(|n| matches!(n, FromAudio::Held(true))));
        assert_eq!(
            log.borrow().last(),
            Some(&Call::Close),
            "closed only at shutdown"
        );
        assert_eq!(closes(&log), 1);
        // A resume while held reuses the open output.
        let pause_resume = || {
            vec![
                ToAudio::Event(Audio::End, None),
                ToAudio::Event(Audio::Start(PCM), None),
            ]
        };
        let (_, log) = run_audio_holding(HOLD_AFTER_PAUSE, |_| {}, pause_resume());
        assert_eq!((opens(&log), closes(&log)), (1, 1));
        // No hold: every resume is a cold start.
        let (notes, log) = run_audio(|_| {}, pause_resume());
        assert_eq!((opens(&log), closes(&log)), (2, 2));
        assert!(!notes.iter().any(|n| matches!(n, FromAudio::Held(true))));
    }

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

    fn acts(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn activations_are_ranked_playback_pairing_empty() {
        assert_eq!(activity_rank(&acts(&["playback"])), 2);
        assert_eq!(activity_rank(&acts(&["pairing", "playback"])), 2);
        assert_eq!(activity_rank(&acts(&["pairing"])), 1);
        assert_eq!(activity_rank(&acts(&[])), 0);
    }

    #[test]
    fn arbitration_follows_the_spec() {
        let (a, b) = ("A", "B");
        // Higher wins, lower loses, equal non-empty wins.
        assert!(activation_wins(2, b, 0, a, None));
        assert!(!activation_wins(0, b, 2, a, None));
        assert!(activation_wins(2, b, 2, a, Some(a)));
        // Both empty: only the last-playback server wins, and only against
        // a connection that is not of it.
        assert!(!activation_wins(0, b, 0, a, None));
        assert!(activation_wins(0, b, 0, a, Some(b)));
        assert!(!activation_wins(0, b, 0, a, Some(a)));
    }

    use crate::luci::Push;

    #[test]
    fn a_short_takeover_resumes_once_the_other_source_stops() {
        let t0 = Instant::now();
        let at = |secs| t0 + Duration::from_secs(secs);
        let src = Push::Source;
        let mut t = Takeover::default();
        // Nothing to resume without a takeover.
        assert!(!t.push(src(0), 31, true, t0));
        t.started(t0);
        // A stale "0" or "stopped" before the other source showed up.
        assert!(!t.push(src(0), 31, true, t0));
        assert!(!t.push(Push::PlayStatus(1), 31, true, t0));
        // Our own source is not the other one.
        assert!(!t.push(src(31), 31, true, t0));
        // The URL player (17) takes over and plays: no resume yet.
        assert!(!t.push(src(17), 31, true, at(1)));
        assert!(!t.push(Push::PlayStatus(0), 31, true, at(1)));
        // Its clip ends: it stays the source and reports stopped, as on the
        // A100. Resume, once.
        assert!(t.push(Push::PlayStatus(1), 31, true, at(3)));
        assert!(!t.push(src(0), 31, true, at(7)));

        // The output going back to no source resumes too.
        t.started(t0);
        assert!(!t.push(src(1), 31, true, t0));
        assert!(t.push(src(0), 31, true, at(9)));
    }

    #[test]
    fn a_paused_long_or_superseded_takeover_does_not_resume() {
        let t0 = Instant::now();
        let at = |secs| t0 + Duration::from_secs(secs);
        let mut t = Takeover::default();
        t.started(t0);
        assert!(!t.push(Push::Source(1), 31, true, t0));
        // A paused AirPlay stays the user's choice.
        assert!(!t.push(Push::PlayStatus(2), 31, true, t0));
        // Someone listened to AirPlay for longer than the window.
        let late = t0 + RESUME_WINDOW + Duration::from_secs(1);
        assert!(!t.push(Push::PlayStatus(1), 31, true, late));
        // Playing again by other means meanwhile.
        t.started(t0);
        assert!(!t.push(Push::Source(17), 31, true, t0));
        assert!(!t.push(Push::PlayStatus(1), 31, false, at(2)));
        t.clear();
        assert!(!t.push(Push::Source(0), 31, true, at(3)));
    }
}
