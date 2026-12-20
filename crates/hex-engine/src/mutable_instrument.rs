//! Bounded engine event ownership for prepared mutable note runtimes.
//!
//! The lattice owns each runtime's fixed voice state. This module owns the
//! source-owned authored/live projections of one native ID space. Authored
//! gates follow musical performance time; released shared occurrences and live
//! gates use an advancing DSP age while Pause freezes both transport clocks.
//! The existing pair owns synthesis and transactional history; input schedulers
//! retain their own ingress/capture acknowledgements, never another instrument.

pub(crate) mod authored_gate;
mod automation;
pub(crate) mod frozen_parameters;
mod live;
pub(crate) mod midi_processor;
pub(crate) mod output_trim;
#[cfg(test)]
mod retarget_deadline_tests;
#[cfg(test)]
mod steal_tests;
mod volume;
pub(crate) use frozen_parameters::FrozenTailContext;
pub(crate) use live::{ImportedLiveOccurrence, LiveInputId};
pub(crate) use render::{InstrumentBypassInput, SegmentHostInputs, TrackSegmentSpan};
pub(crate) use volume::{VolumeLookup, VolumeSlice};
mod budget;
mod render;
mod tail;
mod transition;
mod types;

#[cfg(test)]
pub(crate) use budget::validate_mutable_graph_budget;
use budget::{has_mutable_suppression, map_runtime_error, push_event};
pub(crate) use budget::{
    host_storage_upper_bound, validate_prepared_graph_budget,
    validate_prepared_graph_with_midi_processors,
};
#[cfg(test)]
pub(crate) use tail::PowerOffFade;
pub(crate) use tail::{DetachedSourceSends, MutableInstrumentTail};
use types::reconcile_occurrence_deadline;
pub(crate) use types::{
    ContributorFade, ContributorFadeIn, MutableInstrumentRuntimeError, MutableNoteOnset,
    MutableOccurrence, MutableOccurrenceKey, MutableOccurrenceSignature, MutableOnsetBuffer,
    ReleaseOrigin,
};

use crate::midi_compile::MAX_SIMULTANEOUS_VOICES_PER_TRACK;
use crate::midi_template::MidiOccurrenceSuppression;
#[cfg(test)]
use hex_lattice::PreparedMutableInstrumentRuntime;
use hex_lattice::{
    NativeInstrumentEvent, NativeInstrumentRuntimeError, NativeInstrumentRuntimeLimits,
    NativeInstrumentRuntimePair,
};
use hex_project::TrackId;
#[cfg(test)]
use hex_project::{BeatTime, ClipId, NoteId};

pub(crate) const MAX_MUTABLE_NOTE_EVENTS_PER_QUERY: usize = 256;
pub(crate) const MAX_MUTABLE_EVENTS_PER_QUERY: usize = MAX_MUTABLE_NOTE_EVENTS_PER_QUERY + 3;
pub(crate) const MAX_MUTABLE_SPANS_PER_QUERY: usize = 192;
pub(crate) const MAX_MUTABLE_EXPRESSION_EVENTS_PER_QUERY: usize = 64;

fn native_event_same_frame_key(
    event: NativeInstrumentEvent,
    same_frame_run: &[NativeInstrumentEvent],
    has_note_on: bool,
) -> (u8, u64) {
    match event {
        NativeInstrumentEvent::Expression { .. }
        | NativeInstrumentEvent::ControlChange { .. }
        | NativeInstrumentEvent::PitchBend { .. } => (0, 0),
        NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
            if has_note_on
                && same_frame_run.iter().any(|other| {
                    matches!(
                        *other,
                        NativeInstrumentEvent::NoteOn {
                            occurrence_id: on_id,
                            ..
                        } if on_id == occurrence_id
                    )
                })
            {
                (6, occurrence_id)
            } else {
                (1, occurrence_id)
            }
        }
        NativeInstrumentEvent::NoteOn { occurrence_id, .. } => (2, occurrence_id),
        NativeInstrumentEvent::NotePitchBend { occurrence_id, .. } => (3, occurrence_id.get()),
        NativeInstrumentEvent::NoteTimbre { occurrence_id, .. } => (4, occurrence_id.get()),
        NativeInstrumentEvent::NotePressure { occurrence_id, .. } => (5, occurrence_id.get()),
    }
}

