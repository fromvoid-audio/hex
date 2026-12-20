//! Arrangement-instrument handoff planning across live route transitions.

use super::*;

pub(in crate::session_playback::handoff) struct ArrangementInstrumentHandoff<'a> {
    pub(in crate::session_playback::handoff) revision: &'a PreparedRevision,
    pub(in crate::session_playback::handoff) releases: &'a mut Vec<ReleaseEntry>,
    pub(in crate::session_playback::handoff) suppressions: &'a mut Vec<MidiOccurrenceSuppression>,
    pub(in crate::session_playback::handoff) capacity: usize,
    pub(in crate::session_playback::handoff) arrangement_cut: u64,
    pub(in crate::session_playback::handoff) candidate_loop_end: Option<u64>,
    pub(in crate::session_playback::handoff) arrangement_instrument_changed: &'a [bool; MAX_TRACKS],
    pub(in crate::session_playback::handoff) track_map: &'a [usize; MAX_TRACKS],
    pub(in crate::session_playback::handoff) faded_instrument_track: Option<TrackId>,
    pub(in crate::session_playback::handoff) old_floor:
        Option<crate::midi_compile::InteractiveOnsetFloor>,
    pub(in crate::session_playback::handoff) carried_suppression_count: usize,
    pub(in crate::session_playback::handoff) powered_off_receivers: &'a [bool; MAX_TRACKS],
}

