//! Independent resident audio track processing and Main alignment ring advancement.
use super::*;

impl SessionPlayback {
    /// Advance independent resident audio owners and their Main alignment
    /// rings. The frame loop still pushes stamps and sums in its original order.
    pub(in crate::session_playback::render) fn align_resident_tracks(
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
        let source_dragged = native_parameter_input::processing_targets_any_source(
            &self.native_input.native_parameter_state,
            &self.native_input.live_native_input,
        );
        let precompute = self.revision.wave_precompute;
        let session_alignment_blocked = !self.scratch.releases.is_empty()
            || self.tails.output_scratch.iter().any(|active| *active);
        for (index, ((route, scratch), aligned)) in self
            .scratch
            .routes
            .iter()
            .zip(&mut self.scratch.resident_sources)
            .zip(aligned)
            .enumerate()
        {
            let chain_owner = crate::ProcessorChainOwner::Track(route.id.value());
            let dragged = native_parameter_input::processing_targets_owner(
                &self.native_input.native_parameter_state,
                &self.native_input.live_native_input,
                chain_owner,
            ) || (source_dragged
                && self
                    .mutable_instruments
                    .get(index)
                    .is_some_and(Option::is_some));
            // This shortcut goes straight from the chain to the mixer.
            // A pass-local input must still advance its pre-fader ring.
            if !eligible[index]
                || compensation.retained_fader_edge(index).is_some()
                || !matches!(
                    route.owner,
                    RouteOwner::Arrangement | RouteOwner::SessionAudio { .. }
                )
                || dragged
                || observer.is_some_and(|obs| obs.observes_owner(chain_owner))
                || (has_scalar && precompute.track_has_scalar_automation(index))
                || self.revision.gain_recording_track() == Some(route.id)
                || self.scratch.mixer_recording.affects_track(route.id)
                || self
                    .revision
                    .arrangement()
                    .daw_modulation()
                    .is_some_and(|d| d.affects_track(route.id))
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
                    || (self.telemetry.device_metering && !self.device_chains[index].is_empty())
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
            let work_start = self.telemetry.render_work.track(index);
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
                        chain,
                        stage..stage + 1,
                        samples,
                        crate::native_parameter_input::StageTiming {
                            offset: 0,
                            clock: Some(&input),
                            output_clock: Some(&output),
                            input_arrival: planned.input_arrival_frames,
                            output_arrival: planned.output_arrival_frames,
                        },
                        crate::native_parameter_input::StageIo {
                            input: None,
                            external: None,
                            foreign: &mut hex_lattice::foreign::RefuseForeign,
                            key: None,
                            observer: &mut None,
                        },
                    )
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                }
            }
            let fader = &mut self.scratch.track_faders[index];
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
            self.telemetry.render_work.finish(work_start);
            *aligned = true;
        }
        Ok(())
    }
}