/// Allocation-free stable insertion sort preserving arrival/wire order for
/// equal `(frame_offset, rank, occurrence_id)` (e.g., same-offset CCs), while
/// ensuring same-frame `NoteOff(id)` never inverts ahead of its paired `NoteOn(id)`.
pub(crate) fn stable_sort_native_events(events: &mut [NativeInstrumentEvent]) {
    if events.len() <= 1 {
        return;
    }
    // Phase 1: stable insertion sort by `frame_offset`.
    for i in 1..events.len() {
        let current = events[i];
        let offset = current.frame_offset();
        let mut j = i;
        while j > 0 && events[j - 1].frame_offset() > offset {
            events[j] = events[j - 1];
            j -= 1;
        }
        events[j] = current;
    }

    // Phase 2: stable insertion sort within each contiguous same-frame run.
    let mut start = 0_usize;
    while start < events.len() {
        let frame = events[start].frame_offset();
        let mut end = start + 1;
        while end < events.len() && events[end].frame_offset() == frame {
            end += 1;
        }
        if end - start > 1 {
            let slice = &mut events[start..end];
            let has_note_on = slice
                .iter()
                .any(|ev| matches!(ev, NativeInstrumentEvent::NoteOn { .. }));
            for i in 1..slice.len() {
                let current = slice[i];
                let key = native_event_same_frame_key(current, slice, has_note_on);
                let mut j = i;
                while j > 0 && native_event_same_frame_key(slice[j - 1], slice, has_note_on) > key {
                    slice[j] = slice[j - 1];
                    j -= 1;
                }
                slice[j] = current;
            }
        }
        start = end;
    }
}

/// Live voices and non-stealing instruments retain one record per voice.
pub(crate) const MAX_MUTABLE_OCCURRENCE_PROOFS: usize = MAX_SIMULTANEOUS_VOICES_PER_TRACK;

/// Stealing instruments can reuse a slot before an authored release's
/// conservative quiet deadline. Allow one extra bank of records without
/// increasing held polyphony, live input capacity or event throughput.
pub(crate) const MAX_AUTHORED_PROOFS: usize = 2 * MAX_MUTABLE_OCCURRENCE_PROOFS;

fn authored_proof_capacity(steals_releasing: bool) -> usize {
    if steals_releasing {
        MAX_AUTHORED_PROOFS
    } else {
        MAX_MUTABLE_OCCURRENCE_PROOFS
    }
}

/// Finite duration admission only: voice/query/storage/replay ceilings remain
/// independent and may refuse dense sources or long prerolls at this horizon.
// Vector's global time routing can slow its bounded 140-second companion
// envelope horizon fourfold. Include the fixed decimator drain at 8 kHz while
// retaining a finite admission/replay horizon and independent density caps.
const MAX_MUTABLE_TAIL_SECONDS: u64 = 600;

pub(crate) fn max_mutable_tail_frames(sample_rate: u32) -> Option<u64> {
    u64::from(sample_rate).checked_mul(MAX_MUTABLE_TAIL_SECONDS)
}
pub(crate) fn runtime_limits(
    sample_rate: u32,
) -> Result<NativeInstrumentRuntimeLimits, crate::Invalid> {
    Ok(NativeInstrumentRuntimeLimits {
        max_pair_bytes: MAX_STATEFUL_RUNTIME_PAIR_BYTES,
        max_events_per_block: MAX_MUTABLE_EVENTS_PER_QUERY,
        max_active_occurrences: MAX_SIMULTANEOUS_VOICES_PER_TRACK,
        max_tail_frames: max_mutable_tail_frames(sample_rate)
            .ok_or(crate::Invalid("mutable instrument tail budget overflow"))?,
    })
}
pub(crate) const MAX_MUTABLE_CHECKPOINTS: usize = 16;
pub(crate) const MAX_MUTABLE_CHECKPOINT_STORE_BYTES: usize = 256 * 1024;
/// Per-instrument committed/scratch storage limit. Effect limits are separate;
/// the combined graph/tail pool below charges all providers and owned buffers.
pub(crate) const MAX_STATEFUL_RUNTIME_PAIR_BYTES: usize = 2 * 1024 * 1024;
/// Complete declared DSP pair pool, including owned time-effect rings. Host
/// ledgers/checkpoints and the existing complete candidate cap remain independent.
pub(crate) const MAX_GRAPH_RUNTIME_PAIR_BYTES: usize =
    2 * hex_lattice::MAX_PROCESSOR_BANK_RUNTIME_BYTES;
