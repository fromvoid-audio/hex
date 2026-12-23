//! Session MIDI route handoff planning, proof deadlines, and suppression tracking.

use super::*;

pub(in crate::session_playback::handoff) struct SessionMidiRouteHandoff<'a> {
    pub(in crate::session_playback::handoff) revision: &'a PreparedRevision,
    pub(in crate::session_playback::handoff) midi_admission:
        Option<&'a crate::session_inventory::PreparedSessionMidiAdmission>,
    pub(in crate::session_playback::handoff) spans: &'a mut MidiSpanBuffer,
    pub(in crate::session_playback::handoff) releases: &'a mut Vec<ReleaseEntry>,
    pub(in crate::session_playback::handoff) suppressions: &'a mut Vec<MidiOccurrenceSuppression>,
    pub(in crate::session_playback::handoff) capacity: usize,
    pub(in crate::session_playback::handoff) midi_route_changed: &'a [bool; MAX_TRACKS],
    pub(in crate::session_playback::handoff) track_map: &'a [usize; MAX_TRACKS],
    pub(in crate::session_playback::handoff) powered_off_receivers: &'a [bool; MAX_TRACKS],
    pub(in crate::session_playback::handoff) analytic_owner_matches: &'a [bool; MAX_TRACKS],
}

#[inline(never)]
pub(in crate::session_playback::handoff) fn handoff_session_midi_route_changes(
    candidate: SessionMidiRouteHandoff<'_>,
    previous: &SessionPlayback,
    old_clock: &SessionTimingView<'_>,
    candidate_timing: &SessionTimingView<'_>,
    next_order: &mut u64,
) -> Result<(), SessionPlaybackError> {
    let SessionMidiRouteHandoff {
        revision,
        midi_admission,
        spans,
        releases,
        suppressions,
        capacity,
        midi_route_changed,
        track_map,
        powered_off_receivers,
        analytic_owner_matches,
    } = candidate;
    for (old_index, _) in previous.route_state.routes.iter().enumerate() {
        let old_route =
            effective_midi_route(&previous.revision, &previous.route_state.routes, old_index)?;
        if !midi_route_changed.get(old_index).copied().unwrap_or(false) {
            continue;
        }
        let RouteOwner::Session { clip, origin, .. } = old_route.owner else {
            continue;
        };
        let old_clip = crate::session_inventory::EffectiveSessionMidi::new(
            previous.revision.session(),
            previous.midi_admission.as_ref(),
        )
        .midi_clip_for_track(clip, old_route.id)
        .ok_or(SessionPlaybackError::UnknownClip)?;
        let end = previous
            .clocks
            .performance_frame
            .checked_add(1)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        let old_template = old_clip.instrument_template();
        if previous.clocks.playing
            && old_clip.instrument_enabled()
            && !old_template.is_event_source()
        {
            if let Some(floor) = previous.historical_floor_for(old_index) {
                old_template
                    .query_after_onset_with_origin_and_note_chase(
                        origin,
                        old_clock,
                        (previous.clocks.performance_frame, end),
                        spans,
                        floor,
                        old_route.owner.note_chase(),
                    )
                    .map_err(SessionPlaybackError::Midi)?;
            } else {
                old_template
                    .query_with_origin_and_note_chase(
                        origin,
                        old_clock,
                        (previous.clocks.performance_frame, end),
                        spans,
                        old_route.owner.note_chase(),
                    )
                    .map_err(SessionPlaybackError::Midi)?;
            }
            for span in spans.spans().copied() {
                // A note whose onset is exactly the publication boundary
                // belongs to the candidate graph; it has not yet sounded
                // under the old instrument configuration.
                if span.start_frame >= previous.clocks.performance_frame {
                    continue;
                }
                let key = ContinuationKey {
                    clip: span.clip,
                    note: span.note,
                    iteration: span.iteration,
                };
                if is_suppressed(previous, old_route.id, key) {
                    continue;
                }
                let candidate_clip = crate::session_inventory::EffectiveSessionMidi::new(
                    revision.session(),
                    midi_admission,
                )
                .midi_clip_for_track(clip, old_route.id);
                let candidate_occurrence = candidate_clip
                    .filter(|candidate| {
                        candidate.track == old_route.id && candidate.instrument_enabled()
                    })
                    .and_then(|candidate| {
                        candidate.occurrence_with_origin(span.note, span.iteration, origin)
                    });
                let matches = candidate_occurrence.is_some_and(|occurrence| {
                    occurrence.onset == span.onset_beat
                        && occurrence.gate_end == span.gate_end_beat
                        && occurrence.pitch == span.pitch
                        && occurrence.channel == span.channel
                        && occurrence.velocity == span.velocity
                });
                let mapped_gate = if source_powered_off(previous, powered_off_receivers, old_index)
                {
                    // Device power fades the original waveform independently
                    // of the instrument's authored MIDI note-off envelope.
                    Some(span.gate_end_frame)
                } else if matches && span.gate_end_frame > previous.clocks.performance_frame {
                    Some(
                        candidate_timing
                            .beat_to_frame(span.gate_end_beat)
                            .map_err(|_| SessionPlaybackError::TempoConversion)?,
                    )
                } else {
                    None
                };
                let Some(mut voice) = span
                    .reconcile_at(previous.clocks.performance_frame, mapped_gate, old_template)
                    .map_err(|_| SessionPlaybackError::ArithmeticOverflow)?
                else {
                    continue;
                };
                // A historical floor can also bridge unchanged owned
                // occurrences on other tracks. Keep those current only
                // after proving occurrence AND actual instrument law.
                let compatible_owner = previous
                    .revision
                    .analytic_context_for_track(old_route.id)
                    .is_some_and(|index| analytic_owner_matches[usize::from(index)]);
                if !matches || !compatible_owner {
                    voice.detach(&previous.analytic_state.analytic_continuations);
                }
                if releases.len() >= capacity {
                    return Err(SessionPlaybackError::ReleaseBankFull);
                }
                let new_index = track_map
                    .get(old_index)
                    .copied()
                    .filter(|index| *index != usize::MAX);
                let track_index = new_index.unwrap_or(usize::MAX);
                let old_track = previous
                    .revision
                    .arrangement()
                    .tracks()
                    .get(old_index)
                    .ok_or(SessionPlaybackError::UnknownTrack)?;
                let mix = gain_recording::effective_mix(
                    old_track,
                    previous.clocks.arrangement_frame,
                    previous.revision.gain_recording_track(),
                    previous.capture_gain.live_gain.audible(),
                );
                let continuation = matches.then_some(SessionContinuation {
                    key,
                    onset_beat: span.onset_beat,
                    gate_end_beat: span.gate_end_beat,
                    pitch: span.pitch,
                    channel: span.channel,
                    velocity: span.velocity,
                });
                append_release(
                    releases,
                    capacity,
                    next_order,
                    ReleaseEntry {
                        timeline: ReleaseTimeline::Session,
                        source_origin: ReleaseSourceOrigin::capture(&previous.revision, old_index),
                        monitor_offset: 0,
                        location: ReleaseLocation::new(track_index, None)?,
                        track_id: old_route.id,
                        order: 0,
                        mix,
                        clip_gain: super::super::clip_gain::at_cut(
                            previous,
                            old_index,
                            old_route.owner,
                            span.clip,
                            previous.clocks.arrangement_frame,
                            previous.clocks.performance_frame,
                        )?
                        .0,
                        continuation,
                        inline_tuning_owned: matches
                            && matches!(
                                voice.sampler(),
                                crate::midi_note_bank::PreparedMidiNote::Inline(_)
                            )
                            && revision
                                .arrangement()
                                .tracks()
                                .get(track_index)
                                .is_some_and(|target| {
                                    inline_tuning_owner_matches(old_track, target)
                                })
                            && previous.revision.arrangement().shared_contexts().tuning()
                                != revision.arrangement().shared_contexts().tuning(),
                        voice,
                    },
                )?;
                if continuation.is_some() {
                    add_or_extend_suppression(
                        suppressions,
                        capacity,
                        MidiOccurrenceSuppression::analytic(
                            crate::mutable_instrument::MutableOccurrenceKey {
                                track: old_route.id,
                                clip: key.clip,
                                note: key.note,
                                iteration: key.iteration,
                                loop_pass: 0,
                            },
                            voice.end_frame(),
                        ),
                    )?;
                }
            }
        }
    }
    Ok(())
}

