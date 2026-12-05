//! Outgoing analytic release capture and release-bank capacity reservations.
use super::*;

struct OutgoingCaptureContext {
    index: usize,
    audio_index: usize,
    source_origin: Option<ReleaseSourceOrigin>,
    source_frame: u64,
    performance_frame: u64,
    keep_current_source: bool,
}

impl SessionPlayback {
    pub(in crate::session_playback) fn capture_outgoing(
        &mut self,
        index: usize,
        owner: RouteOwner,
        source_frame: u64,
        performance_frame: u64,
        interactive_onset_floor: Option<crate::midi_compile::InteractiveOnsetFloor>,
    ) -> Result<(), SessionPlaybackError> {
        self.capture_outgoing_with_source_binding(
            index,
            owner,
            source_frame,
            performance_frame,
            false,
            interactive_onset_floor,
        )
    }

    pub(in crate::session_playback) fn capture_outgoing_with_source_binding(
        &mut self,
        index: usize,
        owner: RouteOwner,
        source_frame: u64,
        performance_frame: u64,
        keep_current_source: bool,
        interactive_onset_floor: Option<crate::midi_compile::InteractiveOnsetFloor>,
    ) -> Result<(), SessionPlaybackError> {
        let source_origin = ReleaseSourceOrigin::capture(&self.revision, index);
        let audio_index = self
            .revision
            .source_routing()
            .receiver_index(index)
            .unwrap_or(index);
        let arrangement = self.revision.arrangement();
        arrangement
            .tracks()
            .get(audio_index)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        if source_origin.is_some() && !arrangement.tracks()[index].source_input_enabled() {
            return Ok(());
        }
        let ctx = OutgoingCaptureContext {
            index,
            audio_index,
            source_origin,
            source_frame,
            performance_frame,
            keep_current_source,
        };
        match owner {
            RouteOwner::Arrangement => {
                self.capture_outgoing_arrangement(ctx, interactive_onset_floor)
            }
            RouteOwner::Session { clip, origin, .. } => {
                self.capture_outgoing_session(ctx, owner, clip, origin)
            }
            RouteOwner::SessionAudio { .. } | RouteOwner::Silence => Ok(()),
        }
    }

    fn capture_outgoing_arrangement(
        &mut self,
        ctx: OutgoingCaptureContext,
        interactive_onset_floor: Option<crate::midi_compile::InteractiveOnsetFloor>,
    ) -> Result<(), SessionPlaybackError> {
        let arrangement = self.revision.arrangement();
        let audio_track = arrangement
            .tracks()
            .get(ctx.audio_index)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        let track = arrangement
            .tracks()
            .get(ctx.index)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        let mut failure = None;
        let mut next_order = self.scratch.release_order;
        track
            .for_each_active_midi_span(
                ctx.source_frame,
                interactive_onset_floor,
                |span, sampler| {
                    // The transition boundary belongs to the incoming
                    // owner. A note whose onset equals `source_frame` has
                    // not rendered yet and must not be carried as an
                    // outgoing tail.
                    if span.start >= ctx.source_frame
                        || is_suppressed_in(
                            &self.scratch.suppressions,
                            self.route_state.routes[ctx.index].id,
                            ContinuationKey {
                                clip: span.clip,
                                note: span.note,
                                iteration: span.iteration,
                            },
                            ctx.performance_frame,
                        )
                    {
                        return;
                    }
                    let voice = match MidiReleaseVoice::from_finite_span(
                        span.start,
                        span.gate_end,
                        span.end,
                        if ctx.keep_current_source {
                            sampler
                        } else {
                            sampler.detach(&self.analytic_state.analytic_continuations)
                        },
                        ctx.source_frame,
                        ctx.performance_frame,
                    ) {
                        Ok(voice) => voice,
                        Err(_) => {
                            failure = Some(SessionPlaybackError::ArithmeticOverflow);
                            return;
                        }
                    };
                    if let Some(voice) = voice {
                        let Some(route) = self.route_state.routes.get(ctx.index) else {
                            failure = Some(SessionPlaybackError::UnknownTrack);
                            return;
                        };
                        let clip_gain = match super::super::clip_gain::arrangement(
                            track,
                            self.revision.session().timing(),
                            span.clip,
                            ctx.source_frame,
                        ) {
                            Ok((gain, _)) => gain,
                            Err(error) => {
                                failure = Some(error);
                                return;
                            }
                        };
                        if let Err(error) = append_release(
                            &mut self.scratch.releases,
                            self.route_state.release_capacity,
                            &mut next_order,
                            ReleaseEntry {
                                source_origin: ctx.source_origin,
                                timeline: ReleaseTimeline::Arrangement,
                                monitor_offset: 0,
                                location: match ReleaseLocation::new(ctx.audio_index, None) {
                                    Ok(location) => location,
                                    Err(error) => {
                                        failure = Some(error);
                                        return;
                                    }
                                },
                                track_id: route.id,
                                order: 0,
                                mix: gain_recording::effective_mix(
                                    audio_track,
                                    ctx.source_frame,
                                    self.revision.gain_recording_track(),
                                    self.capture_gain.live_gain.audible(),
                                ),
                                continuation: ctx.keep_current_source.then_some(
                                    SessionContinuation {
                                        key: ContinuationKey {
                                            clip: span.clip,
                                            note: span.note,
                                            iteration: span.iteration,
                                        },
                                        onset_beat: span.onset_beat,
                                        gate_end_beat: span.gate_end_beat,
                                        pitch: span.pitch,
                                        channel: span.channel,
                                        velocity: span.velocity,
                                    },
                                ),
                                inline_tuning_owned: false,
                                clip_gain,
                                voice,
                            },
                        ) {
                            failure = Some(error);
                        }
                    }
                },
            )
            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        self.scratch.release_order = next_order;
        if let Some(error) = failure {
            return Err(error);
        }
        Ok(())
    }

