//! Audio sources and the host that runs them (docs/LS9_SOURCES.md).
//!
//! A source brings its own protocol and discovery: Sendspin or AirPlay 2.
//! The host gives every source the same core services: connecting to
//! the output arbiter, opening the PCM output, the stop request and the log.
//! Sources never reach the platform themselves, so the desktop runs them
//! against the fakes and a later backend (direct ALSA with an in-process
//! arbiter, once the stock services are gone) changes only the host.
//!
//! Libre arbitrates between stock renderers and our streams. Our two
//! clients share one Libre source number, so the host coordinates their
//! claims before asking Libre for focus (see handoff.rs).

use std::sync::Arc;
use std::thread;

use crate::player::Error;

/// Connects to the output arbiter.
pub type ConnectFocus<F> = Arc<dyn Fn() -> Result<F, Error> + Send + Sync>;
/// Opens the PCM output.
pub type MakeOutput<O> = Arc<dyn Fn() -> O + Send + Sync>;

/// Core services handed to every source.
pub struct Host<F, O> {
    pub connect_focus: ConnectFocus<F>,
    /// Optional connection that requires consent from a paused owner.
    pub prepare_focus: Option<ConnectFocus<F>>,
    pub make_output: MakeOutput<O>,
    /// True once the process should stop.
    pub should_stop: fn() -> bool,
    pub log: fn(&str),
}

impl<F, O> Clone for Host<F, O> {
    fn clone(&self) -> Self {
        Host {
            connect_focus: Arc::clone(&self.connect_focus),
            prepare_focus: self.prepare_focus.clone(),
            make_output: Arc::clone(&self.make_output),
            should_stop: self.should_stop,
            log: self.log,
        }
    }
}

impl<F, O> Host<F, O> {
    pub fn new(
        connect_focus: impl Fn() -> Result<F, Error> + Send + Sync + 'static,
        make_output: impl Fn() -> O + Send + Sync + 'static,
        should_stop: fn() -> bool,
        log: fn(&str),
    ) -> Self {
        Host {
            connect_focus: Arc::new(connect_focus),
            prepare_focus: None,
            make_output: Arc::new(make_output),
            should_stop,
            log,
        }
    }
}

/// One audio source. `run` returns once the host asks to stop (or on a
/// fatal error) and must leave the output released.
pub trait Source<F, O>: Send {
    /// Short name for logs, e.g. `sendspin`.
    fn name(&self) -> &'static str;
    fn run(self: Box<Self>, host: Host<F, O>) -> Result<(), String>;
}

/// Run every source on its own thread until all have returned. Returns the
/// first error; the other sources keep running until the host stops them.
pub fn run_sources<F: 'static, O: 'static>(
    sources: Vec<Box<dyn Source<F, O>>>,
    host: Host<F, O>,
) -> Result<(), String> {
    if sources.is_empty() {
        return Err("no audio source enabled".into());
    }
    let log = host.log;
    let threads: Vec<_> = sources
        .into_iter()
        .map(|source| {
            let name = source.name();
            let host = host.clone();
            (name, thread::spawn(move || source.run(host)))
        })
        .collect();
    let mut first_error = None;
    for (name, thread) in threads {
        let result = thread
            .join()
            .unwrap_or_else(|_| Err("the source thread panicked".into()));
        if let Err(e) = result {
            log(&format!("{name}: {e}"));
            first_error.get_or_insert(format!("{name}: {e}"));
        }
    }
    first_error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{self, FakeFocus, FakeOutput};
    use crate::player::Player;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static RAN: AtomicUsize = AtomicUsize::new(0);

    fn quiet(_: &str) {}
    fn never() -> bool {
        false
    }

    struct Plays(&'static str, Result<(), String>);

    impl Source<FakeFocus, FakeOutput> for Plays {
        fn name(&self) -> &'static str {
            self.0
        }
        fn run(self: Box<Self>, host: Host<FakeFocus, FakeOutput>) -> Result<(), String> {
            // A source claims through the host, plays and releases.
            let focus = (host.connect_focus)().map_err(|e| e.to_string())?;
            let mut player = Player::new(focus, (host.make_output)());
            player.start().map_err(|e| e.to_string())?;
            player.stop();
            RAN.fetch_add(1, Ordering::SeqCst);
            self.1
        }
    }

    fn host() -> Host<FakeFocus, FakeOutput> {
        Host::new(
            || Ok(FakeFocus::granting(&fake::log())),
            || FakeOutput::new(&fake::log()),
            never,
            quiet,
        )
    }

    #[test]
    fn every_source_runs_with_the_hosts_services_and_errors_surface() {
        let before = RAN.load(Ordering::SeqCst);
        let result = run_sources(
            vec![
                Box::new(Plays("first", Ok(()))),
                Box::new(Plays("second", Err("lost the network".into()))),
            ],
            host(),
        );
        assert_eq!(
            RAN.load(Ordering::SeqCst) - before,
            2,
            "both ran to the end"
        );
        assert_eq!(result, Err("second: lost the network".into()));
    }

    #[test]
    fn a_host_without_sources_refuses_to_start() {
        let none: Vec<Box<dyn Source<FakeFocus, FakeOutput>>> = Vec::new();
        assert!(run_sources(none, host()).is_err());
    }
}
