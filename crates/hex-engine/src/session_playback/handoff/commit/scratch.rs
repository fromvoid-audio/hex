//! Control-side preallocated scratch storage for live `SessionPlayback` handoff
//! planning and commit.
//!
//! macOS CoreAudio's IOThread runs on a 512 KB stack. Keeping the large
//! per-track/tail-slot handoff plans and `MainPassDelay` scratch in a single
//! control-side `Box<HandoffScratch>` avoids multi-hundred-kilobyte by-value
//! stack frames during callback publication while preserving zero callback
//! allocations and control-only retirement.
use super::super::*;
use super::chain_and_tail_plan::{
    MutableChasePlan, RouteAndSuppressionPlan, TailBudgetPlan, TimingAndContinuityPlan,
};

pub(in crate::session_playback) struct HandoffScratch {
    /// Leave every detached or newly detached track tail with the predecessor.
    pub(super) cut_tails: bool,
    pub(super) foreign_handoff: foreign_arrangement::Handoff,
    pub(super) main_pass_delay: Option<hex_lattice::MainPassDelay>,
    pub(super) timing: TimingAndContinuityPlan,
    pub(super) chase: MutableChasePlan,
    pub(super) routes: RouteAndSuppressionPlan,
    pub(super) drop_analytic_suppressions: [bool; MAX_TRACKS],
    pub(super) tails: TailBudgetPlan,
    pub(super) retained: [Option<TrackId>; MAX_TRACKS],
    pub(super) retained_live: [Option<TrackId>; MAX_TRACKS],
}

impl HandoffScratch {
    pub(in crate::session_playback) fn new_boxed() -> Box<Self> {
        Box::new(Self {
            cut_tails: false,
            foreign_handoff: foreign_arrangement::Handoff::empty(),
            main_pass_delay: None,
            timing: TimingAndContinuityPlan::empty(),
            chase: MutableChasePlan::empty(),
            routes: RouteAndSuppressionPlan::empty(),
            drop_analytic_suppressions: [false; MAX_TRACKS],
            tails: TailBudgetPlan::empty(),
            retained: [None; MAX_TRACKS],
            retained_live: [None; MAX_TRACKS],
        })
    }
}
