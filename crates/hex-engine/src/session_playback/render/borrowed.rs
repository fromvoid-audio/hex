//! Core borrowed-block render pipeline for stopped, paused, and playing transport states.

use super::*;

impl SessionPlayback {
    // Keyboard and sequencer voices commit separately. Sample them together
    // only after the whole block succeeds, including stopped monitoring.
    fn publish_sample_playheads(&self) {
        const EMPTY_HEAD: hex_lattice::SamplePlayhead = hex_lattice::SamplePlayhead {
            frame: 0,
            age: 0,
            pad_note: None,
        };
        let mut kb_buf = [EMPTY_HEAD; hex_lattice::PLAYHEAD_SLOTS];
        let kb_info = self
            .live_input
            .computer_keyboard
            .as_ref()
            .and_then(|k| k.sample_playheads(&mut kb_buf));
        // The current selection bank admits one active keyboard epoch at a time.
        let mut cur_buf = [EMPTY_HEAD; hex_lattice::PLAYHEAD_SLOTS];
        let mut cur_info = None;
        for k in &self.live_input.current_sampler_keyboards {
            if let Some(info) = k.sample_playheads(&mut cur_buf) {
                cur_info = Some(info);
                break;
            }
        }
        let mut seq_buf = [EMPTY_HEAD; hex_lattice::PLAYHEAD_SLOTS];
        for (index, track) in self.revision.arrangement().tracks().iter().enumerate() {
            if track.instrument_id.is_none() || track.instrument_bypassed {
                continue;
            }
            let mut merged = [EMPTY_HEAD; hex_lattice::PLAYHEAD_SLOTS];
            let mut merged_len = 0_usize;
            let mut total_voices = 0_u32;
            if let Some((id, count, voices)) = kb_info
                && Some(id) == track.canonical_track_id()
            {
                total_voices = total_voices.saturating_add(voices);
                for &head in &kb_buf[..count] {
                    hex_lattice::insert_playhead_youngest(&mut merged, &mut merged_len, head);
                }
            }
            if let Some((id, count, voices)) = cur_info
                && Some(id) == track.canonical_track_id()
            {
                total_voices = total_voices.saturating_add(voices);
                for &head in &cur_buf[..count] {
                    hex_lattice::insert_playhead_youngest(&mut merged, &mut merged_len, head);
                }
            }
            if let Some(runtime) = self.mutable_instruments.get(index).and_then(Option::as_ref) {
                let (count, voices) = runtime.sample_playheads(&mut seq_buf);
                total_voices = total_voices.saturating_add(voices);
                for &head in &seq_buf[..count] {
                    hex_lattice::insert_playhead_youngest(&mut merged, &mut merged_len, head);
                }
            }
            track
                .instrument_meter
                .observe_sample_playheads(&merged[..merged_len], total_voices);
        }
    }

