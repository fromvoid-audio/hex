//! Mutable prefix shortening, restoration, and candidate extraction at the cut.

use super::*;

#[derive(Clone, Copy)]
pub(in crate::session_playback::handoff) struct ArrangementQueryCut {
    pub(in crate::session_playback::handoff) frame: u64,
    pub(in crate::session_playback::handoff) loop_pass: u64,
    /// The active loop start once the cursor has wrapped at least once.
    pub(in crate::session_playback::handoff) wrapped_loop_start: Option<u64>,
}

#[derive(Clone, Copy)]
pub(in crate::session_playback::handoff) struct MutableCandidateSpan {
    pub(in crate::session_playback::handoff) signature:
        crate::mutable_instrument::MutableOccurrenceSignature,
    pub(in crate::session_playback::handoff) source_frame: u64,
    pub(in crate::session_playback::handoff) end_frame: u64,
}

/// A narrower gate is authorized only by an actual dispatched occurrence and
/// a canonical retained source prefix. Generic same-key edits remain refused.
#[derive(Clone, Copy)]
pub(in crate::session_playback::handoff) struct GateShortening {
    pub(in crate::session_playback::handoff) deadline_frame: u64,
}
pub(in crate::session_playback::handoff) fn mutable_prefix_shortening(
    previous: &SessionPlayback,
    candidate: &PreparedRevision,
    span: MutableCandidateSpan,
    release_frames: u64,
) -> Option<GateShortening> {
    let key = span.signature.key();
    let (prefix_end, _) = previous.revision.retained_midi_prefix_end(candidate, key)?;
    let (onset, gate, pitch, channel, velocity) = span.signature.details();
    if gate != prefix_end {
        return None;
    }
    let matches = |proof: crate::mutable_instrument::MutableOccurrence| {
        let (old_onset, old_gate, old_pitch, old_channel, old_velocity) = proof.signature.details();
        proof.signature.key() == key
            && !proof.note_off_sent
            && proof.onset_frame < previous.clocks.performance_frame
            && proof.gate_end_frame > previous.clocks.performance_frame
            && (old_onset, old_pitch, old_channel, old_velocity)
                == (onset, pitch, channel, velocity)
            && gate < old_gate
    };
    let actual = previous
        .route_state
        .routes
        .iter()
        .position(|route| route.id == key.track)
        .map(|index| {
            previous
                .revision
                .source_routing()
                .receiver_index(index)
                .unwrap_or(index)
        })
        .and_then(|index| previous.mutable_instruments.get(index))
        .and_then(Option::as_ref)
        .is_some_and(|runtime| runtime.proofs().any(matches))
        || previous
            .tails
            .mutable_instruments
            .iter()
            .flatten()
            .any(|tail| tail.runtime.proofs().any(matches));
    actual
        .then(|| {
            span.end_frame
                .checked_sub(release_frames)
                .map(|deadline_frame| GateShortening { deadline_frame })
        })
        .flatten()
}

/// Restoring an unchanged source beyond its retained prefix authorizes only
/// suppression of an already-started candidate. Its old runtime keeps the
/// admitted cutoff; an ended gate is never chased or given a new NoteOn.
pub(in crate::session_playback::handoff) fn mutable_prefix_restoration(
    previous: &SessionPlayback,
    candidate: &PreparedRevision,
    span: MutableCandidateSpan,
) -> bool {
    let (onset, gate, ..) = span.signature.details();
    candidate
        .retained_midi_prefix_end(&previous.revision, span.signature.key())
        .is_some_and(|(prefix_end, _)| onset < prefix_end && gate > prefix_end)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::session_playback::handoff) enum Restart {
    None,
    Ordinary,
    MidiChase,
    Baked,
    ConfirmedInsert { force: bool },
}

pub(in crate::session_playback::handoff) fn mutable_session_clip_matches(
    previous: EffectiveSessionMidi<'_>,
    candidate: EffectiveSessionMidi<'_>,
    track: TrackId,
    clip: ClipId,
) -> bool {
    previous
        .midi_clip_for_track(clip, track)
        .zip(candidate.midi_clip_for_track(clip, track))
        .is_some_and(|(old, new)| {
            old.id == new.id
                && old.track == track
                && new.track == track
                && old.scene == new.scene
                && old.source_content_matches(&new)
                && old.instrument_config_matches(&new)
        })
}

pub(in crate::session_playback::handoff) struct MutableCutQuery<'a> {
    pub(in crate::session_playback::handoff) revision: &'a PreparedRevision,
    pub(in crate::session_playback::handoff) midi:
        crate::session_inventory::EffectiveSessionMidi<'a>,
    pub(in crate::session_playback::handoff) track_index: usize,
    pub(in crate::session_playback::handoff) track_id: TrackId,
    pub(in crate::session_playback::handoff) owner: RouteOwner,
    pub(in crate::session_playback::handoff) unchanged_gates: bool,
    pub(in crate::session_playback::handoff) arrangement_cut: ArrangementQueryCut,
}

