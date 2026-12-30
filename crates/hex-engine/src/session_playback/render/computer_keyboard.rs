//! Monitor rendering freezes both musical clocks and never consumes authored events.
use super::*;

impl SessionPlayback {
    pub(crate) fn can_switch_keyboard_from(&self, old: &Self) -> bool {
        (old.playing() || self.can_reuse_paused_keyboard_monitor(old))
            && self.handoff_policy.candidate_admission_open
            && self.capture_gain.capture_epoch < u64::MAX
            && old.capture_gain.capture_epoch < u64::MAX
            && Arc::ptr_eq(&self.revision, &old.revision)
            && self.loop_region() == old.loop_region()
            && !self.handoff_policy.live_restart
            && !self.handoff_policy.require_continuous_insert
            && !self.handoff_policy.current_sampler_console
            && !old.handoff_policy.current_sampler_console
            && self.aux_routers.browser_audition.pending_track().is_none()
            && !old.midi_capture_active()
            && !old.foreign_arrangement.has_live_gates()
            && old
                .live_input
                .computer_keyboard
                .as_ref()
                .is_none_or(|k| !k.has_performance_voices())
            && (self.live_input.computer_keyboard.is_some()
                || self.foreign_arrangement.has_keyboard())
    }

    // Redirect an existing keyboard without replacing the mixer that is
    // already monitoring it. First activation after a seek can still need
    // to release authored gates, and a private monitor owns its own history.
    fn can_reuse_paused_keyboard_monitor(&self, old: &Self) -> bool {
        (old.live_input.computer_keyboard.is_some() || old.foreign_arrangement.has_keyboard())
            && (!self.handoff_policy.monitor_source_releases
                || old.handoff_policy.monitor_source_releases)
            && self.handoff_policy.stopped_input.is_none()
            && old.handoff_policy.stopped_input.is_none()
            && self.live_input.defer_paused_source_monitor
                == old.live_input.defer_paused_source_monitor
            && self.live_input.paused_source_monitor.is_some()
                == old.live_input.paused_source_monitor.is_some()
    }

    /// Keep all authored voices, delay lines and processor clocks on the
    /// active owner. The unused candidate retires the old input on control.
    pub(crate) fn swap_keyboard_inputs(&mut self, old: &mut Self) {
        // Invalidate pre-publication capture plans on both owners, just as
        // the general handoff does, even though the mixer stays in place.
        self.capture_gain.capture_epoch += 1;
        old.capture_gain.capture_epoch += 1;
        self.handoff_policy.candidate_admission_open = false;
        std::mem::swap(
            &mut self.live_input.computer_keyboard,
            &mut old.live_input.computer_keyboard,
        );
        std::mem::swap(
            &mut self.live_input.live_expression,
            &mut old.live_input.live_expression,
        );
        self.foreign_arrangement
            .swap_keyboard(&mut old.foreign_arrangement);
    }

    pub(crate) fn prepare_foreign_keyboard(
        &mut self,
        track: hex_project::TrackId,
        input: Arc<crate::live_keyboard_runtime::ComputerKeyboardInput>,
    ) -> Result<(), crate::Invalid> {
        if self.live_input.computer_keyboard.is_some() {
            return Err(crate::Invalid("a computer keyboard is already prepared"));
        }
        self.foreign_arrangement.attach_keyboard(track, input)?;
        if self.validate_candidate_runtime_storage(0).is_err() {
            self.foreign_arrangement.remove_keyboard_on_control();
            return Err(crate::Invalid(
                "computer keyboard exceeds graph storage budget",
            ));
        }
        Ok(())
    }

    pub(crate) fn shares_foreign_keyboard(&self, previous: &Self) -> bool {
        self.foreign_arrangement
            .shares_keyboard(&previous.foreign_arrangement)
    }

    pub(crate) fn detach_foreign_keyboard(&mut self) {
        self.foreign_arrangement.detach_keyboard();
    }

    pub(crate) fn cancel_foreign_keyboard(
        &self,
        priority_stop: Option<&crate::live_keyboard_runtime::KeyboardActivationClock>,
    ) {
        self.foreign_arrangement.cancel_keyboard(priority_stop);
    }

