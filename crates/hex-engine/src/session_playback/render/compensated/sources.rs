//! Resident source window preparation, leaf-track classification, alignment,
//! native origin windows, and compensated transport stamp ring population.
//!
//! Cohesive submodules:
//! - `passthrough`: leaf-track passthrough classification, unity fader batching,
//!   and batched dry/return send preparation.
//! - `prepare`: resident/streamed audio and eligible instrument PCM windows.
//! - `align`: independent resident audio track alignment and Main edge advancement.
//! - `stamps`: native origin windows and compensated transport stamp ring population.
use super::*;

mod align;
mod passthrough;
mod prepare;
mod stamps;

pub(super) use passthrough::resident_return_track_taps;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum ResidentRoute {
    Scalar,
    Passthrough,
    Unity,
}

#[derive(Clone, Copy)]
pub(in super::super) struct BatchedSources<'a> {
    pub(in super::super) index: usize,
    pub(in super::super) audio: &'a [bool; MAX_TRACKS],
    pub(in super::super) instrument: &'a [bool; MAX_TRACKS],
    pub(in super::super) stamps: Option<&'a [Option<TransportStamp>]>,
    pub(in super::super) aligned: &'a [bool; MAX_TRACKS],
    pub(in super::super) passthrough: &'a [ResidentRoute; MAX_TRACKS],
    pub(in super::super) batched_sends: bool,
    /// Track sum in canonical Main mix order, including the incoming frame.
    pub(in super::super) main: Option<Frame>,
}

pub(in super::super) struct ResidentSourceWindow {
    pub(in super::super) performance_frame: u64,
    pub(in super::super) arrangement_frame: u64,
    pub(in super::super) frames: usize,
    pub(in super::super) mutable_loop_pass: Option<u64>,
    pub(in super::super) interactive_onset_floor:
        Option<crate::midi_compile::InteractiveOnsetFloor>,
    pub(in super::super) chase_at_start: bool,
}

pub(in super::super) struct ResidentAlignContext<'a> {
    pub(in super::super) arrangement_frame: u64,
    pub(in super::super) frames: usize,
    pub(in super::super) origins: Option<(&'a [Option<TransportStamp>], u32)>,
    pub(in super::super) observer: Option<&'a crate::NodeSignalObserver<'a>>,
    pub(in super::super) has_scalar: bool,
}

pub(in super::super) fn add_main_track(main: &mut [Frame], track: &[Frame]) {
    for (mixed, sample) in main.iter_mut().zip(track) {
        mixed[0] += sample[0];
        mixed[1] += sample[1];
    }
}
