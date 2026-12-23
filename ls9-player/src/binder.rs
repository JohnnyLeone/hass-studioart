//! Binder messages for Libre's audio focus service, without the LS9 libraries.
//!
//! Layouts follow the 32-bit Binder ABI of the LS9's Linux 3.8 kernel and the
//! AOSP servicemanager helpers that tools/ssclient uses. Only message
//! building and parsing lives here, so it can be tested on a desktop. The
//! ioctl transport comes later.
//!
//! - `libre.sourceswitch` (`libre.ISourceSwitch`) and the listener
//!   (`libre.ISourceSwitchListener`) use **no interface token**: `onTransact`
//!   reads the arguments straight from the Parcel.
//! - The service manager lookup does use the usual strict-mode word and
//!   interface name.

use crate::control::{Control, parse_volume};
use crate::player::{Event, Reported};

/// `libre.ISourceSwitch` transaction codes.
pub mod focus_code {
    pub const PLAY_MY_SOURCE: u32 = 1;
    pub const DISCONNECT_MY_SOURCE: u32 = 2;
    pub const NOTIFY_PLAYBACK_STOPPED: u32 = 3;
    pub const UPDATE_PLAYER_STATE: u32 = 4;
}

/// `libre.ISourceSwitchListener` transaction codes.
pub mod listener_code {
    pub const STOP: u32 = 1;
    pub const PLAY_CONTROL: u32 = 2;
    pub const VOLUME_CHANGE: u32 = 3;
    /// Two strings, purpose not yet known.
    pub const TWO_STRINGS: u32 = 5;
    /// `INTERFACE_TRANSACTION` ('_NTF'): reply with the descriptor.
    pub const INTERFACE: u32 = 0x5f4e_5446;
}

pub const SERVICE_NAME: &str = "libre.sourceswitch";
pub const LISTENER_DESCRIPTOR: &str = "libre.ISourceSwitchListener";
pub const SERVICE_MANAGER_DESCRIPTOR: &str = "android.os.IServiceManager";
/// `IServiceManager::CHECK_SERVICE_TRANSACTION`.
pub const CHECK_SERVICE: u32 = 2;

const fn object_type(a: u8, b: u8, c: u8) -> u32 {
    ((a as u32) << 24) | ((b as u32) << 16) | ((c as u32) << 8) | 0x85
}

/// `BINDER_TYPE_BINDER`: a local object, here our listener.
pub const TYPE_BINDER: u32 = object_type(b's', b'b', b'*');
/// `BINDER_TYPE_HANDLE`: a reference to a remote object.
pub const TYPE_HANDLE: u32 = object_type(b's', b'h', b'*');
/// Priority 0x7f plus `FLAT_BINDER_FLAG_ACCEPTS_FDS`, as AOSP writes it.
pub const OBJECT_FLAGS: u32 = 0x7f | 0x100;

/// A Parcel being built: payload bytes plus the offsets of Binder objects.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parcel {
    pub data: Vec<u8>,
    pub offsets: Vec<u32>,
}

impl Parcel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn put_u32(&mut self, value: u32) -> &mut Self {
        self.data.extend_from_slice(&value.to_le_bytes());
        self
    }

    /// A local Binder object (16 bytes on a 32-bit kernel) and its offset.
    pub fn put_local_object(&mut self, pointer: u32) -> &mut Self {
        self.offsets.push(self.data.len() as u32);
        self.put_u32(TYPE_BINDER)
            .put_u32(OBJECT_FLAGS)
            .put_u32(pointer)
            .put_u32(0)
    }

    /// `writeString16`: length in UTF-16 units, the units, a terminating
    /// zero, padded to four bytes. ASCII only, as the C helper.
    pub fn put_string16(&mut self, text: &str) -> &mut Self {
        self.put_u32(text.len() as u32);
        for byte in text.bytes() {
            self.data.extend_from_slice(&u16::from(byte).to_le_bytes());
        }
        self.data.extend_from_slice(&[0, 0]);
        self.pad();
        self
    }

    fn pad(&mut self) {
        while !self.data.len().is_multiple_of(4) {
            self.data.push(0);
        }
    }
}

/// The service manager request that looks up `libre.sourceswitch`.
pub fn lookup_request(name: &str) -> Parcel {
    let mut parcel = Parcel::new();
    parcel
        .put_u32(0) // strict-mode policy
        .put_string16(SERVICE_MANAGER_DESCRIPTOR)
        .put_string16(name);
    parcel
}

/// A request to the focus service: (transaction code, Parcel).
pub fn focus_request(call: FocusCall, listener: u32) -> (u32, Parcel) {
    let mut parcel = Parcel::new();
    let code = match call {
        FocusCall::PlayMySource(source) => {
            parcel.put_local_object(listener).put_u32(source);
            focus_code::PLAY_MY_SOURCE
        }
        FocusCall::UpdatePlayerState(state) => {
            parcel.put_local_object(listener).put_u32(state as u32);
            focus_code::UPDATE_PLAYER_STATE
        }
        FocusCall::DisconnectMySource => {
            parcel.put_local_object(listener);
            focus_code::DISCONNECT_MY_SOURCE
        }
        FocusCall::NotifyPlaybackStopped => focus_code::NOTIFY_PLAYBACK_STOPPED,
    };
    (code, parcel)
}

/// Calls the player makes on the focus service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusCall {
    PlayMySource(u32),
    UpdatePlayerState(Reported),
    DisconnectMySource,
    NotifyPlaybackStopped,
}