pub(in crate::session_playback::handoff) fn source_powered_off(
    previous: &SessionPlayback,
    powered_off_receivers: &[bool; MAX_TRACKS],
    contributor: usize,
) -> bool {
    let receiver = previous
        .revision
        .source_routing()
        .receiver_index(contributor)
        .unwrap_or(contributor);
    powered_off_receivers[receiver]
}

pub(in crate::session_playback::handoff) fn is_suppressed(
    playback: &SessionPlayback,
    track: TrackId,
    key: ContinuationKey,
) -> bool {
    let target = (track, key.clip, key.note, key.iteration, 0);
    let start = playback.route_state.suppressions.partition_point(|entry| {
        (
            entry.track,
            entry.clip,
            entry.note,
            entry.iteration,
            entry.loop_pass,
        ) < target
    });
    playback.route_state.suppressions[start..]
        .iter()
        .take_while(|entry| {
            (
                entry.track,
                entry.clip,
                entry.note,
                entry.iteration,
                entry.loop_pass,
            ) == target
        })
        .any(|entry| {
            entry.mutable_signature().is_none()
                && entry.until_frame > playback.clocks.performance_frame
        })
}

pub(in crate::session_playback::handoff) fn mutable_proof_deadline(
    playback: &SessionPlayback,
    track: TrackId,
    signature: crate::mutable_instrument::MutableOccurrenceSignature,
) -> Option<u64> {
    let mut deadline = None;
    if let Some(index) = playback
        .route_state
        .routes
        .iter()
        .position(|route| route.id == track)
    {
        let index = playback
            .revision
            .source_routing()
            .receiver_index(index)
            .unwrap_or(index);
        for proof in playback
            .mutable_instruments
            .get(index)
            .and_then(Option::as_ref)
            .into_iter()
            .flat_map(|runtime| runtime.proofs())
        {
            if proof.signature == signature
                && proof.onset_frame < playback.clocks.performance_frame
                && proof.quiet_deadline_frame > playback.clocks.performance_frame
            {
                deadline = Some(deadline.map_or(proof.quiet_deadline_frame, |current: u64| {
                    current.max(proof.quiet_deadline_frame)
                }));
            }
        }
    }
    for tail in playback.tails.mutable_instruments.iter().flatten() {
        for proof in tail.runtime.proofs() {
            if proof.signature == signature
                && proof.onset_frame < playback.clocks.performance_frame
                && proof.quiet_deadline_frame > playback.clocks.performance_frame
            {
                deadline = Some(deadline.map_or(proof.quiet_deadline_frame, |current: u64| {
                    current.max(proof.quiet_deadline_frame)
                }));
            }
        }
    }
    deadline
}

