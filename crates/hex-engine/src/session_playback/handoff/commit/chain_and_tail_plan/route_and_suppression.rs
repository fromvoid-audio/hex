//! Per-track route mapping, analytic suppression carrying/remapping, and release scratch preparation.
use super::super::super::*;
use super::mutable_chase::MutableChasePlan;
use super::timing_and_continuity::TimingAndContinuityPlan;

mod suppressions;

pub(super) struct RouteAndSuppressionInput<'a> {
    pub(super) confirmed_insert: bool,
    pub(super) continuous_insert: bool,
    pub(super) midi_layout_changed: bool,
    pub(super) foreign_handoff: &'a foreign_arrangement::Handoff,
}

pub(in super::super) struct RouteAndSuppressionPlan {
    pub(in super::super) candidate_route_floors: [Option<BeatTime>; MAX_TRACKS],
    pub(in super::super) report: SessionHandoffReport,
    pub(in super::super) source_changed: bool,
    pub(in super::super) midi_route_changed: [bool; MAX_TRACKS],
    pub(in super::super) next_order: u64,
    pub(in super::super) track_map: [usize; MAX_TRACKS],
    pub(in super::super) arrangement_instrument_changed: [bool; MAX_TRACKS],
    pub(in super::super) powered_off_receivers: [bool; MAX_TRACKS],
    pub(in super::super) faded_instrument_track: Option<TrackId>,
}

impl RouteAndSuppressionPlan {
    /// Reuse the canonical ID match from route planning through validation
    /// and transfer. A removed track has no destination, even if its old
    /// slot has already been filled by another track.
    pub(in super::super) fn candidate_index(&self, old_index: usize) -> Option<usize> {
        self.track_map
            .get(old_index)
            .copied()
            .filter(|&index| index != usize::MAX)
    }

    pub(in super::super) fn empty() -> Self {
        Self {
            candidate_route_floors: [None; MAX_TRACKS],
            report: SessionHandoffReport {
                cancelled_pending: [None; MAX_TRACKS],
                cancelled_pending_len: 0,
                restarted_midi_chase: false,
                tail_cuts: TailCuts::default(),
                running_audio_restart: false,
            },
            source_changed: false,
            midi_route_changed: [false; MAX_TRACKS],
            next_order: 0,
            track_map: [usize::MAX; MAX_TRACKS],
            arrangement_instrument_changed: [false; MAX_TRACKS],
            powered_off_receivers: [false; MAX_TRACKS],
            faded_instrument_track: None,
        }
    }
}

