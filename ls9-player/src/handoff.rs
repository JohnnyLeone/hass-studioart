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

/// Files on tmpfs. The kernel drops the locks on process exit.
/// Never unlink them while running: all contenders must use the same inodes.
pub(crate) struct Lease {
    owner: File,
    request: File,
    prepare: File,
    last_poll: Option<Instant>,
}

impl Lease {
    /// Reserve an idle output without requesting a handoff or changing
    /// the preparation mailbox. Keep the file open through recovery.
    pub fn try_recovery(dir: &Path) -> io::Result<Option<File>> {
        let owner = Self::open_owner(dir)?;
        match owner.try_lock() {
            Ok(()) => Ok(Some(owner)),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }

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
        let prepare = Self::open(&dir.join("prepare"))?;
        let start = Instant::now();
        // Hold the request while waiting for the old owner to close PCM
        // and finish DisconnectMySource. A timeout drops the request too.
        retry_busy(timeout, || request.try_lock().map_err(Into::into))?;
        retry_busy(timeout.saturating_sub(start.elapsed()), || {
            owner.try_lock().map_err(Into::into)
        })?;
        owner.set_len(0)?;
        request.unlock()?;
        Ok(Self {
            owner,
            request,
            prepare,
            last_poll: None,
        })
    }

    /// Ask only a willing paused owner. A shared request lock serializes
    /// ordinary acquisitions without generating a normal handoff event.
    #[cfg(any(feature = "airplay2", test))]
    pub fn prepare(dir: &Path, timeout: Duration) -> io::Result<Self> {
        let owner = Self::open_owner(dir)?;
        let request = Self::open(&dir.join("request"))?;
        request.try_lock_shared()?;
        if owner.metadata()?.len() != 1 || owner.try_lock().is_ok() {
            return Err(io::Error::other("no paused owner"));
        }
        let prepare = Self::open(&dir.join("prepare"))?;
        prepare.try_lock()?;
        retry_busy(timeout, || owner.try_lock().map_err(Into::into))?;
        // A crash or unrelated release also frees the lock. Only the
        // consenting owner sets this marker, reset on each acquisition.
        if owner.metadata()?.len() != 2 {
            return Err(io::Error::other("no handoff grant"));
        }
        owner.set_len(0)?;
        prepare.unlock()?;
        request.unlock()?;
        Ok(Self {
            owner,
            request,
            prepare,
            last_poll: None,
        })
    }

    /// The length is a tiny mailbox. 0 = unavailable, 1 = offered, 2 = granted.
    pub fn offer_preparation(&self, offered: bool) -> io::Result<()> {
        self.owner.set_len(u64::from(offered))
    }

    pub fn grant_preparation(&self) -> io::Result<bool> {
        if self.owner.metadata()?.len() != 1 {
            return Ok(false);
        }
        match self.prepare.try_lock_shared() {
            Ok(()) => self.prepare.unlock().map(|()| false),
            Err(std::fs::TryLockError::WouldBlock) => self.owner.set_len(2).map(|()| true),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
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
    fn preparation_requires_consent_and_release_and_cannot_evict_an_active_owner() {
        let dir = std::env::temp_dir().join(format!("ls9-prepare-{}", std::process::id()));
        assert!(Lease::prepare(&dir, Duration::ZERO).is_err());
        let mut current = Lease::acquire(&dir, Duration::ZERO).unwrap();
        assert!(Lease::prepare(&dir, Duration::ZERO).is_err());
        current.offer_preparation(true).unwrap();
        let next = std::thread::scope(|scope| {
            let waiting = scope.spawn(|| Lease::prepare(&dir, Duration::from_secs(2)));
            while !current.grant_preparation().unwrap() {
                assert!(!waiting.is_finished());
                assert!(!current.requested().unwrap());
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!current.requested().unwrap());
            assert!(!waiting.is_finished());
            drop(current);
            waiting.join().unwrap().unwrap()
        });
        assert!(Lease::when_idle(&dir, || ()).unwrap().is_none());
        drop(next);
        let mut active = Lease::acquire(&dir, Duration::ZERO).unwrap();
        assert!(Lease::prepare(&dir, Duration::from_millis(10)).is_err());
        assert!(!active.requested().unwrap());
        assert!(!active.grant_preparation().unwrap());
        drop(active);
        std::fs::remove_dir_all(dir).unwrap();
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
