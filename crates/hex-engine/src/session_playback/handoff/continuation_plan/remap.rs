//! Release-gate remapping, arrangement cut projection, inline retuning, and restart classification.

use super::*;

pub(in crate::session_playback::handoff) fn remap_release_gate(
    previous: &SessionPlayback,
    candidate: &SessionPlayback,
    entry: &ReleaseEntry,
    timing: impl MidiTiming,
) -> Result<Option<u64>, SessionPlaybackError> {
    let Some(continuation) = entry.continuation else {
        return Ok(None);
    };
    let key = continuation.key;
    let Some(index) = previous
        .route_state
        .routes
        .iter()
        .position(|route| route.id == entry.track_id)
    else {
        return Ok(None);
    };
    let RouteOwner::Session { clip, origin, .. } =
        effective_midi_route(&previous.revision, &previous.route_state.routes, index)?.owner
    else {
        return Ok(None);
    };
    if clip != key.clip {
        return Ok(None);
    }
    let Some(next) = crate::session_inventory::EffectiveSessionMidi::new(
        candidate.revision.session(),
        candidate.midi_admission.as_ref(),
    )
    .midi_clip_for_track(clip, entry.track_id) else {
        return Ok(None);
    };
    if next.track != entry.track_id {
        return Ok(None);
    }
    if !next.instrument_enabled() {
        return Ok(None);
    }
    let Some(occurrence) = next.occurrence_with_origin(key.note, key.iteration, origin) else {
        return Ok(None);
    };
    let matches = occurrence.onset == continuation.onset_beat
        && occurrence.gate_end == continuation.gate_end_beat
        && occurrence.pitch == continuation.pitch
        && occurrence.channel == continuation.channel
        && occurrence.velocity == continuation.velocity;
    if !matches {
        return Ok(None);
    }
    if entry.voice.gate_end_frame() <= previous.clocks.performance_frame {
        // A voice already in release keeps its original gate and sampler law;
        // the matching candidate occurrence remains suppressed until it ends.
        return Ok(Some(entry.voice.gate_end_frame()));
    }
    timing
        .beat_to_frame(occurrence.gate_end)
        .map(Some)
        .map_err(|_| SessionPlaybackError::TempoConversion)
}

/// Candidate scratch written by `cut_arrangement_voices_for_remap`.
pub(in crate::session_playback::handoff) struct RemapCandidate<'a> {
    pub(in crate::session_playback::handoff) revision: &'a PreparedRevision,
    pub(in crate::session_playback::handoff) releases: &'a mut Vec<ReleaseEntry>,
    pub(in crate::session_playback::handoff) suppressions: &'a mut Vec<MidiOccurrenceSuppression>,
    pub(in crate::session_playback::handoff) capacity: usize,
    pub(in crate::session_playback::handoff) cut: u64,
    /// The candidate's active loop end at `cut`; occurrences wrap there.
    pub(in crate::session_playback::handoff) loop_end: Option<u64>,
}