impl SessionPlayback {
    pub(in crate::session_playback::handoff) fn mutable_candidates_at_cut<
        T: MidiTiming + ?Sized,
    >(
        query: MutableCutQuery<'_>,
        previous: &Self,
        timing: &T,
        spans: &mut MidiSpanBuffer,
    ) -> Result<
        (
            [Option<MutableCandidateSpan>; crate::mutable_instrument::MAX_MUTABLE_SPANS_PER_QUERY],
            usize,
            u64,
        ),
        SessionPlaybackError,
    > {
        let MutableCutQuery {
            revision,
            midi,
            track_index,
            track_id,
            owner,
            unchanged_gates,
            arrangement_cut,
        } = query;
        let mut candidates = [None; crate::mutable_instrument::MAX_MUTABLE_SPANS_PER_QUERY];
        let mut count = 0_usize;
        let source_frame = match owner {
            RouteOwner::Arrangement => {
                let frame = arrangement_cut.frame;
                let end = frame
                    .checked_add(1)
                    .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                let track = revision
                    .arrangement()
                    .tracks()
                    .get(track_index)
                    .ok_or(SessionPlaybackError::UnknownTrack)?;
                let mut overflow = false;
                let mut arithmetic_failure = false;
                let wrapped_loop_start = arrangement_cut.wrapped_loop_start;
                let collect = |span: &crate::midi_compile::CompiledNoteSpan| {
                    // A pre-loop gate that ended before loop_start is not
                    // chased on later passes. It may still be releasing in
                    // the old runtime; preserve that owned tail, but do not
                    // manufacture a candidate note onset for the new graph.
                    if wrapped_loop_start.is_some_and(|loop_start| {
                        span.start < loop_start && span.gate_end <= loop_start
                    }) {
                        return;
                    }
                    let Some(elapsed) = span.end.checked_sub(frame) else {
                        arithmetic_failure = true;
                        return;
                    };
                    let Some(end_frame) = previous.clocks.performance_frame.checked_add(elapsed)
                    else {
                        arithmetic_failure = true;
                        return;
                    };
                    let Some(slot) = candidates.get_mut(count) else {
                        overflow = true;
                        return;
                    };
                    *slot = Some(MutableCandidateSpan {
                        signature:
                            crate::mutable_instrument::MutableOccurrenceSignature::from_parts(
                                crate::mutable_instrument::MutableOccurrenceKey::new(
                                    track_id,
                                    span.clip,
                                    span.note,
                                    span.iteration,
                                    arrangement_cut.loop_pass,
                                ),
                                span.onset_beat,
                                span.gate_end_beat,
                                span.pitch,
                                span.channel,
                                span.velocity,
                            ),
                        source_frame: span.start,
                        end_frame,
                    });
                    count += 1;
                };
                // With identical MIDI and timing, released notes belong to the
                // old runtime. Its actual tails transfer separately. Counting
                // each possible tail as a new onset can fill the cut buffer
                // with finished hits. An edited prefix still needs the full
                // query to reconcile gates shortened to before this cut.
                if unchanged_gates {
                    track.visit_mutable_playback_spans(frame, end, None, None, collect)
                } else {
                    track.for_each_mutable_midi_span(frame, end, collect)
                }
                .map_err(|_| SessionPlaybackError::MutableInstrumentEvents)?;
                if arithmetic_failure {
                    return Err(SessionPlaybackError::ArithmeticOverflow);
                }
                if overflow {
                    return Err(SessionPlaybackError::ReleaseBankFull);
                }
                frame
            }
            RouteOwner::Session { clip, origin, .. } => {
                let frame = previous.clocks.performance_frame;
                let end = frame
                    .checked_add(1)
                    .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                let Some(prepared) = midi.midi_clip_for_track(clip, track_id) else {
                    return Ok((candidates, 0, frame));
                };
                if prepared.track != track_id
                    || (!prepared.instrument_enabled()
                        && !revision.source_routing().is_shared(track_index))
                {
                    return Ok((candidates, 0, frame));
                }
                prepared
                    .instrument_template()
                    .query_with_origin_and_note_chase(
                        origin,
                        timing,
                        (frame, end),
                        spans,
                        owner.note_chase(),
                    )
                    .map_err(SessionPlaybackError::Midi)?;
                for span in spans.spans().copied() {
                    let Some(slot) = candidates.get_mut(count) else {
                        return Err(SessionPlaybackError::ReleaseBankFull);
                    };
                    *slot = Some(MutableCandidateSpan {
                        signature:
                            crate::mutable_instrument::MutableOccurrenceSignature::from_parts(
                                crate::mutable_instrument::MutableOccurrenceKey::new(
                                    track_id,
                                    span.clip,
                                    span.note,
                                    span.iteration,
                                    if revision.source_routing().source(track_index).is_some() {
                                        previous
                                            .route_state
                                            .routes
                                            .iter()
                                            .find(|route| route.id == track_id)
                                            .map_or(0, |route| route.current_incarnation)
                                    } else {
                                        0
                                    },
                                ),
                                span.onset_beat,
                                span.gate_end_beat,
                                span.pitch,
                                span.channel,
                                span.velocity,
                            ),
                        source_frame: span.start_frame,
                        end_frame: span.end_frame,
                    });
                    count += 1;
                }
                frame
            }
            RouteOwner::SessionAudio { .. } | RouteOwner::Silence => {
                return Ok((candidates, 0, previous.clocks.performance_frame));
            }
        };
        Ok((candidates, count, source_frame))
    }
}