#[inline(never)]
pub(in crate::session_playback::handoff) fn handoff_arrangement_instrument_changes(
    candidate: ArrangementInstrumentHandoff<'_>,
    previous: &SessionPlayback,
    next_order: &mut u64,
) -> Result<(), SessionPlaybackError> {
    let ArrangementInstrumentHandoff {
        revision,
        releases,
        suppressions,
        capacity,
        arrangement_cut,
        candidate_loop_end,
        arrangement_instrument_changed,
        track_map,
        faded_instrument_track,
        old_floor,
        carried_suppression_count,
        powered_off_receivers,
    } = candidate;
    // Each track overwrites its own active prefix before reading it.
    let mut candidate_occurrences = [None; crate::midi_template::MIDI_SPAN_BUFFER_CAPACITY];
    for (old_index, _) in previous.route_state.routes.iter().enumerate() {
        let old_route =
            effective_midi_route(&previous.revision, &previous.route_state.routes, old_index)?;
        let changed = arrangement_instrument_changed
            .get(old_index)
            .copied()
            .unwrap_or(false);
        if faded_instrument_track == Some(old_route.id)
            || old_route.owner != RouteOwner::Arrangement
            || (!changed
                && (!previous.clocks.playing
                    || arrangement_cut != previous.clocks.arrangement_frame))
        {
            continue;
        }
        let Some(new_index) = track_map
            .get(old_index)
            .copied()
            .filter(|index| *index != usize::MAX)
        else {
            continue;
        };
        let old_track = previous
            .revision
            .arrangement()
            .tracks()
            .get(old_index)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        let new_track = revision
            .arrangement()
            .tracks()
            .get(new_index)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        let cut_frame = previous.clocks.arrangement_frame;
        let new_cut_frame = arrangement_cut;
        let analytic = shared_sources::track_has_analytic_source(revision, new_index);
        if !changed && !analytic {
            continue;
        }
        let wrap_frame = candidate_loop_end
            .map(|end| {
                end.checked_sub(new_cut_frame)
                    .and_then(|remaining| previous.clocks.performance_frame.checked_add(remaining))
                    .ok_or(SessionPlaybackError::ArithmeticOverflow)
            })
            .transpose()?;
        let until_wrap = |frame: u64| wrap_frame.map_or(frame, |wrap| frame.min(wrap));
        let mut candidate_occurrence_count = 0;
        if changed && analytic {
            let mut overflow = false;
            new_track
                .for_each_active_midi_span(new_cut_frame, None, |candidate, _| {
                    if let Some(slot) = candidate_occurrences.get_mut(candidate_occurrence_count) {
                        *slot = Some((
                            candidate.clip,
                            candidate.note,
                            candidate.iteration,
                            candidate.start,
                            candidate.gate_end,
                            candidate.end,
                        ));
                        candidate_occurrence_count += 1;
                    } else {
                        overflow = true;
                    }
                })
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            if overflow {
                return Err(SessionPlaybackError::ReleaseBankFull);
            }
            candidate_occurrences[..candidate_occurrence_count].sort_unstable_by_key(|entry| {
                entry.map(|(clip, note, iteration, _, _, _)| (clip, note, iteration))
            });
            // A repeated configuration edit can outlive the sampler which
            // first created this suppression. Extend an already-carried
            // occurrence to the current candidate's full end even when its
            // original copied voice has already completed.
            for (clip, note, iteration, _, _, candidate_end) in candidate_occurrences
                [..candidate_occurrence_count]
                .iter()
                .flatten()
                .copied()
            {
                let existing_index =
                    suppressions
                        .get(..carried_suppression_count)
                        .and_then(|carried| {
                            carried
                                .binary_search_by_key(
                                    &(old_route.id, clip, note, iteration, 0, None),
                                    |entry| {
                                        (
                                            entry.track,
                                            entry.clip,
                                            entry.note,
                                            entry.iteration,
                                            entry.loop_pass,
                                            entry.mutable_signature(),
                                        )
                                    },
                                )
                                .ok()
                        });
                let Some(index) = existing_index else {
                    continue;
                };
                let candidate_end =
                    candidate_loop_end.map_or(candidate_end, |end| candidate_end.min(end));
                let elapsed = candidate_end
                    .checked_sub(new_cut_frame)
                    .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                let candidate_end = previous
                    .clocks
                    .performance_frame
                    .checked_add(elapsed)
                    .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                if let Some(suppression) = suppressions.get_mut(index) {
                    suppression.until_frame =
                        until_wrap(suppression.until_frame.max(candidate_end));
                }
            }
        }
        if changed && shared_sources::track_has_analytic_source(&previous.revision, old_index) {
            if previous.clocks.playing {
                let mut failure = None;
                old_track
                    .for_each_active_midi_span(cut_frame, old_floor, |span, sampler| {
                        if span.start >= cut_frame {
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
                        let voice_result =
                            if source_powered_off(previous, powered_off_receivers, old_index)
                                || (arrangement_cut == previous.clocks.arrangement_frame
                                    && shared_sources::track_has_analytic_source(
                                        revision, new_index,
                                    ))
                            {
                                MidiReleaseVoice::from_finite_span_preserving_gate(
                                    span.start,
                                    span.gate_end,
                                    span.end,
                                    sampler.detach(&previous.analytic_state.analytic_continuations),
                                    cut_frame,
                                    previous.clocks.performance_frame,
                                )
                            } else {
                                MidiReleaseVoice::from_finite_span(
                                    span.start,
                                    span.gate_end,
                                    span.end,
                                    sampler.detach(&previous.analytic_state.analytic_continuations),
                                    cut_frame,
                                    previous.clocks.performance_frame,
                                )
                            };
                        let voice = match voice_result {
                            Ok(Some(voice)) => {
                                wrap_frame.map_or(voice, |wrap| voice.ending_by(wrap))
                            }
                            Ok(None) => return,
                            Err(_) => {
                                failure = Some(SessionPlaybackError::ArithmeticOverflow);
                                return;
                            }
                        };
                        let candidate = candidate_occurrences[..candidate_occurrence_count]
                            .binary_search_by(|entry| {
                                let Some((clip, note, iteration, _, _, _)) = entry else {
                                    return std::cmp::Ordering::Greater;
                                };
                                (*clip, *note, *iteration).cmp(&(key.clip, key.note, key.iteration))
                            })
                            .ok()
                            .and_then(|index| candidate_occurrences[index]);
                        let matching_candidate =
                            candidate.is_some_and(|(_, _, _, start, gate_end, _)| {
                                start == span.start && gate_end == span.gate_end
                            });
                        let candidate_end_frame = if matching_candidate {
                            let Some((_, _, _, _, _, candidate_end)) = candidate else {
                                failure = Some(SessionPlaybackError::ArithmeticOverflow);
                                return;
                            };
                            let candidate_end = candidate_loop_end
                                .map_or(candidate_end, |end| candidate_end.min(end));
                            let Some(elapsed) = candidate_end.checked_sub(new_cut_frame) else {
                                failure = Some(SessionPlaybackError::ArithmeticOverflow);
                                return;
                            };
                            let Some(end_frame) =
                                previous.clocks.performance_frame.checked_add(elapsed)
                            else {
                                failure = Some(SessionPlaybackError::ArithmeticOverflow);
                                return;
                            };
                            Some(end_frame)
                        } else {
                            None
                        };
                        if releases.len() >= capacity {
                            failure = Some(SessionPlaybackError::ReleaseBankFull);
                            return;
                        }
                        if let Err(error) = append_release(
                            releases,
                            capacity,
                            next_order,
                            ReleaseEntry {
                                timeline: ReleaseTimeline::Arrangement,
                                source_origin: ReleaseSourceOrigin::capture(
                                    &previous.revision,
                                    old_index,
                                ),
                                monitor_offset: 0,
                                location: match ReleaseLocation::new(new_index, None) {
                                    Ok(location) => location,
                                    Err(error) => {
                                        failure = Some(error);
                                        return;
                                    }
                                },
                                track_id: old_route.id,
                                order: 0,
                                mix: gain_recording::effective_mix(
                                    old_track,
                                    previous.clocks.arrangement_frame,
                                    previous.revision.gain_recording_track(),
                                    previous.capture_gain.live_gain.audible(),
                                ),
                                clip_gain: match super::super::clip_gain::at_cut(
                                    previous,
                                    old_index,
                                    old_route.owner,
                                    span.clip,
                                    previous.clocks.arrangement_frame,
                                    previous.clocks.performance_frame,
                                ) {
                                    Ok((gain, _)) => gain,
                                    Err(error) => {
                                        failure = Some(error);
                                        return;
                                    }
                                },
                                continuation: (matching_candidate
                                    && matches!(
                                        sampler,
                                        crate::midi_note_bank::PreparedMidiNote::Inline(_)
                                    )
                                    && inline_tuning_owner_matches(old_track, new_track)
                                    && previous.revision.arrangement().shared_contexts().tuning()
                                        != revision.arrangement().shared_contexts().tuning())
                                .then_some(SessionContinuation {
                                    key,
                                    onset_beat: span.onset_beat,
                                    gate_end_beat: span.gate_end_beat,
                                    pitch: span.pitch,
                                    channel: span.channel,
                                    velocity: span.velocity,
                                }),
                                inline_tuning_owned: matching_candidate
                                    && matches!(
                                        sampler,
                                        crate::midi_note_bank::PreparedMidiNote::Inline(_)
                                    )
                                    && inline_tuning_owner_matches(old_track, new_track)
                                    && previous.revision.arrangement().shared_contexts().tuning()
                                        != revision.arrangement().shared_contexts().tuning(),
                                voice,
                            },
                        ) {
                            failure = Some(error);
                            return;
                        }
                        if matching_candidate
                            && let Err(error) = add_or_extend_suppression(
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
                                    until_wrap(
                                        candidate_end_frame.map_or(voice.end_frame(), |end| {
                                            end.max(voice.end_frame())
                                        }),
                                    ),
                                ),
                            )
                        {
                            failure = Some(error);
                        }
                    })
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                if let Some(error) = failure {
                    return Err(error);
                }
            }
            // Increasing release can extend an already-finished past note
            // across the cut. Suppress every past candidate span while
            // playing, and every ended-gate span while paused, so dead
            // notes never resurrect as ghost tails.
            for (clip, note, iteration, start, gate_end, candidate_end) in candidate_occurrences
                [..candidate_occurrence_count]
                .iter()
                .flatten()
                .copied()
            {
                if start >= new_cut_frame || (!previous.clocks.playing && gate_end > new_cut_frame)
                {
                    continue;
                }
                let candidate_end =
                    candidate_loop_end.map_or(candidate_end, |end| candidate_end.min(end));
                let elapsed = candidate_end
                    .checked_sub(new_cut_frame)
                    .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                let until_frame = until_wrap(
                    previous
                        .clocks
                        .performance_frame
                        .checked_add(elapsed)
                        .ok_or(SessionPlaybackError::ArithmeticOverflow)?,
                );
                add_or_extend_suppression(
                    suppressions,
                    capacity,
                    MidiOccurrenceSuppression::analytic(
                        crate::mutable_instrument::MutableOccurrenceKey {
                            track: old_route.id,
                            clip,
                            note,
                            iteration,
                            loop_pass: 0,
                        },
                        until_frame,
                    ),
                )?;
            }
        } else if analytic {
            // Re-enabling an instrument must not chase notes already in
            // progress; exact-boundary and later onsets remain eligible.
            // The loop wrap ends this pass: the next pass is a new onset
            // and must sound (Pulse #4124).
            let mut failure = None;
            new_track
                .for_each_active_midi_span(new_cut_frame, None, |span, _| {
                    if span.start >= new_cut_frame {
                        return;
                    }
                    // A left repeat extension may introduce the release of a
                    // previous cycle whose onset never played. Keep the held
                    // cycle and all future onsets, suppress only the new past.
                    if !changed
                        && !previous
                            .revision
                            .midi_preview()
                            .get(span.clip)
                            .zip(revision.midi_preview().get(span.clip))
                            .is_some_and(|(old, new)| {
                                new.frame_start < old.frame_start
                                    && new.frame_end == old.frame_end
                                    && span.start < old.frame_start
                            })
                    {
                        return;
                    }
                    let end =
                        candidate_loop_end.map_or(span.end, |loop_end| span.end.min(loop_end));
                    let until_frame = match previous
                        .clocks
                        .performance_frame
                        .checked_add(end.saturating_sub(new_cut_frame))
                    {
                        Some(frame) => frame,
                        None => {
                            failure = Some(SessionPlaybackError::ArithmeticOverflow);
                            return;
                        }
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
            if let Some(error) = failure {
                return Err(error);
            }
        }
    }
    Ok(())
}
