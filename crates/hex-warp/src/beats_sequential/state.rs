//! Internal anchor and state-machine phase types for sequential Beats warp.
use super::bed::{BedState, Boundary};

#[derive(Clone, Copy, Debug)]
pub(super) struct Anchor {
    pub(super) source: f64,
    pub(super) output: u64,
    pub(super) before: u64,
    pub(super) after: u64,
    pub(super) attack: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PhysicalStreamState {
    pub(super) next_cycle: i128,
    pub(super) next_onset_local: u64,
    pub(super) emitted_first: bool,
    pub(super) emitted_last: bool,
    pub(super) last_emitted_source: i128,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ChosenStreamState {
    pub(super) next_cycle: i128,
    pub(super) next_item: usize,
    pub(super) emitted_first: bool,
    pub(super) emitted_last: bool,
    pub(super) last_output: u64,
    pub(super) last_source: f64,
}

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
        duration: u64,
        sounding: u64,
        gap: bool,
        onset: u64,
        baseline: [f64; 2],
        join: u64,
        release: u64,
        age: u64,
        native_prev: usize,
        native_next: usize,
        join_prev: usize,
        join_next: usize,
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
        previous_cut_attack: Option<i128>,
        previous_aligned: bool,
        previous_source_cut: Option<f64>,
        previous_gap: bool,
        bounds_prev: usize,
        bounds_next: usize,
        future_idx: usize,
        last_attack: Option<usize>,
    },
    FirstPass {
        group_index: usize,
        a: Boundary,
        b: Boundary,
        duration: u64,
        sounding: u64,
        native_end: u64,
        sustain: bool,
        align_end: bool,
        overlap_len: u64,
        blend_start: u64,
        join: u64,
        correction: [f64; 2],
        release: u64,
        safe_start: f64,
        safe_end: f64,
        age: u64,
        excluded_before: Option<f64>,
        bounds_prev: usize,
        bounds_next: usize,
        future_idx: usize,
        last_attack: Option<usize>,
    },
    SustainBed {
        group_index: usize,
        b: Boundary,
        align_end: bool,
        previous_cut_attack: Option<i128>,
        previous_source_cut: Option<f64>,
        bounds_prev: usize,
        bounds_next: usize,
        future_idx: usize,
        last_attack: Option<usize>,
        bed: BedState,
    },
    Silence {
        group_index: usize,
        b: Boundary,
        at: u64,
        previous_cut_attack: Option<i128>,
        previous_aligned: bool,
        previous_source_cut: Option<f64>,
        previous_gap: bool,
        bounds_prev: usize,
        bounds_next: usize,
        future_idx: usize,
        last_attack: Option<usize>,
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
