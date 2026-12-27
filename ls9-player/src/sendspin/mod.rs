//! Sendspin player (protocol 1.0.0-rc2): discovery, encrypted session,
//! clock synchronization and timed PCM output. [`SendspinSource`] runs it
//! as a [`crate::source::Source`].

pub mod clock;
pub mod noise;
pub mod playout;
pub mod runtime;
pub mod session;
pub mod stats;
pub mod timing;
pub mod volume;

use crate::player::{FocusEvents, Output};
use crate::source::{Host, Source};

/// The Sendspin player as an audio source. Its options, state paths and
/// behaviour are those of [`runtime::run`], unchanged.
pub struct SendspinSource {
    options: runtime::Options,
}

impl SendspinSource {
    pub fn new(options: runtime::Options) -> Self {
        SendspinSource { options }
    }
}

impl<F, O> Source<F, O> for SendspinSource
where
    F: FocusEvents + 'static,
    O: Output + 'static,
{
    fn name(&self) -> &'static str {
        "sendspin"
    }

    fn run(self: Box<Self>, host: Host<F, O>) -> Result<(), String> {
        let Host {
            connect_focus,
            make_output,
            should_stop,
            log,
        } = host;
        runtime::run(
            self.options,
            move || connect_focus(),
            move || make_output(),
            should_stop,
            log,
        )
    }
}
