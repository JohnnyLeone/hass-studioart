//! `ls9-player` command line.
//!
//! - `probe` prints runtime facts and exits, for the first check on the LS9
//! - `selftest` runs a scripted handover against in-memory backends
//! - `tone [source] [seconds]` claims the output through `libre.sourceswitch`
//!   and plays 440 Hz at −30 dBFS on `hw:0,0`, like ssclient's `tone` mode.
//!   Only on the LS9 (32-bit Linux). Stops cleanly on SIGINT, SIGTERM and
//!   SIGHUP
//! - `play <file.wav> [source]` plays a 48 kHz WAV clip the same way.
//!   LS9 only
//! - `sendspin [--name N] [--port P] [--state DIR]` runs a Sendspin player:
//!   advertises itself over mDNS, takes Music Assistant's connection and
//!   plays its stream. LS9 only
//! - `test-clip <out.wav>` writes a 9 s left/right channel check clip
//! - `supervise <command> …` runs another command as a child and, if it
//!   dies holding the output, claims and releases once so the controller
//!   learns playback stopped. Restarts failed receivers with bounded
//!   backoff. LS9 only

use std::process::ExitCode;

use ls9_player::control::Control;
use ls9_player::fake::{self, Call, FakeFocus, FakeOutput};
use ls9_player::player::{Ended, Event, Player, Reported, State};
use ls9_player::probe;

