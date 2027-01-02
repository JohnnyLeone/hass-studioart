//! Crash recovery for the player process.
//!
//! On the A100, a player that dies while holding the output leaves the V44
//! controller with a stale source: `mediaserver` clears its own focus on
//! `binderDied` but sends the controller neither `Play Status` 1 nor
//! `Current Source` 0 (crash test, 2026-12-22). The next stock renderer
//! still gets the output, but until then the amplifier stays unmuted with
//! no audio and the app shows our source as playing.
//!
//! `ls9-player supervise <command> …` runs the player as a child and reads
//! its log. The focus client logs a line when it gains the output and when
//! it gives it up. If the child exits while holding the output, the
//! supervisor claims the same source and releases it at once, which sends
//! the controller the stop and source-clear messages a clean exit would
//! have sent.
//!
//! Recovery reserves the local output before checking the PCM. Another
//! receiver may already have the lease but not yet have opened the PCM.

use crate::handoff::Lease;
use crate::player::{Error, Focus, Reported};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, PartialEq, Eq)]
pub enum Restart {
    Stop,
    After(Duration),
    Exhausted,
}

/// One budget per supervised receiver. Backoff and cleanup time do not
/// count towards the five minutes of continuous runtime needed to reset it.
#[derive(Default)]
pub struct RestartPolicy {
    attempts: usize,
}

impl RestartPolicy {
    pub fn decide(
        &mut self,
        command: &str,
        code: Option<i32>,
        stopping: bool,
        uptime: Duration,
    ) -> Restart {
        if stopping || !matches!(command, "sendspin" | "airplay2") || matches!(code, Some(0 | 2)) {
            return Restart::Stop;
        }
        if uptime >= Duration::from_secs(300) {
            self.attempts = 0;
        }
        let Some(&seconds) = [1, 2, 4, 8].get(self.attempts) else {
            return Restart::Exhausted;
        };
        self.attempts += 1;
        Restart::After(Duration::from_secs(seconds))
    }
}

const CLAIMED_PREFIX: &str = "state: claimed source=";
/// Logged by the focus client after `DisconnectMySource` or
/// `NotifyPlaybackStopped`.
pub const RELEASED_LINE: &str = "state: released";

/// Logged by the focus client when `PlayMySource` is granted.
pub fn claimed_line(source: u32) -> String {
    format!("{CLAIMED_PREFIX}{source}")
}

/// One log record with its timestamp. Control characters become spaces:
/// records carry text from peers, and a line break in it would start a
/// forged record.
pub fn log_line(seconds: f64, text: &str) -> String {
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    format!("{seconds:7.3} {text}")
}

/// Follows the child's log to know whether it holds the output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tracker {
    held: Option<u32>,
}

impl Tracker {
    /// Feed one log line. Lines may carry a timestamp before the marker.
    /// A marker inside other text, such as a peer's name, is ignored.
    pub fn observe(&mut self, line: &str) {
        let line = line.trim();
        let record = match line.split_once(' ') {
            Some((stamp, rest)) if stamp.parse::<f64>().is_ok() => rest.trim_start(),
            _ => line,
        };
        if let Some(rest) = record.strip_prefix(CLAIMED_PREFIX) {
            if let Ok(source) = rest.parse() {
                self.held = Some(source);
            }
        } else if record == RELEASED_LINE {
            self.held = None;
        }
    }

    /// The source the child holds, if any.
    pub fn held(&self) -> Option<u32> {
        self.held
    }
}

/// Whether another process has the PCM open, from
/// `/proc/asound/card0/pcm0p/sub0/status`. "closed" means free.
pub fn pcm_busy(status: &str) -> bool {
    status.trim() != "closed"
}

/// What recovery did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// The child had released the output.
    NotNeeded,
    /// Another renderer owns the local output or has the PCM open.
    OutputBusy,
    /// Claimed, reported stopped and released.
    Cleared,
    /// The service refused the claim: another renderer holds the focus.
    Denied,
}

/// Never ask a new owner to yield. Check ALSA under the same lock we
/// hold until the stale claim has been released, including on errors.
pub fn recover_if_idle<F: Focus>(
    held: Option<u32>,
    dir: &Path,
    pcm_status: impl FnOnce() -> String,
    focus: impl FnOnce() -> Result<F, Error>,
) -> Result<Recovery, Error> {
    if held.is_none() {
        return Ok(Recovery::NotNeeded);
    }
    let Some(_owner) =
        Lease::try_recovery(dir).map_err(|e| Error(format!("checking output ownership: {e}")))?
    else {
        return Ok(Recovery::OutputBusy);
    };
    recover(held, &pcm_status(), focus)
}

