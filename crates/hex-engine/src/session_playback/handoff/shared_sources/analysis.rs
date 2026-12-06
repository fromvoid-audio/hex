//! Shared-source continuity, mute-change, and release-audio planning helpers.

use super::*;

pub(in super::super) fn pending_unchanged_source_start(
    previous: &SessionPlayback,
    candidate: &PreparedRevision,
    track: TrackId,
    owner: RouteOwner,
) -> bool {
    let old = previous
        .route_state
        .routes
        .iter()
        .position(|route| route.id == track);
    let new = candidate
        .arrangement()
        .tracks()
        .iter()
        .position(|candidate| candidate.canonical_track_id() == Some(track));
    let same_binding = old.zip(new).is_some_and(|(old, new)| {
        previous.revision.source_routing().source(old) == candidate.source_routing().source(new)
    });
    same_binding
        && previous.clocks.playing
        && previous.clocks.interactive_start_frame == Some(previous.clocks.performance_frame)
        && matches!(owner, RouteOwner::Arrangement)
        && previous
            .route_state
            .routes
            .iter()
            .position(|route| route.id == track)
            .and_then(|index| {
                effective_midi_route(&previous.revision, &previous.route_state.routes, index).ok()
            })
            .is_some_and(|route| route.owner == owner && route.pending.is_none())
        && previous
            .revision
            .mutable_arrangement_sources_match(candidate, track)
}

/// A quiescent source may have completed a one-shot while its authored gate
/// still spans the cut. Exact canonical continuity can suppress that past
/// occurrence without manufacturing a new DSP dispatch or retaining a voice.
pub(in super::super) fn completed_unchanged_source(
    previous: &SessionPlayback,
    candidate: &PreparedRevision,
    track: TrackId,
    owner: RouteOwner,
) -> bool {
    let Some(index) = previous
        .route_state
        .routes
        .iter()
        .position(|route| route.id == track)
    else {
        return false;
    };
    let Some(receiver) = previous.revision.source_routing().receiver_index(index) else {
        return false;
    };
    let Some(runtime) = previous
        .mutable_instruments
        .get(receiver)
        .and_then(Option::as_ref)
    else {
        return false;
    };
    if !runtime.is_source_owner()
        || !runtime.source_has_rendered()
        || !runtime.committed_is_quiescent()
        || !previous.revision.arrangement().tracks()[index].source_input_enabled()
    {
        return false;
    }
    let Ok(route) = effective_midi_route(&previous.revision, &previous.route_state.routes, index)
    else {
        return false;
    };
    if route.pending.is_some() || route.owner != owner {
        return false;
    }
    match owner {
        RouteOwner::Arrangement => previous
            .revision
            .mutable_arrangement_sources_match(candidate, track),
        RouteOwner::Session { clip, .. } => crate::session_inventory::EffectiveSessionMidi::new(
            previous.revision.session(),
            previous.midi_admission.as_ref(),
        )
        .midi_clip_for_track(clip, track)
        .zip(candidate.session().midi_clip_for_track(clip, track))
        .is_some_and(|(old, new)| {
            old.track == new.track && old.scene == new.scene && old.source_content_matches(new)
        }),
        RouteOwner::SessionAudio { .. } | RouteOwner::Silence => false,
    }
}

