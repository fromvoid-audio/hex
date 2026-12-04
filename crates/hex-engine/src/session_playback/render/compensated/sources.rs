//! Resident source window preparation, leaf-track classification, alignment,
//! native origin windows, and compensated transport stamp ring population.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum ResidentRoute {
    Scalar,
    Passthrough,
    Unity,
}

#[derive(Clone, Copy)]
pub(in super::super) struct BatchedSources<'a> {
    pub(in super::super) index: usize,
    pub(in super::super) audio: &'a [bool; MAX_TRACKS],
    pub(in super::super) instrument: &'a [bool; MAX_TRACKS],
    pub(in super::super) stamps: Option<&'a [Option<TransportStamp>]>,
    pub(in super::super) aligned: &'a [bool; MAX_TRACKS],
    pub(in super::super) passthrough: &'a [ResidentRoute; MAX_TRACKS],
    pub(in super::super) batched_sends: bool,
    /// Track sum in canonical Main mix order, including the incoming frame.
    pub(in super::super) main: Option<Frame>,
}

pub(in super::super) struct ResidentSourceWindow {
    pub(in super::super) performance_frame: u64,
    pub(in super::super) arrangement_frame: u64,
    pub(in super::super) frames: usize,
    pub(in super::super) mutable_loop_pass: Option<u64>,
    pub(in super::super) interactive_onset_floor:
        Option<crate::midi_compile::InteractiveOnsetFloor>,
    pub(in super::super) chase_at_start: bool,
}

