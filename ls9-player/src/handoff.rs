//! AirPlay and Sendspin share Libre source 31. Libre can grant both
//! clients focus without telling the first one to close the single PCM.
//! Coordinate before PlayMySource, including across supervised processes.

use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::Path;
use std::time::{Duration, Instant};

/// Retry only contention. The first attempt is always immediate.
pub(crate) fn retry_busy<T>(
    timeout: Duration,
    mut attempt: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let start = Instant::now();
    loop {
        match attempt() {
            Err(e)
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::ResourceBusy)
                    && start.elapsed() < timeout =>
            {
                std::thread::sleep(Duration::from_millis(5))
            }
            result => return result,
        }
    }
}

/// Empty files on tmpfs. The kernel drops both locks on process exit.
/// Never unlink them while running: all contenders must use the same inodes.
pub(crate) struct Lease {
    _owner: File,
    request: File,
    last_poll: Option<Instant>,
}

impl Lease {
    /// Untimed AirPlay frames may wake an idle speaker, but a Wake while
    /// Sendspin is paused sends Resume to the old queue. Probe only the
    /// owner lock, never the request lock (which would cause a handoff).
    #[cfg(any(feature = "airplay2", test))]
    pub fn when_idle<T>(dir: &Path, wake: impl FnOnce() -> T) -> io::Result<Option<T>> {
        let owner = Self::open_owner(dir)?;
        match owner.try_lock_shared() {
            Ok(()) => Ok(Some(wake())),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }

    fn open_owner(dir: &Path) -> io::Result<File> {
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.recursive(true).create(dir)?;
        Self::open(&dir.join("owner"))
    }

    fn open(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
    }

    pub fn acquire(dir: &Path, timeout: Duration) -> io::Result<Self> {
        let owner = Self::open_owner(dir)?;
        let request = Self::open(&dir.join("request"))?;
        let start = Instant::now();
        // Hold the request while waiting for the old owner to close PCM
        // and finish DisconnectMySource. A timeout drops the request too.
        retry_busy(timeout, || request.try_lock().map_err(Into::into))?;
        retry_busy(timeout.saturating_sub(start.elapsed()), || {
            owner.try_lock().map_err(Into::into)
        })?;
        request.unlock()?;
        Ok(Self {
            _owner: owner,
            request,
            last_poll: None,
        })
    }

    pub fn requested(&mut self) -> io::Result<bool> {
        if self
            .last_poll
            .is_some_and(|t| t.elapsed() < Duration::from_millis(20))
        {
            return Ok(false);
        }
        self.last_poll = Some(Instant::now());
        match self.request.try_lock_shared() {
            Ok(()) => self.request.unlock().map(|()| false),
            Err(std::fs::TryLockError::WouldBlock) => Ok(true),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binder::focus_code;
    use crate::control::Control;
    use crate::fake::{self, Call, FakeOutput};
    use crate::fake_binder::FakeBinder;
    use crate::player::{Event, Player, State};
    use crate::transport::BinderFocus;

    #[test]
    fn retries_contention_only_and_never_waits_forever() {
        let mut attempts = [
            Err(ErrorKind::WouldBlock.into()),
            Err(ErrorKind::ResourceBusy.into()),
            Ok(()),
        ]
        .into_iter();
        retry_busy(Duration::from_secs(2), || attempts.next().unwrap()).unwrap();
        assert_eq!(attempts.len(), 0);
        for (error, timeout) in [
            (ErrorKind::ResourceBusy, Duration::ZERO),
            (ErrorKind::PermissionDenied, Duration::from_secs(1)),
        ] {
            let mut once = Some(Err::<(), _>(error.into()));
            assert_eq!(
                retry_busy(timeout, || once.take().unwrap())
                    .unwrap_err()
                    .kind(),
                error
            );
        }
    }

    #[test]
    fn paused_owner_releases_pcm_and_source_before_next_claim_without_a_binder_stop() {
        let dir = std::env::temp_dir().join(format!("ls9-handoff-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let log = fake::log();
        let (driver, kernel) = FakeBinder::new(true, true);
        let focus = BinderFocus::connect(driver, 0x42000, None)
            .unwrap()
            .with_handoff(&dir)
            .unwrap();
        let mut player = Player::new(focus, FakeOutput::new(&log));
        player.start().unwrap();
        player.handle(Event::Control(Control::Pause));
        player.focus_mut().serve(0).unwrap();
        assert!(player.focus_mut().take_events().is_empty());
        assert_eq!(player.state(), State::Paused);

        // Early AirPlay preparation must neither wake the old owner nor
        // ask it to yield before timed audio exists.
        assert_eq!(
            Lease::when_idle(&dir, || panic!("wake while held")).unwrap(),
            None
        );

        // A timed-out contender must not leave a pending request behind.
        assert!(Lease::acquire(&dir, Duration::ZERO).is_err());
        player.focus_mut().serve(0).unwrap();
        assert!(player.focus_mut().take_events().is_empty());
        let next = std::thread::scope(|scope| {
            let waiting = scope.spawn(|| Lease::acquire(&dir, Duration::from_secs(2)));
            while player.state() != State::Idle && !waiting.is_finished() {
                player.focus_mut().serve(0).unwrap();
                for event in player.focus_mut().take_events() {
                    assert_eq!(event, Event::Handoff);
                    player.handle(event);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            waiting.join().unwrap().unwrap()
        });
        assert_eq!(player.state(), State::Idle);
        assert_eq!(log.borrow().last(), Some(&Call::Close));
        drop(player);
        assert_eq!(
            kernel.borrow().focus_codes().last(),
            Some(&focus_code::DISCONNECT_MY_SOURCE)
        );
        drop(next);
        assert_eq!(Lease::when_idle(&dir, || true).unwrap(), Some(true));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
