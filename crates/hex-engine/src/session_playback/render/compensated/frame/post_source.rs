//! Foreign instrument, device-chain, fader, and post-mix routing stages for
//! per-frame compensated track rendering.

use super::*;

pub(super) struct TrackPostSourceContext<'a, 'obs, 'obs_in> {
    pub(super) index: usize,
    pub(super) route: TrackRoute,
    pub(super) daw: Option<&'a crate::daw_modulation::DawModulationRuntime>,
    pub(super) is_pm_dest: bool,
    pub(super) is_pm_source: bool,
    pub(super) performance_frame: u64,
    pub(super) arrangement_frame: u64,
    pub(super) loop_pass: u64,
    pub(super) frame_offset: usize,
    pub(super) timing: &'a crate::prepared_tempo::SessionTimingView<'a>,
    pub(super) take: Option<&'a dyn RecordedTrackSource>,
    pub(super) live_audio: Option<LiveTrackAudio<'a>>,
    pub(super) external: Option<&'a dyn hex_lattice::NativeExternalAutomationSet>,
    pub(super) foreign: &'a mut dyn hex_lattice::foreign::ForeignProcessors,
    pub(super) observer: &'a mut Option<&'obs mut crate::NodeSignalObserver<'obs_in>>,
}

pub(super) struct TrackOutputRouting<'a, 'cap> {
    pub(super) performance_frame: u64,
    pub(super) daw: Option<&'a crate::daw_modulation::DawModulationRuntime>,
    pub(super) owner: crate::signal_graph::Owner,
    pub(super) index: usize,
    pub(super) route: TrackRoute,
    pub(super) mixed: Frame,
    pub(super) pre_fader: Frame,
    pub(super) key: Frame,
    pub(super) detached: Option<&'a [Frame; MAX_TRACKS]>,
    pub(super) detached_sends: Option<&'a [Frame; MAX_TRACKS]>,
    pub(super) batched_sends: bool,
    pub(super) return_offset: usize,
    pub(super) frame_offset: usize,
    pub(super) capture: &'a mut Option<&'cap mut dyn CaptureSink>,
}

