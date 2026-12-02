//! Public types, modes, and bounds for Arrangement seek preparation.

use hex_engine::{
    ArrangementPrerollError, MAX_ARRANGEMENT_PREROLL_FRAMES, PreparedRevision, playback::Playback,
};
use std::sync::Arc;

/// Maximum prefix replay a request may ask the engine to perform. Ordinary
/// interactive and section destinations replay no prefix and are not limited by it.
pub const MAX_SEEK_WORK_FRAMES: u64 = MAX_ARRANGEMENT_PREROLL_FRAMES;
/// Dedicated control-side preparation stack for the bounded runtime
/// constructor and preroll renderer. This reservation is independent of the
/// candidate's accounted runtime/scratch ceiling, defined by
/// [`hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES`].
pub const SEEK_WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

/// Candidate policy for Arrangement seek preparation. The default remains the
/// export-style linear owner; callers that will admit Session routes opt into
/// an interactive Session runtime explicitly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArrangementSeekMode {
    #[default]
    LinearArrangement,
    /// Replay bounded linear Arrangement history on control, retaining an
    /// interactive runtime. Enabled loops refuse; file-backed requests require
    /// their bounded page preparer to honor this exact policy.
    HistoryPreservingInteractive,
    Interactive,
    /// Fresh playing section loop. The region must be enabled, destination must
    /// equal its start, and start_playing must be true; malformed specs refuse.
    SectionLoop(hex_project::LoopRegion),
}

/// Transient click intent. The region's enabled bit selects a canonical loop
/// or continuous Arrangement playback. Both use the predecessor clock for launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SectionLaunch {
    pub region: hex_project::LoopRegion,
    pub quantization: hex_engine::LaunchQuantization,
}

impl SectionLaunch {
    pub fn mode(self) -> ArrangementSeekMode {
        if self.region.enabled() {
            ArrangementSeekMode::SectionLoop(self.region)
        } else {
            ArrangementSeekMode::Interactive
        }
    }

    pub fn matches_loop(self, current: Option<hex_project::LoopRegion>) -> bool {
        if self.region.enabled() {
            current == Some(self.region)
        } else {
            current.is_none_or(|region| !region.enabled())
        }
    }
}

/// Control-side identity and destination for one prepared seek candidate.
#[derive(Clone)]
pub struct ArrangementSeekSpec {
    /// Captured ordinary-start policy. Linear/history preparation requires On.
    pub note_chase: hex_engine::NoteChase,
    pub mode: ArrangementSeekMode,
    pub generation: u64,
    pub revision: u64,
    pub prepared_revision: Arc<PreparedRevision>,
    pub destination_frame: u64,
    pub work_budget_frames: u64,
    pub start_playing: bool,
}

/// One bounded result. The candidate retains the same prepared revision Arc.
pub struct ArrangementSeekResult {
    /// Exact requested policy, retained for acceptance and retirement.
    pub note_chase: hex_engine::NoteChase,
    pub request_id: u64,
    pub mode: ArrangementSeekMode,
    pub generation: u64,
    pub revision: u64,
    pub prepared_revision: Arc<PreparedRevision>,
    pub destination_frame: u64,
    pub work_budget_frames: u64,
    pub start_playing: bool,
    pub result: Result<Playback, ArrangementPrerollError>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArrangementSeekSubmitError {
    Closed,
    RequestIdsExhausted,
    RetirementPending,
}