    pub(super) fn render_stopped_main_tails(
        &mut self,
        output: &mut [Frame],
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        self.return_effect_tails.begin_block();
        let clock = crate::effect_clock::ArrangementEffectClock::session(
            self.revision.session().timing(),
            self.clocks.arrangement_frame,
            self.clocks.performance_frame,
            self.clocks.arrangement_loop_pass,
            false,
        );
        let step = if self.compensation.is_some() { 1 } else { 256 };
        for (index, chunk) in output.chunks_mut(step).enumerate() {
            self.return_effect_tails.render_main_chunk(
                chunk,
                MainTailClock::current(self.compensation.as_ref(), &clock),
                index * step,
                foreign,
            )?;
        }
        self.return_effect_tails.commit_block();
        self.revision.arrangement().master_mix().apply(output);
        Ok(())
    }
    pub(crate) fn cancel_current_sampler_keyboard(&mut self) {
        self.live_input.current_sampler_keyboard_revoked = self
            .live_input
            .current_sampler_keyboard_revoked
            .max(self.live_input.current_sampler_keyboard_epoch);
        for keyboard in &mut self.live_input.current_sampler_keyboards {
            keyboard.reset_current_activation();
        }
    }
    pub(crate) fn apply_current_sampler_keyboard(
        &mut self,
        frame: Option<crate::live_keyboard_runtime::CurrentSamplerKeyboardFrame>,
    ) -> Result<(), crate::Invalid> {
        let Some(frame) = frame else {
            self.cancel_current_sampler_keyboard();
            return Ok(());
        };
        if frame
            .words
            .iter()
            .any(|word| !crate::live_keyboard_runtime::valid_key_word(*word))
        {
            return Err(crate::Invalid("sampler keyboard words are invalid"));
        }
        if frame.epoch == 0
            || frame.epoch <= self.live_input.current_sampler_keyboard_revoked
            || frame.epoch < self.live_input.current_sampler_keyboard_epoch
            || !self
                .live_input
                .current_sampler_keyboards
                .iter()
                .any(|k| k.is_current_target(frame.track, frame.device))
        {
            return Err(crate::Invalid("sampler keyboard activation is stale"));
        }
        if frame.epoch != self.live_input.current_sampler_keyboard_epoch {
            self.cancel_current_sampler_keyboard();
            self.live_input.current_sampler_keyboard_epoch = frame.epoch;
        }
        let keyboard = self
            .live_input
            .current_sampler_keyboards
            .iter_mut()
            .find(|k| k.is_current_target(frame.track, frame.device))
            .ok_or(crate::Invalid("sampler keyboard target is unavailable"))?;
        keyboard.set_current_words(frame.words)
    }