impl SessionPlayback {
    pub(super) fn finish_compensated_track_mix(
        &mut self,
        mut audio: [Frame; 1],
        mut generator: [Frame; 1],
        ctx: TrackPostSourceContext<'_, '_, '_>,
    ) -> Result<(Frame, Frame, Frame), SessionPlaybackError> {
        let TrackPostSourceContext {
            daw,
            index,
            route,
            is_pm_dest,
            is_pm_source,
            performance_frame,
            arrangement_frame,
            loop_pass,
            frame_offset,
            timing,
            take,
            live_audio,
            external,
            foreign,
            observer,
        } = ctx;
        let track = &self.revision.arrangement().tracks()[index];
        let compensation = self
            .compensation
            .as_mut()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        if track.foreign_instrument.is_some() {
            let stamp0 = compensation.delays.stamp_at_delay(0);
            let clock = crate::signal_graph::OriginClock(stamp0.as_ref());
            let mut wet = [[0.0; 2]];
            let mut pm = (is_pm_dest || is_pm_source)
                .then(|| self.aux_routers.processor_midi_router.take())
                .flatten();
            let is_mo_source = self
                .aux_routers
                .multi_output_router
                .as_deref()
                .is_some_and(|mo| mo.is_source_track(index));
            let mut mo = is_mo_source
                .then(|| self.aux_routers.multi_output_router.take())
                .flatten();
            let mut routing_error = None;
            let block_frames = frame_offset.saturating_add(1);
            let mut collecting;
            let mut multi_out;
            let (routed, base_foreign): (
                &[hex_lattice::foreign::ForeignNote],
                &mut dyn hex_lattice::foreign::ForeignProcessors,
            ) = if let Some(state) = pm.as_deref_mut() {
                let processor_midi::ProcessorMidiState {
                    router, delivered, ..
                } = state;
                let routed = if is_pm_dest {
                    delivered.as_slice()
                } else {
                    &[]
                };
                let inner: &mut dyn hex_lattice::foreign::ForeignProcessors = if is_pm_source {
                    collecting = processor_midi::CollectingForeign {
                        inner: foreign,
                        router,
                        block_frames,
                        routing_error: &mut routing_error,
                    };
                    &mut collecting
                } else {
                    foreign
                };
                (routed, inner)
            } else {
                (&[], foreign)
            };
            let frame_foreign: &mut dyn hex_lattice::foreign::ForeignProcessors =
                if let Some(slot) = mo.as_deref_mut().and_then(|s| s.slot_for_track_mut(index)) {
                    multi_out = multi_output::MultiOutputForeign {
                        inner: base_foreign,
                        slot,
                        local_offset: 0,
                        chunk_len: 1,
                    };
                    &mut multi_out
                } else {
                    base_foreign
                };
            let frame_res = self.foreign_arrangement.render_frame(
                index,
                track,
                foreign_arrangement::FrameContext {
                    performance: performance_frame,
                    arrangement: arrangement_frame,
                    loop_pass,
                    playing: self.clocks.playing,
                    chase: self.clocks.interactive_start_frame == Some(performance_frame),
                    interactive_onset_floor: (loop_pass == 0)
                        .then_some(self.clocks.interactive_onset_floor)
                        .flatten(),
                },
                foreign_arrangement::SessionRoute {
                    route: effective_midi_route(&self.revision, &self.scratch.routes, index)?,
                    midi: crate::session_inventory::EffectiveSessionMidi::new(
                        self.revision.session(),
                        self.midi_admission.as_ref(),
                    )
                    .with_overdub(overdub(take)),
                    timing,
                    spans: &mut self.spans,
                },
                foreign_arrangement::FrameRenderIo {
                    offset: frame_offset,
                    output: &mut wet,
                    onsets: &mut self.analytic_state.mutable_onsets,
                    routed_notes: routed,
                    foreign: frame_foreign,
                    clock: &clock,
                },
            );
            if let Some(state) = mo {
                self.aux_routers.multi_output_router = Some(state);
            }
            if let Some(state) = pm {
                self.aux_routers.processor_midi_router = Some(state);
            }
            if let Some(err) = routing_error {
                return Err(SessionPlaybackError::ProcessorMidiRouting(err));
            }
            frame_res?;
            generator[0][0] += wet[0][0];
            generator[0][1] += wet[0][1];
        }
        if let Some(source) = take {
            source.render(
                performance_frame,
                if source.is_instrument() {
                    &mut generator
                } else {
                    &mut audio
                },
                timing,
            );
        }
        if self.source_effects.has_chain(index) {
            let stamp0 = compensation.delays.stamp_at_delay(0);
            let clock = crate::signal_graph::OriginClock(stamp0.as_ref());
            self.source_effects
                .process_with_live_input(
                    index,
                    &mut generator,
                    &clock,
                    frame_offset,
                    native_parameter_input::active_processing_mut(
                        &mut self.native_input.native_parameter_state,
                        &mut self.native_input.live_native_input,
                    ),
                )
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        }
        if let Some(input) = live_audio.filter(|input| {
            input.track == route.id
                && Self::track_monitors_live_audio_for(
                    track,
                    route.owner,
                    arrangement_frame,
                    self.clocks.playing,
                )
        }) {
            let source = input.frames[frame_offset];
            audio[0][0] += source[0];
            audio[0][1] += source[1];
        }
        let mut pm = is_pm_source
            .then(|| self.aux_routers.processor_midi_router.take())
            .flatten();
        let mut routing_error = None;
        let block_frames = frame_offset.saturating_add(1);
        let processed_res = {
            let mut collecting;
            let track_foreign: &mut dyn hex_lattice::foreign::ForeignProcessors =
                if let Some(state) = pm.as_deref_mut() {
                    collecting = processor_midi::CollectingForeign {
                        inner: foreign,
                        router: &mut state.router,
                        block_frames,
                        routing_error: &mut routing_error,
                    };
                    &mut collecting
                } else {
                    foreign
                };
            compensation
                .process_track_with_foreign(
                    index,
                    track,
                    &mut self.device_chains[index],
                    crate::signal_graph::TrackFrameInput {
                        audio: audio[0],
                        generator: generator[0],
                        offset: frame_offset,
                        metered: self.telemetry.device_metering,
                    },
                    crate::native_parameter_input::StageIo {
                        input: native_parameter_input::active_processing_mut(
                            &mut self.native_input.native_parameter_state,
                            &mut self.native_input.live_native_input,
                        ),
                        external,
                        foreign: track_foreign,
                        key: None,
                        observer,
                    },
                )
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))
        };
        if let Some(state) = pm {
            self.aux_routers.processor_midi_router = Some(state);
        }
        if let Some(err) = routing_error {
            return Err(SessionPlaybackError::ProcessorMidiRouting(err));
        }
        let mut processed = processed_res?;
        compensation
            .delay_fader_input(index, std::slice::from_mut(&mut processed))
            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        let recording_track = self.revision.gain_recording_track() == Some(route.id);
        let mixer_recording_track = self.scratch.mixer_recording.affects_track(route.id);
        let override_gain = self
            .capture_gain
            .gain_recording_override
            .filter(|_| recording_track);
        let sample_rate = self.revision.arrangement().sample_rate();
        let live_gain = if recording_track {
            compensation.fader_content_frame(index).and_then(|frame| {
                self.scratch
                    .live_gain
                    .next(track, frame, override_gain, sample_rate)
            })
        } else {
            None
        };
        let live_mixer = if mixer_recording_track {
            compensation
                .fader_content_frame(index)
                .map_or_else(Default::default, |frame| {
                    self.scratch
                        .mixer_recording
                        .next_mix_for_track(track, frame, sample_rate)
                })
        } else {
            Default::default()
        };
        let gain = daw.and_then(|d| d.track_gain_at(route.id, 0));
        let pan = daw.and_then(|d| d.track_pan_at(route.id, 0));
        let overridden = live_mixer.has_mix_override() || gain.is_some() || pan.is_some();
        let mix_pair = if overridden {
            compensation.fader_mix_override_split(
                track,
                index,
                live_mixer.gain.or(live_gain).or(gain),
                live_mixer.balance.or(pan),
                live_mixer.muted,
            )
        } else {
            compensation.fader_mix_split(track, index, live_gain)
        };
        let result = if let Some((audible_mix, key_mix)) = mix_pair {
            let fader = &mut self.scratch.track_faders[index];
            let pre_fader = fader.pre_fader(audible_mix, processed);
            let (audible_mix, key_mix) = if live_gain.is_some() || overridden {
                fader.follow(audible_mix.channel_gain());
                if fader.mute_active() {
                    let audible_only = fader.mute_audible_only();
                    let scale = fader.next_mute_scale();
                    let gain = audible_mix.channel_gain();
                    let scaled = [gain[0] * scale, gain[1] * scale];
                    (
                        audible_mix.with_channel_gain(scaled),
                        if audible_only {
                            key_mix
                        } else {
                            key_mix.with_channel_gain(scaled)
                        },
                    )
                } else {
                    (audible_mix, key_mix)
                }
            } else if track.has_gain_automation() || override_gain.is_some() {
                let (audible_gain, key_gain) =
                    fader.next_automated_split(audible_mix.channel_gain());
                (
                    audible_mix.with_channel_gain(audible_gain),
                    key_mix.with_channel_gain(key_gain),
                )
            } else {
                let (audible_gain, key_gain) = fader.next_split();
                (
                    audible_mix.with_channel_gain(audible_gain),
                    key_mix.with_channel_gain(key_gain),
                )
            };
            (
                audible_mix.apply_frame(processed),
                key_mix.apply_frame(processed),
                pre_fader,
            )
        } else {
            ([0.0; 2], [0.0; 2], [0.0; 2])
        };
        Ok(result)
    }

    pub(super) fn route_compensated_track_output(
        &mut self,
        routing: TrackOutputRouting<'_, '_>,
    ) -> Result<(), SessionPlaybackError> {
        let TrackOutputRouting {
            performance_frame,
            daw,
            owner,
            index,
            route,
            mixed,
            key,
            pre_fader,
            detached,
            detached_sends,
            batched_sends,
            return_offset,
            frame_offset,
            capture,
        } = routing;
        let tracks = self.revision.arrangement().tracks();
        let track_is_solo_key_only = tracks[index].solo_muted_key_source();
        let compensation = self
            .compensation
            .as_mut()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        // Only tails with an identical-graph handoff proof may
        // re-enter current authored sends and feeds.
        let routed_audible = if let Some(detached) = detached.as_ref() {
            [mixed[0] + detached[index][0], mixed[1] + detached[index][1]]
        } else {
            mixed
        };
        let routed_key = if let Some(detached) = detached.as_ref() {
            [key[0] + detached[index][0], key[1] + detached[index][1]]
        } else {
            key
        };
        let send_audible = if let Some(detached_sends) = detached_sends.as_ref() {
            [
                mixed[0] + detached_sends[index][0],
                mixed[1] + detached_sends[index][1],
            ]
        } else {
            mixed
        };
        let send_key = if let Some(detached_sends) = detached_sends.as_ref() {
            [
                key[0] + detached_sends[index][0],
                key[1] + detached_sends[index][1],
            ]
        } else {
            key
        };
        let target_preserves_key = match compensation.graph.tracks[index].output {
            crate::signal_graph::TrackOutput::Group { target, .. }
            | crate::signal_graph::TrackOutput::Track { target, .. } => {
                tracks[target].solo_muted_key_source()
                    || self.scratch.track_faders[target].mute_audible_only()
            }
            _ => false,
        };
        let main = compensation
            .route_track_output_split(index, routed_audible, routed_key, target_preserves_key)
            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        if let crate::signal_graph::TrackOutput::Return { target, .. } =
            compensation.graph.tracks[index].output
        {
            self.scratch.returns[target][return_offset][0] += main[0];
            self.scratch.returns[target][return_offset][1] += main[1];
        }
        if let Some(capture) = capture.as_mut() {
            let captured = if track_is_solo_key_only && target_preserves_key {
                [0.0; 2]
            } else {
                main
            };
            capture.add_prepared_frame(
                owner,
                OutputCaptureId::Track(route.id),
                frame_offset,
                captured,
            )?;
        }
        for feed_index in 0..compensation.graph.tracks[index].audio_feeds.len() {
            let feed = &compensation.graph.tracks[index].audio_feeds[feed_index];
            let (target, gain, edge) = (feed.target, feed.gain, feed.edge);
            let feed_signal = if tracks[target].solo_muted_key_source()
                || self.scratch.track_faders[target].mute_audible_only()
            {
                send_key
            } else {
                send_audible
            };
            let sent = compensation
                .edge(edge, [feed_signal[0] * gain, feed_signal[1] * gain])
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            if muted_input(
                &tracks[target],
                &self.scratch.routes[target],
                capture.as_deref(),
                performance_frame,
                compensation.track_input_delay(target),
                1,
            )
            .is_empty()
            {
                compensation.inputs[target][0] += sent[0];
                compensation.inputs[target][1] += sent[1];
            }
        }
        if !batched_sends {
            let send_frame = compensation.fader_content_frame(index);
            let compiled_track = &tracks[index];
            let return_buses = self.revision.arrangement().return_buses();
            let sample_rate = self.revision.arrangement().sample_rate();
            for send_index in 0..compensation.graph.tracks[index].sends.len() {
                let send = &compensation.graph.tracks[index].sends[send_index];
                let live_send_active = self.scratch.mixer_recording.affects_send(
                    route.id,
                    send_index,
                    return_buses,
                    compiled_track,
                );
                let gain = send_frame.map_or(send.gain, |frame| {
                    let live = if live_send_active {
                        self.scratch.mixer_recording.next_send_for_track(
                            compiled_track,
                            return_buses,
                            send_index,
                            frame,
                            sample_rate,
                        )
                    } else {
                        None
                    };
                    live.or_else(|| daw?.track_send_at(route.id, return_buses[send.target].id, 0))
                        .unwrap_or_else(|| compiled_track.send_gain_at(send_index, frame))
                });
                let (target, edge) = (send.target, send.edge);
                let send_audible = if return_buses[target].pre_fader {
                    pre_fader
                } else {
                    send_audible
                };
                let sent = compensation
                    .edge(edge, [send_audible[0] * gain, send_audible[1] * gain])
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                self.scratch.returns[target][return_offset][0] += sent[0];
                self.scratch.returns[target][return_offset][1] += sent[1];
            }
            let extra_sends = self.scratch.mixer_recording.next_extra_sends_for_track(
                route.id,
                return_buses,
                compiled_track,
                sample_rate,
            );
            for &(target, gain) in extra_sends.as_slice() {
                let send_audible = if return_buses[target].pre_fader {
                    pre_fader
                } else {
                    send_audible
                };
                self.scratch.returns[target][return_offset][0] += send_audible[0] * gain;
                self.scratch.returns[target][return_offset][1] += send_audible[1] * gain;
            }
        }
        Ok(())
    }
}
