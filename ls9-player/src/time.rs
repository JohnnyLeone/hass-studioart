//! Wall-clock time shared by the sources and the `clock` command.

use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Microseconds since the Unix epoch on the system clock (0 before 1970).
pub fn unix_us() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as i64
}

/// How often [`recv_timeout`] looks at the channel.
const POLL: Duration = Duration::from_millis(5);

/// `Receiver::recv_timeout` without a timed futex wait.
///
/// On the LS9 (Linux 3.8, static 32-bit musl) the standard library's timed
/// waits return at once, so `recv_timeout` spins in system calls until its
/// deadline: an idle loop around it used a third to a half of a core. This
/// checks the channel every 5 ms and sleeps (`nanosleep` works) in between.
pub fn recv_timeout<T>(rx: &Receiver<T>, timeout: Duration) -> Result<T, RecvTimeoutError> {
    let deadline = Instant::now() + timeout;
    loop {
        match rx.try_recv() {
            Ok(value) => return Ok(value),
            Err(TryRecvError::Disconnected) => return Err(RecvTimeoutError::Disconnected),
            Err(TryRecvError::Empty) => {}
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(RecvTimeoutError::Timeout);
        }
        thread::sleep((deadline - now).min(POLL));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn recv_timeout_returns_values_timeouts_and_disconnects() {
        let (tx, rx) = mpsc::channel();
        tx.send(1).unwrap();
        assert_eq!(recv_timeout(&rx, Duration::from_millis(50)), Ok(1));
        let start = Instant::now();
        assert_eq!(
            recv_timeout(&rx, Duration::from_millis(30)),
            Err(RecvTimeoutError::Timeout)
        );
        assert!(start.elapsed() >= Duration::from_millis(30));
        let sender = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            tx.send(2).unwrap();
        });
        assert_eq!(recv_timeout(&rx, Duration::from_secs(2)), Ok(2));
        sender.join().unwrap();
        assert_eq!(
            recv_timeout(&rx, Duration::from_millis(10)),
            Err(RecvTimeoutError::Disconnected)
        );
    }
}
