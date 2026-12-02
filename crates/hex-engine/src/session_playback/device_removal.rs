//! A short fade on the departing native stage or audio track. Preparation
//! previews the existing handoff before changing the donor. Publication owns
//! the outer source fence and restores the donor when it returns a candidate.
use super::hosted_track_effect_move::HostedEffectCut;
use super::{
    RouteOwner, SessionPlayback, SessionPlaybackError, device_move::NativeTrackMove,
    hosted_instrument_move::HostedTrackCut, instrument_move::InstrumentTrackMove,
};
use crate::playback::HostedMoveRequest;
use crate::signal_graph::FreshHistory;
use hex_lattice::{NativeRemovalTransition, NativeRuntimeChain, ProcessorChainOwner};
use hex_lattice_contract::NativeDeviceMetadata;
use hex_project::{ReturnId, TrackId};
use std::num::NonZeroU64;

#[derive(Clone, Copy)]
pub(super) struct ReturnFade {
    pub(super) id: ReturnId,
    pub(super) fader: super::track_fader::TrackFader,
}

/// Progress of a staged native removal at a render boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeRemovalProgress {
    NotApplicable,
    Fading,
    Ready,
}

mod advance;
mod classify;
mod pending;
#[cfg(test)]
mod tests;

pub(super) use pending::PendingNativeRemoval;
use pending::{MuteFadeMask, RemovalTransition, StagedTrackMove};
