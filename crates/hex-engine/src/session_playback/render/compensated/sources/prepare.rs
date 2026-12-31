//! Resident/streamed audio and eligible instrument PCM window preparation for
//! compensated frame-routing batches.
use super::*;

struct ResidentTrackPrep<'a> {
    window: ResidentSourceWindow,
    batch_analytic: bool,
    loop_fade: Option<crate::loop_seam::LoopEndFade>,
    active_loop: Option<hex_project::LoopRegion>,
    timing: &'a SessionTimingView<'a>,
}

fn render_isolated_mutable_window<T: crate::prepared_tempo::MidiTempoBreaks>(
    context: MutableInstrumentChunkContext<'_, T>,
    index: usize,
    track: &crate::Track,
    output: &mut [Frame],
) -> Result<(), SessionPlaybackError> {
    let start = context.arrangement_frame;
    let end = start
        .checked_add(output.len() as u64)
        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
    context
        .performance_frame
        .checked_add(output.len() as u64)
        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
    let mut note_boundaries = [false; 256];
    let note_boundaries = &mut note_boundaries[..output.len()];
    note_boundaries[0] = context.chase_at_start
        || (context.arrangement_loop_pass > 0
            && context
                .loop_region
                .is_some_and(|region| start == region.start()));
    track
        .visit_mutable_playback_spans(start, end, None, None, |span| {
            if (start..end).contains(&span.start) {
                note_boundaries[(span.start - start) as usize] = true;
            }
        })
        .map_err(|_| SessionPlaybackError::MutableInstrumentEvents)?;
    let mut offset = 0;
    while offset < output.len() {
        let performance = context.performance_frame + offset as u64;
        let next_onset = note_boundaries[offset..]
            .iter()
            .position(|&due| due)
            .unwrap_or(output.len() - offset);
        let runtime = context.runtimes[index]
            .as_ref()
            .ok_or(SessionPlaybackError::MutableInstrumentRuntime)?;
        let width = runtime.isolated_segment_width(performance, next_onset.max(1));
        let segment_end = offset + width;
        render_mutable_instrument_chunk(
            MutableInstrumentChunkContext {
                runtimes: &mut *context.runtimes,
                onsets: &mut *context.onsets,
                events: &mut *context.events,
                spans: &mut *context.spans,
                performance_frame: performance,
                arrangement_frame: start + offset as u64,
                chase_at_start: context.chase_at_start && offset == 0,
                ..context
            },
            index,
            &mut output[offset..segment_end],
            None,
        )?;
        offset = segment_end;
    }
    Ok(())
}