/// The defined discontinuity for a remapped Arrangement cut (Pulse #3935).
/// Each analytic/inline Arrangement voice still held at the donor's cut is
/// released there (its gate ends at the cut and only its release tail
/// sounds). Candidate occurrences whose onset precedes the remapped cut
/// are suppressed until they end, so nothing is chased or retriggered.
/// Removed tracks and instrument edits keep their own release paths.
pub(in crate::session_playback::handoff) fn cut_arrangement_voices_for_remap(
    previous: &SessionPlayback,
    candidate: RemapCandidate<'_>,
    track_map: &[usize; MAX_TRACKS],
    instrument_changed: &[bool; MAX_TRACKS],
    next_order: &mut u64,
) -> Result<(), SessionPlaybackError> {
    let RemapCandidate {
        revision,
        releases,
        suppressions,
        capacity,
        cut: candidate_cut,
        loop_end,
    } = candidate;
    let old_cut = previous.clocks.arrangement_frame;
    let old_floor = previous.interactive_note_onset_floor();
    let performance = previous.clocks.performance_frame;
    // The candidate's next pass starts at this performance frame.
    let wrap_frame = loop_end
        .map(|end| {
            end.checked_sub(candidate_cut)
                .and_then(|remaining| performance.checked_add(remaining))
                .ok_or(SessionPlaybackError::ArithmeticOverflow)
        })
        .transpose()?;
    for (old_index, _) in previous.route_state.routes.iter().enumerate() {
        let old_route =
            effective_midi_route(&previous.revision, &previous.route_state.routes, old_index)?;
        if old_route.owner != RouteOwner::Arrangement {
            continue;
        }
        let Some(new_index) = track_map
            .get(old_index)
            .copied()
            .filter(|index| *index != usize::MAX)
        else {
            continue;
        };
        let mut failure = None;
        if previous.clocks.playing
            && !instrument_changed.get(old_index).copied().unwrap_or(true)
            && shared_sources::track_has_analytic_source(&previous.revision, old_index)
        {
            let old_track = previous
                .revision
                .arrangement()
                .tracks()
                .get(old_index)
                .ok_or(SessionPlaybackError::UnknownTrack)?;
            old_track
                .for_each_active_midi_span(old_cut, old_floor, |span, sampler| {
                    if failure.is_some() || span.start >= old_cut {
                        return;
                    }
                    let key = ContinuationKey {
                        clip: span.clip,
                        note: span.note,
                        iteration: span.iteration,
                    };
                    if is_suppressed(previous, old_route.id, key) {
                        return;
                    }
                    let voice = match MidiReleaseVoice::from_finite_span(
                        span.start,
                        span.gate_end,
                        span.end,
                        sampler.detach(&previous.analytic_state.analytic_continuations),
                        old_cut,
                        performance,
                    ) {
                        // Its tail must not sound over the candidate's next
                        // pass; unedited looped playback stops at the wrap.
                        Ok(Some(voice)) => wrap_frame.map_or(voice, |wrap| voice.ending_by(wrap)),
                        Ok(None) => return,
                        Err(_) => {
                            failure = Some(SessionPlaybackError::ArithmeticOverflow);
                            return;
                        }
                    };
                    let entry = (|| -> Result<ReleaseEntry, SessionPlaybackError> {
                        Ok(ReleaseEntry {
                            timeline: ReleaseTimeline::Arrangement,
                            source_origin: ReleaseSourceOrigin::capture(
                                &previous.revision,
                                old_index,
                            ),
                            monitor_offset: 0,
                            location: ReleaseLocation::new(new_index, None)?,
                            track_id: old_route.id,
                            order: 0,
                            mix: gain_recording::effective_mix(
                                old_track,
                                old_cut,
                                previous.revision.gain_recording_track(),
                                previous.capture_gain.live_gain.audible(),
                            ),
                            clip_gain: super::super::clip_gain::at_cut(
                                previous,
                                old_index,
                                old_route.owner,
                                span.clip,
                                old_cut,
                                performance,
                            )?
                            .0,
                            continuation: None,
                            inline_tuning_owned: false,
                            voice,
                        })
                    })();
                    if let Err(error) = entry
                        .and_then(|entry| append_release(releases, capacity, next_order, entry))
                    {
                        failure = Some(error);
                    }
                })
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        }
        if failure.is_none() && shared_sources::track_has_analytic_source(revision, new_index) {
            let new_track = revision
                .arrangement()
                .tracks()
                .get(new_index)
                .ok_or(SessionPlaybackError::UnknownTrack)?;
            new_track
                .for_each_active_midi_span(candidate_cut, None, |span, _| {
                    if failure.is_some() || span.start >= candidate_cut {
                        return;
                    }
                    // The loop wrap ends this pass; a later pass is a new onset.
                    let end = loop_end.map_or(span.end, |loop_end| span.end.min(loop_end));
                    let Some(until_frame) =
                        performance.checked_add(end.saturating_sub(candidate_cut))
                    else {
                        failure = Some(SessionPlaybackError::ArithmeticOverflow);
                        return;
                    };
                    if let Err(error) = add_or_extend_suppression(
                        suppressions,
                        capacity,
                        MidiOccurrenceSuppression::analytic(
                            crate::mutable_instrument::MutableOccurrenceKey {
                                track: old_route.id,
                                clip: span.clip,
                                note: span.note,
                                iteration: span.iteration,
                                loop_pass: 0,
                            },
                            until_frame,
                        ),
                    ) {
                        failure = Some(error);
                    }
                })
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        }
        if let Some(error) = failure {
            return Err(error);
        }
    }
    Ok(())
}

