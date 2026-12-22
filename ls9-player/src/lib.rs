//! Temporary audio player for the Libre LS9 module in the Revox STUDIOART A100.
//!
//! First step of docs/LS9_USERSPACE.md: the playback state machine, tested on
//! a desktop with in-memory backends. [`binder`] builds and parses the focus
//! service's Binder messages. The Binder transport and the ALSA output for
//! the LS9 come next and plug in through [`player::Focus`] and
//! [`player::Output`].

pub mod binder;
pub mod control;
pub mod fake;
pub mod player;
pub mod probe;
