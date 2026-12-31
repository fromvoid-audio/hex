//! Compensated track, Return and Main routing. Once the transport history is
//! warm, current processors and retained bus tails read their delayed clocks
//! from the same upcoming block before its stamps enter the history ring.
//! Pre-roll and sources requiring frame routing use the scalar path.
use super::*;
use crate::compensation::{
    IncomingStampSummary, IncomingStamps, OriginWindow, TransportStamp, UniformStampRun,
};

mod block;
mod frame;
mod monitor;
use monitor::{mix_feed, muted_input};
mod sources;

pub(super) use block::{CompensatedBlockCall, CompensatedMainWindow, PipelinedBlocksCall};
pub(super) use frame::CompensatedFrameCall;
use sources::resident_return_track_taps;
pub(super) use sources::{
    BatchedSources, ResidentAlignContext, ResidentRoute, ResidentSourceWindow, add_main_track,
};

#[cfg(test)]
mod tests;