/// Between wraps the Arrangement cursor advances one frame per performance
/// frame. Existing gates and tails can retain their sample deadlines when
/// the canonical map and sources match and every deadline precedes both
/// possible wraps. Session routes and live sources use a different clock.
pub(in crate::session_playback::handoff) fn arrangement_voices_finish_before_loop_edit_wrap(
    candidate: &SessionPlayback,
    previous: &SessionPlayback,
) -> bool {
    if previous.live_input.computer_keyboard.is_some()
        || candidate.live_input.computer_keyboard.is_some()
        || candidate.revision.arrangement().main_latency_frames() != 0
        || previous.revision.arrangement().main_latency_frames() != 0
        || previous
            .tails
            .mutable_instruments
            .iter()
            .any(Option::is_some)
    {
        return false;
    }
    let boundary = [previous.loop_region(), candidate.loop_region()]
        .into_iter()
        .flatten()
        .filter(|region| region.enabled())
        .map(hex_project::LoopRegion::end)
        .min()
        .unwrap_or(u64::MAX);
    let Some(wrap_deadline) = boundary
        .checked_sub(previous.clocks.arrangement_frame)
        .filter(|remaining| *remaining > 0)
        .and_then(|remaining| previous.clocks.performance_frame.checked_add(remaining))
    else {
        return false;
    };
    for playback in [previous, candidate] {
        for (index, route) in playback.route_state.routes.iter().enumerate() {
            if route.owner != RouteOwner::Arrangement
                || route.pending.is_some()
                || playback.revision.source_routing().is_shared(index)
            {
                return false;
            }
        }
    }
    previous
        .mutable_instruments
        .iter()
        .enumerate()
        .all(|(index, runtime)| {
            let Some(runtime) = runtime else {
                return true;
            };
            let Some(route) = previous.route_state.routes.get(index) else {
                return false;
            };
            previous
                .revision
                .mutable_arrangement_track_matches(&candidate.revision, route.id)
                && !runtime.has_committed_live_occurrences()
                && runtime.proofs().all(|proof| {
                    proof.signature.key().loop_pass == previous.clocks.arrangement_loop_pass
                        && proof.gate_end_frame < wrap_deadline
                        && proof.quiet_deadline_frame < wrap_deadline
                })
        })
}

