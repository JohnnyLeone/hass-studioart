//! mDNS records for AirPlay network discovery.
//!
//! The library builds the `_raop._tcp` and `_airplay._tcp` records
//! ([`AirPlayServiceInfo`]); the application publishes them with its own
//! responder.

use crate::raop::config::Ap1Advertisement;
use crate::util;

// --- AP1 mDNS TXT record constants ---

/// TXT record version.
pub(crate) const RAOP_TXTVERS: &str = "1";
/// Audio channels.
pub(crate) const RAOP_CH: &str = "2";
/// Server version flag.
pub(crate) const RAOP_SV: &str = "false";
/// Digest auth supported.
pub(crate) const RAOP_DA: &str = "true";
/// Sample rate.
pub(crate) const RAOP_SR: &str = "44100";
/// Sample size (bits).
pub(crate) const RAOP_SS: &str = "16";
/// Protocol version.
pub(crate) const RAOP_VN: &str = "3";
/// Transport protocols.
pub(crate) const RAOP_TP: &str = "TCP,UDP";
/// Metadata types: 0=text, 1=artwork, 2=progress.
pub(crate) const RAOP_MD: &str = "0,1,2";
/// System managed.
pub(crate) const RAOP_SM: &str = "false";
/// Encryption key type.
pub(crate) const RAOP_EK: &str = "1";
/// AP2 codecs advertised in `_raop` TXT (0=PCM, 1=ALAC) — AP2 supports both.
pub(crate) const RAOP_AP2_CN: &str = "0,1";
/// AP2 encryption types advertised in `_raop` TXT
/// (0=none, 3=FairPlay, 5=FairPlay SAP 2.5; 4=MFi-SAP is not advertised).
pub(crate) const RAOP_AP2_ET: &str = "0,3,5";
/// AP2 `_raop` protocol version (65537 = 0x10001).
pub(crate) const RAOP_AP2_VN: &str = "65537";

/// Global feature bitmask for AP1 discovery.
pub(crate) const GLOBAL_FEATURES: u32 = 0x7;
/// Device model identifier.
pub(crate) const GLOBAL_MODEL: &str = crate::raop::config::GLOBAL_MODEL;
/// Software version string.
pub(crate) const GLOBAL_VERSION: &str = "130.14";

// --- AP2 mDNS TXT record constants ---

/// Source version string.
pub(crate) const AP2_SRCVERS: &str = crate::raop::config::AP2_SRCVERS;
/// OS version string.
pub(crate) const AP2_OSVERS: &str = "15.6";
/// Firmware version string.
pub(crate) const AP2_FW_VERSION: &str = "77.40.00";
/// Protocol version string.
pub(crate) const AP2_PROTOVERS: &str = crate::raop::config::AP2_PROTOVERS;

/// mDNS service information for AirPlay network discovery.
#[derive(Debug, Clone)]
pub struct AirPlayServiceInfo {
    /// RAOP service name ("AABBCCDDEEFF@Display Name").
    pub raop_name: String,
    /// AirPlay display name.
    pub airplay_name: String,
    /// RTSP listening port.
    pub port: u16,
    /// TXT records for _raop._tcp.
    pub raop_txt: Vec<(String, String)>,
    /// TXT records for _airplay._tcp.
    pub airplay_txt: Vec<(String, String)>,
}

impl AirPlayServiceInfo {
    /// Apply TXT overrides in order: `Some` sets (or adds) the key in
    /// `_airplay._tcp`, `None` removes it from both services.
    pub(crate) fn with_txt_overrides(mut self, overrides: &[(String, Option<String>)]) -> Self {
        for (key, value) in overrides {
            match value {
                Some(value) => match self.airplay_txt.iter_mut().find(|(k, _)| k == key) {
                    Some((_, v)) => v.clone_from(value),
                    None => self.airplay_txt.push((key.clone(), value.clone())),
                },
                None => {
                    self.airplay_txt.retain(|(k, _)| k != key);
                    self.raop_txt.retain(|(k, _)| k != key);
                }
            }
        }
        self
    }

    /// OR feature bits into the `features` and `ft` TXT records.
    pub(crate) fn with_extra_features(mut self, bits: u64) -> Self {
        if bits == 0 {
            return self;
        }
        for (key, value) in self.airplay_txt.iter_mut().chain(self.raop_txt.iter_mut()) {
            if key != "features" && key != "ft" {
                continue;
            }
            let parse = |s: &str| u64::from_str_radix(s.trim_start_matches("0x"), 16).unwrap_or(0);
            let (lo, hi) = value.split_once(',').unwrap_or((value.as_str(), "0x0"));
            let all = (parse(hi) << 32 | parse(lo)) | bits;
            *value = format!("0x{:X},0x{:X}", all & 0xFFFF_FFFF, all >> 32);
        }
        self
    }