    fn capture_outgoing_session(
        &mut self,
        ctx: OutgoingCaptureContext,
        owner: RouteOwner,
        clip: ClipId,
        origin: SessionMidiOrigin,
    ) -> Result<(), SessionPlaybackError> {
        // A prior handoff may have copied active held voices into the
        // shared release bank. Cut those copies in-place in scratch
        // before querying the current template so they are neither
        // left ringing nor captured twice.
        for entry in &mut self.scratch.releases {
            if entry.track_id != self.route_state.routes[ctx.index].id
                || entry.continuation.is_none()
            {
                continue;
            }
            entry.voice = entry
                .voice
                .reconcile_at(ctx.performance_frame, None)
                .map_err(|_| SessionPlaybackError::ArithmeticOverflow)?
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
            if !ctx.keep_current_source {
                entry
                    .voice
                    .detach(&self.analytic_state.analytic_continuations);
                entry.continuation = None;
            }
        }
        let track_id = self.route_state.routes[ctx.index].id;
        let prepared = crate::session_inventory::EffectiveSessionMidi::new(
            self.revision.session(),
            self.midi_admission.as_ref(),
        )
        .midi_clip_for_track(clip, track_id)
        .ok_or(SessionPlaybackError::UnknownClip)?;
        if prepared.track != track_id {
            return Err(SessionPlaybackError::ClipTrackMismatch);
        }
        let end = ctx
            .performance_frame
            .checked_add(1)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        let timing = timing_view_for(
            self.revision.session(),
            self.periodic_tempo(),
            self.clocks.anchor,
        );
        let template = prepared.instrument_template();
        if let Some(floor) = self.historical_floor_for(ctx.index) {
            template
                .query_after_onset_with_origin_and_note_chase(
                    origin,
                    &timing,
                    (ctx.performance_frame, end),
                    &mut self.spans,
                    floor,
                    owner.note_chase(),
                )
                .map_err(SessionPlaybackError::Midi)?;
        } else {
            template
                .query_with_origin_and_note_chase(
                    origin,
                    &timing,
                    (ctx.performance_frame, end),
                    &mut self.spans,
                    owner.note_chase(),
                )
                .map_err(SessionPlaybackError::Midi)?;
        }
        let audio_track = self
            .revision
            .arrangement()
            .tracks()
            .get(ctx.audio_index)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        for span in self.spans.spans() {
            if is_suppressed_in(
                &self.scratch.suppressions,
                track_id,
                ContinuationKey {
                    clip: span.clip,
                    note: span.note,
                    iteration: span.iteration,
                },
                ctx.performance_frame,
            ) || span.start_frame >= ctx.performance_frame
            {
                continue;
            }
            if let Some(mut voice) = span
                .release_at(ctx.performance_frame, template)
                .map_err(|_| SessionPlaybackError::ArithmeticOverflow)?
            {
                if !ctx.keep_current_source {
                    voice.detach(&self.analytic_state.analytic_continuations);
                }
                let route = self
                    .route_state
                    .routes
                    .get(ctx.index)
                    .ok_or(SessionPlaybackError::UnknownTrack)?;
                let mix = gain_recording::effective_mix(
                    audio_track,
                    ctx.source_frame,
                    self.revision.gain_recording_track(),
                    self.capture_gain.live_gain.audible(),
                );
                let clip_gain = super::super::clip_gain::at_cut(
                    self,
                    ctx.index,
                    owner,
                    span.clip,
                    ctx.source_frame,
                    ctx.performance_frame,
                )?
                .0;
                append_release(
                    &mut self.scratch.releases,
                    self.route_state.release_capacity,
                    &mut self.scratch.release_order,
                    ReleaseEntry {
                        source_origin: ctx.source_origin,
                        timeline: ReleaseTimeline::Session,
                        monitor_offset: 0,
                        location: ReleaseLocation::new(ctx.audio_index, None)?,
                        track_id: route.id,
                        order: 0,
                        mix,
                        continuation: ctx.keep_current_source.then_some(SessionContinuation {
                            key: ContinuationKey {
                                clip: span.clip,
                                note: span.note,
                                iteration: span.iteration,
                            },
                            onset_beat: span.onset_beat,
                            gate_end_beat: span.gate_end_beat,
                            pitch: span.pitch,
                            channel: span.channel,
                            velocity: span.velocity,
                        }),
                        inline_tuning_owned: false,
                        clip_gain,
                        voice,
                    },
                )?;
            }
        }
        Ok(())
    }

