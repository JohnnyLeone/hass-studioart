//! Temporary audio player for the Libre LS9 module in the Revox STUDIOART A100.
//!
//! Following docs/LS9_USERSPACE.md: the playback state machine
//! ([`player`]), the focus service's Binder messages ([`binder`]) and
//! transport ([`transport`]), ALSA layouts ([`alsa`]) and a test tone
//! ([`tone`], [`session`]), local WAV clips ([`wav`]) and crash recovery ([`supervisor`]). Everything but [`sys`] is plain Rust and runs on
//! a desktop against the fakes. Audio sources ([`source`], Sendspin behind
//! the default `sendspin` feature) run on the host's core services
//! (docs/LS9_SOURCES.md). [`sys`] talks to `/dev/binder` and
//! `/dev/snd` and is built only for 32-bit Linux, where those layouts match
//! the LS9's kernel.

#[cfg(feature = "airplay2")]
pub mod airplay2;
pub mod alsa;
pub mod b64;
pub mod binder;
#[cfg(any(feature = "bluetooth", test))]
pub mod bluetooth;
pub mod control;
pub mod fake;
pub mod fake_binder;
mod handoff;
pub mod json;
pub mod luci;
pub mod mdns;
pub mod player;
pub mod playout;
pub mod probe;
#[cfg(feature = "sendspin")]
pub mod sendspin;
pub mod session;
pub mod source;
pub mod speaker_api;
pub mod supervisor;
#[cfg(all(target_os = "linux", target_pointer_width = "32"))]
pub mod sys;
pub mod time;
pub mod tone;
pub mod transport;
pub mod wav;
#[cfg(feature = "sendspin")]
pub mod websocket;