/// The candidate frame and loop pass at the donor cursor's Arrangement beat.
/// A cursor inside the donor's active loop stays inside the candidate loop: a
/// remapped frame at or after its end wraps as rendering would, one pass per
/// whole loop length.
pub(in crate::session_playback::handoff) fn candidate_arrangement_cut(
    previous: &SessionPlayback,
    candidate_timing: &impl crate::MidiTiming,
    candidate_loop: Option<hex_project::LoopRegion>,
) -> Result<(u64, u64), SessionPlaybackError> {
    map_arrangement_cut(
        &base_timing_for(previous.revision.session(), previous.periodic_tempo()),
        candidate_timing,
        previous.clocks.arrangement_frame,
        previous.clocks.arrangement_loop_pass,
        candidate_loop.filter(|_| previous.active_loop_region().is_some()),
    )
}

pub(in crate::session_playback::handoff) fn map_arrangement_cut(
    previous_timing: &impl crate::MidiTiming,
    candidate_timing: &impl crate::MidiTiming,
    previous_frame: u64,
    pass: u64,
    candidate_loop: Option<hex_project::LoopRegion>,
) -> Result<(u64, u64), SessionPlaybackError> {
    let beat = previous_timing
        .frame_to_beat(previous_frame)
        .map_err(|_| SessionPlaybackError::TempoConversion)?;
    let frame = candidate_timing
        .beat_to_frame(beat)
        .map_err(|_| SessionPlaybackError::TempoConversion)?;
    match candidate_loop {
        Some(region) => super::super::render::normalize_loop_cursor(frame, region, pass),
        None => Ok((frame, pass)),
    }
}

pub(in crate::session_playback::handoff) fn inline_tuning_owner_matches(
    source: &crate::Track,
    target: &crate::Track,
) -> bool {
    source.instrument_id == target.instrument_id
        && source.instrument_state == target.instrument_state
        && source.instrument_slot_enabled()
        && target.instrument_slot_enabled()
        && source.midi_source_index == target.midi_source_index
}

