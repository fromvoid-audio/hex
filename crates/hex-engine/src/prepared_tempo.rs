//! Immutable, graph-owned access to the canonical project tempo conversion.
//!
//! Preparation and map construction belong on a control thread. Conversion
//! methods borrow this value, do not clone shared ownership, and delegate all
//! rounding and inverse boundary selection to `hex-project::TempoMap`. A future
//! callback may borrow a map only at bounded event/block boundaries. The graph
//! containing this owned map must be retired away from the callback so its
//! backing point and prefix vectors are never freed there.
use hex_project::{BeatTime, LoopRegion, MAX_TEMPO_POINTS, TempoMap};

mod borrowed;
mod breaks;
mod capture;
mod map;
mod periodic;
mod persistent;
mod session_view;
#[cfg(test)]
mod tests;

pub(crate) use borrowed::CanonicalMidiTiming;
pub(crate) use breaks::{MidiTempoBreaks, TempoBreaks};
pub use capture::CaptureTempo;
pub use map::PreparedTempoMap;
pub(crate) use periodic::{PeriodicSessionTempoView, PreparedPeriodicSessionTempo};
pub use session_view::SessionClockAnchor;
pub(crate) use session_view::{AnchoredSessionTempoView, SessionBaseTimingView, SessionTimingView};

/// Maximum canonical tempo segments admitted into a prepared graph.
pub const MAX_PREPARED_TEMPO_POINTS: usize = 1_024;

/// A checked preparation or conversion failure with no owned error text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreparedTempoError {
    SampleRateMismatch { expected: u32, actual: u32 },
    PointCountOutOfRange { points: usize },
    BeatToFrame(&'static str),
    FrameToBeat(&'static str),
    BeatLowerBound(&'static str),
    InvalidLoop(&'static str),
}

impl std::fmt::Display for PreparedTempoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SampleRateMismatch { expected, actual } => {
                write!(
                    f,
                    "tempo map rate {actual} hz does not match expected {expected} hz"
                )
            }
            Self::PointCountOutOfRange { points } => {
                write!(
                    f,
                    "prepared tempo map has {points} points; expected 1..=1024"
                )
            }
            Self::BeatToFrame(message)
            | Self::FrameToBeat(message)
            | Self::BeatLowerBound(message) => f.write_str(message),
            Self::InvalidLoop(message) => f.write_str(message),
        }
    }
}

/// Small event-boundary timing contract shared by canonical and periodic maps.
/// Beat conversion is for block/event boundaries. The optional local-tempo
/// query also serves native effects at sample offsets through a bounded map lookup.
pub trait MidiTiming {
    /// Optional exact local tempo, excluding any constant beat-origin shift.
    fn tempo_micro_bpm_at_frame(&self, _frame: u64) -> Option<u32> {
        None
    }
    fn sample_rate(&self) -> u32;
    fn max_micro_bpm(&self) -> u64;
    fn beat_to_frame(&self, beat: BeatTime) -> Result<u64, PreparedTempoError>;
    fn frame_to_beat(&self, frame: u64) -> Result<BeatTime, PreparedTempoError>;
    fn beat_lower_bound_for_frame(&self, frame: u64) -> Result<u128, PreparedTempoError>;
}

impl std::error::Error for PreparedTempoError {}