    #[cfg(test)]
    pub(super) fn render_internal_borrowed<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: Option<&mut P>,
        host: super::dispatch::RenderHost<'_, '_, '_, '_, '_>,
        inputs: RenderBlockInputs<'_>,
    ) -> Result<(), SessionPlaybackError> {
        let revision = Arc::clone(&self.revision);
        self.render_internal_borrowed_with_revision(&revision, output, pages, host, inputs)
    }

    pub(super) fn render_internal_borrowed_with_revision<P: MediaPages + ?Sized>(
        &mut self,
        revision: &PreparedRevision,
        output: &mut [Frame],
        pages: Option<&mut P>,
        host: super::dispatch::RenderHost<'_, '_, '_, '_, '_>,
        inputs: RenderBlockInputs<'_>,
    ) -> Result<(), SessionPlaybackError> {
        let super::dispatch::RenderHost {
            observer,
            mut capture,
            foreign,
            mut wave,
        } = host;
        let RenderBlockInputs {
            sources,
            live_audio,
            pending_monitor_pcm,
        } = inputs;
        if let Some(state) = self.native_input.native_parameter_state.as_deref_mut() {
            state.application = None;
            state.processing = state.input.filter(|_| self.clocks.playing).map(|input| {
                crate::native_parameter_input::Processing::new(
                    input,
                    self.clocks.performance_frame,
                    self.revision.arrangement().main_latency_frames(),
                )
            });
        }
        self.native_input.live_native_input.application = None;
        self.native_input.live_native_input.processing = self
            .native_input
            .live_native_input
            .input
            .filter(|_| self.clocks.playing)
            .map(|input| {
                crate::native_parameter_input::Processing::new(
                    input,
                    self.clocks.performance_frame,
                    self.revision.arrangement().main_latency_frames(),
                )
            });
        self.native_input
            .live_native_input
            .prepare_multi_processing(
                self.clocks.playing,
                self.clocks.performance_frame,
                self.revision.arrangement().main_latency_frames(),
            );
        self.native_input.live_native_input.live_preview_processing = self
            .native_input
            .live_native_input
            .live_preview
            .map(crate::native_parameter_input::Processing::new_live_preview);
        self.begin_midi_capture_render(output.len());
        if self.revision.resource_scope.is_some()
            && self.revision.resource_scope != sources.map(|s| s.id())
        {
            self.fail_midi_capture_render();
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "sampler requires its exact source scope",
            ));
        }
        output.fill([0.0; 2]);
        let stopped_edit_tails = self.stopped_edit_tails();
        let pending_monitor_pcm = pending_monitor_pcm
            || (live_audio.is_none()
                && self.stopped_input_has_history()
                && self
                    .compensation
                    .as_ref()
                    .is_some_and(|runtime| !runtime.delays.pcm_history_is_silent()));
        if output.is_empty()
            || (live_audio.is_none() && self.renders_no_device_chains())
            || (!self.clocks.playing
                && live_audio.is_none()
                && !pending_monitor_pcm
                && !self.foreign_arrangement.has_started()
                && !self.foreign_arrangement.has_keyboard()
                && !self.has_pending_processor_midi_releases()
                && self.live_input.computer_keyboard.is_none()
                && self.live_input.current_sampler_keyboards.is_empty()
                && !self
                    .return_effect_tails
                    .slots()
                    .iter()
                    .flatten()
                    .any(|tail| tail.output_active)
                && self
                    .mutable_instruments
                    .iter()
                    .flatten()
                    .all(|runtime| runtime.committed_is_quiescent())
                && !self.has_analytic_release_output()
                && !self.source_effects.has_monitor_tail()
                && self
                    .device_chains
                    .iter()
                    .all(|chain| chain.committed_range_is_quiescent(0..chain.len()))
                && self
                    .return_chains
                    .iter()
                    .all(|chain| chain.committed_range_is_quiescent(0..chain.len()))
                && self
                    .main_chain
                    .committed_range_is_quiescent(0..self.main_chain.len())
                && !self.tails.output_active.iter().any(|active| *active)
                && self
                    .tails
                    .mutable_instruments
                    .iter()
                    .flatten()
                    .all(|tail| tail.committed_is_quiescent()))
        {
            if let Some(capture) = capture.as_mut() {
                capture.commit(output.len());
            }
            return Ok(());
        }
        // A handoff can occupy a sparse set of slots. Rendering may drain
        // them, but only a handoff can install a new detached owner (which
        // refreshes `detached_tail_group_limit`). Shrink monotonically so
        // blocks with no active tails touch zero detached-tail storage.
        while self.tails.group_limit > 0 {
            let last = self.tails.group_limit - 1;
            if self.tails.groups[last].is_some()
                || self.tails.mutable_instruments[last].is_some()
                || self.tails.output_active[last]
            {
                break;
            }
            self.tails.output_scratch[last] = false;
            self.tails.group_limit = last;
        }
        let tail_limit = self.tails.group_limit;
        let selected = self
            .live_input
            .live_expression
            .as_ref()
            .map(|input| (input.track, input.instrument, input.snapshot()));
        let source_selected = self.live_input.live_expression.as_ref().and_then(|input| {
            input
                .published_snapshot()
                .map(|snapshot| (input.track, input.instrument, snapshot))
        });
        for (route, runtime) in self
            .route_state
            .routes
            .iter()
            .zip(self.mutable_instruments.iter_mut())
        {
            if let Some(runtime) = runtime {
                runtime.expression = match if runtime.is_source_owner() {
                    source_selected
                } else {
                    selected
                } {
                    Some((track, instrument, snapshot))
                        if (track == route.id
                            || self.revision.source_routing().receiver(track)
                                == Some(route.id))
                            && runtime.expression_identity == Some(instrument) =>
                    {
                        Some(snapshot)
                    }
                    _ => runtime.expression,
                };
            }
        }
        for tail in self.tails.mutable_instruments[..tail_limit]
            .iter_mut()
            .flatten()
        {
            if tail.is_powering_off() {
                continue;
            }
            tail.runtime.expression = match if tail.runtime.is_source_owner() {
                source_selected
            } else {
                selected
            } {
                Some((track, instrument, snapshot))
                    if track == tail.track_id
                        && tail.runtime.expression_identity == Some(instrument) =>
                {
                    Some(snapshot)
                }
                _ => tail.runtime.expression,
            };
        }
        if let Some(keyboard) = self.live_input.computer_keyboard.as_mut() {
            keyboard.set_expression(selected);
        }
        let mut observer = observer;
        if let Some(compensation) = self.compensation.as_mut()
            && compensation.delays.begin_transaction().is_err()
        {
            self.fail_midi_capture_render();
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        if let Some(keyboard) = &mut self.live_input.computer_keyboard {
            keyboard.begin_block();
        }
        for keyboard in &mut self.live_input.current_sampler_keyboards {
            keyboard.begin_block();
        }
        self.foreign_arrangement.begin();
        if let Some(router) = self.aux_routers.processor_midi_router.as_deref_mut() {
            router.begin_block();
        }
        if let Some(router) = self.aux_routers.multi_output_router.as_deref_mut() {
            router.begin_block();
        }
        let main_tails_only = !self.clocks.playing
            && live_audio.is_none()
            && !self.foreign_arrangement.has_started()
            && !self.foreign_arrangement.has_keyboard()
            && !self.has_pending_processor_midi_releases()
            && stopped_edit_tails
            && !self.handoff_policy.monitor_source_releases
            && !self.stopped_input_has_history()
            && self.live_input.computer_keyboard.is_none()
            && self.live_input.current_sampler_keyboards.is_empty()
            && !self
                .return_effect_tails
                .slots()
                .iter()
                .flatten()
                .any(|tail| tail.output_active && tail.return_id().is_some());
        let ordinary_monitor = !self.clocks.playing && !main_tails_only;
        let audition_before = self.aux_routers.browser_audition.voices;
        let track_count = self.route_state.routes.len();
        self.scratch.track_faders[..track_count]
            .copy_from_slice(&self.route_state.track_faders[..track_count]);
        for fader in &mut self.scratch.track_faders[..track_count] {
            fader.reset_mute_touched();
        }
        self.scratch.return_fade = self.device_transitions.return_fade;
        self.scratch.live_gain = self.capture_gain.live_gain;
        self.scratch.mixer_recording = self.capture_gain.mixer_recording;
        let result = if self.clocks.playing {
            let mut sinks = RenderSinks {
                observer: &mut observer,
                capture: &mut capture,
                wave: &mut wave,
            };
            self.render_playing(revision, output, pages, &mut sinks, foreign, inputs)
        } else if main_tails_only {
            // No admitted source monitoring can still feed the current chain.
            // Its flag survives input removal until an explicit discontinuity.
            // Detached Main output has no input for the new current chain.
            // Drain only its original owners; do not advance a newly restored
            // plugin's DSP clock by feeding it invented monitoring callbacks.
            self.render_stopped_main_tails(output, foreign)
        } else {
            self.render_keyboard_monitor(
                revision,
                output,
                &mut RenderSinks {
                    observer: &mut observer,
                    capture: &mut capture,
                    wave: &mut wave,
                },
                sources,
                foreign,
                live_audio,
            )
        };
        if result.is_err() {
            if let Some(router) = self.aux_routers.processor_midi_router.as_deref_mut() {
                router.rollback_block();
            }
            if let Some(router) = self.aux_routers.multi_output_router.as_deref_mut() {
                router.rollback_block();
            }
            self.aux_routers.browser_audition.voices = audition_before;
            self.fail_midi_capture_render();
            for chain in self
                .device_chains
                .iter_mut()
                .chain(self.source_effects.chains_mut())
                .chain(self.return_chains.iter_mut())
                .chain(std::iter::once(&mut self.main_chain))
            {
                chain.rollback_block();
            }
            for chain in self.tails.groups[..tail_limit].iter_mut().flatten() {
                chain.rollback_block();
            }
            if let Some(keyboard) = &mut self.live_input.computer_keyboard {
                keyboard.rollback();
            }
            for keyboard in &mut self.live_input.current_sampler_keyboards {
                keyboard.rollback();
            }
            if let Some(compensation) = self.compensation.as_mut() {
                let _ = compensation.delays.rollback_transaction();
            }
            output.fill([0.0; 2]);
            for runtime in self.mutable_instruments.iter_mut().flatten() {
                runtime.rollback_block();
            }
            for tail in self.tails.mutable_instruments[..tail_limit]
                .iter_mut()
                .flatten()
            {
                tail.rollback_block();
            }
            self.return_effect_tails.rollback_block();
            if let Some(daw) = self.daw_modulation.as_deref_mut() {
                daw.rollback_block();
            }
            if let Some(capture) = capture.as_mut() {
                capture.invalidate();
            }
        } else {
            if let Some(compensation) = self.compensation.as_mut()
                && compensation.delays.commit_transaction().is_err()
            {
                if let Some(router) = self.aux_routers.processor_midi_router.as_deref_mut() {
                    router.rollback_block();
                }
                if let Some(router) = self.aux_routers.multi_output_router.as_deref_mut() {
                    router.rollback_block();
                }
                self.aux_routers.browser_audition.voices = audition_before;
                self.fail_midi_capture_render();
                if let Some(keyboard) = &mut self.live_input.computer_keyboard {
                    keyboard.rollback();
                }
                for keyboard in &mut self.live_input.current_sampler_keyboards {
                    keyboard.rollback();
                }
                output.fill([0.0; 2]);
                return Err(SessionPlaybackError::DeviceRuntime);
            }
            self.foreign_arrangement.commit();
            if let Some(router) = self.aux_routers.processor_midi_router.as_deref_mut() {
                router.commit_block();
            }
            if let Some(router) = self.aux_routers.multi_output_router.as_deref_mut() {
                router.commit_block();
            }
            if self.clocks.playing {
                for fader in &mut self.scratch.track_faders[..track_count] {
                    if fader.mute_active() && !fader.mute_touched() {
                        fader.advance_mute_silent(output.len());
                    }
                    fader.reset_mute_touched();
                }
            }
            self.route_state.track_faders[..track_count]
                .copy_from_slice(&self.scratch.track_faders[..track_count]);
            self.device_transitions.return_fade =
                self.scratch.return_fade.filter(|fade| fade.fader.active());
            self.capture_gain.live_gain = self.scratch.live_gain;
            self.capture_gain.mixer_recording = self.scratch.mixer_recording;
            if ordinary_monitor {
                // Main-only draining never staged these source/tail buffers.
                std::mem::swap(&mut self.route_state.releases, &mut self.scratch.releases);
                if tail_limit > 0 {
                    self.tails.output_active[..tail_limit]
                        .copy_from_slice(&self.tails.output_scratch[..tail_limit]);
                }
            }
            if let Some(keyboard) = &mut self.live_input.computer_keyboard {
                keyboard.commit();
            }
            for keyboard in &mut self.live_input.current_sampler_keyboards {
                keyboard.commit();
            }
            if self.telemetry.device_metering {
                self.publish_sample_playheads();
            }
            // The ordinary current context already owns the target endpoint.
            // Retire only after the whole block commits; detached voices retain
            // their own captured transition, and refused blocks keep this state.
            for transition in &mut self.analytic_state.analytic_continuations {
                if transition.as_ref().is_some_and(|transition| {
                    transition
                        .elapsed_at(self.clocks.performance_frame)
                        .is_ok_and(|elapsed| elapsed == transition.duration())
                }) {
                    *transition = None;
                }
            }
            if let Some(capture) = capture.as_mut() {
                capture.commit(output.len());
            }
        }
        if result.is_ok() {
            if let Some(state) = self.native_input.native_parameter_state.as_deref_mut() {
                state.application = state.processing.as_ref().and_then(|input| input.applied);
            }
            self.native_input.live_native_input.application = self
                .native_input
                .live_native_input
                .processing
                .as_ref()
                .and_then(|input| input.applied);
            self.native_input
                .live_native_input
                .finalize_multi_processing();
            self.seal_midi_capture_render();
        }
        result
    }
}