/// Whether every proof belongs to a donor Arrangement route, so an edited
/// base map can cut each held gate at the cut (Pulse #4117).
pub(in crate::session_playback::handoff) fn arrangement_only_proofs(
    previous: &SessionPlayback,
    runtime: &MutableInstrumentTrackRuntime,
) -> bool {
    runtime.proofs().all(|proof| {
        let track = proof.signature.key().track;
        previous
            .route_state
            .routes
            .iter()
            .position(|route| route.id == track)
            .is_some_and(|index| {
                effective_midi_route(&previous.revision, &previous.route_state.routes, index)
                    .is_ok_and(|route| route.owner == RouteOwner::Arrangement)
            })
    })
}

pub(in crate::session_playback::handoff) fn mutable_key_has_live_proof(
    playback: &SessionPlayback,
    track: TrackId,
    key: crate::mutable_instrument::MutableOccurrenceKey,
) -> bool {
    let matches_key = |proof: crate::mutable_instrument::MutableOccurrence| {
        proof.signature.matches_current_key(key)
            && proof.onset_frame < playback.clocks.performance_frame
            && proof.quiet_deadline_frame > playback.clocks.performance_frame
    };
    playback
        .route_state
        .routes
        .iter()
        .position(|route| route.id == track)
        .map(|index| {
            playback
                .revision
                .source_routing()
                .receiver_index(index)
                .unwrap_or(index)
        })
        .and_then(|index| playback.mutable_instruments.get(index))
        .and_then(Option::as_ref)
        .is_some_and(|runtime| runtime.proofs().any(matches_key))
        || playback
            .tails
            .mutable_instruments
            .iter()
            .flatten()
            .any(|tail| tail.runtime.proofs().any(matches_key))
}

pub(in crate::session_playback::handoff) fn add_or_extend_suppression(
    suppressions: &mut Vec<MidiOccurrenceSuppression>,
    capacity: usize,
    entry: MidiOccurrenceSuppression,
) -> Result<(), SessionPlaybackError> {
    if let Some(existing) = suppressions.iter_mut().find(|existing| {
        (
            existing.track,
            existing.clip,
            existing.note,
            existing.iteration,
            existing.loop_pass,
            existing.mutable_signature(),
        ) == (
            entry.track,
            entry.clip,
            entry.note,
            entry.iteration,
            entry.loop_pass,
            entry.mutable_signature(),
        )
    }) {
        existing.merge_expiry_and_cutoff(entry);
        return Ok(());
    }
    if suppressions.len() >= capacity {
        return Err(SessionPlaybackError::ReleaseBankFull);
    }
    suppressions.push(entry);
    Ok(())
}