    /// Replace the advertised hardware model (`model` and `am` TXT records).
    pub(crate) fn with_model(mut self, model: &str) -> Self {
        for (key, value) in self.airplay_txt.iter_mut().chain(self.raop_txt.iter_mut()) {
            if key == "model" || key == "am" {
                *value = model.to_string();
            }
        }
        self
    }

    /// Create AP1 service info with the default advertised capabilities.
    pub fn new(name: &str, port: u16, hwaddr: &[u8], password: bool) -> Self {
        Self::new_with_ap1_advertisement(name, port, hwaddr, password, &Ap1Advertisement::default())
    }

    /// Create AP1 service info with a validated server advertisement.
    pub(crate) fn new_with_ap1_advertisement(
        name: &str,
        port: u16,
        hwaddr: &[u8],
        password: bool,
        advertisement: &Ap1Advertisement,
    ) -> Self {
        let hw_raop = util::hwaddr_raop(hwaddr);
        let hw_airplay = util::hwaddr_airplay(hwaddr);
        let raop_name = format!("{hw_raop}@{name}");

        let raop_txt = vec![
            ("txtvers".into(), RAOP_TXTVERS.into()),
            ("ch".into(), RAOP_CH.into()),
            ("cn".into(), advertisement.codecs_txt().into()),
            ("et".into(), advertisement.encryption_txt().into()),
            ("sv".into(), RAOP_SV.into()),
            ("da".into(), RAOP_DA.into()),
            ("sr".into(), RAOP_SR.into()),
            ("ss".into(), RAOP_SS.into()),
            (
                "pw".into(),
                (if password { "true" } else { "false" }).into(),
            ),
            ("vn".into(), RAOP_VN.into()),
            ("tp".into(), RAOP_TP.into()),
            ("md".into(), RAOP_MD.into()),
            ("vs".into(), GLOBAL_VERSION.into()),
            ("sm".into(), RAOP_SM.into()),
            ("ek".into(), RAOP_EK.into()),
        ];

        let airplay_txt = vec![
            ("deviceid".into(), hw_airplay),
            ("features".into(), format!("0x{GLOBAL_FEATURES:x}")),
            ("model".into(), GLOBAL_MODEL.into()),
        ];

        Self {
            raop_name,
            airplay_name: name.to_string(),
            port,
            raop_txt,
            airplay_txt,
        }
    }

