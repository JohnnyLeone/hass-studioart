//! Volume and mute for Music Assistant, on a speaker without a mute.
//!
//! The A100 has a volume (0-100, applied in the DSP by the V44 controller)
//! but no mute. Mute is emulated as the Home Assistant integration does:
//! remember the level and set 0; unmute restores it. As the Sendspin spec
//! requires, volume and mute stay independent: a volume command while muted
//! only changes the level that unmute restores. Turning the volume up on
//! the speaker itself (knob, app, AirPlay) while muted unmutes.

/// What the player reports and what to send to the speaker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VolumeControl {
    /// The level: the speaker's volume, or while muted the one to restore.
    level: Option<u8>,
    muted: bool,
}

impl VolumeControl {
    /// `(volume, muted)` to report, once the level is known.
    pub fn state(&self) -> Option<(u8, bool)> {
        self.level.map(|level| (level, self.muted))
    }

    /// Music Assistant's `volume` command. Returns the volume to set on the
    /// speaker, or `None` while muted.
    pub fn command_volume(&mut self, volume: u8) -> Option<u8> {
        let volume = volume.min(100);
        self.level = Some(volume);
        (!self.muted).then_some(volume)
    }

    /// Music Assistant's `mute` command. Returns the volume to set.
    pub fn command_mute(&mut self, mute: bool) -> Option<u8> {
        if mute == self.muted {
            return None;
        }
        self.muted = mute;
        if mute { Some(0) } else { self.level }
    }

    /// The speaker reported its volume. Returns whether the reported state
    /// changed.
    pub fn observed(&mut self, volume: u8) -> bool {
        let before = self.state();
        if self.muted {
            if volume > 0 {
                // Turned up on the speaker: that ends the mute.
                self.muted = false;
                self.level = Some(volume);
            }
        } else {
            self.level = Some(volume);
        }
        self.state() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_speaker_and_applies_commands() {
        let mut v = VolumeControl::default();
        assert_eq!(v.state(), None);
        assert!(v.observed(30));
        assert_eq!(v.state(), Some((30, false)));
        assert!(!v.observed(30));
        assert_eq!(v.command_volume(45), Some(45));
        assert_eq!(v.command_volume(140), Some(100));
    }

    #[test]
    fn mute_sets_zero_and_unmute_restores() {
        let mut v = VolumeControl::default();
        v.observed(30);
        assert_eq!(v.command_mute(true), Some(0));
        // The speaker's push of 0 keeps the level and the mute.
        assert!(!v.observed(0));
        assert_eq!(v.state(), Some((30, true)));
        assert_eq!(v.command_mute(true), None);
        assert_eq!(v.command_mute(false), Some(30));
        assert_eq!(v.state(), Some((30, false)));
    }

    #[test]
    fn volume_while_muted_only_changes_the_restore_level() {
        let mut v = VolumeControl::default();
        v.observed(30);
        v.command_mute(true);
        assert_eq!(v.command_volume(50), None);
        assert_eq!(v.state(), Some((50, true)));
        assert_eq!(v.command_mute(false), Some(50));
    }

    #[test]
    fn turning_up_on_the_speaker_unmutes() {
        let mut v = VolumeControl::default();
        v.observed(30);
        v.command_mute(true);
        assert!(v.observed(12));
        assert_eq!(v.state(), Some((12, false)));
    }
}
