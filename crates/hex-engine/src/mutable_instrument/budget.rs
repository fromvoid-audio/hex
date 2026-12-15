//! Storage upper-bound accounting, prepared graph budget validation, and
//! bounded event/suppression helpers for mutable instrument graphs.

use super::{
    MAX_GRAPH_RUNTIME_PAIR_BYTES, MAX_INSTRUMENT_RETARGET_PROOF_BYTES,
    MAX_MUTABLE_EVENTS_PER_QUERY, MAX_MUTABLE_NOTE_EVENTS_PER_QUERY, MutableInstrumentRuntimeError,
    MutableInstrumentTail, MutableInstrumentTrackRuntime, MutableOccurrence,
    MutableOccurrenceSignature, MutableOnsetBuffer, frozen_parameters, live,
};
use crate::midi_compile::MAX_SIMULTANEOUS_VOICES_PER_TRACK;
use crate::midi_template::MidiOccurrenceSuppression;
use hex_lattice::{NativeInstrumentEvent, NativeInstrumentRuntimeError};

/// Maximum fixed host-side storage attributable to mutable instrument
/// ownership for a graph with `track_count` routes, including the complete
/// tail bank and two ledgers per active or retained owner. Runtime pair
/// payloads are separately checked against the lattice DSP budget.
pub(crate) fn host_storage_upper_bound(track_count: usize) -> Option<usize> {
    if track_count > hex_project::MAX_TRACKS {
        return None;
    }
    let runtime_slots =
        track_count.checked_mul(std::mem::size_of::<Option<MutableInstrumentTrackRuntime>>())?;
    let active_ledger_entries = track_count
        .checked_mul(2)?
        .checked_mul(MAX_SIMULTANEOUS_VOICES_PER_TRACK)?
        .checked_mul(std::mem::size_of::<MutableOccurrence>())?;
    let tail_slots = hex_lattice::MAX_STATEFUL_PROCESSORS;
    let tail_owner_slots =
        tail_slots.checked_mul(std::mem::size_of::<Option<MutableInstrumentTail>>())?;
    let tail_ledger_entries = tail_slots
        .checked_mul(2)?
        .checked_mul(MAX_SIMULTANEOUS_VOICES_PER_TRACK)?
        .checked_mul(std::mem::size_of::<MutableOccurrence>())?;
    let events =
        MAX_MUTABLE_EVENTS_PER_QUERY.checked_mul(std::mem::size_of::<NativeInstrumentEvent>())?;
    let vector_headers = std::mem::size_of::<Vec<Option<MutableInstrumentTrackRuntime>>>()
        .checked_add(std::mem::size_of::<Vec<NativeInstrumentEvent>>())?
        .checked_add(std::mem::size_of::<Vec<Option<MutableInstrumentTail>>>())?;
    runtime_slots
        .checked_add(active_ledger_entries)?
        .checked_add(tail_owner_slots)?
        .checked_add(tail_ledger_entries)?
        .checked_add(track_count.checked_add(tail_slots)?.checked_mul(
            frozen_parameters::FrozenParameters::quote(
                hex_lattice_contract::MAX_PARAMETERS_PER_DEVICE,
            )?,
        )?)?
        .checked_add(std::mem::size_of::<MutableOnsetBuffer>())?
        .checked_add(events)?
        .checked_add(vector_headers)?
        .checked_add(
            track_count
                .checked_add(tail_slots)?
                .checked_mul(std::mem::size_of::<live::LiveLedger>())?,
        )
}

pub(super) fn push_event(
    events: &mut Vec<NativeInstrumentEvent>,
    event: NativeInstrumentEvent,
    has_expression_prefix: bool,
) -> Result<(), MutableInstrumentRuntimeError> {
    let limit = MAX_MUTABLE_NOTE_EVENTS_PER_QUERY
        .saturating_add(if has_expression_prefix { 3 } else { 0 })
        .min(events.capacity());
    if events.len() >= limit {
        return Err(MutableInstrumentRuntimeError::EventCapacity);
    }
    events.push(event);
    Ok(())
}

