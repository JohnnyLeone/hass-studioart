//! Bluetooth uses the same source 31 lease and ALSA format as the network
//! receivers. Only decoded media can request focus, never pairing or START.
use super::host::Session;
use crate::control::Control;
use crate::player::{Event, FocusEvents, Output, Player, State};
use crate::source::Host;
use std::io;

pub(super) const LEAD_US: i64 = 120_000;
const BLOCK: usize = 1024;

pub(super) struct Audio<F: FocusEvents, O: Output> {
    player: Option<Player<F, O>>,
    blocked: bool,
    block: Vec<u8>,
    end: Option<f64>,
}

impl<F: FocusEvents, O: Output> Audio<F, O> {
    pub fn new() -> Self {
        Self {
            player: None,
            blocked: false,
            block: Vec::new(),
            end: None,
        }
    }

    pub fn stop(&mut self) {
        if let Some(mut player) = self.player.take() {
            player.stop();
        }
        self.end = None;
    }

    fn yield_output(&mut self, session: &mut Session, key: Control) {
        self.stop();
        self.blocked = true;
        session.output().reset();
        // AVRCP can be absent or already disconnected.
        let _ = session.control(key);
    }

    pub fn pump(
        &mut self,
        host: &Host<F, O>,
        session: &mut Session,
        clock: impl Fn() -> i64,
    ) -> io::Result<()> {
        if !session.streaming() {
            self.stop();
            self.blocked = false;
            return Ok(());
        }
        if self.blocked {
            session.output().reset();
            return Ok(());
        }
        if let Some(end) = session.output().buffered_until() {
            self.end = Some(end);
        }
        if self.player.is_none() {
            if self.end.is_none() {
                return Ok(());
            }
            let focus = (host.connect_focus)().map_err(io::Error::other)?;
            let mut player = Player::new(focus, (host.make_output)());
            player.start().map_err(io::Error::other)?;
            if player.state() != State::Playing {
                (host.log)("Bluetooth focus denied, waiting for a fresh stream");
                self.yield_output(session, Control::Pause);
                return Ok(());
            }
            self.player = Some(player);
        }
        let player = self.player.as_mut().unwrap();
        player.focus_mut().serve(0).map_err(io::Error::other)?;
        for event in player.focus_mut().take_events() {
            if let Event::Control(key) = event {
                if key == Control::Stop {
                    self.yield_output(session, key);
                    return Ok(());
                }
                // The peer's AVDTP suspend/resume owns the transport state.
                let _ = session.control(key);
                continue;
            }
            player.handle(event);
            if player.state() == State::Idle {
                self.yield_output(session, Control::Pause);
                return Ok(());
            }
        }
        let now = clock();
        if self.end.is_some_and(|end| now as f64 > end + 1_000_000.0) {
            (host.log)("Bluetooth media stalled, releasing output");
            self.yield_output(session, Control::Pause);
            return Ok(());
        }
        // Keep two to three periods queued, without waiting behind a full
        // four-period ALSA buffer while the controller needs servicing.
        let delay = player.output_delay_frames().unwrap_or(0);
        if delay >= 2 * BLOCK as u32 {
            return Ok(());
        }
        let play_at = now.saturating_add(i64::from(delay) * 1_000_000 / 48_000);
        session.output().render(BLOCK, play_at, &mut self.block);
        // Keep remote volume separate from the physical DSP master.
        let gain = i64::from(session.volume());
        if gain != 100 {
            for sample in self.block.as_chunks_mut::<4>().0 {
                let scaled = i64::from(i32::from_le_bytes(*sample)) * gain / 100;
                *sample = (scaled as i32).to_le_bytes();
            }
        }
        let mut rest = self.block.as_slice();
        while !rest.is_empty() {
            let written = player.write(rest);
            if written == 0 || written > rest.len() || !written.is_multiple_of(8) {
                return Err(io::Error::other("Bluetooth PCM write failed"));
            }
            rest = &rest[written..];
        }
        Ok(())
    }
}

impl<F: FocusEvents, O: Output> Drop for Audio<F, O> {
    fn drop(&mut self) {
        self.stop();
    }
}
