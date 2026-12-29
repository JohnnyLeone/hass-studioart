//! AirPlay 2 receiver (feature `airplay2`), on the vendored shairplay library.
//!
//! shairplay handles discovery records, pairing, FairPlay, RTSP and decoding,
//! and hands over each decoded frame with its RTP timestamp plus the sender's
//! timing anchor (timed delivery). Here frames get their local play time from
//! the anchor and the followed PTP clock, and play through the shared
//! [`Playout`](crate::playout::Playout) on the speaker's output, like Sendspin.

pub mod dacp;
mod identity;
pub mod mfi;
pub mod runtime;
mod session;

use crate::player::{FocusEvents, Output};
use crate::source::{Host, Source};

pub use runtime::Options;

/// The AirPlay 2 receiver as an audio source.
pub struct Airplay2Source {
    options: Options,
}

impl Airplay2Source {
    pub fn new(options: Options) -> Self {
        Airplay2Source { options }
    }
}

impl<F, O> Source<F, O> for Airplay2Source
where
    F: FocusEvents + 'static,
    O: Output + 'static,
{
    fn name(&self) -> &'static str {
        "airplay2"
    }

    fn run(self: Box<Self>, host: Host<F, O>) -> Result<(), String> {
        let Host {
            connect_focus,
            prepare_focus,
            make_output,
            should_stop,
            log,
        } = host;
        runtime::run(
            self.options,
            move || connect_focus(),
            prepare_focus,
            move || make_output(),
            should_stop,
            log,
        )
    }
}
