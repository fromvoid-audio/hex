//! Allocation-free placement of one retained processing cycle.
use super::*;
#[path = "view_content.rs"]
mod content_projection;
#[path = "view_directed_fade.rs"]
mod directed_fade;
pub use directed_fade::DirectedFadeClock;
#[path = "view_directed_start.rs"]
mod directed_start;
#[path = "view_ranges.rs"]
mod ranges;
#[path = "view_repeat.rs"]
mod repeat_spans;

mod cycles;
#[cfg(test)]
mod independent_repeat_period_tests;
mod leading_silence;
mod projection;
mod resize;

pub use cycles::ProjectedAudioCycles;
use cycles::{CycleClock, ElapsedFrameClock};
pub(crate) use resize::resize_view;
pub(super) use resize::trim_placement;
pub use resize::{
    AudioViewResize, AudioViewResizeOperation, preview_audio_view_resize, preview_view_resize,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioViewMode {
    Once,
    Repeat,
    /// Finite musical read preceded by this many ticks in its placement clock.
    /// The outer length includes the silence. The source crop and cycle phase
    /// still describe the first readable frame.
    OnceWithLead(u64),
}

impl AudioViewMode {
    pub const fn leading_ticks(self) -> u64 {
        match self {
            Self::OnceWithLead(ticks) => ticks,
            Self::Once | Self::Repeat => 0,
        }
    }
}

/// Copy-only placement; processing metadata and media remain in one domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioViewPlacement {
    pub mode: AudioViewMode,
    pub outer_length: AudioDomainClock,
    pub cycle_phase: u64,
}

/// One visible occurrence's full processing-root projection and retained crop.
/// Root offsets are relative to `root_frame_origin`; destinations are absolute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioViewOccurrence {
    /// Half-open interval in the retained outer clip clock.
    pub elapsed_start: u64,
    pub elapsed_end: u64,
    /// Signed raw BeatTime units for a beat domain, project frames otherwise.
    pub root_origin: i128,
    /// Signed project-frame projection of that root origin.
    pub root_frame_origin: i128,
    pub root_frame_length: u64,
    pub root_start: u64,
    pub root_end: u64,
    pub destination_start: u64,
    pub destination_end: u64,
}

/// Validated metadata projection. Indexing performs constant work, allocates
/// nothing and never prepares DSP. Consumers must admit aggregate work before
/// iterating the occurrence count. A final partial musical repeat whose two
/// boundaries round to the same outer end frame contributes no occurrence.
/// A partial first cycle with no output frames is also skipped, preserving its
/// authored cursor so later tempo edits remain defined. Full cycles and all other
/// invalid/empty projections retain their existing validation.
#[derive(Clone, Copy)]
pub struct AudioViewProjection<'a> {
    clip: &'a Clip,
    tempo: &'a TempoMap,
    beat_clock: bool,
    domain_length: u64,
    start: i128,
    first_read: i128,
    end: i128,
    view_start: u64,
    lead_in: u64,
    cycle: u64,
    audible: u64,
    phase: u64,
    count: u64,
    first_index: u64,
    outer_frames: (u64, u64),
    first_boundary: i128,
    displacement: i128,
    placed_frames: (u64, u64),
    content: Option<(crate::ContentWindow, i128, i128)>,
}