    fn owner_voice_budget(&self, index: usize, owner: RouteOwner) -> usize {
        match owner {
            RouteOwner::Arrangement => self
                .revision
                .arrangement()
                .tracks()
                .get(index)
                .filter(|track| track.has_instrument_source())
                .map_or(0, |_| MAX_SIMULTANEOUS_VOICES_PER_TRACK),
            RouteOwner::Session { clip, .. } => {
                crate::session_inventory::EffectiveSessionMidi::new(
                    self.revision.session(),
                    self.midi_admission.as_ref(),
                )
                .midi_clip_for_track(clip, self.route_state.routes[index].id)
                .map_or(0, |prepared| prepared.work().active_voices)
            }
            RouteOwner::SessionAudio { .. } => 0,
            RouteOwner::Silence => 0,
        }
    }

    pub(super) fn check_release_reservations(
        &self,
        routes: &[TrackRoute],
        release_count: usize,
    ) -> Result<(), SessionPlaybackError> {
        let reserved = routes
            .iter()
            .enumerate()
            .try_fold(0_usize, |sum, (index, _)| {
                let route = effective_midi_route(&self.revision, routes, index)?;
                let pending = if !self.current_sampler_route_track(index)
                    && route
                        .pending
                        .is_some_and(|pending| transition_captures(route.owner, pending.target))
                {
                    self.owner_voice_budget(index, route.owner)
                } else {
                    0
                };
                let audio = routes.get(index).map_or(0, |route| {
                    audio_release::charged(route, self.clocks.performance_frame)
                });
                sum.checked_add(pending)
                    .and_then(|sum| sum.checked_add(audio))
                    .ok_or(SessionPlaybackError::ArithmeticOverflow)
            })?;
        if release_count
            .checked_add(reserved)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?
            > self.route_state.release_capacity
        {
            return Err(SessionPlaybackError::ReleaseBankFull);
        }
        Ok(())
    }
}

fn is_suppressed_in(
    suppressions: &[MidiOccurrenceSuppression],
    track: TrackId,
    key: ContinuationKey,
    frame: u64,
) -> bool {
    let target = (track, key.clip, key.note, key.iteration, 0);
    let start = suppressions.partition_point(|entry| {
        (
            entry.track,
            entry.clip,
            entry.note,
            entry.iteration,
            entry.loop_pass,
        ) < target
    });
    suppressions[start..]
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
        .any(|entry| entry.mutable_signature().is_none() && entry.until_frame > frame)
}