pub(in super::super) fn add_main_track(main: &mut [Frame], track: &[Frame]) {
    for (mixed, sample) in main.iter_mut().zip(track) {
        mixed[0] += sample[0];
        mixed[1] += sample[1];
    }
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
        .for_each_mutable_midi_span(start, end, |span| {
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

pub(super) fn resident_return_track_taps(
    track: &crate::Track,
    mut frame: Frame,
    route: ResidentRoute,
    metering: bool,
) -> Frame {
    // Unity scratch already preserves both tap magnitudes. Other tracks
    // retain their raw scratch so each tap can observe its own gain stage.
    if route != ResidentRoute::Unity {
        track.apply_instrument_input_gain(std::slice::from_mut(&mut frame));
    }
    if metering {
        track.instrument_meter.observe_input(&[frame]);
    }
    if route != ResidentRoute::Unity {
        track.apply_instrument_output_gain(std::slice::from_mut(&mut frame));
    }
    if metering {
        track.instrument_meter.observe_output(&[frame]);
    }
    frame
}

pub(in super::super) struct ResidentAlignContext<'a> {
    pub(in super::super) arrangement_frame: u64,
    pub(in super::super) frames: usize,
    pub(in super::super) origins: Option<(&'a [Option<TransportStamp>], u32)>,
    pub(in super::super) observer: Option<&'a crate::NodeSignalObserver<'a>>,
    pub(in super::super) has_scalar: bool,
}

impl SessionPlayback {
    /// Identify resident tracks whose local processing is a pure pass-through;
    /// raw samples stay in scratch so meter observations remain per frame.
    pub(in super::super) fn classify_resident_passthrough_tracks(
        &self,
        eligible: &[bool; MAX_TRACKS],
        observer: Option<&crate::NodeSignalObserver<'_>>,
        has_scalar: bool,
        passthrough: &mut [ResidentRoute; MAX_TRACKS],
    ) {
        passthrough.fill(ResidentRoute::Scalar);
        if !self.release_scratch.is_empty() {
            return;
        }
        let Some(compensation) = self.compensation.as_ref() else {
            return;
        };
        let mut group_receivers = [false; MAX_TRACKS];
        if !compensation.resident_return_graph_is_passthrough() {
            let graph = &compensation.graph;
            if !graph.supports_closed_compensated_audio_groups()
                || !graph.supports_block_compensated_routing()
            {
                return;
            }
            // A group receiver must mix its children before processing its own
            // signal. Only leaves may read their local PCM directly here.
            for track in &graph.tracks {
                if let crate::signal_graph::TrackOutput::Group { target, .. } = track.output {
                    group_receivers[target] = true;
                }
            }
        }
        let active_drag_owner = native_parameter_input::active_processing_owner(
            &self.native_parameter_state,
            &self.live_native_input,
        );
        let precompute = self.revision.wave_precompute;
        for (index, (route, done)) in self.route_scratch.iter().zip(passthrough).enumerate() {
            let track = &self.revision.arrangement().tracks()[index];
            let chain_owner = crate::ProcessorChainOwner::Track(route.id.value());
            if group_receivers[index]
                || !eligible[index]
                || !matches!(
                    route.owner,
                    RouteOwner::Arrangement | RouteOwner::SessionAudio { .. }
                )
                || observer.is_some_and(|obs| obs.observes_owner(chain_owner))
                || (has_scalar && precompute.track_has_scalar_automation(index))
                || active_drag_owner == Some(chain_owner)
                || self.revision.gain_recording_track() == Some(route.id)
                || self.mixer_recording_scratch.affects_track(route.id)
                || track.has_gain_automation()
                || track.instrument_id.is_some()
                || track.instrument.is_some()
                || track.foreign_instrument.is_some()
                || track.midi_source_index.is_some()
                || track.instrument_position() != 0
                || self.revision.source_routing().is_shared(index)
                || self.revision.source_routing().contributes(index)
                || self
                    .mutable_instruments
                    .get(index)
                    .is_some_and(Option::is_some)
                || self.source_effects.has_chain(index)
                || !compensation.resident_track_is_passthrough(index)
            {
                continue;
            }
            *done = ResidentRoute::Passthrough;
        }
    }
    /// Batch only a stationary unity fader whose post-fader samples retain
    /// each tap's magnitude. Publishing both taps still happens per frame.
    pub(in super::super) fn prepare_unity_faders(
        &mut self,
        _frames: usize,
        passthrough: &mut [ResidentRoute; MAX_TRACKS],
        aligned: &[bool; MAX_TRACKS],
    ) {
        for index in 0..self.route_scratch.len() {
            if passthrough[index] != ResidentRoute::Passthrough || aligned[index] {
                continue;
            }
            let fader = self.track_fader_scratch[index];
            if fader.active() || fader.current() != [1.0; 2] {
                continue;
            }
            let track = &self.revision.arrangement().tracks()[index];
            if track.instrument_input_gain != 1.0
                || track.instrument_output_gain != 1.0
                || track.mix().with_channel_gain(fader.current())
                    != crate::PreparedTrackMix::identity()
            {
                continue;
            }
            passthrough[index] = ResidentRoute::Unity;
        }
    }
    /// Prepare Return inputs in graph owner order. Only zero-delay sends from
    /// completely eligible tracks may advance ahead of the per-frame route.
    pub(in super::super) fn prepare_resident_return_sends(
        &mut self,
        frames: usize,
        routes: &[ResidentRoute; MAX_TRACKS],
    ) -> bool {
        let Some(compensation) = self.compensation.as_ref() else {
            return false;
        };
        if !compensation.resident_return_graph_is_passthrough()
            || !compensation.resident_return_sends_are_independent()
            || frames > 256
            || self.route_scratch.len() > routes.len()
            || self.route_scratch.len() != compensation.graph.tracks.len()
            || self.resident_source_scratch.len() != self.route_scratch.len()
            || self.return_scratch.len() != compensation.graph.returns.len()
            || compensation.graph.owner_order.iter().any(|owner| {
                matches!(*owner, crate::signal_graph::Owner::Track(index) if index >= self.route_scratch.len())
            })
            || routes[..self.route_scratch.len()]
                .iter()
                .enumerate()
                .any(|(index, route)| *route == ResidentRoute::Scalar || self.track_fader_scratch[index].active())
        {
            return false;
        }
        for scratch in &mut self.return_scratch {
            scratch[..frames].fill([0.0; 2]);
        }
        for owner in &compensation.graph.owner_order {
            if let crate::signal_graph::Owner::Track(index) = *owner {
                let work_start = self.render_work.track(index);
                let samples = &self.resident_source_scratch[index][..frames];
                let track = &self.revision.arrangement().tracks()[index];
                let mix = track
                    .mix()
                    .with_channel_gain(self.track_fader_scratch[index].current());
                for send in &compensation.graph.tracks[index].sends {
                    for (output, input) in self.return_scratch[send.target][..frames]
                        .iter_mut()
                        .zip(samples)
                    {
                        let mut value = *input;
                        if routes[index] == ResidentRoute::Passthrough {
                            // Match the per-frame input/output taps below exactly;
                            // the original raw sample remains for meter publication.
                            value = resident_return_track_taps(track, value, routes[index], false);
                            value = mix.apply_frame(value);
                        }
                        output[0] += value[0] * send.gain;
                        output[1] += value[1] * send.gain;
                    }
                }
                self.render_work.finish(work_start);
            }
        }
        true
    }

    /// After independent sends are prepared, advance each track's dry Main
    /// edge in sample order. The wet Return processors still run per frame.
    /// Keep the undelayed source scratch for the original per-frame meters.
    pub(in super::super) fn prepare_resident_return_main(
        &mut self,
        main: &mut [Frame],
        routes: &[ResidentRoute; MAX_TRACKS],
    ) -> Result<(), SessionPlaybackError> {
        let compensation = self
            .compensation
            .as_mut()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let mut aligned = [[0.0; 2]; 256];
        let aligned = &mut aligned[..main.len()];
        for (index, (samples, &route)) in
            self.resident_source_scratch.iter().zip(routes).enumerate()
        {
            let crate::signal_graph::TrackOutput::Main { edge } =
                compensation.graph.tracks[index].output
            else {
                return Err(SessionPlaybackError::DeviceRuntime);
            };
            let work_start = self.render_work.track(index);
            let samples = &samples[..aligned.len()];
            if route == ResidentRoute::Unity {
                aligned.copy_from_slice(samples);
            } else {
                let track = &self.revision.arrangement().tracks()[index];
                let mix = track
                    .mix()
                    .with_channel_gain(self.track_fader_scratch[index].current());
                for (output, &sample) in aligned.iter_mut().zip(samples) {
                    *output =
                        mix.apply_frame(resident_return_track_taps(track, sample, route, false));
                }
            }
            compensation
                .edge_block(edge, aligned)
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            add_main_track(main, aligned);
            self.render_work.finish(work_start);
        }
        Ok(())
    }

    /// Prepare resident/streamed audio and eligible instrument PCM. An instrument's
    /// window must have no local audio in the same scratch. The caller bounds
    /// windows at route and transport cuts and admits mutable processing only
    /// on an independent dry graph with no live inputs or observable capture.
    /// Downstream DSP still advances through the scalar route.
    pub(in super::super) fn prepare_resident_sources<P: MediaPages + ?Sized>(
        &mut self,
        window: ResidentSourceWindow,
        mut pages: Option<&mut P>,
        eligible: &mut [bool; MAX_TRACKS],
        instruments: &mut [bool; MAX_TRACKS],
        live_track: Option<TrackId>,
    ) -> Result<(), SessionPlaybackError> {
        let ResidentSourceWindow {
            performance_frame,
            arrangement_frame,
            frames,
            mutable_loop_pass,
            interactive_onset_floor,
            chase_at_start,
        } = window;
        if frames > 256 || self.resident_source_scratch.len() != self.route_scratch.len() {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        // Keep small Session graphs on the original one-frame path; larger
        // graphs can amortize the preparation work across the window.
        let batch_session = self
            .route_scratch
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
        let batch_analytic = self.suppression_scratch.is_empty()
            && self.analytic_continuations.iter().all(Option::is_none);
        let revision = Arc::clone(&self.revision);
        let timing = timing_view_for(revision.session(), self.periodic_tempo(), self.anchor);
        let active_loop = mutable_loop_pass.and_then(|_| self.active_loop_region());
        for (index, (route, scratch)) in self
            .route_scratch
            .iter()
            .zip(self.resident_source_scratch.iter_mut())
            .enumerate()
        {
            let work_start = self.render_work.track(index);
            let output = &mut scratch[..frames];
            output.fill([0.0; 2]);
            if live_track == Some(route.id)
                || !self.browser_audition.voices.for_track(route).is_empty()
            {
                // The ordinary per-frame route consumes the live clip clock.
                self.render_work.finish(work_start);
                continue;
            }
            if batch_analytic && self.revision.source_routing().is_shared(index) {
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
                if audio_free
                    && track.receives_source_audio()
                    && self
                        .mutable_instruments
                        .get(index)
                        .is_some_and(Option::is_none)
                {
                    let floor = self
                        .historical_floor
                        .into_iter()
                        .chain(self.route_historical_floors.get(index).copied().flatten())
                        .max();
                    render_source_instrument_chunk(
                        RouteSourceContext {
                            revision: &self.revision,
                            midi: crate::session_inventory::EffectiveSessionMidi::new(
                                self.revision.session(),
                                self.midi_admission.as_ref(),
                            ),
                            route: effective_midi_route(
                                &self.revision,
                                &self.route_scratch,
                                index,
                            )?,
                            historical_floor: floor,
                            interactive_onset_floor,
                            suppressions: &self.suppression_scratch,
                            continuations: &self.analytic_continuations,
                            index,
                            raw: true,
                            loop_fade: None,
                            timing: &timing,
                            table: self.revision.session().sine_table(),
                        },
                        &self.route_scratch,
                        self.historical_floor,
                        &self.route_historical_floors,
                        &mut self.spans,
                        performance_frame,
                        arrangement_frame,
                        output,
                    )?;
                    *instruments
                        .get_mut(index)
                        .ok_or(SessionPlaybackError::DeviceRuntime)? = true;
                    self.render_work.finish(work_start);
                    continue;
                }
            }
            match route.owner {
                RouteOwner::Arrangement => {
                    let track = self
                        .revision
                        .arrangement()
                        .tracks()
                        .get(index)
                        .ok_or(SessionPlaybackError::UnknownTrack)?;
                    if let Some(arrangement_loop_pass) = mutable_loop_pass
                        && batch_analytic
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
                            .is_some_and(|runtime| runtime.can_batch_isolated_window(frames as u64))
                    {
                        render_isolated_mutable_window(
                            MutableInstrumentChunkContext {
                                revision: &self.revision,
                                midi: crate::session_inventory::EffectiveSessionMidi::new(
                                    self.revision.session(),
                                    self.midi_admission.as_ref(),
                                ),
                                sources: None,
                                routes: &self.route_scratch,
                                runtimes: &mut self.mutable_instruments,
                                onsets: &mut self.mutable_onsets,
                                suppressions: &self.suppression_scratch,
                                events: &mut self.mutable_events,
                                spans: &mut self.spans,
                                performance_frame,
                                arrangement_frame,
                                arrangement_loop_pass,
                                transient: None,
                                chase_at_start,
                                interactive_onset_floor,
                                pending_shared_chase: None,
                                loop_region: active_loop,
                                timing: &timing,
                            },
                            index,
                            track,
                            output,
                        )?;
                        instruments[index] = true;
                    } else if batch_analytic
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
                                (arrangement_frame, performance_frame),
                                output,
                                &self.suppression_scratch,
                                &self.analytic_continuations,
                                Some(self.revision.session().timing()),
                                interactive_onset_floor,
                            )
                            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                        *instruments
                            .get_mut(index)
                            .ok_or(SessionPlaybackError::DeviceRuntime)? = true;
                    } else if route.audio_release.is_none()
                        && (!track.has_streamed_clips || pages.is_some())
                    {
                        if track.audio_content_enabled() {
                            track
                                .render_raw_audio(arrangement_frame, output, pages.as_deref_mut())
                                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                            if let Some(fade) = loop_fade {
                                fade.apply(arrangement_frame, output);
                            }
                        }
                        *eligible
                            .get_mut(index)
                            .ok_or(SessionPlaybackError::DeviceRuntime)? = true;
                    }
                }
                RouteOwner::Session { clip, .. } if batch_analytic => {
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
                        self.render_work.finish(work_start);
                        continue;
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
                    if !prepared.instrument_enabled()
                        || prepared.instrument_template().is_event_source()
                    {
                        self.render_work.finish(work_start);
                        continue;
                    }
                    let floor = self
                        .historical_floor
                        .into_iter()
                        .chain(self.route_historical_floors.get(index).copied().flatten())
                        .max();
                    render_route_source_chunk::<dyn MediaPages, _>(
                        RouteSourceContext {
                            revision: &self.revision,
                            midi,
                            route: *route,
                            historical_floor: floor,
                            interactive_onset_floor,
                            suppressions: &self.suppression_scratch,
                            continuations: &self.analytic_continuations,
                            index,
                            raw: true,
                            loop_fade: None,
                            timing: &timing,
                            table: self.revision.session().sine_table(),
                        },
                        &mut self.spans,
                        performance_frame,
                        arrangement_frame,
                        output,
                        None,
                        SourceStage::Instrument,
                    )?;
                    *instruments
                        .get_mut(index)
                        .ok_or(SessionPlaybackError::DeviceRuntime)? = true;
                }
                // A fading outgoing clip renders on the per-frame route path.
                RouteOwner::SessionAudio { clip, launch_frame }
                    if batch_session && route.audio_release.is_none() =>
                {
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
                        self.render_work.finish(work_start);
                        continue;
                    }
                    let prepared = self
                        .revision
                        .session()
                        .audio_clip(clip)
                        .ok_or(SessionPlaybackError::UnknownClip)?;
                    if prepared.track != route.id {
                        return Err(SessionPlaybackError::ClipTrackMismatch);
                    }
                    match prepared.source() {
                        PreparedAudioSource::Resident(audio) => {
                            if prepared.active {
                                render_resident_session_audio(
                                    prepared,
                                    audio,
                                    launch_frame,
                                    performance_frame,
                                    output,
                                    crate::PreparedTrackMix::identity(),
                                )?;
                            }
                            *is_eligible = true;
                        }
                        PreparedAudioSource::Streamed(_) => {
                            if let Some(pages) = pages.as_deref_mut() {
                                if prepared.active {
                                    render_session_audio_clip(
                                        &self.revision,
                                        route.id,
                                        clip,
                                        launch_frame,
                                        performance_frame,
                                        output,
                                        crate::PreparedTrackMix::identity(),
                                        Some(pages),
                                    )?;
                                }
                                *is_eligible = true;
                            }
                        }
                    }
                }
                _ => {}
            }
            self.render_work.finish(work_start);
        }
        Ok(())
    }
    /// Advance independent resident audio owners and their Main alignment
    /// rings. The frame loop still pushes stamps and sums in its original order.
    pub(in super::super) fn align_resident_tracks(
        &mut self,
        ctx: ResidentAlignContext<'_>,
        eligible: &[bool; MAX_TRACKS],
        aligned: &mut [bool; MAX_TRACKS],
    ) -> Result<(), SessionPlaybackError> {
        let ResidentAlignContext {
            arrangement_frame,
            frames,
            origins,
            observer,
            has_scalar,
        } = ctx;
        aligned.fill(false);
        let Some(compensation) = self.compensation.as_mut() else {
            return Ok(());
        };
        if !compensation.graph.independent_main_routes() {
            return Ok(());
        }
        arrangement_frame
            .checked_add(frames as u64)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        let active_drag_owner = native_parameter_input::active_processing_owner(
            &self.native_parameter_state,
            &self.live_native_input,
        );
        let precompute = self.revision.wave_precompute;
        let session_alignment_blocked = !self.release_scratch.is_empty()
            || self.tail_output_scratch.iter().any(|active| *active);
        for (index, ((route, scratch), aligned)) in self
            .route_scratch
            .iter()
            .zip(&mut self.resident_source_scratch)
            .zip(aligned)
            .enumerate()
        {
            let chain_owner = crate::ProcessorChainOwner::Track(route.id.value());
            let dragged = match active_drag_owner {
                Some(drag_owner) if drag_owner == chain_owner => true,
                Some(crate::ProcessorChainOwner::Source(_)) => self
                    .mutable_instruments
                    .get(index)
                    .is_some_and(Option::is_some),
                _ => false,
            };
            if !eligible[index]
                || !matches!(
                    route.owner,
                    RouteOwner::Arrangement | RouteOwner::SessionAudio { .. }
                )
                || dragged
                || observer.is_some_and(|obs| obs.observes_owner(chain_owner))
                || (has_scalar && precompute.track_has_scalar_automation(index))
                || self.revision.gain_recording_track() == Some(route.id)
                || self.mixer_recording_scratch.affects_track(route.id)
            {
                continue;
            }
            let track = &self.revision.arrangement().tracks()[index];
            if matches!(route.owner, RouteOwner::SessionAudio { .. })
                && (track.instrument.is_some()
                    || track.foreign_instrument.is_some()
                    || track.midi_source_index.is_some()
                    || self.revision.source_routing().is_shared(index)
                    || self.revision.source_routing().contributes(index)
                    || self
                        .mutable_instruments
                        .get(index)
                        .is_some_and(Option::is_some)
                    || self.source_effects.has_chain(index)
                    // Device taps must publish as each frame is rendered.
                    || (self.device_metering && !self.device_chains[index].is_empty())
                    || session_alignment_blocked)
            {
                continue;
            }
            let Some((edge, arrival)) = compensation.graph.resident_main_alignment(index) else {
                continue;
            };
            if track.instrument_id.is_some() || track.instrument_position() != 0 {
                continue;
            }
            let chain = &mut self.device_chains[index];
            let native_origins = if chain.is_empty() {
                None
            } else {
                let Some((incoming, _)) = origins.filter(|&(_, history_frames)| {
                    // In this independent serial track, the fader arrival
                    // bounds the lookback of every native device stage.
                    arrival <= history_frames
                        && track.device_chain.iter().all(|device| {
                            !matches!(
                                device.definition.as_ref(),
                                Some(hex_lattice::PreparedProcessorFactory::Foreign(_))
                            )
                        })
                }) else {
                    continue;
                };
                Some(OriginWindow::new(&compensation.delays, incoming, arrival))
            };
            let work_start = self.render_work.track(index);
            let samples = &mut scratch[..frames];
            for frame in samples.iter_mut() {
                // Match the two zero-valued merges in the scalar route.
                frame[0] += 0.0;
                frame[1] += 0.0;
            }
            track.apply_instrument_input_gain(samples);
            for frame in samples.iter_mut() {
                frame[0] += 0.0;
                frame[1] += 0.0;
            }
            track.apply_instrument_output_gain(samples);
            if let Some(origins) = native_origins.as_ref() {
                for (stage, &node) in compensation.graph.tracks[index].devices.iter().enumerate() {
                    let planned = &compensation.graph.plan.nodes()[node];
                    let input = OriginWindow {
                        delay: planned.input_arrival_frames,
                        ..*origins
                    };
                    let output = OriginWindow {
                        delay: planned.output_arrival_frames,
                        ..*origins
                    };
                    crate::native_parameter_input::process_range_with_key(
                        None,
                        None,
                        chain,
                        stage..stage + 1,
                        samples,
                        0,
                        Some(&input),
                        Some(&output),
                        planned.input_arrival_frames,
                        planned.output_arrival_frames,
                        &mut hex_lattice::RefuseForeign,
                        None,
                        &mut None,
                    )
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                }
            }
            let fader = &mut self.track_fader_scratch[index];
            let automated = track.has_gain_automation();
            for (offset, frame) in samples.iter_mut().enumerate() {
                let mix = if automated {
                    let content = if let Some(origins) = native_origins.as_ref() {
                        origins
                            .stamp(offset)
                            .ok_or(SessionPlaybackError::DeviceRuntime)?
                            .arrangement_frame
                    } else {
                        arrangement_frame + offset as u64
                    };
                    track.mix_at(content)
                } else {
                    track.mix()
                };
                let mix = if automated {
                    mix.with_channel_gain(fader.next_automated(mix.channel_gain()))
                } else {
                    mix.with_channel_gain(fader.next())
                };
                *frame = mix.apply_frame(*frame);
            }
            compensation
                .edge_block(edge, samples)
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            self.render_work.finish(work_start);
            *aligned = true;
        }
        Ok(())
    }
    /// Return the contiguous running history available to independent stages.
    /// A long delay on another track, such as a VST3 bridge, does not enlarge
    /// the native batching window or exclude tracks with shorter arrivals.
    pub(in super::super) fn prepare_native_origin_window(
        &self,
        performance_frame: u64,
        arrangement_frame: u64,
        loop_pass: u64,
        stamps: &mut [Option<TransportStamp>],
    ) -> Result<Option<u32>, SessionPlaybackError> {
        let Some(compensation) = self.compensation.as_ref() else {
            return Ok(None);
        };
        if !compensation.graph.independent_main_routes()
            || self.tail_output_scratch.iter().any(|active| *active)
            || self
                .return_effect_tails
                .slots()
                .iter()
                .flatten()
                .any(|tail| tail.output_active)
        {
            return Ok(None);
        }
        let lookback = compensation.graph.main_latency().min(256);
        let history_frames = (0..lookback)
            .take_while(|&delay| {
                compensation
                    .delays
                    .stamp_at_delay(delay)
                    .is_some_and(|stamp| stamp.transport_is_running)
            })
            .count() as u32;
        for (offset, stamp) in stamps.iter_mut().enumerate() {
            let performance = performance_frame
                .checked_add(offset as u64)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
            let arrangement = arrangement_frame
                .checked_add(offset as u64)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
            *stamp = Some(self.compensated_stamp(performance, arrangement, loop_pass)?);
        }
        Ok(Some(history_frames))
    }

    pub(super) fn compensated_stamp(
        &self,
        performance_frame: u64,
        arrangement_frame: u64,
        loop_pass: u64,
    ) -> Result<TransportStamp, SessionPlaybackError> {
        let revision = Arc::clone(&self.revision);
        let timing = timing_view_for(revision.session(), self.periodic_tempo(), self.anchor);
        let beat = timing
            .frame_to_beat(performance_frame)
            .map_err(|_| SessionPlaybackError::TempoConversion)?;
        let session = self.revision.session();
        let arrangement_beat = session.timing().frame_to_beat(arrangement_frame).ok();
        Ok(TransportStamp {
            authored_clock_epoch: Some(self.authored_clock_epoch),
            tempo_micro_bpm: timing.micro_bpm_at_frame(performance_frame).ok(),
            performance_frame,
            transport_is_running: self.playing,
            arrangement_frame,
            loop_pass,
            performance_beat_raw: beat.raw(),
            arrangement_beat_raw: arrangement_beat.map(hex_project::BeatTime::raw),
            meter: arrangement_beat.map(|beat| session.meter_map().meter_at(beat)),
            cycle_beats_raw: self
                .periodic_tempo_at(arrangement_frame)
                .map(|cycle| cycle.beat_range_raw()),
        })
    }

    /// Prepare the upcoming block's transport stamps either as an O(1) affine
    /// `IncomingStamps::Uniform` run (when canonical-aligned within a single
    /// constant-tempo segment and constant meter) or as a materialized slice in
    /// `out`.
    pub(in super::super) fn try_uniform_stamps_run(
        &self,
        performance_frame: u64,
        arrangement_frame: u64,
        loop_pass: u64,
        count: usize,
    ) -> Result<Option<UniformStampRun>, SessionPlaybackError> {
        if count == 0 {
            return Ok(None);
        }
        performance_frame
            .checked_add((count - 1) as u64)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        arrangement_frame
            .checked_add((count - 1) as u64)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        let session = self.revision.session();
        let cycle_first = self
            .periodic_tempo_at(arrangement_frame)
            .map(|cycle| cycle.beat_range_raw());
        let cycle_last = self
            .periodic_tempo_at(arrangement_frame + (count - 1) as u64)
            .map(|cycle| cycle.beat_range_raw());
        if cycle_first == cycle_last
            && self.periodic_tempo().is_none()
            && self.anchor.is_none()
            && performance_frame == arrangement_frame
        {
            let meter_map = session.meter_map();
            if meter_map.points().len() <= 1
                && let Some((micro_bpm, beats)) = session
                    .timing()
                    .single_constant_tempo_beat_formula(arrangement_frame, count)
            {
                let meter = meter_map.meter_at(hex_project::BeatTime::ZERO);
                return Ok(Some(UniformStampRun {
                    len: count,
                    authored_clock_epoch: Some(self.authored_clock_epoch),
                    tempo_micro_bpm: micro_bpm,
                    transport_is_running: self.playing,
                    meter,
                    cycle_beats_raw: cycle_first,
                    loop_pass,
                    start_frame: arrangement_frame,
                    beats,
                }));
            }
        }
        Ok(None)
    }

    pub(in super::super) fn fill_compensated_stamps_incoming<'a>(
        &self,
        performance_frame: u64,
        arrangement_frame: u64,
        loop_pass: u64,
        out: &'a mut [Option<TransportStamp>],
        arr_beats: &mut [hex_project::BeatTime; 256],
        perf_beats: &mut [hex_project::BeatTime; 256],
    ) -> Result<(IncomingStamps<'a>, Option<IncomingStampSummary>), SessionPlaybackError> {
        let count = out.len();
        if count == 0 {
            return Ok((IncomingStamps::Slice(out), None));
        }
        if count <= 256
            && let Some(run) =
                self.try_uniform_stamps_run(performance_frame, arrangement_frame, loop_pass, count)?
        {
            return Ok((IncomingStamps::Uniform(run), Some(run.summary())));
        }
        let summary = self.fill_compensated_stamps(
            performance_frame,
            arrangement_frame,
            loop_pass,
            out,
            arr_beats,
            perf_beats,
        )?;
        Ok((IncomingStamps::Slice(out), summary))
    }

    pub(in super::super) fn fill_compensated_stamps(
        &self,
        performance_frame: u64,
        arrangement_frame: u64,
        loop_pass: u64,
        out: &mut [Option<TransportStamp>],
        arr_beats: &mut [hex_project::BeatTime; 256],
        perf_beats: &mut [hex_project::BeatTime; 256],
    ) -> Result<Option<IncomingStampSummary>, SessionPlaybackError> {
        let count = out.len();
        if count == 0 {
            return Ok(None);
        }
        performance_frame
            .checked_add((count - 1) as u64)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        arrangement_frame
            .checked_add((count - 1) as u64)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        let session = self.revision.session();
        let cycle_first = self
            .periodic_tempo_at(arrangement_frame)
            .map(|cycle| cycle.beat_range_raw());
        let cycle_last = self
            .periodic_tempo_at(arrangement_frame + (count - 1) as u64)
            .map(|cycle| cycle.beat_range_raw());
        if count <= 256 && cycle_first == cycle_last {
            let canonical_aligned = self.periodic_tempo().is_none()
                && self.anchor.is_none()
                && performance_frame == arrangement_frame;
            if canonical_aligned {
                if let Some(micro_bpm) = session
                    .timing()
                    .fill_constant_segment_beats(arrangement_frame, &mut arr_beats[..count])
                {
                    let meter_map = session.meter_map();
                    let constant_meter =
                        (meter_map.points().len() <= 1).then(|| meter_map.meter_at(arr_beats[0]));
                    let epoch = Some(self.authored_clock_epoch);
                    let playing = self.playing;
                    if let Some(meter) = constant_meter {
                        let mut frame = arrangement_frame;
                        if cycle_first.is_none() {
                            for (slot, &arr_beat) in out.iter_mut().zip(&arr_beats[..count]) {
                                let beat_raw = arr_beat.raw();
                                *slot = Some(TransportStamp {
                                    authored_clock_epoch: epoch,
                                    tempo_micro_bpm: Some(micro_bpm),
                                    performance_frame: frame,
                                    transport_is_running: playing,
                                    arrangement_frame: frame,
                                    loop_pass,
                                    performance_beat_raw: beat_raw,
                                    arrangement_beat_raw: Some(beat_raw),
                                    meter: Some(meter),
                                    cycle_beats_raw: None,
                                });
                                frame += 1;
                            }
                        } else {
                            for (slot, &arr_beat) in out.iter_mut().zip(&arr_beats[..count]) {
                                let beat_raw = arr_beat.raw();
                                *slot = Some(TransportStamp {
                                    authored_clock_epoch: epoch,
                                    tempo_micro_bpm: Some(micro_bpm),
                                    performance_frame: frame,
                                    transport_is_running: playing,
                                    arrangement_frame: frame,
                                    loop_pass,
                                    performance_beat_raw: beat_raw,
                                    arrangement_beat_raw: Some(beat_raw),
                                    meter: Some(meter),
                                    cycle_beats_raw: cycle_first,
                                });
                                frame += 1;
                            }
                        }
                    } else {
                        let mut frame = arrangement_frame;
                        for (slot, &arr_beat) in out.iter_mut().zip(&arr_beats[..count]) {
                            let beat_raw = arr_beat.raw();
                            *slot = Some(TransportStamp {
                                authored_clock_epoch: epoch,
                                tempo_micro_bpm: Some(micro_bpm),
                                performance_frame: frame,
                                transport_is_running: playing,
                                arrangement_frame: frame,
                                loop_pass,
                                performance_beat_raw: beat_raw,
                                arrangement_beat_raw: Some(beat_raw),
                                meter: Some(meter_map.meter_at(arr_beat)),
                                cycle_beats_raw: cycle_first,
                            });
                            frame += 1;
                        }
                    }
                    return Ok(Some(IncomingStampSummary {
                        transport_is_running: playing,
                        constant_tempo_micro_bpm: Some(micro_bpm),
                        contiguous_running: playing,
                        monotonic_arr_beats: true,
                    }));
                }
            } else {
                let timing = timing_view_for(session, self.periodic_tempo(), self.anchor);
                if let Some(micro_bpm) =
                    timing.fill_constant_range_beats(performance_frame, &mut perf_beats[..count])
                    && session
                        .timing()
                        .fill_constant_segment_beats(arrangement_frame, &mut arr_beats[..count])
                        .is_some()
                {
                    let meter_map = session.meter_map();
                    let constant_meter =
                        (meter_map.points().len() <= 1).then(|| meter_map.meter_at(arr_beats[0]));
                    let epoch = Some(self.authored_clock_epoch);
                    let playing = self.playing;
                    for (i, slot) in out.iter_mut().enumerate() {
                        let arr_beat = arr_beats[i];
                        let meter = constant_meter.unwrap_or_else(|| meter_map.meter_at(arr_beat));
                        *slot = Some(TransportStamp {
                            authored_clock_epoch: epoch,
                            tempo_micro_bpm: Some(micro_bpm),
                            performance_frame: performance_frame + i as u64,
                            transport_is_running: playing,
                            arrangement_frame: arrangement_frame + i as u64,
                            loop_pass,
                            performance_beat_raw: perf_beats[i].raw(),
                            arrangement_beat_raw: Some(arr_beat.raw()),
                            meter: Some(meter),
                            cycle_beats_raw: cycle_first,
                        });
                    }
                    return Ok(Some(IncomingStampSummary {
                        transport_is_running: playing,
                        constant_tempo_micro_bpm: Some(micro_bpm),
                        contiguous_running: playing,
                        monotonic_arr_beats: true,
                    }));
                }
            }
        }
        for (offset, slot) in out.iter_mut().enumerate() {
            let perf = performance_frame + offset as u64;
            let arr = arrangement_frame + offset as u64;
            *slot = Some(self.compensated_stamp(perf, arr, loop_pass)?);
        }
        Ok(None)
    }

    /// Append a stamp immediately before consuming that frame. Pre-pushing
    /// a whole window could overwrite the bounded delay history.
    pub(in super::super) fn push_compensated_stamp(
        &mut self,
        performance_frame: u64,
        arrangement_frame: u64,
        loop_pass: u64,
    ) -> Result<(), SessionPlaybackError> {
        let stamp = self.compensated_stamp(performance_frame, arrangement_frame, loop_pass)?;
        self.push_stamp(stamp)
    }

    pub(super) fn push_stamp(&mut self, stamp: TransportStamp) -> Result<(), SessionPlaybackError> {
        self.compensation
            .as_mut()
            .ok_or(SessionPlaybackError::DeviceRuntime)?
            .delays
            .push_transport_stamp(stamp)
            .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
        Ok(())
    }
}
