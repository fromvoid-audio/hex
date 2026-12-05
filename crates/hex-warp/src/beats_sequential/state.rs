//! Internal state-machine phase types for sequential Beats warp.
use crate::beats::{
    Boundary,
    groups::{GroupCursor, GroupHistory, GroupPlan},
    plan::ChosenStream,
    stop::{AttackBounds, StopSegmentPlan},
    synthesis::BedState,
};

#[derive(Clone, Copy, Debug)]
pub(super) struct PhysicalStreamState {
    pub(super) next_cycle: i128,
    pub(super) next_onset_local: u64,
    pub(super) emitted_first: bool,
    pub(super) emitted_last: bool,
    pub(super) last_emitted_source: i128,
}

pub(super) type ChosenStreamState = ChosenStream;

#[derive(Clone, Copy, Debug)]
pub(super) enum PhysicalPhase {
    NeedFirst,
    NeedNextAttack {
        prev_idx: usize,
        curr_idx: usize,
        output_cursor: u64,
        source_cursor: f64,
    },
    Bed {
        prev_idx: usize,
        curr_idx: usize,
        next_idx: usize,
        bed: BedState,
    },
    AttackGuard {
        prev_idx: usize,
        curr_idx: usize,
        next_idx: usize,
        frame: u64,
        end: u64,
    },
    FinalBed {
        bed: BedState,
    },
    Done,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum StopPhase {
    NeedSegment {
        seg_index: usize,
        previous_gap: bool,
        prev_seg_source: f64,
    },
    Sounding {
        seg_index: usize,
        a: Boundary,
        b: Boundary,
        plan: StopSegmentPlan,
        age: u64,
        native_bounds: AttackBounds,
        join_bounds: AttackBounds,
    },
    Silence {
        seg_index: usize,
        a: Boundary,
        b: Boundary,
        at: u64,
        gap: bool,
    },
    Done,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum ChosenPhase {
    NeedGroup {
        group_index: usize,
        history: GroupHistory,
        cursor: GroupCursor,
    },
    FirstPass {
        group_index: usize,
        a: Boundary,
        b: Boundary,
        plan: GroupPlan,
        age: u64,
        prior_history: GroupHistory,
        cursor: GroupCursor,
    },
    SustainBed {
        group_index: usize,
        history: GroupHistory,
        cursor: GroupCursor,
        bed: BedState,
    },
    Silence {
        group_index: usize,
        b: Boundary,
        at: u64,
        history: GroupHistory,
        cursor: GroupCursor,
    },
    Done,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum EnginePhase {
    UnityCopy { cursor: u64 },
    UnityDecay { cursor: u64, seg_index: usize },
    Physical(PhysicalPhase),
    Stop(StopPhase),
    Chosen(ChosenPhase),
}
