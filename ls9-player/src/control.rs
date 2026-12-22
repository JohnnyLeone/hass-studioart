//! Parse the text callbacks Libre's focus service sends to a listener.
//!
//! `libre.ISourceSwitchListener` receives transaction 2,
//! `OnPlayControlEvent(text)`, and transaction 3, `OnVolumeChangeEvent(text)`.
//! The play control texts seen on build 3957 are `PAUSE`, `RESUME`, `STOP`,
//! `NEXT` and `PREV`. See docs/HARDWARE.md, "Source handover".

/// A play control request from the speaker (touch keys, app or controller).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Pause,
    Resume,
    Stop,
    Next,
    Previous,
}

impl Control {
    /// Parse an `OnPlayControlEvent` text. Unknown texts return `None`.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_uppercase().as_str() {
            "PAUSE" => Some(Self::Pause),
            "RESUME" | "PLAY" => Some(Self::Resume),
            "STOP" => Some(Self::Stop),
            "NEXT" => Some(Self::Next),
            "PREV" | "PREVIOUS" => Some(Self::Previous),
            _ => None,
        }
    }
}

/// Parse an `OnVolumeChangeEvent` text into a volume of 0–100.
///
/// The text carries a decimal number. Values above 100 are clamped, as the
/// V44 controller does for LUCI volume 0x40.
pub fn parse_volume(text: &str) -> Option<u8> {
    let value: u32 = text.trim().parse().ok()?;
    Some(value.min(100) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn play_control_texts() {
        assert_eq!(Control::parse("PAUSE"), Some(Control::Pause));
        assert_eq!(Control::parse(" resume\n"), Some(Control::Resume));
        assert_eq!(Control::parse("STOP"), Some(Control::Stop));
        assert_eq!(Control::parse("PREV"), Some(Control::Previous));
        assert_eq!(Control::parse("SHUFFLE"), None);
    }

    #[test]
    fn volume_texts() {
        assert_eq!(parse_volume("27"), Some(27));
        assert_eq!(parse_volume(" 140 "), Some(100));
        assert_eq!(parse_volume(""), None);
        assert_eq!(parse_volume("-3"), None);
    }
}