fn main() -> ExitCode {
    let command = std::env::args().nth(1).unwrap_or_default();
    match command.as_str() {
        "probe" => {
            for (key, value) in probe::report() {
                println!("{key}={value}");
            }
            ExitCode::SUCCESS
        }
        "selftest" => selftest(),
        "clock" => {
            // One timestamp per request on a persistent pipe, excluding SSH setup.
            use std::io::{BufRead, Write};
            let mut out = std::io::stdout().lock();
            for line in std::io::stdin().lock().lines() {
                if line.is_err()
                    || writeln!(out, "{}", ls9_player::time::unix_us()).is_err()
                    || out.flush().is_err()
                {
                    return ExitCode::FAILURE;
                }
            }
            ExitCode::SUCCESS
        }
        "tone" | "supervise" | "play" | "sendspin" | "airplay2" => speaker_command(&command),
        #[cfg(feature = "bluetooth")]
        "bluetooth-check" | "bluetooth-probe" | "bluetooth-cycle" | "bluetooth" => {
            speaker_command(&command)
        }
        "test-clip" => test_clip(),
        "--version" | "-V" => {
            println!("ls9-player {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        _ => {
            #[cfg(feature = "bluetooth")]
            eprintln!(
                "ls9-player bluetooth-check | bluetooth-probe | bluetooth-cycle | bluetooth --peer XX:XX:XX:XX:XX:XX"
            );
            eprintln!(
                "usage: ls9-player probe | clock | selftest | tone [source] [seconds] | play <file.wav> [source] | supervise <command> … | test-clip <out.wav> | sendspin [--name N] [--port P] [--state DIR] [--no-speaker] [--no-wake-before-play] [--lead MS] [--held-lead MS] [--hold SECONDS] [--trace-start|--trace-controls] | airplay2 [--name N] [--port P] [--state DIR] [--no-speaker] [--no-mfi] [--hold SECONDS] | --version"
            );
            ExitCode::from(2)
        }
    }
}

/// Grant, play, pause, resume, lose focus to another renderer, then a
/// denied request. Prints the backend calls and checks the invariants.
fn selftest() -> ExitCode {
    let log = fake::log();
    let mut player = Player::new(FakeFocus::granting(&log), FakeOutput::new(&log));
    let frame = vec![0u8; 1024 * 8];

    let mut ok = player.start().is_ok() && player.state() == State::Playing;
    ok &= player.write(&frame) == frame.len();
    player.handle(Event::Control(Control::Pause));
    ok &= player.write(&frame) == 0;
    player.handle(Event::Control(Control::Resume));
    player.handle(Event::Volume(27));
    player.handle(Event::FocusLost);
    ok &= player.state() == State::Idle && player.last_end() == Some(Ended::FocusLost);
    ok &= player.write(&frame) == 0;
    player.stop();
    drop(player);

    let calls = log.borrow().clone();
    for call in &calls {
        println!("{call:?}");
    }
    ok &= calls.first() == Some(&Call::Request(31))
        && calls.get(1) == Some(&Call::Report(Reported::Playing))
        && calls.contains(&Call::NotifyStopped)
        && !calls.contains(&Call::Release);

    let denied = fake::log();
    let mut player = Player::new(FakeFocus::denying(&denied), FakeOutput::new(&denied));
    ok &= player.start().is_ok() && player.last_end() == Some(Ended::Denied);
    ok &= !denied.borrow().iter().any(|c| matches!(c, Call::Open(_)));

    println!("selftest {}", if ok { "passed" } else { "FAILED" });
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Commands that run on the speaker: `/dev/binder` and `/dev/snd`.
#[cfg(all(target_os = "linux", target_pointer_width = "32"))]
fn speaker_command(command: &str) -> ExitCode {
    match command {
        "tone" => ls9::tone(),
        "supervise" => ls9::supervise(),
        "play" => ls9::play(),
        #[cfg(feature = "sendspin")]
        "sendspin" => ls9::sendspin(),
        #[cfg(feature = "airplay2")]
        "airplay2" => ls9::airplay2(),
        #[cfg(feature = "bluetooth")]
        "bluetooth" => ls9::bluetooth(),
        #[cfg(feature = "bluetooth")]
        "bluetooth-check" | "bluetooth-probe" | "bluetooth-cycle" => {
            if std::env::args_os().len() != 2 {
                eprintln!("usage: ls9-player {command}");
                return ExitCode::from(2);
            }
            use ls9_player::sys::bluetooth;
            let result = if command == "bluetooth-check" {
                bluetooth::check().map(|()| println!("exclusive preflight passed, no bind"))
            } else if command == "bluetooth-cycle" {
                bluetooth::cycle()
                    .map(|info| println!("{info:?}, initialized and released hci0 twice"))
            } else {
                bluetooth::probe().map(|info| println!("{info:?}, released hci0"))
            };
            match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("ls9-player {command}: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("ls9-player {command}: not in this build");
            ExitCode::from(2)
        }
    }
}

/// Elsewhere (the build host runs the tests) these commands only explain.
#[cfg(not(all(target_os = "linux", target_pointer_width = "32")))]
fn speaker_command(command: &str) -> ExitCode {
    eprintln!("ls9-player {command}: runs on the LS9 only (32-bit Linux with /dev/binder)");
    ExitCode::from(2)
}

/// Commands that talk to the speaker: `/dev/binder` and `/dev/snd`.
#[cfg(all(target_os = "linux", target_pointer_width = "32"))]
mod ls9 {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, ExitCode, ExitStatus, Stdio};
    use std::sync::OnceLock;
    use std::thread;
    use std::time::{Duration, Instant};

    use ls9_player::session::{self, RunOptions, ToneOptions, play_tone};
    use ls9_player::supervisor::{Restart, RestartPolicy, Tracker, recover_if_idle};
    use ls9_player::sys::{self, AlsaOutput, LinuxBinder};
    use ls9_player::transport::BinderFocus;
    use ls9_player::wav::WavReader;

    const PCM_STATUS: &str = "/proc/asound/card0/pcm0p/sub0/status";

    /// One clock for every thread's log lines.
    static START: OnceLock<Instant> = OnceLock::new();

    /// Timestamped log line. Write errors are ignored: a closed pipe to a
    /// dead supervisor must not abort the player while it holds the output.
    fn log(text: &str) {
        let t = START.get_or_init(Instant::now).elapsed().as_secs_f64();
        let _ = writeln!(
            std::io::stdout(),
            "{}",
            ls9_player::supervisor::log_line(t, text)
        );
    }

    // Its address names our listener object to the kernel, as ssclient's
    // g_listener_token does.
    static LISTENER: u32 = 0;

    fn connect() -> Result<BinderFocus<LinuxBinder>, ls9_player::player::Error> {
        LinuxBinder::open().and_then(|driver| {
            BinderFocus::connect(driver, &LISTENER as *const u32 as u32, Some(log))
        })
    }

    #[cfg(any(feature = "sendspin", feature = "airplay2", feature = "bluetooth"))]
    fn connect_stream() -> Result<BinderFocus<LinuxBinder>, ls9_player::player::Error> {
        connect()?.with_handoff(std::path::Path::new(ls9_player::transport::OUTPUT_DIR))
    }

    fn usage_error(command: &str, text: &str) -> ExitCode {
        eprintln!("ls9-player {command}: {text}");
        ExitCode::from(2)
    }

    pub fn tone() -> ExitCode {
        sys::catch_stop_signals();
        let mut options = ToneOptions::default();
        let args: Vec<String> = std::env::args().skip(2).collect();
        if let Some(source) = args.first() {
            match source.parse() {
                Ok(value) => options.source = value,
                Err(_) => return usage_error("tone", "source must be a number"),
            }
        }
        if let Some(seconds) = args.get(1) {
            match seconds.parse::<f64>() {
                Ok(value) if (0.1..=60.0).contains(&value) => options.seconds = value,
                _ => return usage_error("tone", "seconds must be between 0.1 and 60"),
            }
        }
        log("opening /dev/binder");
        let focus = match connect() {
            Ok(focus) => focus,
            Err(error) => {
                log(&format!("error: {error}"));
                return ExitCode::from(3);
            }
        };
        log(&format!(
            "source {}, {:.1} s of {} Hz at {} dBFS",
            options.source, options.seconds, options.frequency, options.dbfs
        ));
        match play_tone(focus, AlsaOutput::new(), options, &sys::stop_requested) {
            Ok(outcome) => {
                log(&format!(
                    "granted={} frames={} ended={:?} events={:?}",
                    outcome.granted, outcome.frames, outcome.ended, outcome.events
                ));
                if outcome.granted {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(4)
                }
            }
            Err(error) => {
                log(&format!("error: {error}"));
                ExitCode::FAILURE
            }
        }
    }

    /// Play a WAV clip: claim, report playing, wait for the unmute, stream
    /// the file, report stopped, release.
    pub fn play() -> ExitCode {
        sys::catch_stop_signals();
        let args: Vec<String> = std::env::args().skip(2).collect();
        let Some(path) = args.first() else {
            return usage_error("play", "missing file, e.g. `play /tmp/clip.wav`");
        };
        let mut options = RunOptions::default();
        if let Some(source) = args.get(1) {
            match source.parse() {
                Ok(value) => options.source = value,
                Err(_) => return usage_error("play", "source must be a number"),
            }
        }
        // Check the file before claiming the output.
        let file = match std::fs::File::open(path) {
            Ok(file) => std::io::BufReader::with_capacity(64 * 1024, file),
            Err(error) => return usage_error("play", &format!("{path}: {error}")),
        };
        let mut clip = match WavReader::new(file) {
            Ok(clip) => clip,
            Err(error) => return usage_error("play", &format!("{path}: {error}")),
        };
        let info = clip.info();
        log("opening /dev/binder");
        let focus = match connect() {
            Ok(focus) => focus,
            Err(error) => {
                log(&format!("error: {error}"));
                return ExitCode::from(3);
            }
        };
        let seconds = info.frames.map(|f| f as f64 / f64::from(info.rate));
        log(&format!(
            "source {}, {path}: {} ch, {} bit{}, {}",
            options.source,
            info.channels,
            info.bits,
            if info.float { " float" } else { "" },
            seconds.map_or("length unknown".into(), |s| format!("{s:.1} s"))
        ));
        let started = Instant::now();
        match session::play(
            focus,
            AlsaOutput::new(),
            &mut clip,
            options,
            &sys::stop_requested,
        ) {
            Ok(outcome) => {
                log(&format!(
                    "granted={} frames={} ({:.1} s audio in {:.1} s) ended={:?} events={:?}",
                    outcome.granted,
                    outcome.frames,
                    outcome.frames as f64 / 48_000.0,
                    started.elapsed().as_secs_f64(),
                    outcome.ended,
                    outcome.events
                ));
                if outcome.granted {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(4)
                }
            }
            Err(error) => {
                log(&format!("error: {error}"));
                ExitCode::FAILURE
            }
        }
    }

    #[cfg(feature = "bluetooth")]
    pub fn bluetooth() -> ExitCode {
        use ls9_player::{bluetooth::runtime::peer_address, source::Host};
        let args: Vec<_> = std::env::args().skip(2).collect();
        let [flag, address] = args.as_slice() else {
            return usage_error("bluetooth", "expected --peer XX:XX:XX:XX:XX:XX");
        };
        let Some(peer) = peer_address(address).filter(|_| flag == "--peer") else {
            return usage_error("bluetooth", "invalid --peer address");
        };
        sys::catch_stop_signals();
        let host = Host::new(connect_stream, AlsaOutput::new, sys::stop_requested, log);
        match sys::bluetooth::run(peer, host) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("ls9-player bluetooth: {error}");
                ExitCode::FAILURE
            }
        }
    }

    /// Run the Sendspin player until SIGINT, SIGTERM or SIGHUP.
    #[cfg(feature = "sendspin")]
    pub fn sendspin() -> ExitCode {
        use ls9_player::sendspin::SendspinSource;
        use ls9_player::sendspin::runtime::Options;
        use ls9_player::source::{Host, Source, run_sources};
        sys::catch_stop_signals();
        let mut options = Options {
            // The speaker's own control API, for its name and volume.
            speaker_host: Some("127.0.0.1".into()),
            name_from_speaker: true,
            ..Options::default()
        };
        // Keep the identity across reboots on the persistent partition.
        if std::path::Path::new("/lsync").is_dir() {
            options.identity_path = "/lsync/ls9-player/identity".into();
        }
        let mut args = std::env::args().skip(2);
        while let Some(arg) = args.next() {
            let mut value = || args.next().unwrap_or_default();
            match arg.as_str() {
                "--name" => {
                    options.config.name = value();
                    options.name_from_speaker = false;
                }
                "--trace-start" => options.trace_start = true,
                // On by default now; the flag stays accepted.
                "--wake-before-play" => options.wake_before_play = true,
                "--no-wake-before-play" => options.wake_before_play = false,
                "--lead" => match value().parse::<i64>() {
                    Ok(ms @ 250..=2000) => options.config.required_lead_time_ms = ms,
                    _ => return usage_error("sendspin", "--lead needs 250-2000 ms"),
                },
                "--held-lead" => match value().parse::<i64>() {
                    Ok(ms @ 250..=2000) => options.config.held_lead_time_ms = ms,
                    _ => return usage_error("sendspin", "--held-lead needs 250-2000 ms"),
                },
                "--hold" => match value().parse::<u64>() {
                    Ok(secs @ 0..=600) => {
                        options.hold_after_pause = std::time::Duration::from_secs(secs)
                    }
                    _ => return usage_error("sendspin", "--hold needs 0-600 seconds"),
                },
                "--trace-controls" => {
                    options.trace_start = true;
                    options.trace_controls = true;
                }
                "--no-speaker" => options.speaker_host = None,
                "--port" => match value().parse() {
                    Ok(port) => options.port = port,
                    Err(_) => return usage_error("sendspin", "--port needs a number"),
                },
                "--state" => {
                    options.identity_path = std::path::Path::new(&value()).join("identity")
                }
                "--source" => match value().parse() {
                    Ok(source) => options.source = source,
                    Err(_) => return usage_error("sendspin", "--source needs a number"),
                },
                other => return usage_error("sendspin", &format!("unknown option {other}")),
            }
        }
        if options.config.name.is_empty() || options.config.name.len() > 63 {
            return usage_error("sendspin", "--name must be 1-63 bytes");
        }
        log(&format!(
            "sendspin: \"{}\" on port {}, identity {}",
            options.config.name,
            options.port,
            options.identity_path.display()
        ));
        // Sendspin runs as a source on the host's core services; more
        // sources join this list as features (docs/LS9_SOURCES.md).
        let host = Host::new(connect_stream, AlsaOutput::new, sys::stop_requested, log);
        let sources: Vec<Box<dyn Source<_, _>>> = vec![Box::new(SendspinSource::new(options))];
        match run_sources(sources, host) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                log(&format!("error: {error}"));
                ExitCode::FAILURE
            }
        }
    }

    /// Run the AirPlay 2 receiver until SIGINT, SIGTERM or SIGHUP.
    #[cfg(feature = "airplay2")]
    pub fn airplay2() -> ExitCode {
        use ls9_player::airplay2::{Airplay2Source, Options};
        use ls9_player::source::{Host, Source, run_sources};
        sys::catch_stop_signals();
        let mut options = Options {
            speaker_host: Some("127.0.0.1".into()),
            mfi_bus: Some(open_mfi_bus),
            ..Options::default()
        };
        // Keep the device ID and pairing identity on the persistent partition.
        if std::path::Path::new("/lsync").is_dir() {
            options.state_dir = "/lsync/ls9-player".into();
        }
        let mut args = std::env::args().skip(2);
        while let Some(arg) = args.next() {
            let mut value = || args.next().unwrap_or_default();
            match arg.as_str() {
                "--name" => options.name = Some(value()),
                "--port" => match value().parse() {
                    Ok(port) => options.port = port,
                    Err(_) => return usage_error("airplay2", "--port needs a number"),
                },
                "--state" => options.state_dir = value().into(),
                "--no-speaker" => options.speaker_host = None,
                "--no-mfi" => options.mfi_bus = None,
                "--hold" => match value().parse::<u64>() {
                    Ok(secs @ 0..=600) => {
                        options.hold_after_pause = std::time::Duration::from_secs(secs)
                    }
                    _ => return usage_error("airplay2", "--hold needs 0-600 seconds"),
                },
                "--source" => match value().parse() {
                    Ok(source) => options.source = source,
                    Err(_) => return usage_error("airplay2", "--source needs a number"),
                },
                other => return usage_error("airplay2", &format!("unknown option {other}")),
            }
        }
        let mut host = Host::new(connect_stream, AlsaOutput::new, sys::stop_requested, log);
        if options.speaker_host.is_some() && options.source == ls9_player::player::DEFAULT_SOURCE {
            host.prepare_focus = Some(std::sync::Arc::new(|| {
                connect()?.with_preparation(std::path::Path::new(ls9_player::transport::OUTPUT_DIR))
            }));
        }
        let sources: Vec<Box<dyn Source<_, _>>> = vec![Box::new(Airplay2Source::new(options))];
        match run_sources(sources, host) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                log(&format!("error: {error}"));
                ExitCode::FAILURE
            }
        }
    }

    /// The speaker's Apple authentication coprocessor (`/dev/i2c-0`, 0x10).
    #[cfg(feature = "airplay2")]
    fn open_mfi_bus() -> std::io::Result<Box<dyn ls9_player::airplay2::mfi::I2cBus>> {
        struct Bus(sys::LinuxI2c);
        impl ls9_player::airplay2::mfi::I2cBus for Bus {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.write(bytes)
            }
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.0.read(buf)
            }
        }
        let bus = sys::LinuxI2c::open("/dev/i2c-0", ls9_player::airplay2::mfi::ADDRESS)?;
        Ok(Box::new(Bus(bus)))
    }

    /// Run `ls9-player <command> …` as a child, pass its output through,
    /// forward stop signals to it, and clear the controller's stale source
    /// if it exits while holding the output.
    pub fn supervise() -> ExitCode {
        let args: Vec<String> = std::env::args().skip(2).collect();
        match args.first().map(String::as_str) {
            None => return usage_error("supervise", "missing command, e.g. `supervise tone`"),
            Some("supervise") => return usage_error("supervise", "cannot supervise itself"),
            #[cfg(feature = "bluetooth")]
            Some("bluetooth-check" | "bluetooth-probe" | "bluetooth-cycle" | "bluetooth") => {
                return usage_error("supervise", "Bluetooth commands are one-shot only");
            }
            Some(_) => {}
        }
        sys::catch_stop_signals();
        let exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(error) => return usage_error("supervise", &error.to_string()),
        };
        let mut policy = RestartPolicy::default();
        while !sys::stop_requested() {
            let (status, uptime) = match run_child(&exe, &args) {
                Ok(result) => result,
                Err(error) => {
                    say(&format!("cannot supervise child: {error}"));
                    return ExitCode::FAILURE;
                }
            };
            let stopping = sys::stop_requested()
                || matches!(
                    status.signal(),
                    Some(sys::SIGTERM | sys::SIGINT | sys::SIGHUP)
                );
            match policy.decide(&args[0], status.code(), stopping, uptime) {
                Restart::Stop => return ExitCode::from(status.code().unwrap_or(1) as u8),
                Restart::Exhausted => {
                    say("restart limit reached, leaving receiver stopped");
                    return ExitCode::FAILURE;
                }
                Restart::After(delay) => {
                    say(&format!("restarting {} in {} s", args[0], delay.as_secs()));
                    let start = Instant::now();
                    while start.elapsed() < delay && !sys::stop_requested() {
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        }
        ExitCode::SUCCESS
    }

    fn say(text: &str) {
        log(&format!("supervisor: {text}"));
    }

    fn run_child(
        exe: &std::path::Path,
        args: &[String],
    ) -> std::io::Result<(ExitStatus, Duration)> {
        let mut child = Command::new(exe)
            .args(args)
            .stdout(Stdio::piped())
            .spawn()?;
        let started = Instant::now();
        say(&format!(
            "child {} running `{}`",
            child.id(),
            args.join(" ")
        ));

        let reader = child.stdout.take().map(|stdout| {
            thread::spawn(move || {
                let mut tracker = Tracker::default();
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    tracker.observe(&line);
                    let _ = writeln!(std::io::stdout(), "{line}");
                }
                tracker.held()
            })
        });

        let mut forwarded = false;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if sys::stop_requested() && !forwarded {
                say("stop signal: asking the child to stop");
                sys::send_signal(child.id(), sys::SIGTERM);
                forwarded = true;
            }
            thread::sleep(Duration::from_millis(50));
        };
        let uptime = started.elapsed();
        let held = reader.and_then(|reader| reader.join().ok().flatten());
        let how = match (status.code(), status.signal()) {
            (Some(code), _) => format!("code {code}"),
            (None, Some(signum)) => format!("signal {signum}"),
            _ => "unknown".into(),
        };
        say(&format!("child exited with {how}, holding source {held:?}"));

        if held.is_some() {
            // mediaserver handles the child's death from a kernel work
            // queue; let it clear its focus before claiming.
            thread::sleep(Duration::from_millis(250));
        }
        // Without positive confirmation that the PCM is closed, leave it alone.
        let pcm = || {
            std::fs::read_to_string(PCM_STATUS).unwrap_or_else(|e| {
                say(&format!("cannot check PCM status: {e}"));
                String::new()
            })
        };
        let dir = std::path::Path::new(ls9_player::transport::OUTPUT_DIR);
        match recover_if_idle(held, dir, pcm, || {
            let mut focus = connect()?;
            // Serve the reference-count traffic before the claim.
            focus.serve(0)?;
            Ok(focus)
        }) {
            Ok(result) => say(&format!("recovery: {result:?}")),
            Err(error) => say(&format!("recovery failed: {error}")),
        }
        Ok((status, uptime))
    }
}

/// Write the left/right channel check as a 16-bit stereo WAV.
fn test_clip() -> ExitCode {
    let Some(path) = std::env::args().nth(2) else {
        eprintln!("usage: ls9-player test-clip <out.wav>");
        return ExitCode::from(2);
    };
    let samples = ls9_player::wav::channel_check();
    let bytes = ls9_player::wav::encode(2, 16, &samples);
    match std::fs::write(&path, bytes) {
        Ok(()) => {
            println!("wrote {path}: 9 s, left 440 Hz, right 660 Hz, then both");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("ls9-player test-clip: {path}: {error}");
            ExitCode::FAILURE
        }
    }
}