    pub(super) fn render_keyboard_monitor(
        &mut self,
        revision: &PreparedRevision,
        output: &mut [Frame],
        sinks: &mut RenderSinks<'_, '_, '_, '_, '_>,
        sources: Option<crate::native_device_resources::SamplerSourcesRef<'_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
        live_audio: Option<LiveTrackAudio<'_>>,
    ) -> Result<(), SessionPlaybackError> {
        let observer = &mut *sinks.observer;
        let capture = &mut *sinks.capture;
        let wave = &mut *sinks.wave;
        for runtime in self.mutable_instruments.iter_mut().flatten() {
            runtime.begin_block();
        }
        if let Some(keyboard) = &mut self.live_input.computer_keyboard {
            self.foreign_arrangement.pad_audition = keyboard.stage_pad_audition(
                &self.revision,
                &mut self.mutable_instruments,
                &self.route_state.source_voice_envelopes,
            )?;
        }
        let pad_capture = self.begin_pad_capture(observer.as_deref());
        self.scratch.releases.clear();
        self.scratch.releases.extend(
            self.route_state
                .releases
                .iter()
                .copied()
                .filter(|entry| entry.end_frame() > self.clocks.performance_frame),
        );
        for release in &self.scratch.releases {
            release
                .monitor_offset
                .checked_add(output.len() as u64)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        }
        let tail_limit = self.tails.group_limit;
        for tail in self.tails.mutable_instruments[..tail_limit]
            .iter_mut()
            .flatten()
        {
            tail.begin_block();
        }
        for chain in self.tails.groups[..tail_limit].iter_mut().flatten() {
            chain.begin_block();
        }
        if tail_limit > 0 {
            self.tails.output_scratch[..tail_limit]
                .copy_from_slice(&self.tails.output_active[..tail_limit]);
        }

        for chain in &mut self.device_chains {
            chain.begin_block();
        }
        for chain in self.source_effects.chains_mut() {
            chain.begin_block();
        }
        for chain in &mut self.return_chains {
            chain.begin_block();
        }
        self.main_chain.begin_block();
        // A state replacement can introduce a retained bus/Main suffix while
        // transport is already stopped. Its real zero-input completion still
        // owns the original endpoint; monitoring must drain that suffix too.
        // An explicit Stop separately resets these tails in the command owner.
        let drain_edit_tails =
            self.clocks.performance_frame == 0 && self.clocks.arrangement_frame == 0;
        if drain_edit_tails {
            self.return_effect_tails.begin_block();
        }
        self.scratch
            .routes
            .copy_from_slice(&self.route_state.routes);
        let mut offset = 0usize;
        while offset < output.len() {
            if self.compensation.is_some() {
                let remaining = (output.len() - offset).min(256);
                let block_span = self
                    .live_input
                    .computer_keyboard
                    .as_ref()
                    .map_or(remaining, |keyboard| keyboard.source_input_span(remaining));
                if self.can_block_compensated_monitor(block_span) {
                    let end = offset
                        .checked_add(block_span)
                        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                    let chunk = &mut output[offset..end];
                    self.with_render_scratch_and_scalar(|playback, render_scratch, _, _| {
                        playback.render_compensated_monitor_block(
                            chunk,
                            compensated::CompensatedBlockCall {
                                revision,
                                timing: RouteChunkTiming {
                                    performance_frame: playback.clocks.performance_frame,
                                    arrangement_frame: playback.clocks.arrangement_frame,
                                    arrangement_loop_pass: playback.clocks.arrangement_loop_pass,
                                    frame_offset: offset,
                                },
                                pages: None,
                                inputs: RenderBlockInputs {
                                    sources,
                                    live_audio,
                                    pending_monitor_pcm: false,
                                },
                                render_scratch,
                            },
                            drain_edit_tails,
                            &mut RenderSinks {
                                observer: &mut *observer,
                                capture: &mut *capture,
                                wave: &mut *wave,
                            },
                            foreign,
                        )
                    })?;
                    self.advance_paused_analytic_releases(block_span)?;
                    offset = end;
                    continue;
                }
            }
            let max_frames =
                (output.len() - offset).min(if self.compensation.is_some() { 1 } else { 256 });
            let count = self
                .live_input
                .computer_keyboard
                .as_ref()
                .map_or(max_frames, |keyboard| {
                    keyboard.source_input_span(max_frames)
                });
            let end = offset
                .checked_add(count)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
            let chunk = &mut output[offset..end];
            if self.compensation.is_some() {
                self.render_compensated_route_frame::<dyn MediaPages>(
                    chunk,
                    compensated::CompensatedFrameCall {
                        revision,
                        timing: RouteChunkTiming {
                            performance_frame: self.clocks.performance_frame,
                            arrangement_frame: self.clocks.arrangement_frame,
                            arrangement_loop_pass: self.clocks.arrangement_loop_pass,
                            frame_offset: offset,
                        },
                        pages: None,
                        observer: &mut *observer,
                        capture: &mut *capture,
                        sources,
                        resident_source: None,
                        live_audio,
                    },
                    ForeignRenderStage {
                        foreign: &mut *foreign,
                        external: None,
                        daw: None,
                    },
                )?;
                if drain_edit_tails {
                    self.return_effect_tails
                        .render_chunk(chunk, offset, capture, foreign)?;
                }
                if let Some(sink) = capture.as_mut() {
                    sink.pre_main(offset, chunk, self.main_serial_latency_frames());
                }
                self.compensation
                    .as_mut()
                    .ok_or(SessionPlaybackError::DeviceRuntime)?
                    .process_main_with_foreign(
                        &mut self.main_chain,
                        chunk,
                        offset,
                        crate::native_parameter_input::StageIo {
                            input: native_parameter_input::active_processing_mut(
                                &mut self.native_input.native_parameter_state,
                                &mut self.native_input.live_native_input,
                            ),
                            external: None,
                            foreign,
                            key: None,
                            observer,
                        },
                    )
                    .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
                let tail_clock = crate::effect_clock::ArrangementEffectClock::session(
                    self.revision.session().timing(),
                    self.clocks.arrangement_frame,
                    self.clocks.performance_frame,
                    self.clocks.arrangement_loop_pass,
                    false,
                );
                if drain_edit_tails {
                    self.return_effect_tails.render_main_chunk(
                        chunk,
                        MainTailClock::current(self.compensation.as_ref(), &tail_clock),
                        offset,
                        foreign,
                    )?;
                }
                self.advance_paused_analytic_releases(count)?;
                offset = end;
                continue;
            }
            for frames in &mut self.scratch.returns {
                frames[..chunk.len()].fill([0.0; 2]);
            }
            let timing = timing_view_for(
                self.revision.session(),
                self.periodic_tempo(),
                self.clocks.anchor,
            );
            for (index, track) in self.revision.arrangement().tracks().iter().enumerate() {
                let mut frames = [[0.0; 2]; 256];
                let frames = &mut frames[..chunk.len()];
                if self.source_input_receiver() == Some(index) {
                    let parameter_context = instrument_automation::SourceAutomation::new(
                        &self.revision,
                        index,
                        instrument_automation::Origin {
                            arrangement: Some(self.clocks.arrangement_frame),
                            performance: self.clocks.performance_frame,
                            pass: self.clocks.arrangement_loop_pass,
                            running: false,
                        },
                        frames.len(),
                    )?;
                    let parameter_block = parameter_context.block();
                    source_live::render_source_live_input(
                        source_live::SourceLiveInput {
                            revision: &self.revision,
                            keyboard: self.live_input.computer_keyboard.as_mut().map(Box::as_mut),
                            source: self.mutable_instruments[index].as_mut(),
                            onsets: &mut self.analytic_state.mutable_onsets,
                            events: &mut self.analytic_state.mutable_events,
                            authored: 0,
                            performance: self.clocks.performance_frame,
                            timing: &timing,
                            playing: false,
                            parameter_values: parameter_block.as_ref().map(|values| {
                                values as &dyn hex_lattice::NativeParameterAutomation
                            }),
                            pending: None,
                        },
                        frames,
                    )?;
                    self.source_effects.stage_effect_notes(
                        index,
                        &mut self.device_chains[index],
                        &self.analytic_state.mutable_events,
                        frames.len(),
                    )?;
                } else if let Some(runtime) = self.mutable_instruments[index]
                    .as_mut()
                    .filter(|runtime| runtime.is_source_owner())
                {
                    self.analytic_state.mutable_onsets.clear();
                    let source_clock = runtime
                        .source_monitor_clock(
                            timing
                                .frame_to_beat(self.clocks.performance_frame)
                                .map_err(|_| SessionPlaybackError::TempoConversion)?
                                .raw(),
                            timing
                                .tempo_micro_bpm_at_frame(self.clocks.performance_frame)
                                .ok_or(SessionPlaybackError::TempoConversion)?,
                            timing.sample_rate(),
                        )
                        .map_err(|error| error.render_error())?;
                    let parameter_context = instrument_automation::SourceAutomation::new(
                        &self.revision,
                        index,
                        instrument_automation::Origin {
                            arrangement: Some(self.clocks.arrangement_frame),
                            performance: self.clocks.performance_frame,
                            pass: self.clocks.arrangement_loop_pass,
                            running: false,
                        },
                        frames.len(),
                    )?;
                    let parameter_block = parameter_context.block();
                    let instrument_bypass = parameter_block.as_ref().map(|block| {
                        crate::mutable_instrument::InstrumentBypassInput {
                            block,
                            offset: 0,
                            static_bypassed: track.instrument_bypassed,
                        }
                    });
                    runtime
                        .process_source_segment(
                            self.clocks.performance_frame,
                            frames,
                            &mut self.analytic_state.mutable_onsets,
                            &mut self.analytic_state.mutable_events,
                            crate::mutable_instrument::SegmentHostInputs {
                                clock: Some(&source_clock),
                                arrangement_clock: parameter_context.arrangement_clock(),
                                automation: parameter_block
                                    .as_ref()
                                    .filter(|values| {
                                        !hex_lattice::NativeParameterAutomation::parameter_ids(
                                            *values,
                                        )
                                        .is_empty()
                                    })
                                    .map(|values| {
                                        values as &dyn hex_lattice::NativeParameterAutomation
                                    }),
                                instrument_bypass,
                                ..Default::default()
                            },
                            None,
                        )
                        .map_err(|error| error.render_error())?;
                    self.source_effects.stage_effect_notes(
                        index,
                        &mut self.device_chains[index],
                        &self.analytic_state.mutable_events,
                        frames.len(),
                    )?;
                }
                if let Some(keyboard) =
                    self.live_input
                        .computer_keyboard
                        .as_mut()
                        .filter(|keyboard| {
                            !keyboard.is_source_input()
                                && Some(keyboard.track()) == track.canonical_track_id()
                        })
                {
                    let clock = keyboard
                        .musical_clock(&timing, self.clocks.performance_frame, false)
                        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                    keyboard
                        .render(frames, Some(&clock))
                        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                }
                for keyboard in self
                    .live_input
                    .current_sampler_keyboards
                    .iter_mut()
                    .filter(|k| Some(k.track()) == track.canonical_track_id())
                {
                    let source = sources.ok_or(SessionPlaybackError::DeviceRuntime)?;
                    let resources = source
                        .resources(keyboard.track())
                        .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
                    keyboard
                        .render_with_resources(frames, None, &resources)
                        .map_err(|e| SessionPlaybackError::Arrangement(e.0))?;
                }
                for release in self.scratch.releases.iter().filter(|release| {
                    release.location.track_index() == index
                        && release.location.tail_group().is_none()
                }) {
                    render_release_raw(
                        release,
                        self.revision.arrangement().shared_contexts(),
                        &self.analytic_state.retained_contexts,
                        &self.analytic_state.analytic_continuations,
                        self.clocks.performance_frame,
                        self.clocks.playing,
                        frames,
                    )?;
                }
                if let Some(slot) = self.tails.receiver_power_off_slots[index].map(usize::from)
                    && let Some(tail) = self.tails.mutable_instruments[slot].as_mut()
                    && !tail.speculative_is_quiescent()
                {
                    process_mutable_tail(
                        tail,
                        &mut self.analytic_state.mutable_onsets,
                        &mut self.analytic_state.mutable_events,
                        self.clocks.performance_frame,
                        frames,
                        &timing,
                        false,
                    )?;
                }
                if self.source_effects.has_chain(index) {
                    let clock = crate::effect_clock::ArrangementEffectClock::session(
                        self.revision.session().timing(),
                        self.clocks.arrangement_frame,
                        self.clocks.performance_frame,
                        self.clocks.arrangement_loop_pass,
                        false,
                    );
                    self.source_effects
                        .process_with_clock(index, frames, &clock)
                        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                }
                track.apply_instrument_output_gain(frames);
                if let Some(input) = live_audio.filter(|input| {
                    input.track == self.scratch.routes[index].id
                        && self.track_monitors_live_audio(
                            index,
                            self.clocks.arrangement_frame,
                            false,
                        )
                }) {
                    for (frame, source) in frames.iter_mut().zip(&input.frames[offset..end]) {
                        frame[0] += source[0];
                        frame[1] += source[1];
                    }
                }
                let chain = &mut self.device_chains[index];
                if chain.is_empty() {
                    track.apply_ordered_suffix(frames);
                } else {
                    crate::native_parameter_input::process_range_with_external(
                        chain,
                        track.instrument_position()..chain.len(),
                        frames,
                        crate::native_parameter_input::StageTiming::zero_latency(offset, None),
                        crate::native_parameter_input::StageIo {
                            input: native_parameter_input::active_processing_mut(
                                &mut self.native_input.native_parameter_state,
                                &mut self.native_input.live_native_input,
                            ),
                            external: None,
                            foreign: &mut hex_lattice::foreign::RefuseForeign,
                            key: None,
                            observer,
                        },
                    )
                    .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
                }
                for (frame_index, frame) in frames.iter_mut().enumerate() {
                    let mix = track.mix_at(self.clocks.arrangement_frame);
                    let fader = &mut self.scratch.track_faders[index];
                    let tap_fader = *fader;
                    let mix = if track.has_gain_automation() {
                        mix.with_channel_gain(fader.next_automated(mix.channel_gain()))
                    } else {
                        mix.with_channel_gain(fader.next())
                    };
                    let mixed = mix.apply_frame(*frame);
                    let source = *frame;
                    *frame = mixed;
                    chunk[frame_index][0] += mixed[0];
                    chunk[frame_index][1] += mixed[1];
                    for send in track.sends() {
                        let mixed = if self.revision.arrangement().return_buses()[send.return_index]
                            .pre_fader
                        {
                            tap_fader.pre_fader(mix, source)
                        } else {
                            mixed
                        };
                        self.scratch.returns[send.return_index][frame_index][0] +=
                            mixed[0] * send.gain;
                        self.scratch.returns[send.return_index][frame_index][1] +=
                            mixed[1] * send.gain;
                    }
                }
                if let Some(capture) = capture.as_mut()
                    && let Some(id) = track.canonical_track_id()
                {
                    capture.add(OutputCaptureId::Track(id), offset, frames)?;
                }
            }
            let mut no_wave = None;
            self.render_return_buses(
                chunk,
                offset,
                None,
                &mut RenderSinks {
                    observer: &mut *observer,
                    capture: &mut *capture,
                    wave: &mut no_wave,
                },
                ForeignRenderStage {
                    foreign: &mut hex_lattice::foreign::RefuseForeign,
                    external: None,
                    daw: None,
                },
            )?;
            if drain_edit_tails {
                self.return_effect_tails
                    .render_chunk(chunk, offset, capture, foreign)?;
            }
            self.render_detached_tails(
                self.clocks.performance_frame,
                chunk,
                offset,
                capture,
                DetachedTailRouting::UNROUTED,
                foreign,
            )?;
            self.advance_paused_analytic_releases(count)?;
            offset = end;
        }
        if self.compensation.is_none() {
            if let Some(sink) = capture.as_mut() {
                sink.pre_main(0, output, self.main_serial_latency_frames());
            }
            let main_clock = crate::effect_clock::ArrangementEffectClock::session(
                self.revision.session().timing(),
                self.clocks.arrangement_frame,
                self.clocks.performance_frame,
                self.clocks.arrangement_loop_pass,
                false,
            );
            crate::main_chain::process_with_native_input_and_external(
                &mut self.main_chain,
                output,
                0,
                Some(&main_clock),
                native_parameter_input::active_processing_mut(
                    &mut self.native_input.native_parameter_state,
                    &mut self.native_input.live_native_input,
                ),
                None,
                observer,
            )
            .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
            if drain_edit_tails {
                for (index, chunk) in output.chunks_mut(256).enumerate() {
                    self.return_effect_tails.render_main_chunk(
                        chunk,
                        MainTailClock::Timeline(&main_clock),
                        index * 256,
                        foreign,
                    )?;
                }
            }
        }
        self.finish_pad_capture(pad_capture, observer, output.len());
        self.commit_instruments();
        for tail in self.tails.mutable_instruments[..tail_limit]
            .iter_mut()
            .flatten()
        {
            tail.commit_block();
        }
        for chain in self.tails.groups[..tail_limit].iter_mut().flatten() {
            chain.commit_block();
        }

        self.main_chain.commit_block();
        if drain_edit_tails {
            self.return_effect_tails.commit_block();
        }
        self.revision.arrangement().master_mix().apply(output);
        for chain in &mut self.device_chains {
            chain.commit_block();
        }
        for chain in self.source_effects.chains_mut() {
            chain.commit_block();
        }
        for chain in &mut self.return_chains {
            chain.commit_block();
        }
        Ok(())
    }
}
