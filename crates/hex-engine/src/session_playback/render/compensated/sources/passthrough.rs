//! Leaf-track passthrough classification, unity fader detection, and batched
//! dry/return send preparation for compensated resident sources.
use super::*;

pub(in super::super) fn resident_return_track_taps(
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

impl SessionPlayback {
    /// Identify resident tracks whose local processing is a pure pass-through;
    /// raw samples stay in scratch so meter observations remain per frame.
    pub(in crate::session_playback::render) fn classify_resident_passthrough_tracks(
        &self,
        eligible: &[bool; MAX_TRACKS],
        observer: Option<&crate::NodeSignalObserver<'_>>,
        has_scalar: bool,
        passthrough: &mut [ResidentRoute; MAX_TRACKS],
    ) {
        passthrough.fill(ResidentRoute::Scalar);
        if !self.scratch.releases.is_empty() {
            return;
        }
        let Some(compensation) = self.compensation.as_ref() else {
            return;
        };
        let mut routed_receivers = [false; MAX_TRACKS];
        if !compensation.resident_return_graph_is_passthrough() {
            let graph = &compensation.graph;
            if !graph.supports_closed_compensated_audio_groups()
                || !graph.supports_block_compensated_routing()
            {
                return;
            }
            // A group or audio-feed receiver must mix its upstream inputs before
            // processing its own signal. Only leaves may read local PCM directly.
            graph.visit_routed_track_inputs(|target| {
                routed_receivers[target] = true;
            });
        }
        let precompute = self.revision.wave_precompute;
        for (index, (route, done)) in self.scratch.routes.iter().zip(passthrough).enumerate() {
            let track = &self.revision.arrangement().tracks()[index];
            let chain_owner = crate::ProcessorChainOwner::Track(route.id.value());
            if routed_receivers[index]
                || !eligible[index]
                || !matches!(
                    route.owner,
                    RouteOwner::Arrangement | RouteOwner::SessionAudio { .. }
                )
                || observer.is_some_and(|obs| obs.observes_owner(chain_owner))
                || (has_scalar && precompute.track_has_scalar_automation(index))
                || native_parameter_input::processing_targets_owner(
                    &self.native_input.native_parameter_state,
                    &self.native_input.live_native_input,
                    chain_owner,
                )
                || self.revision.gain_recording_track() == Some(route.id)
                || self.scratch.mixer_recording.affects_track(route.id)
                || self
                    .revision
                    .arrangement()
                    .daw_modulation()
                    .is_some_and(|d| d.affects_track(route.id))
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
    pub(in crate::session_playback::render) fn prepare_unity_faders(
        &mut self,
        _frames: usize,
        passthrough: &mut [ResidentRoute; MAX_TRACKS],
        aligned: &[bool; MAX_TRACKS],
    ) {
        for index in 0..self.scratch.routes.len() {
            if passthrough[index] != ResidentRoute::Passthrough || aligned[index] {
                continue;
            }
            let fader = self.scratch.track_faders[index];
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
    pub(in crate::session_playback::render) fn prepare_resident_return_sends(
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
            || self.scratch.routes.len() > routes.len()
            || self.scratch.routes.len() != compensation.graph.tracks.len()
            || self.scratch.resident_sources.len() != self.scratch.routes.len()
            || self.scratch.returns.len() != compensation.graph.returns.len()
            || compensation.graph.owner_order.iter().any(|owner| {
                matches!(*owner, crate::signal_graph::Owner::Track(index) if index >= self.scratch.routes.len())
            })
            || routes[..self.scratch.routes.len()]
                .iter()
                .enumerate()
                .any(|(index, route)| *route == ResidentRoute::Scalar || self.scratch.track_faders[index].active())
        {
            return false;
        }
        for scratch in &mut self.scratch.returns {
            scratch[..frames].fill([0.0; 2]);
        }
        for owner in &compensation.graph.owner_order {
            if let crate::signal_graph::Owner::Track(index) = *owner {
                let work_start = self.telemetry.render_work.track(index);
                let samples = &self.scratch.resident_sources[index][..frames];
                let track = &self.revision.arrangement().tracks()[index];
                let mix = track
                    .mix()
                    .with_channel_gain(self.scratch.track_faders[index].current());
                for send in &compensation.graph.tracks[index].sends {
                    for (output, input) in self.scratch.returns[send.target][..frames]
                        .iter_mut()
                        .zip(samples)
                    {
                        let mut value = *input;
                        if routes[index] == ResidentRoute::Passthrough {
                            // Match the per-frame input/output taps below exactly;
                            // the original raw sample remains for meter publication.
                            value = resident_return_track_taps(track, value, routes[index], false);
                            value = if self.revision.arrangement().return_buses()[send.target]
                                .pre_fader
                            {
                                mix.with_channel_gain([1.0; 2]).apply_frame(value)
                            } else {
                                mix.apply_frame(value)
                            };
                        }
                        output[0] += value[0] * send.gain;
                        output[1] += value[1] * send.gain;
                    }
                }
                self.telemetry.render_work.finish(work_start);
            }
        }
        true
    }

    /// After independent sends are prepared, advance each track's dry Main
    /// edge in sample order. The wet Return processors still run per frame.
    /// Keep the undelayed source scratch for the original per-frame meters.
    pub(in crate::session_playback::render) fn prepare_resident_return_main(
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
            self.scratch.resident_sources.iter().zip(routes).enumerate()
        {
            let crate::signal_graph::TrackOutput::Main { edge } =
                compensation.graph.tracks[index].output
            else {
                return Err(SessionPlaybackError::DeviceRuntime);
            };
            let work_start = self.telemetry.render_work.track(index);
            let samples = &samples[..aligned.len()];
            if route == ResidentRoute::Unity {
                aligned.copy_from_slice(samples);
            } else {
                let track = &self.revision.arrangement().tracks()[index];
                let mix = track
                    .mix()
                    .with_channel_gain(self.scratch.track_faders[index].current());
                for (output, &sample) in aligned.iter_mut().zip(samples) {
                    *output =
                        mix.apply_frame(resident_return_track_taps(track, sample, route, false));
                }
            }
            compensation
                .edge_block(edge, aligned)
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            add_main_track(main, aligned);
            self.telemetry.render_work.finish(work_start);
        }
        Ok(())
    }
}