    /// Create AP2 service info with full AirPlay 2 feature flags.
    /// `pk_hex` is the hex-encoded Ed25519 public key, `pi` is the pairing identifier (UUID).
    #[allow(clippy::too_many_arguments)]
    pub fn new_airplay2(
        name: &str,
        port: u16,
        hwaddr: &[u8],
        password: bool,
        pk_hex: &str,
        pi: &str,
        requires_pin_pairing: bool,
        already_paired: bool,
    ) -> Self {
        let hw_raop = util::hwaddr_raop(hwaddr);
        let hw_airplay = util::hwaddr_airplay(hwaddr);
        let raop_name = format!("{hw_raop}@{name}");

        let features = super::features::receiver_features_for_pairing(requires_pin_pairing);
        let features_lo = features & 0xFFFFFFFF;
        let features_hi = (features >> 32) & 0xFFFFFFFF;
        let ft = format!("0x{features_lo:X},0x{features_hi:X}");
        let status_flags =
            crate::raop::config::ap2_status_flags(requires_pin_pairing, already_paired);

        let raop_txt = vec![
            // AP1 compatibility fields (allows classic AirPlay fallback)
            ("cn".into(), RAOP_AP2_CN.into()),
            ("da".into(), RAOP_DA.into()),
            ("et".into(), RAOP_AP2_ET.into()),
            (
                "pw".into(),
                (if password { "true" } else { "false" }).into(),
            ),
            // AP2 fields
            ("ft".into(), ft.clone()),
            ("fv".into(), AP2_FW_VERSION.into()),
            ("sf".into(), format!("0x{status_flags:X}")),
            ("md".into(), RAOP_MD.into()),
            ("am".into(), GLOBAL_MODEL.into()),
            ("pk".into(), pk_hex.into()),
            ("tp".into(), RAOP_TP.into()), // TCP for AP1 fallback, UDP for AP2
            ("vn".into(), RAOP_AP2_VN.into()),
            ("vs".into(), AP2_SRCVERS.into()),
            ("ov".into(), AP2_OSVERS.into()),
        ];

        let airplay_txt = vec![
            ("acl".into(), "0".into()),
            ("btaddr".into(), "00:00:00:00:00:00".into()),
            ("deviceid".into(), hw_airplay),
            ("features".into(), ft),
            ("flags".into(), format!("0x{status_flags:X}")),
            ("gid".into(), pi.into()),
            ("igl".into(), "0".into()),
            ("gcgl".into(), "0".into()),
            ("model".into(), GLOBAL_MODEL.into()),
            ("protovers".into(), AP2_PROTOVERS.into()),
            ("pi".into(), pi.into()),
            ("pk".into(), pk_hex.into()),
            ("srcvers".into(), AP2_SRCVERS.into()),
            ("osvers".into(), AP2_OSVERS.into()),
            ("vv".into(), "2".into()),
            ("fv".into(), AP2_FW_VERSION.into()),
        ];

        Self {
            raop_name,
            airplay_name: name.to_string(),
            port,
            raop_txt,
            airplay_txt,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ap2_raop_txt_has_required_fields() {
        let info = AirPlayServiceInfo::new_airplay2(
            "Test Speaker",
            7000,
            &[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF],
            false,
            "abcdef1234567890abcdef1234567890abcdef1234567890abcdef1234567890",
            "12345678-1234-1234-1234-123456789abc",
            false,
            false,
        );

        let find = |key: &str| {
            info.raop_txt
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        };

        // AP2 _raop._tcp must have these fields (matching shairport-sync)
        assert_eq!(find("vn"), Some("65537")); // AP2 version, not "3"
        assert_eq!(find("tp"), Some("TCP,UDP")); // TCP for AP1 fallback, UDP for AP2
        assert!(find("ft").unwrap().contains(",")); // features has hi,lo
        assert!(find("pk").is_some()); // Ed25519 public key
        assert!(find("sf").is_some()); // status flags
        assert_eq!(find("cn"), Some("0,1"));
        assert_eq!(find("da"), Some("true"));
        assert_eq!(find("pw"), Some("false"));
    }

    #[test]
    fn ap2_airplay_txt_has_required_fields() {
        let info = AirPlayServiceInfo::new_airplay2(
            "Test Speaker",
            7000,
            &[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF],
            false,
            "abcd1234",
            "my-uuid-here",
            false,
            false,
        );

        let find = |key: &str| {
            info.airplay_txt
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        };

        // AP2 _airplay._tcp required fields
        assert_eq!(find("acl"), Some("0"));
        assert!(find("deviceid").is_some());
        assert!(find("features").is_some());
        assert!(find("flags").is_some());
        assert!(find("gid").is_some());
        assert_eq!(find("model"), Some("AppleTV2,1"));
        assert_eq!(find("protovers"), Some("1.1"));
        assert!(find("pi").is_some());
        assert!(find("pk").is_some());
        assert_eq!(find("vv"), Some("2"));
    }

    #[test]
    fn ap2_raop_name_format() {
        let info = AirPlayServiceInfo::new_airplay2(
            "My Speaker",
            5000,
            &[0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC],
            false,
            "pk",
            "pi",
            false,
            false,
        );
        assert_eq!(info.raop_name, "123456789ABC@My Speaker");
        assert_eq!(info.airplay_name, "My Speaker");
    }

    #[test]
    fn txt_overrides_set_add_and_remove() {
        let info = AirPlayServiceInfo::new_airplay2(
            "Test",
            7000,
            &[1, 2, 3, 4, 5, 6],
            false,
            "00",
            "pi",
            false,
            false,
        )
        .with_txt_overrides(&[
            ("manufacturer".into(), Some("Acme".into())),
            ("acl".into(), Some("1".into())),
            ("osvers".into(), None),
            ("ov".into(), None),
        ]);
        let get = |txt: &[(String, String)], key: &str| {
            txt.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
        };
        assert_eq!(
            get(&info.airplay_txt, "manufacturer").as_deref(),
            Some("Acme")
        );
        assert_eq!(get(&info.airplay_txt, "acl").as_deref(), Some("1"));
        assert_eq!(get(&info.airplay_txt, "osvers"), None);
        assert_eq!(get(&info.raop_txt, "ov"), None);
    }

    #[test]
    fn with_model_replaces_model_and_am() {
        let info = AirPlayServiceInfo::new_airplay2(
            "Test",
            7000,
            &[1, 2, 3, 4, 5, 6],
            false,
            "00",
            "pi",
            false,
            false,
        )
        .with_model("Speaker1,1");
        let get = |txt: &[(String, String)], key: &str| {
            txt.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
        };
        assert_eq!(
            get(&info.airplay_txt, "model").as_deref(),
            Some("Speaker1,1")
        );
        assert_eq!(get(&info.raop_txt, "am").as_deref(), Some("Speaker1,1"));
    }

    #[test]
    fn ap2_pin_pairing_txt_changes_features_and_flags() {
        let info = AirPlayServiceInfo::new_airplay2(
            "Test Speaker",
            7000,
            &[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF],
            false,
            "abcd1234",
            "my-uuid-here",
            true,
            false,
        );
        let raop = |key: &str| {
            info.raop_txt
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        };
        let airplay = |key: &str| {
            info.airplay_txt
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        };

        assert_eq!(raop("ft"), Some("0x405D4A00,0x14340"));
        assert_eq!(airplay("features"), Some("0x405D4A00,0x14340"));
        assert_eq!(raop("sf"), Some("0x204"));
        assert_eq!(airplay("flags"), Some("0x204"));
    }
}