pub(super) fn push_expression_prefix(
    events: &mut Vec<NativeInstrumentEvent>,
    expression: crate::live_expression::Snapshot,
) -> Result<(), MutableInstrumentRuntimeError> {
    let prefix = expression.events();
    if events.capacity().saturating_sub(events.len()) < prefix.len() {
        return Err(MutableInstrumentRuntimeError::EventCapacity);
    }
    events.extend(prefix);
    Ok(())
}

pub(super) fn map_runtime_error(
    error: NativeInstrumentRuntimeError,
) -> MutableInstrumentRuntimeError {
    match error {
        NativeInstrumentRuntimeError::RuntimeBudgetExceeded => {
            MutableInstrumentRuntimeError::Budget
        }
        _ => MutableInstrumentRuntimeError::Runtime(error),
    }
}

pub(super) fn has_mutable_suppression(
    suppressions: &[MidiOccurrenceSuppression],
    signature: MutableOccurrenceSignature,
    onset_frame: u64,
) -> bool {
    let key = signature.key();
    let target = (key.track, key.clip, key.note, key.iteration, key.loop_pass);
    let start = suppressions.partition_point(|entry| {
        (
            entry.track,
            entry.clip,
            entry.note,
            entry.iteration,
            entry.loop_pass,
        ) < target
    });
    let end = start
        + suppressions[start..].partition_point(|entry| {
            (
                entry.track,
                entry.clip,
                entry.note,
                entry.iteration,
                entry.loop_pass,
            ) == target
        });
    suppressions[start..end]
        .binary_search_by_key(&Some(signature), |entry| entry.mutable_signature())
        .ok()
        .and_then(|offset| suppressions.get(start + offset))
        .is_some_and(|entry| entry.until_frame > onset_frame)
}

/// Checked complete active-pair budget. The already-prepared effect graph
/// admits at most 256 stateful instances. Effects retain their separate 256 KiB
/// per-twin bound; variable-size instruments consume the same aggregate pool.
pub(crate) fn validate_mutable_graph_budget(
    existing_count: usize,
    existing_bytes: usize,
    pair_count: usize,
    pair_bytes: usize,
) -> Result<(), MutableInstrumentRuntimeError> {
    let total_count = existing_count
        .checked_add(pair_count)
        .ok_or(MutableInstrumentRuntimeError::Budget)?;
    let total_bytes = existing_bytes
        .checked_add(pair_bytes)
        .ok_or(MutableInstrumentRuntimeError::Budget)?;
    if total_count > hex_lattice::MAX_STATEFUL_PROCESSORS
        || total_bytes > MAX_GRAPH_RUNTIME_PAIR_BYTES
    {
        return Err(MutableInstrumentRuntimeError::Budget);
    }
    Ok(())
}

/// Validate one prepared graph's combined stateful effects and mutable
/// instruments before the candidate can be published or history committed.
pub(crate) fn validate_prepared_graph_budget(
    arrangement: &crate::Project,
    session: &crate::PreparedSessionInventory,
) -> Result<(), MutableInstrumentRuntimeError> {
    let mut midi_count = 0_usize;
    let mut midi_bytes = 0_usize;
    for track in arrangement.tracks() {
        let Some(track_id) = track.canonical_track_id() else {
            return Err(MutableInstrumentRuntimeError::Budget);
        };
        if let Some((_, _, _, modulation, prepared)) = session.mutable_midi_processor(track_id) {
            midi_count = midi_count
                .checked_add(1)
                .ok_or(MutableInstrumentRuntimeError::Budget)?;
            midi_bytes = midi_bytes
                .checked_add(
                    prepared
                        .declared_twin_bytes()
                        .checked_mul(2)
                        .ok_or(MutableInstrumentRuntimeError::Budget)?,
                )
                .ok_or(MutableInstrumentRuntimeError::Budget)?;
            if let Some(modulation) = modulation {
                midi_bytes = midi_bytes
                    .checked_add(
                        modulation
                            .quoted_runtime_heap_bytes()
                            .ok_or(MutableInstrumentRuntimeError::Budget)?,
                    )
                    .and_then(|bytes| {
                        bytes.checked_add(std::mem::size_of::<hex_lattice::ModulationRuntime>())
                    })
                    .ok_or(MutableInstrumentRuntimeError::Budget)?;
            }
        }
        for (_, _, _, modulation, prepared) in session.mutable_source_midi_processors(track_id) {
            midi_count = midi_count
                .checked_add(1)
                .ok_or(MutableInstrumentRuntimeError::Budget)?;
            midi_bytes = midi_bytes
                .checked_add(
                    prepared
                        .declared_twin_bytes()
                        .checked_mul(2)
                        .ok_or(MutableInstrumentRuntimeError::Budget)?,
                )
                .ok_or(MutableInstrumentRuntimeError::Budget)?;
            if let Some(modulation) = modulation {
                midi_bytes = midi_bytes
                    .checked_add(
                        modulation
                            .quoted_runtime_heap_bytes()
                            .ok_or(MutableInstrumentRuntimeError::Budget)?,
                    )
                    .and_then(|bytes| {
                        bytes.checked_add(std::mem::size_of::<hex_lattice::ModulationRuntime>())
                    })
                    .ok_or(MutableInstrumentRuntimeError::Budget)?;
            }
        }
    }
    validate_prepared_graph_with_midi_processors(arrangement, session, midi_count, midi_bytes)
}

