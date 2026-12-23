//! Runs a Sendspin player: advertises `_sendspin._tcp` over mDNS, accepts
//! Music Assistant's WebSocket connection, runs the session, and plays the
//! stream through the player (focus service plus PCM output) on an audio
//! thread.
//!
//! Threads: the accept loop (caller's thread), per connection a reader and
//! a ticker (clock sync, notifications), the mDNS responder, and one audio
//! thread that owns the focus client and the output for the whole run.

use std::io::{self, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::clock::TimeFilter;
use super::noise::Identity;
use super::playout::{Playout, RATE};
use super::session::{Audio, Config, Out, Session};
use crate::mdns;
use crate::player::{DEFAULT_SOURCE, Error, Event, FocusEvents, Output, Player, State};
use crate::websocket::{self, Event as WsEvent};

const BLOCK_FRAMES: usize = 1024;
const TICK: Duration = Duration::from_millis(20);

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
}

impl Default for Options {
    fn default() -> Self {
        Options {
            config: Config::default(),
            port: 8928,
            path: "/sendspin".into(),
            identity_path: PathBuf::from("/tmp/ls9-sendspin/identity"),
            source: DEFAULT_SOURCE,
        }
    }
}

enum ToAudio {
    Event(Audio),
    Shutdown,
}

enum FromAudio {
    Volume(u8),
    Leave,
}

/// Run until `should_stop` turns true.
pub fn run<F, O, C, M>(
    options: Options,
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
    let audio = thread::spawn(move || {
        audio_thread(
            audio_rx,
            audio_tx,
            audio_filter,
            connect_focus,
            make_output,
            source,
            log,
        )
    });

    let shared = Arc::new(Shared {
        options,
        identity,
        filter,
        to_audio: Mutex::new(to_audio.clone()),
        from_audio,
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
    responder.stop();
    Ok(())
}

struct Shared {
    options: Options,
    identity: Identity,
    filter: Arc<Mutex<TimeFilter>>,
    to_audio: Mutex<Sender<ToAudio>>,
    from_audio: Arc<Mutex<Receiver<FromAudio>>>,
    should_stop: fn() -> bool,
    log: fn(&str),
    /// Stop flag of the connection whose session is in use.
    admitted: Mutex<Option<Arc<AtomicBool>>>,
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
    // After the upgrade, block on reads; liveness comes from server pings.
    stream.set_read_timeout(None).map_err(|e| e.to_string())?;
    let _ = stream.set_nodelay(true);
    let writer = Arc::new(Mutex::new(stream.try_clone().map_err(|e| e.to_string())?));
    let session = Arc::new(Mutex::new(Session::new(
        shared.options.config.clone(),
        shared.identity.clone(),
        Arc::clone(&shared.filter),
        shared.log,
    )));
    {
        let mut s = session.lock().expect("session");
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
                        FromAudio::Volume(v) => s.set_volume(v),
                        FromAudio::Leave => s.leave(),
                    };
                }
                let _ = s.tick(now_us());
                if !matches!(flush(&mut s, &writer, &shared), Ok(true)) {
                    break;
                }
            }
        })
    };

    let mut reader = websocket::Reader::new(stream);
    let result = loop {
        let event = match reader.read_event() {
            Ok(event) => event,
            Err(e) => break Err(format!("read: {e}")),
        };
        let now = now_us();
        let mut s = session.lock().expect("session");
        let handled = match event {
            WsEvent::Text(bytes) => s.on_text(&bytes, now).map_err(|e| e.0),
            WsEvent::Binary(bytes) => s.on_binary(&bytes, now).map_err(|e| e.0),
            WsEvent::Ping(data) => {
                let mut w = writer.lock().expect("writer");
                websocket::write_pong(&mut *w, &data).map_err(|e| e.to_string())
            }
            WsEvent::Pong => Ok(()),
            WsEvent::Close => break Ok(()),
        };
        let open = flush(&mut s, &writer, shared);
        if let Err(e) = handled {
            break Err(e);
        }
        if !matches!(open, Ok(true)) {
            break Ok(());
        }
    };
    closed.store(true, Ordering::SeqCst);
    let _ = ticker.join();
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

fn audio_thread<F, O, C, M>(
    rx: Receiver<ToAudio>,
    tx: Sender<FromAudio>,
    filter: Arc<Mutex<TimeFilter>>,
    connect_focus: C,
    make_output: M,
    source: u32,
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
                ToAudio::Event(Audio::End) => {
                    if streaming {
                        log(&format!("audio: stream ends, {:?}", playout.stats));
                    }
                    streaming = false;
                    playout.reset();
                    if let Some(mut p) = player.take() {
                        p.stop();
                    }
                }
            }
        }
        let Some(p) = player.as_mut() else {
            continue;
        };
        match p.state() {
            State::Playing => {
                let delay = i64::from(p.output_delay_frames().unwrap_or(0));
                let local = now_us() + delay * 1_000_000 / RATE as i64;
                let play_at = filter.lock().expect("filter").compute_server_time(local);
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
            }
            State::Idle => {}
        }
        for event in p.focus_mut().take_events() {
            match &event {
                Event::Volume(v) => {
                    let _ = tx.send(FromAudio::Volume(*v));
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
        if p.state() == State::Idle {
            log(&format!("audio: playback ended ({:?})", p.last_end()));
            player = None;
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
