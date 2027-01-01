//! AVCTP single packets for AVRCP controller (playback keys) and
//! target (category 2 volume). Values at the speaker boundary are 0–100.
use crate::control::Control;

const VOLUME: u8 = 0x0d;
const NOTIFY: u8 = 0x31;

#[derive(Default)]
pub(super) struct Remote {
    label: u8,
    subscription: Option<u8>,
}

fn absolute(volume: u8) -> u8 {
    ((u16::from(volume) * 127 + 50) / 100) as u8
}

fn vendor(label: u8, code: u8, pdu: u8, params: &[u8]) -> Vec<u8> {
    let mut out = vec![
        label | 2,
        0x11,
        0x0e,
        code,
        0x48,
        0,
        0,
        0x19,
        0x58,
        pdu,
        0,
        0,
        params.len() as u8,
    ];
    out.extend(params);
    out
}

impl Remote {
    pub fn keys(&mut self, control: Control) -> [Vec<u8>; 2] {
        let op = match control {
            Control::Resume => 0x44,
            Control::Pause => 0x46,
            Control::Stop => 0x45,
            Control::Next => 0x4b,
            Control::Previous => 0x4c,
        };
        [op, op | 0x80].map(|key| {
            let label = self.label;
            self.label = self.label.wrapping_add(16);
            vec![label, 0x11, 0x0e, 0, 0x48, 0x7c, key, 0]
        })
    }

    pub fn changed(&mut self, volume: u8) -> Option<Vec<u8>> {
        Some(vendor(
            self.subscription.take()?,
            0x0d,
            NOTIFY,
            &[VOLUME, absolute(volume)],
        ))
    }

    pub fn receive(&mut self, packet: &[u8], volume: &mut u8) -> Option<Vec<u8>> {
        let [tag, hi, lo, cmd @ ..] = packet else {
            return None;
        };
        if tag & 15 != 0 {
            return None;
        } // no response to a response or fragment
        if [*hi, *lo] != [0x11, 0x0e] {
            return Some(vec![tag | 3, *hi, *lo]);
        }
        let mut reply = packet.to_vec();
        reply[0] |= 2;
        match cmd {
            [1, 0xff, 0x30, _, _, _, _, _] => {
                reply[3..].copy_from_slice(&[12, 0xff, 0x30, 7, 0x48, 0xff, 0xff, 0xff])
            }
            [1, 0xff, 0x31, page, _, _, _, _] => {
                reply[3..].copy_from_slice(&[12, 0xff, 0x31, *page, 0x48, 0xff, 0xff, 0xff])
            }
            [0, 0x48, 0x7c, key, 0] if matches!(key & 127, 0x41 | 0x42) => {
                if key & 128 == 0 {
                    *volume = if *key == 0x41 {
                        (*volume + 1).min(100)
                    } else {
                        volume.saturating_sub(1)
                    };
                }
                reply[3] = 9;
            }
            [kind, 0x48, 0, 0, 0x19, 0x58, pdu, 0, a, b, params @ ..] => {
                if params.len() != u16::from_be_bytes([*a, *b]) as usize {
                    return Some(vendor(*tag, 10, *pdu, &[1]));
                }
                return Some(match (*kind, *pdu, params) {
                    (1, 0x10, [2]) => vendor(*tag, 12, *pdu, &[2, 1, 0, 0x19, 0x58]),
                    (1, 0x10, [3]) => vendor(*tag, 12, *pdu, &[3, 1, VOLUME]),
                    (3, NOTIFY, [VOLUME, _, _, _, _]) => {
                        self.subscription = Some(*tag);
                        vendor(*tag, 15, NOTIFY, &[VOLUME, absolute(*volume)])
                    }
                    (0, 0x50, [value]) => {
                        // AVRCP §6.13.1: bit 7 is reserved and ignored.
                        // §6.13.3: retain the subscription on remote changes.
                        let value = value & 0x7f;
                        *volume = ((u16::from(value) * 100 + 63) / 127) as u8;
                        vendor(*tag, 9, *pdu, &[absolute(*volume)])
                    }
                    // Known PDU with bad parameters: invalid parameter (1);
                    // anything else: invalid command (0).
                    (_, 0x10 | NOTIFY | 0x50, _) => vendor(*tag, 10, *pdu, &[1]),
                    _ => vendor(*tag, 10, *pdu, &[0]),
                });
            }
            [_, _, _, ..] => reply[3] = 8, // AV/C NOT IMPLEMENTED
            _ => return None,
        }
        Some(reply)
    }
}
