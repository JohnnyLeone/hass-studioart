//! Cryptographic primitives for AirPlay authentication and encryption.

pub mod aes;
#[cfg(feature = "fairplay")]
pub(crate) mod fairplay;
#[cfg(feature = "fairplay")]
mod fairplay_blender;
#[cfg(feature = "fairplay")]
mod fairplay_cipher;
#[cfg(feature = "fairplay")]
mod fairplay_data;
#[cfg(feature = "fairplay")]
mod fairplay_digest;
#[cfg(all(test, feature = "fairplay"))]
mod fairplay_golden;
pub mod pairing;
pub mod rsa;

pub mod chacha_transport;
pub mod pairing_homekit;
pub mod tlv;