pub(crate) fn validate_prepared_graph_with_midi_processors(
    arrangement: &crate::Project,
    session: &crate::PreparedSessionInventory,
    midi_count: usize,
    midi_pair_bytes: usize,
) -> Result<(), MutableInstrumentRuntimeError> {
    let max_retarget_bytes = hex_project::MAX_TRACKS
        .checked_mul(MAX_INSTRUMENT_RETARGET_PROOF_BYTES)
        .ok_or(MutableInstrumentRuntimeError::Budget)?;
    if session.mutable_history_retarget_storage_bytes() > max_retarget_bytes {
        return Err(MutableInstrumentRuntimeError::Budget);
    }
    let mut effect_count = 0_usize;
    let mut effect_bytes = 0_usize;
    for track in arrangement.tracks() {
        effect_count = effect_count
            .checked_add(track.stateful_device_count())
            .ok_or(MutableInstrumentRuntimeError::Budget)?;
        effect_bytes = effect_bytes
            .checked_add(
                track
                    .stateful_device_declared_bytes()
                    .ok_or(MutableInstrumentRuntimeError::Budget)?,
            )
            .ok_or(MutableInstrumentRuntimeError::Budget)?;
    }
    for device in arrangement
        .return_buses()
        .iter()
        .flat_map(|bus| bus.device_chain.iter())
        .chain(arrangement.main_device_chain.iter())
    {
        let Some(definition) = &device.definition else {
            continue;
        };
        effect_count = effect_count
            .checked_add(1)
            .ok_or(MutableInstrumentRuntimeError::Budget)?;
        effect_bytes = effect_bytes
            .checked_add(
                definition
                    .declared_pair_bytes()
                    .ok_or(MutableInstrumentRuntimeError::Budget)?,
            )
            .ok_or(MutableInstrumentRuntimeError::Budget)?;
    }

    let mut mutable_count = midi_count;
    let mut mutable_bytes = midi_pair_bytes;
    for track in arrangement.tracks() {
        let Some(track_id) = track.canonical_track_id() else {
            return Err(MutableInstrumentRuntimeError::Budget);
        };
        if let Some(factory) = session.mutable_instrument_factory(track_id) {
            mutable_count = mutable_count
                .checked_add(1)
                .ok_or(MutableInstrumentRuntimeError::Budget)?;
            mutable_bytes = mutable_bytes
                .checked_add(
                    factory
                        .declared_twin_bytes()
                        .checked_mul(2)
                        .ok_or(MutableInstrumentRuntimeError::Budget)?,
                )
                .ok_or(MutableInstrumentRuntimeError::Budget)?;
            if let Some(modulation) = session.instrument_modulation(track_id) {
                mutable_bytes = mutable_bytes
                    .checked_add(
                        modulation
                            .quoted_runtime_heap_bytes()
                            .ok_or(MutableInstrumentRuntimeError::Budget)?,
                    )
                    .and_then(|bytes| {
                        bytes.checked_add(std::mem::size_of::<hex_lattice::ModulationRuntime>())
                    })
                    .ok_or(MutableInstrumentRuntimeError::Budget)?;
            }
        }
    }

    validate_mutable_graph_budget(effect_count, effect_bytes, mutable_count, mutable_bytes)
}