/// Decide and, if needed, clear the stale source: claim `held`, report
/// stopped and release. `focus` is only touched when recovery runs.
fn recover<F: Focus>(
    held: Option<u32>,
    pcm_status: &str,
    focus: impl FnOnce() -> Result<F, Error>,
) -> Result<Recovery, Error> {
    let Some(source) = held else {
        return Ok(Recovery::NotNeeded);
    };
    if pcm_busy(pcm_status) {
        return Ok(Recovery::OutputBusy);
    }
    let mut focus = focus()?;
    if !focus.request(source)? {
        return Ok(Recovery::Denied);
    }
    let stopped = focus.report(Reported::Stopped);
    focus.release();
    stopped?;
    Ok(Recovery::Cleared)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{self, Call, FakeFocus};

    #[test]
    fn repeated_crashes_stop_until_a_new_supervisor_is_started() {
        for receiver in ["sendspin", "airplay2"] {
            let mut policy = RestartPolicy::default();
            for delay in [1, 2, 4, 8] {
                assert_eq!(
                    policy.decide(receiver, None, false, Duration::from_secs(299)),
                    Restart::After(Duration::from_secs(delay))
                );
            }
            assert_eq!(
                policy.decide(receiver, Some(1), false, Duration::ZERO),
                Restart::Exhausted
            );
        }
    }

    #[test]
    fn sustained_runtime_resets_backoff() {
        let mut policy = RestartPolicy::default();
        for (uptime, delay) in [(0, 1), (12, 2), (300, 1), (0, 2)] {
            assert_eq!(
                policy.decide("sendspin", Some(1), false, Duration::from_secs(uptime)),
                Restart::After(Duration::from_secs(delay))
            );
        }
    }

    #[test]
    fn no_restarts_on_stop_success_usage_error_or_one_shot_commands() {
        let mut policy = RestartPolicy::default();
        for (command, code, stop) in [
            ("airplay2", None, true),
            ("sendspin", Some(1), true),
            ("airplay2", Some(0), false),
            ("sendspin", Some(2), false),
            ("tone", None, false),
            ("play", Some(3), false),
        ] {
            assert_eq!(
                policy.decide(command, code, stop, Duration::ZERO),
                Restart::Stop
            );
        }
    }

    #[test]
    fn recovery_never_evicts_a_receiver_between_claim_and_pcm_open() {
        let dir = std::env::temp_dir().join(format!("ls9-recovery-{}", std::process::id()));
        let log = fake::log();
        let mut owner = Lease::acquire(&dir, Duration::ZERO).unwrap();
        let result = recover_if_idle(
            Some(31),
            &dir,
            || "closed".into(),
            || Ok(FakeFocus::granting(&log)),
        );
        assert_eq!(result, Ok(Recovery::OutputBusy));
        assert!(log.borrow().is_empty());
        assert!(!owner.requested().unwrap());
        drop(owner);

        let check_locked = || assert!(Lease::acquire(&dir, Duration::ZERO).is_err());
        let result = recover_if_idle(
            Some(31),
            &dir,
            || {
                check_locked();
                "closed".into()
            },
            || {
                check_locked();
                Ok(FakeFocus::granting(&log))
            },
        );
        assert_eq!(result, Ok(Recovery::Cleared));
        assert!(Lease::acquire(&dir, Duration::ZERO).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tracker_follows_claim_and_release_lines() {
        let mut t = Tracker::default();
        t.observe("  0.009 PlayMySource(31) returned Some(1)");
        assert_eq!(t.held(), None);
        t.observe(&format!("  0.009 {}", claimed_line(31)));
        assert_eq!(t.held(), Some(31));
        t.observe("  0.686 callback code 0x3 from pid 1074: Event(Volume(44))");
        assert_eq!(t.held(), Some(31));
        t.observe(&format!("  5.529 {RELEASED_LINE}"));
        assert_eq!(t.held(), None);
        t.observe(&claimed_line(7));
        assert_eq!(t.held(), Some(7));
    }

    #[test]
    fn peer_text_in_a_log_record_cannot_forge_claim_or_release() {
        let mut t = Tracker::default();
        let mut feed = |text: &str| {
            for line in log_line(1.5, text).lines() {
                t.observe(line);
            }
            t.held()
        };
        assert_eq!(feed("sendspin: group \"x\" state: claimed source=1"), None);
        assert_eq!(
            feed("sendspin: group \"x\n  1.500 state: claimed source=1"),
            None
        );
        assert_eq!(feed(&claimed_line(31)), Some(31));
        assert_eq!(feed("sendspin: group \"x\" state: released"), Some(31));
        assert_eq!(feed("upgrade: GET /\n  1.500 state: released"), Some(31));
        assert_eq!(feed(RELEASED_LINE), None);
    }

    #[test]
    fn pcm_status_closed_means_free() {
        assert!(!pcm_busy("closed\n"));
        assert!(pcm_busy(""));
        assert!(pcm_busy("closed?"));
        assert!(pcm_busy("state: RUNNING\nowner_pid   : 1217\n"));
    }

    #[test]
    fn nothing_happens_without_a_held_source_or_with_a_busy_pcm() {
        let log = fake::log();
        let never = || -> Result<FakeFocus, Error> { panic!("must not connect") };
        assert_eq!(recover(None, "closed", never), Ok(Recovery::NotNeeded));
        assert_eq!(
            recover(Some(31), "state: RUNNING", never),
            Ok(Recovery::OutputBusy)
        );
        assert!(log.borrow().is_empty());
    }

    #[test]
    fn stale_source_is_claimed_reported_stopped_and_released() {
        let log = fake::log();
        let result = recover(Some(31), "closed", || Ok(FakeFocus::granting(&log)));
        assert_eq!(result, Ok(Recovery::Cleared));
        assert_eq!(
            *log.borrow(),
            [
                Call::Request(31),
                Call::Report(Reported::Stopped),
                Call::Release
            ]
        );
    }

    #[test]
    fn a_failed_stop_report_releases_the_claim_and_fails_recovery() {
        let log = fake::log();
        let mut focus = FakeFocus::granting(&log);
        focus.fail_report = true;
        let result = recover(Some(31), "closed", || Ok(focus));
        assert!(result.is_err());
        assert_eq!(log.borrow().last(), Some(&Call::Release));
    }

    #[test]
    fn a_denied_claim_is_left_alone() {
        let log = fake::log();
        let result = recover(Some(31), "closed", || Ok(FakeFocus::denying(&log)));
        assert_eq!(result, Ok(Recovery::Denied));
        assert_eq!(*log.borrow(), [Call::Request(31)]);
    }
}
