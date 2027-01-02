//! Bounded control-side compilation of MIDI edges and prepared note spans.
//!
//! Count stored runs before allocating banks. Convert absolute on/off beats
//! independently through canonical timing, refuse zero-frame gates and sort equal-frame note-offs
//! before note-ons with stable authored identity ordering. Prepared event edges alone produce no
//! audio. Rendering borrows admitted fixed span/query storage; no per-sample beat conversion,
//! voice preparation or note bank allocation belongs on callback. Named occurrence/edge/runtime
//! limits here and in mutable_instrument are independent bounds, not physical device-deadline
//! evidence.
use crate::Invalid;
use hex_lattice::PreparedNativeInstrument;
use hex_project::{BeatTime, ClipId, MidiClip, MidiNote, NoteId, Project, Track, TrackId};
use std::sync::Arc;

mod density;
mod expression;
use expression::compile_track_expression_events;
pub(crate) use expression::{ExpressionRun, expression_count, expression_window};
mod envelope;
mod runs;
pub(crate) use density::InteractiveOnsetFloor;
#[cfg(test)]
use density::{DensitySpan, validate_onset_density};
use density::{build_interval_tree, validate_density};
pub(crate) use envelope::envelope;
pub(crate) use runs::stored_count;

/// A flat query emits one attack and one release per occurrence.
pub fn midi_event_capacity() -> usize {
    2 * hex_project::midi_note_capacity()
}

/// Device-specific limits copied from the prepared mutable factory before
/// Arrangement span compilation. The copy keeps admission independent of
/// runtime construction and avoids preparing the factory twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MutableInstrumentLimits {
    pub(crate) max_events_per_query: usize,
    pub(crate) max_active_occurrences: usize,
    pub(crate) max_release_tail_frames: u64,
    /// Both immutable host declarations are required for exact per-note volume.
    pub(crate) supports_clip_volume: bool,
    /// The callback can confirm which releases have retired before staging new onsets.
    pub(crate) supports_active_occurrence_ids: bool,
    /// The factory's `steals_releasing_voices` declaration: its voice slots
    /// bound held density only, while releases still bound the proof ledger.
    pub(crate) steals_releasing_voices: bool,
}

impl MutableInstrumentLimits {
    /// Match the callback's pressure path and transport-loop admission. Before
    /// staging a query the runtime can discard only confirmed retired releases.
    /// Reserve every active ID, every held gate (even if silent), and all edges
    /// in this query without relying on any overlap between those sets.
    pub(crate) fn can_reclaim_releases(self, held: usize, edges: usize) -> bool {
        self.steals_releasing_voices
            && self.supports_active_occurrence_ids
            && self
                .max_active_occurrences
                .saturating_add(held)
                .saturating_add(edges)
                <= crate::mutable_instrument::MAX_AUTHORED_PROOFS
    }