#[cfg(test)]
mod live_expression_capacity_tests {
    use super::*;

    #[test]
    fn controllers_supplement_all_256_note_events_including_note_offs() {
        let mut events = Vec::with_capacity(MAX_MUTABLE_EVENTS_PER_QUERY);
        push_expression_prefix(&mut events, crate::live_expression::Snapshot::default()).unwrap();
        let capacity = events.capacity();
        for id in 1..=MAX_MUTABLE_NOTE_EVENTS_PER_QUERY {
            push_event(
                &mut events,
                NativeInstrumentEvent::NoteOff {
                    frame_offset: 0,
                    occurrence_id: id as u64,
                },
                true,
            )
            .unwrap();
        }
        assert_eq!(events.len(), 259);
        assert_eq!(events.capacity(), capacity);
        assert_eq!(
            push_event(
                &mut events,
                NativeInstrumentEvent::NoteOff {
                    frame_offset: 0,
                    occurrence_id: 257,
                },
                true,
            ),
            Err(MutableInstrumentRuntimeError::EventCapacity)
        );
        assert_eq!(events.capacity(), capacity);
        assert!(matches!(
            events.last(),
            Some(NativeInstrumentEvent::NoteOff {
                occurrence_id: 256,
                ..
            })
        ));
    }

    #[test]
    fn expression_prefix_and_live_expression_never_reallocate_event_buffer() {
        let mut events = Vec::with_capacity(MAX_MUTABLE_EVENTS_PER_QUERY);
        let capacity = events.capacity();
        push_expression_prefix(&mut events, crate::live_expression::Snapshot::default()).unwrap();
        // A live channel-pressure Expression event followed by 255 notes fills 259 slots exactly.
        push_event(
            &mut events,
            crate::live_expression::Snapshot::default().events()[0],
            true,
        )
        .unwrap();
        for id in 1..=255 {
            push_event(
                &mut events,
                NativeInstrumentEvent::NoteOff {
                    frame_offset: 0,
                    occurrence_id: id,
                },
                true,
            )
            .unwrap();
        }
        assert_eq!(events.len(), MAX_MUTABLE_EVENTS_PER_QUERY);
        assert_eq!(events.capacity(), capacity);
        assert_eq!(
            push_event(
                &mut events,
                NativeInstrumentEvent::NoteOff {
                    frame_offset: 0,
                    occurrence_id: 256,
                },
                true,
            ),
            Err(MutableInstrumentRuntimeError::EventCapacity)
        );
        assert_eq!(events.capacity(), capacity);
    }

    #[test]
    fn operator_feedback_64_voice_aggregate_budget_enforces_unchanged_pool_ceilings() {
        const PAIR_BYTES: usize = 24_272;
        assert_eq!(
            validate_mutable_graph_budget(0, 0, 25, 25 * PAIR_BYTES),
            Ok(())
        );
        // Independent effect/Return capacity remains intact alongside 25x64 tracks.
        assert_eq!(
            validate_mutable_graph_budget(32, 32 * 8_192, 25, 25 * PAIR_BYTES),
            Ok(())
        );
        // 100x64 feedback pairs (2.31 MiB) fit unchanged 128 MiB / 256-processor ceilings.
        assert_eq!(
            validate_mutable_graph_budget(0, 0, 100, 100 * PAIR_BYTES),
            Ok(())
        );
        // Exceeding MAX_STATEFUL_PROCESSORS (256) or MAX_GRAPH_RUNTIME_PAIR_BYTES refuses.
        assert_eq!(
            validate_mutable_graph_budget(hex_lattice::MAX_STATEFUL_PROCESSORS, 0, 1, PAIR_BYTES,),
            Err(MutableInstrumentRuntimeError::Budget)
        );
        assert_eq!(
            validate_mutable_graph_budget(
                0,
                MAX_GRAPH_RUNTIME_PAIR_BYTES - PAIR_BYTES + 1,
                1,
                PAIR_BYTES,
            ),
            Err(MutableInstrumentRuntimeError::Budget)
        );
    }
}