/// Retune only still-owned occurrences; unrelated source/device tails retain the
/// copied source sampler forever. The actual occurrence sampler carries offsets
/// from earlier applied edits, so rapid revisions and Undo never restart phase.
pub(in crate::session_playback::handoff) fn retune_inline_release(
    previous: &SessionPlayback,
    candidate: &PreparedRevision,
    routes: &[TrackRoute],
    candidate_cut: u64,
    release: &mut ReleaseEntry,
) -> Result<(), SessionPlaybackError> {
    use crate::midi_note_bank::PreparedMidiNote;
    if !release.inline_tuning_owned {
        return Ok(());
    }
    let Some(owned) = release.continuation else {
        release.inline_tuning_owned = false;
        return Ok(());
    };
    let Some(old_index) = previous
        .route_state
        .routes
        .iter()
        .position(|route| route.id == release.track_id)
    else {
        release.inline_tuning_owned = false;
        return Ok(());
    };
    let Some(new_index) = routes.iter().position(|route| route.id == release.track_id) else {
        release.inline_tuning_owned = false;
        return Ok(());
    };
    let old_route =
        effective_midi_route(&previous.revision, &previous.route_state.routes, old_index)?;
    let new_route = effective_midi_route(candidate, routes, new_index)?;
    let source = &previous.revision.arrangement().tracks()[old_index];
    let target = &candidate.arrangement().tracks()[new_index];
    if old_route.owner != new_route.owner
        || !inline_tuning_owner_matches(source, target)
        || release.location.tail_group().is_some()
    {
        release.inline_tuning_owned = false;
        return Ok(());
    }
    let target_sampler = match new_route.owner {
        RouteOwner::Arrangement => {
            let mut sampler = None;
            target
                .for_each_active_midi_span(candidate_cut, None, |span, prepared| {
                    if span.clip == owned.key.clip
                        && span.note == owned.key.note
                        && span.iteration == owned.key.iteration
                        && span.onset_beat == owned.onset_beat
                        && span.gate_end_beat == owned.gate_end_beat
                        && span.pitch == owned.pitch
                        && span.channel == owned.channel
                        && span.velocity == owned.velocity
                    {
                        sampler = Some(prepared);
                    }
                })
                .map_err(|e| SessionPlaybackError::Arrangement(e.0))?;
            sampler
        }
        RouteOwner::Session { clip, origin, .. } => candidate
            .session()
            .midi_clip_for_track(clip, release.track_id)
            .and_then(|clip| {
                let occurrence =
                    clip.occurrence_with_origin(owned.key.note, owned.key.iteration, origin)?;
                if clip.id != owned.key.clip
                    || occurrence.onset != owned.onset_beat
                    || occurrence.gate_end != owned.gate_end_beat
                    || occurrence.pitch != owned.pitch
                    || occurrence.channel != owned.channel
                    || occurrence.velocity != owned.velocity
                {
                    return None;
                }
                let bank = clip.instrument_template().note_bank();
                bank.index(owned.pitch, owned.velocity)
                    .and_then(|index| bank.sampler(index))
            }),
        _ => None,
    };
    let Some(PreparedMidiNote::Inline(target)) = target_sampler else {
        release.inline_tuning_owned = false;
        return Ok(());
    };
    let PreparedMidiNote::Inline(source) = release.voice.sampler() else {
        return Err(SessionPlaybackError::SharedAnalyticContext);
    };
    let age = previous
        .clocks
        .performance_frame
        .checked_sub(release.voice.start_frame())
        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
    let continued = target
        .continue_from(&source, age)
        .map_err(|_| SessionPlaybackError::Arrangement("inline tuning continuation was refused"))?;
    release
        .voice
        .set_sampler(PreparedMidiNote::Inline(continued));
    Ok(())
}

/// Strict-planner refusals for transitions whose history cannot carry over.
/// The live publication path replaces them with a restart at the cursor.
pub(crate) const MIDI_SOURCE_LAYOUT_CHANGED: &str = "midi source layout changed";

/// Transition refusals the live reset handoff replaces. Capacity, budget,
/// foreign-tail and source-custody refusals stay refusals: a restart would
/// not satisfy what they protect.
pub(in crate::session_playback::handoff) fn restartable(error: SessionPlaybackError) -> bool {
    match error {
        SessionPlaybackError::LatencyLayoutChanged
        | SessionPlaybackError::MutableInstrumentChase
        | SessionPlaybackError::MutableInstrumentActive
        | SessionPlaybackError::MutableInstrumentLoopBoundsActive
        | SessionPlaybackError::SourceHistoryUnavailable => true,
        SessionPlaybackError::Arrangement(message) => [
            MIDI_SOURCE_LAYOUT_CHANGED,
            COMPENSATED_TIMING_CHANGED,
            COMPENSATED_TAILS_CHANGED,
        ]
        .contains(&message),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restartable_classifies_transition_versus_custody_refusals() {
        assert!(restartable(SessionPlaybackError::LatencyLayoutChanged));
        assert!(restartable(SessionPlaybackError::MutableInstrumentChase));
        assert!(restartable(SessionPlaybackError::Arrangement(
            MIDI_SOURCE_LAYOUT_CHANGED
        )));
        assert!(restartable(SessionPlaybackError::Arrangement(
            COMPENSATED_TIMING_CHANGED
        )));
        assert!(restartable(SessionPlaybackError::Arrangement(
            COMPENSATED_TAILS_CHANGED
        )));
        assert!(!restartable(SessionPlaybackError::DeviceRuntime));
        assert!(!restartable(SessionPlaybackError::SharedAnalyticContext));
    }
}