    pub(crate) fn from_factory(
        factory: &dyn hex_lattice::PreparedMutableInstrumentRuntime,
    ) -> Result<Self, Invalid> {
        let max_events_per_query = factory.max_events_per_block();
        let max_active_occurrences = factory.max_active_occurrences();
        if max_events_per_query == 0
            || max_events_per_query > crate::mutable_instrument::MAX_MUTABLE_EVENTS_PER_QUERY
            || max_active_occurrences == 0
            || max_active_occurrences > MAX_SIMULTANEOUS_VOICES_PER_TRACK
        {
            return Err(Invalid(
                "mutable instrument capacity declaration is unsupported",
            ));
        }
        let supports_active_occurrence_ids = factory.supports_active_occurrence_ids();
        Ok(Self {
            max_events_per_query,
            max_active_occurrences,
            max_release_tail_frames: factory.max_release_tail_frames(),
            supports_active_occurrence_ids,
            supports_clip_volume: factory.supports_occurrence_gain()
                && supports_active_occurrence_ids,
            steals_releasing_voices: factory.steals_releasing_voices(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MidiEventKind {
    NoteOff,
    NoteOn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledMidiEvent {
    pub frame: u64,
    pub kind: MidiEventKind,
    pub track: TrackId,
    pub clip: ClipId,
    pub note: NoteId,
    /// Zero for the initial source pass, then one per loop repetition.
    pub iteration: u64,
    pub pitch: u8,
    pub channel: u8,
    pub velocity: u8,
    /// The projected occurrence begins inside its authored gate. Both paired
    /// edges carry the same transient provenance; scheduling is unchanged.
    pub starts_inside_gate: bool,
}

/// Resolve all note boundaries through the project's tempo map. This allocates
/// on the control side and does not schedule MIDI in the audio callback.
pub fn midi_events(project: &Project) -> Result<Vec<CompiledMidiEvent>, Invalid> {
    let occurrence_count = count_project_occurrences(project, true)?;
    let edge_count = occurrence_count
        .checked_mul(2)
        .ok_or(Invalid("midi event count overflow"))?;
    if edge_count > midi_event_capacity() {
        return Err(Invalid("midi event edge limit reached"));
    }
    let mut ordered = Vec::new();
    ordered
        .try_reserve_exact(edge_count)
        .map_err(|_| Invalid("could not reserve midi event storage"))?;
    for (track_index, track) in project.tracks().iter().enumerate() {
        for clip in track.midi_clips().iter().filter(|clip| clip.active()) {
            append_clip(project, track_index, track.id(), clip, &mut ordered)?;
        }
    }
    ordered.sort_by_key(|(track_index, event)| {
        (
            event.frame,
            if event.kind == MidiEventKind::NoteOff {
                0_u8
            } else {
                1
            },
            *track_index,
            event.clip.value(),
            event.note.value(),
            event.iteration,
        )
    });
    let mut result = Vec::new();
    result
        .try_reserve_exact(edge_count)
        .map_err(|_| Invalid("could not reserve midi event storage"))?;
    result.extend(ordered.into_iter().map(|(_, event)| event));
    Ok(result)
}

/// A flat edge query charges each output pair. Arrangement charges only retained runs.
fn count_project_occurrences(project: &Project, flat: bool) -> Result<usize, Invalid> {
    let mut total = 0_usize;
    for clip in project
        .tracks()
        .iter()
        .flat_map(Track::midi_clips)
        .filter(|clip| clip.active())
    {
        let source = clip.source_playback().map_err(|error| Invalid(error.0))?;
        for note in clip
            .source()
            .playback_notes()
            .map_err(|e| crate::Invalid(e.0))?
            .iter()
            .filter(|note| note.active())
        {
            let count = if flat {
                let count = source
                    .note_occurrences(note.start(), note.duration())
                    .map_err(|error| Invalid(error.0))?
                    .count();
                usize::try_from(count)
                    .map_err(|_| Invalid("compiled midi occurrence count overflow"))?
            } else {
                stored_count(project.tempo_map(), clip, note)?
            };
            total = total
                .checked_add(count)
                .ok_or(Invalid("compiled midi occurrence count overflow"))?;
            if total > hex_project::midi_note_capacity() {
                return Err(Invalid("compiled midi occurrence limit reached"));
            }
        }
    }
    Ok(total)
}

/// Admit authored and routed occurrences before full or incremental Arrangement preparation
/// allocates clip spans or previews. Each destination consumes its source's occurrences.
pub(crate) fn validate_arrangement_occurrences(project: &Project) -> Result<(), Invalid> {
    count_project_occurrences(project, false)?;
    if project.midi_routes().is_empty() {
        return Ok(());
    }
    // Fanout is real work: bound stored destination runs before note-bank allocation.
    let mut routed_occurrences = 0usize;
    for track in project.tracks() {
        let root = project.midi_source_track(track.id());
        let source = project
            .track(root)
            .ok_or(Invalid("midi source root is missing"))?;
        for clip in source.midi_clips().iter().filter(|clip| clip.active()) {
            for note in clip
                .source()
                .playback_notes()
                .map_err(|e| crate::Invalid(e.0))?
                .iter()
                .filter(|note| note.active() && track.kind().routed_pitch(note.pitch()).is_some())
            {
                routed_occurrences = routed_occurrences
                    .checked_add(stored_count(project.tempo_map(), clip, note)?)
                    .filter(|n| *n <= hex_project::midi_note_capacity())
                    .ok_or(Invalid("routed midi occurrence limit reached"))?;
            }
        }
    }
    Ok(())
}

fn append_clip(
    project: &Project,
    track_index: usize,
    track: TrackId,
    clip: &MidiClip,
    events: &mut Vec<(usize, CompiledMidiEvent)>,
) -> Result<(), Invalid> {
    for_each_clip_occurrence(
        project,
        clip,
        true,
        |note, iteration, onset, off, _, _, playable, starts_inside_gate, _| {
            if !playable {
                return Ok(());
            }
            for (frame, kind) in [
                (onset, MidiEventKind::NoteOn),
                (off, MidiEventKind::NoteOff),
            ] {
                events.push((
                    track_index,
                    CompiledMidiEvent {
                        frame,
                        kind,
                        track,
                        clip: clip.id(),
                        note: note.id(),
                        iteration,
                        pitch: note.pitch(),
                        channel: note.channel(),
                        velocity: note.velocity(),
                        starts_inside_gate,
                    },
                ));
            }
            Ok(())
        },
    )
}

fn for_each_clip_occurrence(
    project: &Project,
    clip: &MidiClip,
    flat: bool,
    mut visit: impl FnMut(
        &MidiNote,
        u64,
        u64,
        u64,
        BeatTime,
        BeatTime,
        bool,
        bool,
        Option<runs::Run>,
    ) -> Result<(), Invalid>,
) -> Result<(), Invalid> {
    let source = clip.source_playback().map_err(|error| Invalid(error.0))?;
    for note in clip
        .source()
        .playback_notes()
        .map_err(|e| crate::Invalid(e.0))?
        .iter()
        .filter(|n| n.active())
    {
        let plan = source
            .note_occurrences(note.start(), note.duration())
            .map_err(|error| Invalid(error.0))?;
        let mut emit = |occurrence: hex_project::MidiNoteOccurrence, repeat: Option<runs::Run>| {
            let onset_raw = clip
                .start()
                .raw()
                .checked_add(occurrence.timeline_start().raw())
                .ok_or(Invalid("midi note onset beat overflow"))?;
            let off_raw = onset_raw
                .checked_add(occurrence.gate_duration().raw())
                .ok_or(Invalid("midi note offset beat overflow"))?;
            let onset = project
                .tempo_map()
                .beat_to_frame(BeatTime::from_raw(onset_raw))
                .map_err(|_| Invalid("midi note onset exceeds frame range"))?;
            let off = project
                .tempo_map()
                .beat_to_frame(BeatTime::from_raw(off_raw))
                .map_err(|_| Invalid("midi note offset exceeds frame range"))?;
            let clamped = occurrence.gate_duration() < note.duration();
            if off < onset || (off == onset && !clamped) {
                return Err(Invalid("midi note duration quantizes to zero frames"));
            }
            // A clamp can leave a positive beat gate with no representable
            // frame. Keep it in preview accounting, but schedule no note edges.
            let playable = off > onset;
            visit(
                note,
                occurrence.iteration(),
                onset,
                off,
                BeatTime::from_raw(onset_raw),
                BeatTime::from_raw(off_raw),
                playable,
                occurrence.starts_inside_gate(),
                repeat,
            )
        };
        if flat {
            for occurrence in plan.iter() {
                emit(occurrence, None)?;
            }
        } else {
            runs::groups(project.tempo_map(), clip, plan, emit)?;
        }
    }
    Ok(())
}

/// Compile-time limit on notes sounding at once on each instrument track, including release tails.
pub const MAX_SIMULTANEOUS_VOICES_PER_TRACK: usize = 64;
/// Maximum note onsets in any half-open 256-frame window on each instrument track.
pub const MAX_ONSETS_PER_WINDOW: usize = 128;
/// Renderer queries instrument intervals in chunks no larger than this frame count.
pub const RENDER_QUERY_FRAMES: u64 = 256;

/// Maximum retained clip CC / pitch-bend expression runs per track.
pub const MAX_MIDI_EXPRESSION_EVENTS_PER_TRACK: usize = 16_384;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompiledExpressionKind {
    ControlChange { cc: u8, value: u8 },
    PitchBend { value: i16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CompiledExpressionEvent {
    pub(crate) frame: u64,
    pub(crate) channel: u8,
    pub(crate) kind: CompiledExpressionKind,
}

/// Mutable instruments already own their release tails. Their event queries
/// need gates, while reconstruction and admission also need sounding tails.
#[derive(Clone, Copy)]
pub(crate) enum SpanQuery {
    Gates,
    Sounding {
        minimum_start_exclusive: Option<u64>,
    },
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct CompiledNoteSpan {
    pub(crate) repeat: Option<runs::Run>,
    pub(crate) starts_inside_gate: bool,
    pub(crate) start: u64,
    pub(crate) gate_end: u64,
    pub(crate) end: u64,
    pub(crate) onset_beat: BeatTime,
    pub(crate) gate_end_beat: BeatTime,
    pub(crate) sampler_index: u16,
    pub(crate) pitch: u8,
    pub(crate) channel: u8,
    pub(crate) velocity: u8,
    pub(crate) expression: hex_project::NoteExpression,
    pub(crate) clip: ClipId,
    pub(crate) note: hex_project::NoteId,
    pub(crate) iteration: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct SpanNode {
    pub(crate) has_repeats: bool,
    pub(crate) span_index: usize,
    pub(crate) span_start: u64,
    pub(crate) max_end: u64,
    pub(crate) max_gate_end: u64,
    pub(crate) left: Option<usize>,
    pub(crate) right: Option<usize>,
}

struct InstrumentTrackCompileContext<'a> {
    instrument: Option<&'a dyn PreparedNativeInstrument>,
    mutable_limits: Option<MutableInstrumentLimits>,
    shared_context: Option<(u16, &'a crate::shared_analytic::SharedContextOwner)>,
    shared_contexts: Arc<crate::shared_analytic::SharedAnalyticContextTable>,
    previews: Option<&'a mut Vec<crate::MidiClipPreview>>,
}

pub(crate) fn compile_instrument_track(
    project: &Project,
    track: &Track,
    instrument: Option<&dyn PreparedNativeInstrument>,
    mutable_limits: Option<MutableInstrumentLimits>,
    shared_context: Option<(u16, &crate::shared_analytic::SharedContextOwner)>,
    shared_contexts: Arc<crate::shared_analytic::SharedAnalyticContextTable>,
    previews: Option<&mut Vec<crate::MidiClipPreview>>,
) -> Result<Option<crate::InstrumentTrack>, Invalid> {
    compile_instrument_track_with_empty_bank(
        project,
        track,
        InstrumentTrackCompileContext {
            instrument,
            mutable_limits,
            shared_context,
            shared_contexts,
            previews,
        },
        crate::midi_note_bank::PreparedMidiNoteBank::empty,
    )
}

#[cfg(test)]
thread_local! { pub(crate) static CURRENT_SAMPLER_COMPILER_ENTRIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
/// The actual native constructor owns the bank declaration at allocation birth.
/// Reuse the same validated occurrence compiler; no alternate MIDI scheduler.
pub(crate) fn compile_current_sampler_track(
    project: &Project,
    track: &Track,
    prepared: &hex_devices::sampler::PreparedSamplerRuntime,
    contexts: Arc<crate::shared_analytic::SharedAnalyticContextTable>,
    declaration: &mut Option<crate::owned_shared::SharedDeclaration>,
) -> Result<Option<crate::InstrumentTrack>, Invalid> {
    #[cfg(test)]
    CURRENT_SAMPLER_COMPILER_ENTRIES.with(|n| n.set(n.get() + 1));
    if declaration.is_some() {
        return Err(Invalid("native midi bank destination is occupied"));
    }
    let limits = MutableInstrumentLimits::from_factory(prepared)?;
    let instrument =
        hex_devices::sampler::catalog::PreparedSamplerInstrument::from_runtime_on_control(
            prepared.clone(),
        );
    compile_instrument_track_with_empty_bank(
        project,
        track,
        InstrumentTrackCompileContext {
            instrument: Some(&instrument),
            mutable_limits: Some(limits),
            shared_context: None,
            shared_contexts: contexts,
            previews: None,
        },
        || {
            let bank = crate::owned_shared::OwnedShared::new_owned(
                crate::midi_note_bank::PreparedMidiNoteBank::empty_value(),
            );
            let (bank, paired) = bank.into_paired_parts_on_control();
            *declaration = Some(paired);
            bank
        },
    )
}

fn compile_instrument_track_with_empty_bank(
    project: &Project,
    track: &Track,
    context: InstrumentTrackCompileContext<'_>,
    empty_bank: impl FnOnce() -> Arc<crate::midi_note_bank::PreparedMidiNoteBank>,
) -> Result<Option<crate::InstrumentTrack>, Invalid> {
    let InstrumentTrackCompileContext {
        instrument,
        mutable_limits,
        shared_context,
        shared_contexts,
        mut previews,
    } = context;
    // MIDI clip timing and editor previews are project data even when the
    // selected instrument is absent or bypassed; only note sampling is silent.
    if track.midi_clips().is_empty() {
        return Ok(None);
    }
    let volumes = if track
        .midi_clips()
        .iter()
        .any(|clip| !clip.volume().is_unity())
    {
        let max =
            crate::PreparedTempoMap::validate_canonical(project.tempo_map(), project.sample_rate())
                .map_err(|_| Invalid("invalid clip volume preparation timing"))?;
        let timing =
            crate::prepared_tempo::CanonicalMidiTiming::for_validated(project.tempo_map(), max);
        crate::midi_clip_volume::arrangement::PreparedArrangementVolumes::prepare(
            project, track, &timing,
        )?
    } else {
        None
    };
    if volumes.is_some() && mutable_limits.is_some_and(|limits| !limits.supports_clip_volume) {
        return Err(Invalid(
            "clip volume is unsupported by this mutable instrument mode",
        ));
    }
    let mut keys = crate::midi_note_bank::PreparedMidiNoteBank::empty_keys();
    let mut span_count = 0usize;
    for clip in track.midi_clips().iter().filter(|c| c.active()) {
        for note in clip
            .source()
            .playback_notes()
            .map_err(|e| crate::Invalid(e.0))?
            .iter()
            .filter(|n| n.active())
        {
            let count = stored_count(project.tempo_map(), clip, note)?;
            if count != 0 && instrument.is_some() {
                crate::midi_note_bank::PreparedMidiNoteBank::add_key(
                    &mut keys,
                    note.pitch(),
                    note.velocity(),
                )?;
            }
            span_count = span_count
                .checked_add(count)
                .filter(|n| *n <= hex_project::midi_note_capacity())
                .ok_or(Invalid("compiled midi occurrence limit reached"))?;
        }
    }
    let bank = if instrument.is_some() && mutable_limits.is_none() {
        instrument
            .map(|instrument| {
                crate::midi_note_bank::PreparedMidiNoteBank::prepare(
                    &mut keys,
                    instrument,
                    None,
                    shared_context,
                )
            })
            .transpose()?
    } else {
        None
    };
    let mutable = mutable_limits.is_some();
    let has_playable_source = instrument.is_some() || mutable;
    let mut spans = Vec::new();
    spans
        .try_reserve_exact(if has_playable_source { span_count } else { 0 })
        .map_err(|_| Invalid("could not reserve instrument note storage"))?;
    let mut timeline_end = None;
    for clip in track.midi_clips() {
        let source = clip.source_playback().map_err(|e| Invalid(e.0))?;
        let clip_end_raw = clip
            .start()
            .raw()
            .checked_add(source.arrangement_duration().raw())
            .ok_or(Invalid("midi clip end beat overflow"))?;
        let clip_end = project
            .tempo_map()
            .beat_to_frame(hex_project::BeatTime::from_raw(clip_end_raw))
            .map_err(|_| Invalid("midi clip end exceeds frame range"))?;
        timeline_end = Some(timeline_end.map_or(clip_end, |current: u64| current.max(clip_end)));
        if let Some(previews) = previews.as_deref_mut() {
            previews.push(crate::midi_preview::midi_clip_preview(project, clip)?);
        }
        if !clip.active() {
            continue;
        }
        for_each_clip_occurrence(
            project,
            clip,
            false,
            |note,
             iteration,
             start,
             gate_end,
             onset_beat,
             off_beat,
             playable,
             starts_inside_gate,
             repeat| {
                if let Some(run) = repeat
                    && u128::from(off_beat.raw() - onset_beat.raw()) < run.ticks(1)
                    && off_beat.raw() - onset_beat.raw() == note.duration().raw()
                {
                    return Err(Invalid("midi note duration quantizes to zero frames"));
                }
                if (playable || repeat.is_some()) && has_playable_source {
                    let (sampler_index, end) = if mutable {
                        let tail = mutable_limits
                            .ok_or(Invalid("mutable instrument limits are missing"))?
                            .max_release_tail_frames;
                        (
                            u16::MAX,
                            gate_end
                                .checked_add(tail)
                                .ok_or(Invalid("midi release end frame overflow"))?,
                        )
                    } else {
                        let bank = bank
                            .as_ref()
                            .ok_or(Invalid("midi note bank is missing after preparation"))?;
                        let sampler_index = bank
                            .index(note.pitch(), note.velocity())
                            .ok_or(Invalid("midi note sampler key is missing from its bank"))?;
                        let voice = bank
                            .sampler(sampler_index)
                            .ok_or(Invalid("midi note sampler index is invalid"))?;
                        (
                            sampler_index,
                            gate_end
                                .checked_add(voice.release_frames())
                                .ok_or(Invalid("midi release end frame overflow"))?,
                        )
                    };
                    if let Some(run) = repeat {
                        run.frame(off_beat.raw() + (run.count - 1) * run.period)
                            .checked_add(end - gate_end)
                            .ok_or(Invalid("midi release end frame overflow"))?;
                    }
                    spans.push(CompiledNoteSpan {
                        repeat,
                        starts_inside_gate,
                        start,
                        gate_end,
                        end,
                        onset_beat,
                        gate_end_beat: off_beat,
                        sampler_index,
                        pitch: note.pitch(),
                        channel: note.channel(),
                        velocity: note.velocity(),
                        expression: note.expression(),
                        clip: clip.id(),
                        note: note.id(),
                        iteration,
                    });
                }
                Ok(())
            },
        )?;
    }
    timeline_end = timeline_end
        .into_iter()
        .chain(spans.iter().map(CompiledNoteSpan::last_end))
        .max();
    spans.sort_by_key(|span| {
        (
            span.start,
            span.clip.value(),
            span.note.value(),
            span.iteration,
        )
    });
    let expression_events = compile_track_expression_events(project, track)?;
    envelope::validate(&spans, mutable_limits)?;
    let mut nodes = Vec::with_capacity(spans.len());
    let root = build_interval_tree(&spans, 0, spans.len(), &mut nodes);
    Ok(Some(crate::InstrumentTrack {
        spans,
        nodes,
        root,
        timeline_end,
        bank: bank.unwrap_or_else(empty_bank),
        shared_contexts,
        mutable,
        volumes,
        expression_events,
    }))
}

#[cfg(test)]
mod density_tests {
    use super::*;

    #[test]
    fn onset_window_is_half_open_and_accepts_exact_capacity() {
        assert_eq!(MAX_ONSETS_PER_WINDOW, 128);
        assert!(validate_onset_density(&[0; 128]).is_ok());
        assert_eq!(
            validate_onset_density(&[0; 129]),
            Err(Invalid("midi onset density exceeds 128 per 256 frames"))
        );
        let mut boundary = vec![0; 128];
        boundary.extend([RENDER_QUERY_FRAMES; 128]);
        assert!(validate_onset_density(&boundary).is_ok());
    }
}

#[cfg(test)]
mod declared_capacity_tests {
    use super::*;

    #[derive(Clone, Copy)]
    struct Span {
        start: u64,
        gate_end: u64,
        end: u64,
    }

    impl DensitySpan for Span {
        fn start(&self) -> u64 {
            self.start
        }
        fn gate_end(&self) -> u64 {
            self.gate_end
        }
        fn end(&self) -> u64 {
            self.end
        }
    }

    fn limits(events: usize, voices: usize) -> MutableInstrumentLimits {
        MutableInstrumentLimits {
            max_events_per_query: events,
            max_active_occurrences: voices,
            max_release_tail_frames: 0,
            supports_clip_volume: false,
            supports_active_occurrence_ids: false,
            steals_releasing_voices: false,
        }
    }

    #[test]
    fn aggregate_gateoffs_and_short_note_edges_are_counted_per_half_open_query() {
        let mut spans = Vec::new();
        spans.extend((0..64).map(|_| Span {
            start: 0,
            gate_end: 256,
            end: 256,
        }));
        // At frame 256 the old gates end before these new gates begin. Their
        // 64 NoteOffs and 128 adjacent one-frame notes produce 320 edges in
        // one query without exceeding one simultaneously active voice.
        spans.extend((0..128).map(|index| {
            let start = 256 + index * 2;
            Span {
                start,
                gate_end: start + 1,
                end: start + 1,
            }
        }));
        assert_eq!(
            validate_density(&spans, Some(limits(256, 64))),
            Err(Invalid(
                "mutable midi event density exceeds the instrument capacity per query",
            ))
        );

        spans.truncate(64 + 96);
        assert_eq!(validate_density(&spans, Some(limits(256, 64))), Ok(()));
    }

    #[test]
    fn voice_capacity_uses_release_end_not_noteoff_edges() {
        let overlapping_release_spans = (0..65)
            .map(|_| Span {
                start: 0,
                gate_end: 256,
                end: 300,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            validate_density(&overlapping_release_spans, Some(limits(256, 64))),
            Err(Invalid(
                "midi voice density exceeds the instrument capacity per track",
            ))
        );

        // A NoteOff exactly at the boundary is processed before a new NoteOn
        // there, so 64 adjacent releases and 64 fresh gates remain within the
        // fixed host voice bound. The 256-frame event windows are half-open.
        let adjacent_boundary_spans = (0..64)
            .map(|_| Span {
                start: 0,
                gate_end: 256,
                end: 256,
            })
            .chain((0..64).map(|_| Span {
                start: 256,
                gate_end: 512,
                end: 512,
            }))
            .collect::<Vec<_>>();
        assert_eq!(
            validate_density(&adjacent_boundary_spans, Some(limits(256, 64))),
            Ok(())
        );
    }

    #[test]
    fn stealing_capacity_bounds_held_gates_and_the_ledger_bounds_releases() {
        let stealing = |voices| MutableInstrumentLimits {
            steals_releasing_voices: true,
            ..limits(256, voices)
        };
        // One-voice retrigger: each release overlaps the next gate.
        let retrigger = (0..64)
            .map(|index| Span {
                start: index * 100,
                gate_end: index * 100 + 100,
                end: index * 100 + 150,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            validate_density(&retrigger, Some(limits(256, 1))),
            Err(Invalid(
                "midi voice density exceeds the instrument capacity per track",
            ))
        );
        assert_eq!(validate_density(&retrigger, Some(stealing(1))), Ok(()));

        let mut held = retrigger.clone();
        held.push(Span {
            start: 50,
            gate_end: 60,
            end: 60,
        });
        assert_eq!(
            validate_density(&held, Some(stealing(1))),
            Err(Invalid(
                "midi voice density exceeds the instrument capacity per track",
            ))
        );

        // One held gate at a time, with long overlapping release records.
        let releases = (0..129)
            .map(|index| Span {
                start: index * 100,
                gate_end: index * 100 + 1,
                end: 20_000,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            validate_density(&releases[..128], Some(stealing(1))),
            Ok(())
        );
        assert_eq!(
            validate_density(&releases, Some(stealing(1))),
            Err(Invalid(
                "midi release history exceeds 128 occurrences per track",
            ))
        );
        let identifiable = MutableInstrumentLimits {
            supports_active_occurrence_ids: true,
            ..stealing(64)
        };
        assert_eq!(validate_density(&releases, Some(identifiable)), Ok(()));
        // Too many new attacks can still exhaust the ledger within one query.
        let burst = (0..516)
            .step_by(4)
            .map(|start| Span {
                start,
                gate_end: start + 1,
                end: 20_000,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            validate_density(&burst, Some(identifiable)),
            Err(Invalid(
                "midi release history exceeds 128 occurrences per track"
            ))
        );
    }
}

#[cfg(test)]
mod onset_provenance_tests {
    use super::*;
    use hex_project::{Command, Created, Editor, TrackContentSnapshot};

    fn beat(n: u64) -> BeatTime {
        BeatTime::from_quarters(n).unwrap()
    }

    #[test]
    fn controller_events_follow_the_shifted_directed_window_and_repeat() {
        let mut editor = Editor::new(Project::new(8_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "cc".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: beat(7),
                length: beat(4),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        editor
            .execute(Command::from(
                hex_project::MidiCommand::SetMidiExpressionLane {
                    clip,
                    kind: hex_project::MidiLaneKind::ControlChange(1),
                    points: [1, 3]
                        .map(|i| hex_project::MidiLanePoint {
                            beat: beat(i),
                            channel: 2,
                            value: i as i16,
                        })
                        .into(),
                },
            ))
            .unwrap();
        for (reversed, looping, expected) in [
            (false, false, &[32_000][..]),
            (true, false, &[40_000][..]),
            (false, true, &[32_000, 40_000][..]),
        ] {
            let mut snapshot = editor.project().snapshot();
            let clips = match &mut snapshot.tracks[0].content {
                TrackContentSnapshot::Instrument(clips)
                | TrackContentSnapshot::Hybrid {
                    midi_clips: clips, ..
                } => clips,
                _ => panic!("midi clips"),
            };
            clips[0].source_length_raw = beat(8).raw();
            clips[0].loop_start_raw = beat(2).raw();
            clips[0].loop_end_raw = beat(4).raw();
            clips[0].looping = looping;
            clips[0].playback_offset_raw = beat(2).raw();
            if reversed {
                clips[0].content_view = Some(
                    hex_project::ContentWindow::new(beat(2).raw(), beat(6).raw(), true).unwrap(),
                );
            }
            let project = Project::from_snapshot(snapshot).unwrap();
            let events =
                compile_track_expression_events(&project, project.track(track).unwrap()).unwrap();
            let events = expression_window(&events, 0, u64::MAX).collect::<Vec<_>>();
            assert!(
                events
                    .iter()
                    .map(|event| event.frame)
                    .eq(expected.iter().copied()),
                "{events:?}"
            );
            assert!(events.iter().all(|event| event.channel == 2
                && event.kind == CompiledExpressionKind::ControlChange { cc: 1, value: 3 }));
        }
    }

    #[test]
    fn late_controller_block_orders_pitch_and_cc_after_tempo_change() {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "controller".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: beat(1),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        for kind in [
            hex_project::MidiLaneKind::ControlChange(7),
            hex_project::MidiLaneKind::PitchBend,
        ] {
            editor
                .execute(Command::from(
                    hex_project::MidiCommand::SetMidiExpressionLane {
                        clip,
                        kind,
                        points: [0, 1]
                            .map(|tick| hex_project::MidiLanePoint {
                                beat: BeatTime::from_raw(tick),
                                channel: 1,
                                value: tick as i16,
                            })
                            .into(),
                    },
                ))
                .unwrap();
        }
        editor
            .execute(Command::from(hex_project::MidiCommand::SetMidiClipSource {
                clip,
                source_length: beat(1),
                source_start: BeatTime::ZERO,
                loop_start: BeatTime::ZERO,
                loop_end: beat(1),
                looping: true,
                length: beat(1_000_000),
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
                beat: beat(4),
                tempo: hex_project::Tempo::new(137_000_000).unwrap(),
            }))
            .unwrap();
        let project = editor.project();
        let events =
            compile_track_expression_events(project, project.track(track).unwrap()).unwrap();
        assert_eq!(events.len(), 8);
        let frame = project.tempo_map().beat_to_frame(beat(999_999)).unwrap();
        let kinds = expression_window(&events, frame, frame + 1)
            .map(|event| event.kind)
            .collect::<Vec<_>>();
        use CompiledExpressionKind::{ControlChange, PitchBend};
        assert_eq!(
            kinds,
            [
                PitchBend { value: 0 },
                PitchBend { value: 1 },
                ControlChange { cc: 7, value: 0 },
                ControlChange { cc: 7, value: 1 }
            ]
        );
        assert!(
            expression_window(&events, frame - 256, frame)
                .next()
                .is_none()
        );
        assert!(
            expression_window(&events, frame + 1, frame + 256)
                .next()
                .is_none()
        );
    }

    #[test]
    fn reversed_controller_ties_stay_in_played_order_on_the_last_frame() {
        let mut editor = Editor::new(Project::new(8_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "cc".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: beat(7),
                length: beat(1),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        editor
            .execute(Command::from(
                hex_project::MidiCommand::SetMidiExpressionLane {
                    clip,
                    kind: hex_project::MidiLaneKind::PitchBend,
                    points: [0, 1]
                        .map(|tick| hex_project::MidiLanePoint {
                            beat: BeatTime::from_raw(tick),
                            channel: 3,
                            value: tick as i16,
                        })
                        .into(),
                },
            ))
            .unwrap();
        for (reversed, frame, values) in [(false, 28_000, [0, 1]), (true, 31_999, [1, 0])] {
            if reversed {
                editor
                    .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
                        clip,
                    ])))
                    .unwrap();
            }
            let project = editor.project();
            let events =
                compile_track_expression_events(project, project.track(track).unwrap()).unwrap();
            let events = expression_window(&events, 0, u64::MAX).collect::<Vec<_>>();
            assert_eq!(events.len(), 2);
            for (event, value) in events.iter().zip(values) {
                assert_eq!(event.frame, frame);
                assert_eq!(event.channel, 3);
                assert_eq!(event.kind, CompiledExpressionKind::PitchBend { value });
            }
        }
    }

    #[test]
    fn arrangement_event_pairs_keep_directed_window_origin_at_any_placement() {
        for (placement, reversed) in [(0, false), (7, false), (0, true), (7, true)] {
            let mut editor = Editor::new(Project::new(8_000).unwrap(), 16).unwrap();
            let Created::Track(track) = editor
                .execute(Command::from(hex_project::TrackCommand::AddTrack {
                    name: "origin".into(),
                }))
                .unwrap()
            else {
                panic!("track")
            };
            let Created::Clip(clip) = editor
                .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                    track,
                    start: beat(placement),
                    length: beat(4),
                }))
                .unwrap()
            else {
                panic!("clip")
            };
            editor
                .execute(Command::from(hex_project::MidiCommand::SetMidiClipSource {
                    clip,
                    source_length: beat(10),
                    source_start: beat(0),
                    loop_start: beat(0),
                    loop_end: beat(10),
                    looping: false,
                    length: beat(4),
                }))
                .unwrap();
            for (start, duration, pitch) in [(1, 3, 60), (2, 2, 67), (4, 4, 72), (4, 2, 74)] {
                editor
                    .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                        clip,
                        start: beat(start),
                        duration: beat(duration),
                        pitch,
                        channel: 0,
                        velocity: 90,
                    }))
                    .unwrap();
            }
            let mut snapshot = editor.project().snapshot();
            let clips = match &mut snapshot.tracks[0].content {
                TrackContentSnapshot::Instrument(clips)
                | TrackContentSnapshot::Hybrid {
                    midi_clips: clips, ..
                } => clips,
                TrackContentSnapshot::Audio(_) => panic!("midi clips"),
            };
            clips[0].playback_offset_raw = beat(2).raw();
            clips[0].content_view = Some(
                hex_project::ContentWindow::new(beat(2).raw(), beat(6).raw(), reversed).unwrap(),
            );
            let project = Project::from_snapshot(snapshot).unwrap();
            let events = midi_events(&project).unwrap();
            assert_eq!(events.len(), 8);
            for pitch in [60, 67, 72, 74] {
                let expected = if reversed { pitch == 72 } else { pitch == 60 };
                let paired = events
                    .iter()
                    .filter(|event| event.pitch == pitch)
                    .collect::<Vec<_>>();
                assert_eq!(paired.len(), 2);
                assert!(
                    paired
                        .iter()
                        .all(|event| event.starts_inside_gate == expected)
                );
                let onset = paired
                    .iter()
                    .find(|event| event.kind == MidiEventKind::NoteOn)
                    .unwrap();
                let off = paired
                    .iter()
                    .find(|event| event.kind == MidiEventKind::NoteOff)
                    .unwrap();
                assert!(onset.frame >= placement * 4_000);
                assert!(off.frame > onset.frame);
            }
        }
    }
}