impl SessionPlayback {
    #[inline(never)]
    pub(super) fn plan_routes_and_suppressions_into(
        &mut self,
        previous: &Self,
        timing: &TimingAndContinuityPlan,
        chase: &MutableChasePlan,
        input: RouteAndSuppressionInput<'_>,
        drop_analytic_suppressions: &mut [bool; MAX_TRACKS],
        out: &mut RouteAndSuppressionPlan,
    ) -> Result<(), SessionPlaybackError> {
        let RouteAndSuppressionInput {
            confirmed_insert,
            continuous_insert,
            midi_layout_changed,
            foreign_handoff,
        } = input;
        let old_frame = timing.old_frame;
        let old_floor = timing.old_floor;
        let old_beat = timing.old_beat;
        let timing_changed = timing.timing_changed;
        let analytic_new_for_old = &timing.analytic_new_for_old;
        let mutable_retarget_new_for_old = &timing.mutable_retarget_new_for_old;
        let analytic_imported_old = &timing.analytic_imported_old;
        let candidate_timing = timing.candidate_timing(&self.revision);
        self.scratch
            .routes
            .copy_from_slice(&self.route_state.routes);
        let candidate_route_floors = &mut out.candidate_route_floors;
        candidate_route_floors.fill(None);
        let report = &mut out.report;
        report.cancelled_pending.fill(None);
        report.cancelled_pending_len = 0;
        report.running_audio_restart = false;
        let mut source_changed = timing_changed;
        // Instrument-only edits are route-local. Source or timing edits keep
        // the established global historical floor and carry every active
        // Session MIDI route across it.
        let midi_route_changed = &mut out.midi_route_changed;
        midi_route_changed.fill(timing_changed);
        // Keep analytic suppressions across pure instrument parameter edits on
        // the same Session clip (including Pause suppressions). Drop them only
        // when the clip/track is removed, its note content changes, or timing
        // remaps the route's clock (which re-derives active suppressions below).
        drop_analytic_suppressions.fill(timing_changed);
        self.scratch.releases.clear();
        let mut next_order = previous.route_state.release_order;
        let track_map = &mut out.track_map;
        track_map.fill(usize::MAX);
        let arrangement_instrument_changed = &mut out.arrangement_instrument_changed;
        arrangement_instrument_changed.fill(false);
        for (old_index, _) in previous.route_state.routes.iter().enumerate() {
            let old_route =
                effective_midi_route(&previous.revision, &previous.route_state.routes, old_index)?;
            let Some(new_index) =
                super::matching_route(&self.route_state.routes, old_index, old_route.id)
            else {
                if matches!(
                    old_route.owner,
                    RouteOwner::Session { .. } | RouteOwner::SessionAudio { .. }
                ) {
                    source_changed = true;
                    if matches!(old_route.owner, RouteOwner::Session { .. }) {
                        if let Some(changed) = midi_route_changed.get_mut(old_index) {
                            *changed = true;
                        }
                        if let Some(drop_entry) = drop_analytic_suppressions.get_mut(old_index) {
                            *drop_entry = true;
                        }
                    }
                } else if previous.clocks.playing
                    && matches!(old_route.owner, RouteOwner::Arrangement)
                {
                    let old_track = previous
                        .revision
                        .arrangement()
                        .tracks()
                        .get(old_index)
                        .ok_or(SessionPlaybackError::UnknownTrack)?;
                    let mut failure = None;
                    old_track
                        .for_each_active_midi_span(old_frame, old_floor, |span, sampler| {
                            let key = ContinuationKey {
                                clip: span.clip,
                                note: span.note,
                                iteration: span.iteration,
                            };
                            // This occurrence was already copied to a release bank
                            // by an earlier instrument handoff. Removing the track
                            // must carry that release, not recapture its source span.
                            if is_suppressed(previous, old_route.id, key) {
                                return;
                            }
                            let voice = MidiReleaseVoice::from_finite_span(
                                span.start,
                                span.gate_end,
                                span.end,
                                sampler.detach(&previous.analytic_state.analytic_continuations),
                                previous.clocks.arrangement_frame,
                                previous.clocks.performance_frame,
                            );
                            match voice {
                                Ok(Some(voice)) => {
                                    if let Err(error) = append_release(
                                        &mut self.scratch.releases,
                                        self.route_state.release_capacity,
                                        &mut next_order,
                                        ReleaseEntry {
                                            timeline: ReleaseTimeline::Arrangement,
                                            source_origin: ReleaseSourceOrigin::capture(
                                                &previous.revision,
                                                old_index,
                                            ),
                                            monitor_offset: 0,
                                            location: match ReleaseLocation::new(usize::MAX, None) {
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
                                            continuation: None,
                                            inline_tuning_owned: false,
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
                                            voice,
                                        },
                                    ) {
                                        failure = Some(error);
                                    }
                                }
                                Ok(None) => {}
                                Err(_) => failure = Some(SessionPlaybackError::ArithmeticOverflow),
                            }
                        })
                        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                    if let Some(error) = failure {
                        return Err(error);
                    }
                }
                if old_route.pending.is_some()
                    && report.cancelled_pending_len < report.cancelled_pending.len()
                {
                    report.cancelled_pending[report.cancelled_pending_len] = Some(old_route.id);
                    report.cancelled_pending_len += 1;
                }
                continue;
            };
            let Some(route) = self.scratch.routes.get_mut(new_index) else {
                return Err(SessionPlaybackError::UnknownTrack);
            };
            let Some(mapped_index) = track_map.get_mut(old_index) else {
                return Err(SessionPlaybackError::RevisionTrackMismatch);
            };
            *mapped_index = new_index;
            let retained_foreign_session = foreign_handoff.carries_held_session_from(old_index);
            if retained_foreign_session
                || previous
                    .revision
                    .source_routing()
                    .source(old_index)
                    .is_some()
                || self.revision.source_routing().source(new_index).is_some()
            {
                route.current_incarnation = old_route.current_incarnation;
                route.current_first_frame = old_route.current_first_frame;
            }
            if old_route.owner == RouteOwner::Arrangement {
                let old_track = previous
                    .revision
                    .arrangement()
                    .tracks()
                    .get(old_index)
                    .ok_or(SessionPlaybackError::UnknownTrack)?;
                let new_track = self
                    .revision
                    .arrangement()
                    .tracks()
                    .get(new_index)
                    .ok_or(SessionPlaybackError::UnknownTrack)?;
                let carried_by_retarget = mutable_retarget_new_for_old
                    .get(old_index)
                    .is_some_and(|candidate_index| *candidate_index == new_index)
                    || analytic_imported_old[old_index];
                let analytic_retarget = previous
                    .revision
                    .analytic_context_for_track(old_route.id)
                    .is_some_and(|index| analytic_new_for_old[usize::from(index)].is_some());
                let source_binding_changed = previous.revision.source_routing().source(old_index)
                    != self.revision.source_routing().source(new_index)
                    || (previous
                        .revision
                        .source_routing()
                        .receiver_index(old_index)
                        .is_some()
                        && self
                            .revision
                            .source_routing()
                            .receiver_index(new_index)
                            .is_none());
                let analytic_bypass_changed = shared_sources::shared_analytic_bypass_changed(
                    &previous.revision,
                    old_index,
                    &self.revision,
                    new_index,
                );
                if (source_binding_changed
                    || analytic_bypass_changed
                    || !old_track.instrument_config_matches(new_track))
                    && !previous
                        .revision
                        .track_retains_source_configuration(&self.revision, old_route.id)
                    && !analytic_retarget
                    && !carried_by_retarget
                    && let Some(changed) = arrangement_instrument_changed.get_mut(old_index)
                {
                    *changed = true;
                }
            }
            if let Some(floor) = previous
                .clocks
                .route_historical_floors
                .get(old_index)
                .copied()
                .flatten()
                && let Some(candidate_floor) = candidate_route_floors.get_mut(new_index)
            {
                *candidate_floor = Some(floor);
            }
            route.owner = match old_route.owner {
                RouteOwner::Arrangement => RouteOwner::Arrangement,
                RouteOwner::Silence => RouteOwner::Silence,
                RouteOwner::Session { clip, origin, .. } => {
                    if let Some(next) = crate::session_inventory::EffectiveSessionMidi::new(
                        self.revision.session(),
                        self.midi_admission.as_ref(),
                    )
                    .midi_clip_for_track(clip, old_route.id)
                    {
                        let old = crate::session_inventory::EffectiveSessionMidi::new(
                            previous.revision.session(),
                            previous.midi_admission.as_ref(),
                        )
                        .midi_clip_for_track(clip, old_route.id)
                        .ok_or(SessionPlaybackError::UnknownClip)?;
                        if next.track != old_route.id {
                            source_changed = true;
                            if let Some(changed) = midi_route_changed.get_mut(old_index) {
                                *changed = true;
                            }
                            if let Some(drop_entry) = drop_analytic_suppressions.get_mut(old_index)
                            {
                                *drop_entry = true;
                            }
                            RouteOwner::Silence
                        } else {
                            if !next.source_content_matches(&old) {
                                source_changed = true;
                                if let Some(changed) = midi_route_changed.get_mut(old_index) {
                                    *changed = true;
                                }
                                if let Some(drop_entry) =
                                    drop_analytic_suppressions.get_mut(old_index)
                                {
                                    *drop_entry = true;
                                }
                            }
                            let carried_by_retarget = mutable_retarget_new_for_old
                                .get(old_index)
                                .is_some_and(|candidate_index| *candidate_index == new_index)
                                || analytic_imported_old[old_index];
                            let analytic_retarget = previous
                                .revision
                                .analytic_context_for_track(old_route.id)
                                .is_some_and(|index| {
                                    analytic_new_for_old[usize::from(index)].is_some()
                                });
                            if !retained_foreign_session
                                && !next.instrument_config_matches(&old)
                                && !analytic_retarget
                                && !carried_by_retarget
                            {
                                if let Some(changed) = midi_route_changed.get_mut(old_index) {
                                    *changed = true;
                                }
                                if let Some(floor) = candidate_route_floors.get_mut(new_index) {
                                    *floor =
                                        Some(floor.map_or(old_beat, |prior| prior.max(old_beat)));
                                }
                            }
                            RouteOwner::Session {
                                clip,
                                origin,
                                note_chase: old_route.owner.note_chase(),
                            }
                        }
                    } else {
                        source_changed = true;
                        if let Some(changed) = midi_route_changed.get_mut(old_index) {
                            *changed = true;
                        }
                        if let Some(drop_entry) = drop_analytic_suppressions.get_mut(old_index) {
                            *drop_entry = true;
                        }
                        RouteOwner::Silence
                    }
                }
                RouteOwner::SessionAudio { clip, launch_frame } => {
                    if let Some(next) = self.revision.session().audio_clip(clip) {
                        let old = previous
                            .revision
                            .session()
                            .audio_clip(clip)
                            .ok_or(SessionPlaybackError::UnknownClip)?;
                        if next.track != old_route.id {
                            source_changed = true;
                            RouteOwner::Silence
                        } else {
                            if !next.source_matches(old) {
                                source_changed = true;
                            }
                            RouteOwner::SessionAudio { clip, launch_frame }
                        }
                    } else {
                        source_changed = true;
                        RouteOwner::Silence
                    }
                }
            };
            route.pending = old_route.pending;
            // Never render the candidate's different source as the outgoing
            // clip. Both revisions must retain the same prepared source facts.
            route.audio_release = old_route.audio_release.filter(|release| {
                self.revision
                    .session()
                    .audio_clip(release.clip)
                    .zip(previous.revision.session().audio_clip(release.clip))
                    .is_some_and(|(next, old)| {
                        next.track == old_route.id && next.source_matches(old)
                    })
            });
            if confirmed_insert && route.owner != old_route.owner {
                return Err(SessionPlaybackError::InvalidCommand);
            }
            if let Some(mut pending) = route.pending {
                let valid = match pending.target {
                    RouteTarget::Arrangement | RouteTarget::Silence => true,
                    RouteTarget::Session(clip) => {
                        crate::session_inventory::EffectiveSessionMidi::new(
                            self.revision.session(),
                            self.midi_admission.as_ref(),
                        )
                        .midi_clip_for_track(clip, old_route.id)
                        .is_some_and(|prepared| prepared.track == old_route.id)
                            || self
                                .revision
                                .session()
                                .audio_clip(clip)
                                .is_some_and(|prepared| prepared.track == old_route.id)
                    }
                };
                if !valid {
                    route.pending = None;
                    if report.cancelled_pending_len < report.cancelled_pending.len() {
                        report.cancelled_pending[report.cancelled_pending_len] = Some(old_route.id);
                        report.cancelled_pending_len += 1;
                    }
                } else {
                    pending.frame = if old_route
                        .pending
                        .is_some_and(|old| old.frame <= previous.clocks.performance_frame)
                    {
                        previous.clocks.performance_frame
                    } else {
                        candidate_timing
                            .beat_to_frame(pending.beat)
                            .map_err(|_| SessionPlaybackError::TempoConversion)?
                            .max(previous.clocks.performance_frame)
                    };
                    if continuous_insert
                        && old_route.pending.is_some_and(|old| {
                            old.frame.max(previous.clocks.performance_frame) != pending.frame
                        })
                    {
                        return Err(SessionPlaybackError::DeviceInsertNeedsConfirmation);
                    }
                    route.pending = Some(pending);
                }
            }
        }
        scene_lead_in::drop_orphans(&mut self.scratch.routes);
        if continuous_insert && report.cancelled_pending_len != 0 {
            return Err(SessionPlaybackError::DeviceInsertNeedsConfirmation);
        }
        // Source/timing edits retain the historical global-floor policy: all
        // currently active Session MIDI routes need copied voices to bridge
        // that floor. Instrument-only edits leave this global flag false and
        // remain scoped to their own stable track IDs.
        if source_changed {
            for (old_index, _) in previous.route_state.routes.iter().enumerate() {
                let route = effective_midi_route(
                    &previous.revision,
                    &previous.route_state.routes,
                    old_index,
                )?;
                if matches!(route.owner, RouteOwner::Session { .. })
                    && !analytic_imported_old[old_index]
                    && let Some(changed) = midi_route_changed.get_mut(old_index)
                {
                    *changed = true;
                }
            }
        }

        self.scratch.suppressions.clear();
        self.scratch
            .suppressions
            .extend(
                previous
                    .route_state
                    .suppressions
                    .iter()
                    .copied()
                    .filter(|entry| {
                        entry.until_frame > previous.clocks.performance_frame
                            && previous
                                .route_state
                                .routes
                                .iter()
                                .position(|route| route.id == entry.track)
                                .and_then(|index| {
                                    if entry.mutable_signature().is_some() {
                                        midi_route_changed.get(index)
                                    } else {
                                        drop_analytic_suppressions.get(index)
                                    }
                                })
                                .is_none_or(|changed| !changed)
                    }),
            );
        out.source_changed = source_changed;
        out.next_order = next_order;
        self.plan_suppressions_and_releases_into(
            previous,
            timing,
            chase,
            RouteAndSuppressionInput {
                confirmed_insert,
                continuous_insert,
                midi_layout_changed,
                foreign_handoff,
            },
            out,
        )
    }
}