/// Provider history adoption owns one source; contributor content and identity
/// stay independent of the receiver's local effect topology.
pub(in super::super) fn analytic_import_sources_match(
    candidate: &SessionPlayback,
    previous: &SessionPlayback,
    old_receiver: usize,
    new_receiver: usize,
) -> Result<bool, SessionPlaybackError> {
    let old = previous.revision.source_routing();
    let new = candidate.revision.source_routing();
    let Some(source) = old.source(old_receiver) else {
        return Ok(false);
    };
    if new.source(new_receiver) != Some(source)
        || !previous
            .revision
            .retained_source_identity_matches(&candidate.revision, source)
        || old.contributors(old_receiver).len() != new.contributors(new_receiver).len()
    {
        return Ok(false);
    }
    for &index in old.contributors(old_receiver) {
        let index = usize::from(index);
        let track = previous.route_state.routes[index].id;
        let Some(next) = candidate
            .route_state
            .routes
            .iter()
            .position(|route| route.id == track)
            .filter(|index| new.source(*index) == Some(source))
        else {
            return Ok(false);
        };
        if previous.revision.arrangement().tracks()[index].source_input_enabled()
            != candidate.revision.arrangement().tracks()[next].source_input_enabled()
        {
            return Ok(false);
        }
        let route = effective_midi_route(&previous.revision, &previous.route_state.routes, index)?;
        if route.pending.is_some() {
            return Ok(false);
        }
        let unchanged = match route.owner {
            RouteOwner::Arrangement => previous
                .revision
                .mutable_arrangement_sources_match(&candidate.revision, track),
            RouteOwner::Session { clip, .. } => {
                crate::session_inventory::EffectiveSessionMidi::new(
                    previous.revision.session(),
                    previous.midi_admission.as_ref(),
                )
                .midi_clip_for_track(clip, track)
                .zip(
                    crate::session_inventory::EffectiveSessionMidi::new(
                        candidate.revision.session(),
                        candidate.midi_admission.as_ref(),
                    )
                    .midi_clip_for_track(clip, track),
                )
                .is_some_and(|(old, new)| old.source_content_matches(&new))
            }
            RouteOwner::Silence | RouteOwner::SessionAudio { .. } => true,
        };
        if !unchanged {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Find removed, unbound or newly disabled source contributors before
/// reconciling owners. Track IDs are unique; an absent old source cannot
/// contribute a voice to release.
pub(in super::super) fn disconnected_contributors(
    previous: &PreparedRevision,
    candidate: &PreparedRevision,
) -> [Option<TrackId>; MAX_TRACKS] {
    std::array::from_fn(|old| {
        let old_track = previous.arrangement().tracks().get(old)?;
        let track = old_track.canonical_track_id()?;
        let source = previous.source_routing().source(old)?;
        let new = candidate
            .arrangement()
            .tracks()
            .iter()
            .position(|row| row.canonical_track_id() == Some(track));
        new.is_none_or(|index| {
            candidate.source_routing().source(index) != Some(source)
                || candidate.source_routing().receiver_index(index).is_none()
                || (old_track.source_input_enabled()
                    && !candidate.arrangement().tracks()[index].source_input_enabled())
        })
        .then_some(track)
    })
}

pub(in super::super) fn release_disconnected_contributors(
    runtime: &mut MutableInstrumentTrackRuntime,
    disconnected: &[Option<TrackId>; MAX_TRACKS],
    retained: &[Option<TrackId>; MAX_TRACKS],
    retained_live: &[Option<TrackId>; MAX_TRACKS],
    frame: u64,
) {
    runtime.reconcile_gate_deadlines_at(frame, |signature| {
        let track = Some(signature.key().track);
        (disconnected.contains(&track) && !retained.contains(&track)).then_some(frame)
    });
    for &track in disconnected.iter().flatten() {
        if !retained_live.contains(&Some(track)) {
            runtime.release_live_contributor(track);
        }
    }
}

/// Shared bindings whose contributor input was muted or restored in place.
pub(in super::super) fn contributor_mute_changes(
    previous: &SessionPlayback,
    candidate: &SessionPlayback,
) -> [Option<(TrackId, bool)>; MAX_TRACKS] {
    let old_revision = &previous.revision;
    let new_revision = &candidate.revision;
    if !old_revision.source_routing().has_shared_sources()
        || !new_revision.source_routing().has_shared_sources()
    {
        return [None; MAX_TRACKS];
    }
    std::array::from_fn(|index| {
        let old = old_revision.arrangement().tracks().get(index)?;
        let track = old.canonical_track_id()?;
        let source = old_revision.source_routing().source(index)?;
        let tracks = new_revision.arrangement().tracks();
        let next = if tracks
            .get(index)
            .is_some_and(|row| row.canonical_track_id() == Some(track))
        {
            index
        } else {
            tracks
                .iter()
                .position(|row| row.canonical_track_id() == Some(track))?
        };
        let old_receiver = old_revision.source_routing().receiver_index(index)?;
        let new_receiver = new_revision.source_routing().receiver_index(next)?;
        if !old_revision.source_routing().is_shared(index)
            || !new_revision.source_routing().is_shared(next)
            || new_revision.source_routing().source(next) != Some(source)
            || old_receiver == index
            || new_receiver == next
        {
            return None;
        }
        let enabled = new_revision.arrangement().tracks()[next].source_input_enabled();
        if old.source_input_enabled() == enabled {
            return None;
        }
        let old_receiver = old_revision
            .arrangement()
            .tracks()
            .get(old_receiver)?
            .canonical_track_id()?;
        let new_receiver = new_revision
            .arrangement()
            .tracks()
            .get(new_receiver)?
            .canonical_track_id()?;
        if old_receiver != new_receiver
            || !old_revision.retained_source_identity_matches(new_revision, source)
            || !old_revision.retained_source_configuration_matches_on_callback(new_revision, source)
        {
            return None;
        }
        let old_route =
            effective_midi_route(old_revision, &previous.route_state.routes, index).ok()?;
        let new_route =
            effective_midi_route(new_revision, &candidate.route_state.routes, next).ok()?;
        if old_route.owner != new_route.owner || old_route.pending != new_route.pending {
            return None;
        }
        let same_content = match old_route.owner {
            RouteOwner::Arrangement => {
                old_revision.bounded_mutable_arrangement_sources_match(new_revision, track, 64)
            }
            RouteOwner::Session { clip, .. } => {
                let old_midi = crate::session_inventory::EffectiveSessionMidi::new(
                    old_revision.session(),
                    previous.midi_admission.as_ref(),
                );
                let new_midi = crate::session_inventory::EffectiveSessionMidi::new(
                    new_revision.session(),
                    candidate.midi_admission.as_ref(),
                );
                old_midi
                    .midi_clip_for_track(clip, track)
                    .zip(new_midi.midi_clip_for_track(clip, track))
                    .is_some_and(|(old, new)| old.source_content_matches(&new))
            }
            RouteOwner::SessionAudio { .. } | RouteOwner::Silence => false,
        };
        same_content.then_some((track, !enabled))
    })
}

pub(in super::super) fn track_has_analytic_source(
    revision: &PreparedRevision,
    index: usize,
) -> bool {
    let track = &revision.arrangement().tracks()[index];
    track.has_instrument_source()
        && track.source_input_enabled()
        && if track.source_id().is_some() {
            revision
                .source_routing()
                .receiver_index(index)
                .and_then(|receiver| revision.arrangement().tracks().get(receiver))
                .is_some_and(crate::Track::instrument_slot_enabled)
        } else {
            track.instrument_enabled()
        }
}

/// Contributors store their own MIDI, but the receiver owns the bypass bit.
/// Give each Arrangement contributor the same release and onset suppression
/// as the receiver when that bit changes.
pub(in super::super) fn shared_analytic_bypass_changed(
    old: &PreparedRevision,
    old_index: usize,
    new: &PreparedRevision,
    new_index: usize,
) -> bool {
    if old.source_routing().source(old_index) != new.source_routing().source(new_index)
        || !(old.source_routing().is_shared(old_index) || new.source_routing().is_shared(new_index))
    {
        return false;
    }
    let receiver = |revision: &PreparedRevision, index| {
        revision
            .source_routing()
            .receiver_index(index)
            .map(|receiver| {
                let track = &revision.arrangement().tracks()[receiver];
                (track.instrument_id, track.instrument_bypassed)
            })
    };
    matches!(receiver(old, old_index).zip(receiver(new, new_index)),
        Some(((Some(old_device), old_bypassed), (Some(new_device), new_bypassed)))
            if old_device == new_device && old_bypassed != new_bypassed)
        && (track_has_analytic_source(old, old_index) || track_has_analytic_source(new, new_index))
}

pub(in super::super) struct ReleaseAudioPlan {
    pub(in super::super) current_receiver: Option<usize>,
    pub(in super::super) old_receiver: Option<usize>,
}
/// The entry's recorded source origin is authoritative. A current configuration
/// follows the new receiver as one summed generator; a detached configuration
/// keeps the old receiver suffix once for all of its contributor voices.
pub(in super::super) fn plan_release_audio_owner(
    release: &mut ReleaseEntry,
    previous: &SessionPlayback,
    candidate: &PreparedRevision,
    analytic_owner_matches: &[bool; MAX_TRACKS],
    source_continues: bool,
) -> Result<ReleaseAudioPlan, SessionPlaybackError> {
    let Some(mut origin) = release.source_origin else {
        return Ok(ReleaseAudioPlan {
            current_receiver: None,
            old_receiver: previous
                .route_state
                .routes
                .iter()
                .position(|route| route.id == release.track_id),
        });
    };
    if !origin.follows_current_configuration {
        return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
            "detached source release has no captured receiver suffix",
        ));
    }
    let old_receiver = previous
        .route_state
        .routes
        .iter()
        .position(|route| route.id == origin.receiver)
        .ok_or(SessionPlaybackError::RevisionTrackMismatch)?;
    let current_receiver = candidate
        .arrangement()
        .tracks()
        .iter()
        .enumerate()
        .find(|(index, track)| {
            candidate.source_routing().source(*index) == Some(origin.source)
                && track.receives_source_audio()
        })
        .map(|(index, _)| index);
    let continued_context = previous
        .revision
        .arrangement()
        .shared_contexts()
        .index_for_source(origin.source)
        .is_some_and(|index| analytic_owner_matches[usize::from(index)]);
    // Inline tuning continuations already prove the same device/source owner
    // and preserve its gate. A project tuning change alone must not detach that
    // still-owned voice into an old receiver suffix and release it early.
    let inline_tuning = release.inline_tuning_owned
        && current_receiver.is_some_and(|receiver| {
            inline_tuning_owner_matches(
                &previous.revision.arrangement().tracks()[old_receiver],
                &candidate.arrangement().tracks()[receiver],
            )
        });
    // A compatible source effect stage has already verified the explicit
    // prepared generator. Keep its held voices on the new source input;
    // a dry detached copy would bypass the transferred effect history.
    let follows = source_continues
        || previous
            .revision
            .retained_source_configuration_matches(candidate, origin.source)
        || continued_context
        || inline_tuning;
    if follows && let Some(receiver) = current_receiver {
        origin.receiver = candidate.arrangement().tracks()[receiver]
            .canonical_track_id()
            .ok_or(SessionPlaybackError::RevisionTrackMismatch)?;
        release.source_origin = Some(origin);
        release.mix = gain_recording::effective_mix(
            &candidate.arrangement().tracks()[receiver],
            previous.clocks.arrangement_frame,
            candidate.gain_recording_track(),
            None,
        );
        return Ok(ReleaseAudioPlan {
            current_receiver: Some(receiver),
            old_receiver: Some(old_receiver),
        });
    }
    origin.follows_current_configuration = false;
    release.source_origin = Some(origin);
    let source_track = &previous.revision.arrangement().tracks()[old_receiver];
    if !source_track.instrument_bypassed {
        release.clip_gain *= f64::from(source_track.instrument_output_gain);
    }
    release.mix = gain_recording::detached_mix(
        previous,
        &previous.revision.arrangement().tracks()[old_receiver],
        old_receiver,
        previous.clocks.arrangement_frame,
    );
    Ok(ReleaseAudioPlan {
        current_receiver: None,
        old_receiver: Some(old_receiver),
    })
}

pub(super) fn analytic_source_has_precut(
    revision: &PreparedRevision,
    admission: Option<&crate::session_inventory::PreparedSessionMidiAdmission>,
    previous: &SessionPlayback,
    receiver: usize,
    spans: &mut MidiSpanBuffer,
) -> Result<bool, SessionPlaybackError> {
    for &index in revision.source_routing().contributors(receiver) {
        let index = usize::from(index);
        let track = &revision.arrangement().tracks()[index];
        if !track.source_input_enabled() {
            continue;
        }
        let id = track
            .canonical_track_id()
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        let old_index = previous
            .route_state
            .routes
            .iter()
            .position(|route| route.id == id);
        let owner = old_index
            .map(|old| effective_midi_route(&previous.revision, &previous.route_state.routes, old))
            .transpose()?
            .map_or(RouteOwner::Arrangement, |route| route.owner);
        match owner {
            RouteOwner::Arrangement => {
                let mut past = false;
                track
                    .for_each_active_midi_span(
                        previous.clocks.arrangement_frame,
                        None,
                        |span, _| {
                            past |= span.start < previous.clocks.arrangement_frame;
                        },
                    )
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                if past {
                    return Ok(true);
                }
            }
            RouteOwner::Session { clip, origin, .. } => {
                let Some(clip) = crate::session_inventory::EffectiveSessionMidi::new(
                    revision.session(),
                    admission,
                )
                .midi_clip_for_track(clip, id) else {
                    continue;
                };
                let frame = previous.clocks.performance_frame;
                let end = frame
                    .checked_add(1)
                    .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                let clock = timing_view_for(
                    revision.session(),
                    previous.periodic_tempo(),
                    previous.clocks.anchor,
                );
                if let Some(floor) = old_index.and_then(|old| previous.historical_floor_for(old)) {
                    clip.instrument_template()
                        .query_after_onset_with_origin(origin, &clock, frame, end, spans, floor)
                } else {
                    clip.instrument_template()
                        .query_with_origin(origin, &clock, frame, end, spans)
                }
                .map_err(SessionPlaybackError::Midi)?;
                if spans.spans().any(|span| span.start_frame < frame) {
                    return Ok(true);
                }
            }
            RouteOwner::SessionAudio { .. } | RouteOwner::Silence => {}
        }
    }
    Ok(false)
}