/// The reply value of a focus call: the first word, if present.
pub fn reply_value(data: &[u8]) -> Option<u32> {
    data.get(..4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// `Parcel::readCString`: bytes up to a NUL, then padding to four bytes.
/// Returns the text and the remaining data.
pub fn read_cstring(data: &[u8]) -> Option<(String, &[u8])> {
    let end = data.iter().position(|&b| b == 0)?;
    let advance = (end + 4) & !3;
    if advance > data.len() {
        return None;
    }
    let text = String::from_utf8_lossy(&data[..end]).into_owned();
    Some((text, &data[advance..]))
}

/// What a listener transaction asks of the player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Callback {
    /// Deliver this event to the player.
    Event(Event),
    /// Answer `INTERFACE_TRANSACTION` with the listener descriptor.
    Describe,
    /// Known transaction with no player meaning, or unreadable data.
    Ignore,
}

/// Decode a transaction sent to our listener.
pub fn decode_listener(code: u32, data: &[u8]) -> Callback {
    match code {
        listener_code::STOP => Callback::Event(Event::FocusLost),
        listener_code::PLAY_CONTROL => read_cstring(data)
            .and_then(|(text, _)| Control::parse(&text))
            .map_or(Callback::Ignore, |c| Callback::Event(Event::Control(c))),
        listener_code::VOLUME_CHANGE => read_cstring(data)
            .and_then(|(text, _)| parse_volume(&text))
            .map_or(Callback::Ignore, |v| Callback::Event(Event::Volume(v))),
        listener_code::INTERFACE => Callback::Describe,
        _ => Callback::Ignore,
    }
}

/// Reply to `INTERFACE_TRANSACTION`.
pub fn describe_reply() -> Parcel {
    let mut parcel = Parcel::new();
    parcel.put_string16(LISTENER_DESCRIPTOR);
    parcel
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(data: &[u8]) -> Vec<u32> {
        data.chunks(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }

    #[test]
    fn object_types_match_the_kernel_values() {
        assert_eq!(TYPE_BINDER, 0x7362_2a85);
        assert_eq!(TYPE_HANDLE, 0x7368_2a85);
        assert_eq!(OBJECT_FLAGS, 0x17f);
    }

    #[test]
    fn play_my_source_carries_listener_object_then_source() {
        let (code, parcel) = focus_request(FocusCall::PlayMySource(31), 0x1234);
        assert_eq!(code, 1);
        assert_eq!(words(&parcel.data), [TYPE_BINDER, 0x17f, 0x1234, 0, 31]);
        assert_eq!(parcel.offsets, [0]);
    }

    #[test]
    fn state_disconnect_and_notify_layouts() {
        let (code, parcel) = focus_request(FocusCall::UpdatePlayerState(Reported::Paused), 0x40);
        assert_eq!((code, words(&parcel.data)[4]), (4, 2));
        let (code, parcel) = focus_request(FocusCall::DisconnectMySource, 0x40);
        assert_eq!((code, parcel.data.len(), parcel.offsets.len()), (2, 16, 1));
        let (code, parcel) = focus_request(FocusCall::NotifyPlaybackStopped, 0x40);
        assert_eq!((code, parcel.data.len(), parcel.offsets.len()), (3, 0, 0));
    }

    #[test]
    fn lookup_uses_strict_mode_word_and_string16() {
        let parcel = lookup_request("ab");
        let d = &parcel.data;
        assert_eq!(words(&d[..4]), [0]);
        // "android.os.IServiceManager" is 26 units: 4 + 54 bytes, padded to 60.
        assert_eq!(words(&d[4..8]), [26]);
        assert_eq!(&d[8..12], &[b'a', 0, b'n', 0]);
        let name = &d[4 + 60..];
        assert_eq!(name, &[2, 0, 0, 0, b'a', 0, b'b', 0, 0, 0, 0, 0]);
        assert!(parcel.offsets.is_empty());
    }

    #[test]
    fn cstrings_are_padded_to_four_bytes() {
        let data = b"PAUSE\0\0\0rest";
        let (text, rest) = read_cstring(data).unwrap();
        assert_eq!((text.as_str(), rest), ("PAUSE", &b"rest"[..]));
        assert_eq!(read_cstring(b"ABC\0").unwrap().0, "ABC");
        assert!(read_cstring(b"no terminator").is_none());
    }

    #[test]
    fn listener_transactions_become_player_events() {
        assert_eq!(decode_listener(1, &[]), Callback::Event(Event::FocusLost));
        assert_eq!(
            decode_listener(2, b"RESUME\0\0"),
            Callback::Event(Event::Control(Control::Resume))
        );
        assert_eq!(
            decode_listener(3, b"27\0\0"),
            Callback::Event(Event::Volume(27))
        );
        assert_eq!(decode_listener(0x5f4e_5446, &[]), Callback::Describe);
        assert_eq!(decode_listener(2, b"???"), Callback::Ignore);
        assert_eq!(decode_listener(5, b"a\0\0\0b\0\0\0"), Callback::Ignore);
    }

    #[test]
    fn reply_value_reads_the_first_word() {
        assert_eq!(reply_value(&[1, 0, 0, 0, 9]), Some(1));
        assert_eq!(reply_value(&[1, 0]), None);
    }

    #[test]
    fn describe_reply_names_the_listener() {
        let parcel = describe_reply();
        assert_eq!(words(&parcel.data[..4]), [27]);
        assert_eq!(parcel.data.len(), 4 + 56);
    }
}