/// Retarget proof storage is independent of effect runtime payload size.
pub(crate) const MAX_INSTRUMENT_RETARGET_PROOF_BYTES: usize = 4_096;

#[derive(Clone, Copy)]
pub(crate) struct InstrumentBypassState {
    committed_bypassed: bool,
    scratch_bypassed: bool,
    committed_initialized: bool,
    scratch_initialized: bool,
    committed_ramp: hex_lattice::BypassRamp,
    scratch_ramp: hex_lattice::BypassRamp,
}

impl InstrumentBypassState {
    pub(crate) const fn new() -> Self {
        Self {
            committed_bypassed: false,
            scratch_bypassed: false,
            committed_initialized: false,
            scratch_initialized: false,
            committed_ramp: hex_lattice::BypassRamp::INACTIVE,
            scratch_ramp: hex_lattice::BypassRamp::INACTIVE,
        }
    }

    pub(crate) fn begin_block(&mut self) {
        self.scratch_bypassed = self.committed_bypassed;
        self.scratch_initialized = self.committed_initialized;
        self.scratch_ramp = self.committed_ramp;
    }

    pub(crate) fn commit_block(&mut self) {
        self.committed_bypassed = self.scratch_bypassed;
        self.committed_initialized = self.scratch_initialized;
        self.committed_ramp = self.scratch_ramp;
    }

    pub(crate) fn rollback_block(&mut self) {
        self.scratch_bypassed = self.committed_bypassed;
        self.scratch_initialized = self.committed_initialized;
        self.scratch_ramp = self.committed_ramp;
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::new();
    }

    pub(crate) fn inherit_from(&mut self, previous: &Self) {
        self.committed_bypassed = previous.committed_bypassed;
        self.scratch_bypassed = previous.committed_bypassed;
        self.committed_initialized = previous.committed_initialized;
        self.scratch_initialized = previous.committed_initialized;
        self.committed_ramp = previous.committed_ramp;
        self.scratch_ramp = previous.committed_ramp;
    }

    pub(crate) fn is_active(&self) -> bool {
        self.committed_initialized || self.scratch_initialized
    }

    pub(crate) fn gain_at(&mut self, bypassed: bool, sample_rate: u32) -> f32 {
        if !self.scratch_initialized {
            self.scratch_bypassed = bypassed;
            self.scratch_initialized = true;
            self.scratch_ramp = hex_lattice::BypassRamp::INACTIVE;
            return if bypassed { 0.0 } else { 1.0 };
        }
        if bypassed != self.scratch_bypassed {
            self.scratch_ramp = hex_lattice::BypassRamp::inherited(
                self.scratch_ramp,
                self.scratch_bypassed,
                bypassed,
                sample_rate,
            );
            self.scratch_bypassed = bypassed;
        }
        if self.scratch_ramp.is_active() {
            self.scratch_ramp.next(bypassed)
        } else if bypassed {
            0.0
        } else {
            1.0
        }
    }
}

/// Per-track mutable pair and transactional occurrence ledger. Both ledger
/// buffers are reserved during control-side construction.
pub(crate) struct MutableInstrumentTrackRuntime {
    pair: NativeInstrumentRuntimePair,
    sample_rate: u32,
    frozen_parameters: frozen_parameters::FrozenParameters,
    modulation: Option<Box<hex_lattice::ModulationRuntime>>,
    midi_processors: Vec<midi_processor::MidiProcessorStage>,
    source_midi_processors: Vec<midi_processor::MidiProcessorStage>,
    output_trim: Option<output_trim::OutputTrim>,
    bypass_state: InstrumentBypassState,
    pub(crate) resources: Option<crate::native_device_resources::PreparedDeviceResourceLease>,
    pub(crate) expression_identity: Option<hex_project::DeviceId>,
    pub(crate) expression: Option<crate::live_expression::Snapshot>,
    primary: Vec<MutableOccurrence>,
    scratch: Vec<MutableOccurrence>,
    next_id: u64,
    next_id_scratch: u64,
    retained_at_latency_cut: Option<u64>,
    live: Option<Box<live::LiveLedger>>,
}