impl SessionPlayback {
    /// Prepare resident/streamed audio and eligible instrument PCM. An instrument's
    /// window must have no local audio in the same scratch. The caller bounds
    /// windows at route and transport cuts and admits mutable processing only
    /// on an independent dry graph with no live inputs or observable capture.
    /// Downstream DSP still advances through the scalar route.
    pub(in crate::session_playback::render) fn prepare_resident_sources<P: MediaPages + ?Sized>(
        &mut self,
        revision: &PreparedRevision,
        window: ResidentSourceWindow,
        mut pages: Option<&mut P>,
        eligible: &mut [bool; MAX_TRACKS],
        instruments: &mut [bool; MAX_TRACKS],
        live_track: Option<TrackId>,
    ) -> Result<(), SessionPlaybackError> {
        let ResidentSourceWindow {
            arrangement_frame,
            frames,
            mutable_loop_pass,
            ..
        } = window;
        if frames > 256 || self.scratch.resident_sources.len() != self.scratch.routes.len() {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        // Keep small Session graphs on the original one-frame path; larger
        // graphs can amortize the preparation work across the window.
        let batch_session = self
            .scratch
            .routes
            .iter()
            .filter(|route| matches!(route.owner, RouteOwner::SessionAudio { .. }))
            .take(4)
            .count()
            == 4;
        let loop_fade = self
            .active_loop_region_at(arrangement_frame)
            .and_then(|region| {
                crate::loop_seam::LoopEndFade::new(
                    region,
                    self.revision.arrangement().sample_rate(),
                )
            });
        eligible.fill(false);
        instruments.fill(false);
        let batch_analytic = self.scratch.suppressions.is_empty()
            && self
                .analytic_state
                .analytic_continuations
                .iter()
                .all(Option::is_none);
        let timing = timing_view_for(
            revision.session(),
            self.periodic_tempo(),
            self.clocks.anchor,
        );
        let active_loop = mutable_loop_pass.and_then(|_| self.active_loop_region());
        let prep = ResidentTrackPrep {
            window,
            batch_analytic,
            loop_fade,
            active_loop,
            timing: &timing,
        };
        for index in 0..self.scratch.routes.len() {
            let work_start = self.telemetry.render_work.track(index);
            let route = self.scratch.routes[index];
            self.scratch.resident_sources[index][..frames].fill([0.0; 2]);
            if live_track == Some(route.id)
                || !self
                    .aux_routers
                    .browser_audition
                    .voices
                    .for_track(&route)
                    .is_empty()
                || self
                    .aux_routers
                    .processor_midi_router
                    .as_deref()
                    .is_some_and(|pm| pm.participates_in_routing(index))
            {
                // The ordinary per-frame route consumes the live clip clock
                // or exchanges processor-emitted MIDI in merged graph order.
                self.telemetry.render_work.finish(work_start);
                continue;
            }
            if self.try_prepare_shared_analytic_source(index, route, &prep, instruments)? {
                self.telemetry.render_work.finish(work_start);
                continue;
            }
            match route.owner {
                RouteOwner::Arrangement => {
                    self.prepare_arrangement_resident_source(
                        index,
                        route,
                        &prep,
                        pages.as_deref_mut(),
                        eligible,
                        instruments,
                    )?;
                }
                RouteOwner::Session { clip, .. } if batch_analytic => {
                    self.prepare_session_midi_resident_source(
                        index,
                        route,
                        clip,
                        &prep,
                        instruments,
                    )?;
                }
                // A fading outgoing clip renders on the per-frame route path.
                RouteOwner::SessionAudio { clip, launch_frame }
                    if batch_session && route.audio_release.is_none() =>
                {
                    self.prepare_session_audio_resident_source(
                        index,
                        route,
                        (clip, launch_frame),
                        &prep,
                        pages.as_deref_mut(),
                        eligible,
                    )?;
                }
                _ => {}
            }
            self.telemetry.render_work.finish(work_start);
        }
        Ok(())
    }

    fn try_prepare_shared_analytic_source(
        &mut self,
        index: usize,
        route: TrackRoute,
        prep: &ResidentTrackPrep<'_>,
        instruments: &mut [bool; MAX_TRACKS],
    ) -> Result<bool, SessionPlaybackError> {
        if !prep.batch_analytic || !self.revision.source_routing().is_shared(index) {
            return Ok(false);
        }
        let track = self
            .revision
            .arrangement()
            .tracks()
            .get(index)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        let audio_free = match route.owner {
            RouteOwner::Arrangement => track.clips.is_empty(),
            RouteOwner::Session { .. } | RouteOwner::Silence => true,
            RouteOwner::SessionAudio { .. } => false,
        };
        if !audio_free
            || !track.receives_source_audio()
            || !self
                .mutable_instruments
                .get(index)
                .is_some_and(Option::is_none)
        {
            return Ok(false);
        }
        let floor = self
            .clocks
            .historical_floor
            .into_iter()
            .chain(
                self.clocks
                    .route_historical_floors
                    .get(index)
                    .copied()
                    .flatten(),
            )
            .max();
        let output = &mut self.scratch.resident_sources[index][..prep.window.frames];
        render_source_instrument_chunk(
            RouteSourceContext {
                revision: &self.revision,
                midi: crate::session_inventory::EffectiveSessionMidi::new(
                    self.revision.session(),
                    self.midi_admission.as_ref(),
                ),
                route: effective_midi_route(&self.revision, &self.scratch.routes, index)?,
                historical_floor: floor,
                interactive_onset_floor: prep.window.interactive_onset_floor,
                suppressions: &self.scratch.suppressions,
                continuations: &self.analytic_state.analytic_continuations,
                index,
                raw: true,
                loop_fade: None,
                timing: prep.timing,
                table: self.revision.session().sine_table(),
            },
            shared_source::SharedSourceRoutes {
                routes: &self.scratch.routes,
                historical_floor: self.clocks.historical_floor,
                route_floors: &self.clocks.route_historical_floors,
            },
            &mut self.spans,
            prep.window.performance_frame,
            prep.window.arrangement_frame,
            output,
        )?;
        *instruments
            .get_mut(index)
            .ok_or(SessionPlaybackError::DeviceRuntime)? = true;
        Ok(true)
    }

    fn prepare_arrangement_resident_source<P: MediaPages + ?Sized>(
        &mut self,
        index: usize,
        route: TrackRoute,
        prep: &ResidentTrackPrep<'_>,
        pages: Option<&mut P>,
        eligible: &mut [bool; MAX_TRACKS],
        instruments: &mut [bool; MAX_TRACKS],
    ) -> Result<(), SessionPlaybackError> {
        let track = self
            .revision
            .arrangement()
            .tracks()
            .get(index)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        let output = &mut self.scratch.resident_sources[index][..prep.window.frames];
        if let Some(arrangement_loop_pass) = prep.window.mutable_loop_pass
            && prep.batch_analytic
            // A pre-rendered window loses the per-segment note stream.
            && !self.device_chains[index].has_note_input()
            && !self.source_effects.receives_notes(index)
            && track.clips.is_empty()
            && track.receives_source_audio()
            && track.midi_source_index.is_none()
            && !self.revision.source_routing().is_shared(index)
            && track
                .instrument
                .as_ref()
                .is_some_and(|device| device.mutable && device.volumes.is_none())
            && track.instrument_id.is_some_and(|device| {
                self.revision
                    .session()
                    .instrument_automation_at(index, device)
                    .is_none()
            })
            && self.mutable_instruments[index]
                .as_ref()
                .is_some_and(|runtime| runtime.can_batch_isolated_window(prep.window.frames as u64))
        {
            render_isolated_mutable_window(
                MutableInstrumentChunkContext {
                    revision: &self.revision,
                    midi: crate::session_inventory::EffectiveSessionMidi::new(
                        self.revision.session(),
                        self.midi_admission.as_ref(),
                    ),
                    sources: None,
                    routes: &self.scratch.routes,
                    runtimes: &mut self.mutable_instruments,
                    onsets: &mut self.analytic_state.mutable_onsets,
                    suppressions: &self.scratch.suppressions,
                    events: &mut self.analytic_state.mutable_events,
                    spans: &mut self.spans,
                    performance_frame: prep.window.performance_frame,
                    arrangement_frame: prep.window.arrangement_frame,
                    arrangement_loop_pass,
                    transient: None,
                    chase_at_start: prep.window.chase_at_start,
                    interactive_onset_floor: prep.window.interactive_onset_floor,
                    pending_shared_chase: None,
                    loop_region: prep.active_loop,
                    timing: prep.timing,
                    daw: None,
                },
                index,
                track,
                output,
            )?;
            instruments[index] = true;
        } else if prep.batch_analytic
            && track.clips.is_empty()
            && track.midi_source_index.is_none()
            && !self.revision.source_routing().is_shared(index)
            && self
                .mutable_instruments
                .get(index)
                .is_some_and(Option::is_none)
            && track
                .instrument
                .as_ref()
                .is_some_and(|instrument| !instrument.mutable)
        {
            track
                .render_raw_instrument(
                    prep.window.arrangement_frame,
                    output,
                    crate::track::TrackInstrumentContext {
                        paste: route.midi_paste,
                        performance_frame: prep.window.performance_frame,
                        suppressions: &self.scratch.suppressions,
                        continuations: &self.analytic_state.analytic_continuations,
                        timing: Some(self.revision.session().timing()),
                        interactive_onset_floor: prep.window.interactive_onset_floor,
                    },
                )
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            quantized_jump::apply_or_record_track_source(
                &mut self.scratch.routes[index],
                self.device_transitions.jump_crossfade,
                prep.window.performance_frame,
                output,
            );
            *instruments
                .get_mut(index)
                .ok_or(SessionPlaybackError::DeviceRuntime)? = true;
        } else if route.audio_release.is_none() && (!track.has_streamed_clips || pages.is_some()) {
            if track.audio_content_enabled() {
                if let Some(ramp) = route
                    .active_clip_fade(prep.window.arrangement_frame, prep.window.performance_frame)
                {
                    ramp.render(
                        track,
                        prep.window.arrangement_frame,
                        output,
                        pages,
                        crate::PreparedTrackMix::identity(),
                    )
                } else {
                    track.render_raw_audio(prep.window.arrangement_frame, output, pages)
                }
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                if let Some(fade) = prep.loop_fade {
                    fade.apply(prep.window.arrangement_frame, output);
                }
                quantized_jump::apply_or_record_track_source(
                    &mut self.scratch.routes[index],
                    self.device_transitions.jump_crossfade,
                    prep.window.performance_frame,
                    output,
                );
            }
            *eligible
                .get_mut(index)
                .ok_or(SessionPlaybackError::DeviceRuntime)? = true;
        }
        Ok(())
    }

    fn prepare_session_midi_resident_source(
        &mut self,
        index: usize,
        route: TrackRoute,
        clip: ClipId,
        prep: &ResidentTrackPrep<'_>,
        instruments: &mut [bool; MAX_TRACKS],
    ) -> Result<(), SessionPlaybackError> {
        let track = self
            .revision
            .arrangement()
            .tracks()
            .get(index)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        if track.midi_source_index.is_some()
            || self.revision.source_routing().is_shared(index)
            || !self
                .mutable_instruments
                .get(index)
                .is_some_and(Option::is_none)
        {
            return Ok(());
        }
        let midi = crate::session_inventory::EffectiveSessionMidi::new(
            self.revision.session(),
            self.midi_admission.as_ref(),
        );
        let prepared = midi
            .midi_clip_for_track(clip, route.id)
            .ok_or(SessionPlaybackError::UnknownClip)?;
        if prepared.track != route.id {
            return Err(SessionPlaybackError::ClipTrackMismatch);
        }
        if !prepared.instrument_enabled() || prepared.instrument_template().is_event_source() {
            return Ok(());
        }
        let floor = self
            .clocks
            .historical_floor
            .into_iter()
            .chain(
                self.clocks
                    .route_historical_floors
                    .get(index)
                    .copied()
                    .flatten(),
            )
            .max();
        let output = &mut self.scratch.resident_sources[index][..prep.window.frames];
        render_route_source_chunk::<dyn MediaPages, _>(
            RouteSourceContext {
                revision: &self.revision,
                midi,
                route,
                historical_floor: floor,
                interactive_onset_floor: prep.window.interactive_onset_floor,
                suppressions: &self.scratch.suppressions,
                continuations: &self.analytic_state.analytic_continuations,
                index,
                raw: true,
                loop_fade: None,
                timing: prep.timing,
                table: self.revision.session().sine_table(),
            },
            &mut self.spans,
            prep.window.performance_frame,
            prep.window.arrangement_frame,
            output,
            None,
            SourceStage::Instrument,
        )?;
        *instruments
            .get_mut(index)
            .ok_or(SessionPlaybackError::DeviceRuntime)? = true;
        Ok(())
    }

    fn prepare_session_audio_resident_source<P: MediaPages + ?Sized>(
        &mut self,
        index: usize,
        route: TrackRoute,
        (clip, launch_frame): (ClipId, u64),
        prep: &ResidentTrackPrep<'_>,
        pages: Option<&mut P>,
        eligible: &mut [bool; MAX_TRACKS],
    ) -> Result<(), SessionPlaybackError> {
        let track = self
            .revision
            .arrangement()
            .tracks()
            .get(index)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        let is_eligible = eligible
            .get_mut(index)
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        if !track.audio_content_enabled() {
            *is_eligible = true;
            return Ok(());
        }
        let prepared = self
            .revision
            .session()
            .audio_clip(clip)
            .ok_or(SessionPlaybackError::UnknownClip)?;
        if prepared.track != route.id {
            return Err(SessionPlaybackError::ClipTrackMismatch);
        }
        let output = &mut self.scratch.resident_sources[index][..prep.window.frames];
        if let Some(placement) = &prepared.placement {
            if !placement.streamed || pages.is_some() {
                if prepared.active
                    && let Some(elapsed) = prep.window.performance_frame.checked_sub(launch_frame)
                {
                    placement.render(elapsed, output, crate::PreparedTrackMix::identity(), pages);
                }
                *is_eligible = true;
            }
            return Ok(());
        }
        match prepared.source() {
            PreparedAudioSource::Resident(audio) => {
                if prepared.active {
                    render_resident_session_audio(
                        prepared,
                        audio,
                        prep.timing,
                        launch_frame,
                        prep.window.performance_frame,
                        output,
                        crate::PreparedTrackMix::identity(),
                    )?;
                }
                *is_eligible = true;
            }
            PreparedAudioSource::Streamed(_) => {
                if let Some(pages) = pages {
                    if prepared.active {
                        render_session_audio_clip(
                            route_chunk::SessionAudioClipRender {
                                timing: prep.timing,
                                revision: &self.revision,
                                track: route.id,
                                clip,
                                launch_frame,
                                performance_frame: prep.window.performance_frame,
                                source_mix: crate::PreparedTrackMix::identity(),
                            },
                            output,
                            Some(pages),
                        )?;
                    }
                    *is_eligible = true;
                }
            }
        }
        Ok(())
    }
}
