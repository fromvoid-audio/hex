//! Callback rendering entry points and audible position publication.
use crate::prepared::*;

struct StreamedBlockContext<'a> {
    domain_pages: &'a mut [Option<crate::candidate_custody::DomainEnvelope>; 2],
    wave_pool: &'a mut Option<crate::worker_pool::AudioWorkerPool>,
    pending_play: bool,
    stream_prefix: u64,
}

struct StreamedBlockTaps<'a, 'b, 'c> {
    node: Option<&'a mut hex_engine::NodeSignalObserver<'b>>,
    project: Option<&'a mut hex_engine::ProjectOutputTap<'b, 'c>>,
    foreign: Option<&'a mut dyn hex_lattice::foreign::ForeignProcessors>,
}

impl Callback {
    pub fn render(&mut self, output: &mut [Frame]) -> Result<(), Invalid> {
        let block = self.scheduled_transport();
        let result = self.render_inner(output, block);
        self.release_current_quantum_pins();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if result.is_ok()
            && let Some((_, before, true)) = block
            && let Some((_, after, false)) = self.scheduled_transport()
            && let Ok(frame) = usize::try_from(after.saturating_sub(before))
            && frame < output.len()
            && self
                .custody
                .active
                .as_ref()
                .and_then(ActivePublication::current)
                .is_some_and(|active| active.playback.device_insert_held())
        {
            self.plugins
                .native_sources
                .end_staging_at_rendered_prefix(frame);
        }
        if self.custody.transport_fade.is_some() && !self.transport_fade_pending() {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            if result.is_ok()
                && self.transport_fade_is_pause()
                && let Some((_, before, true)) = block
                && let Some((_, after, false)) = self.scheduled_transport()
                && let Ok(frame) = usize::try_from(after.saturating_sub(before))
                && frame < output.len()
            {
                self.plugins
                    .native_sources
                    .end_staging_at_rendered_prefix(frame);
            }
            self.settle_transport_fade();
        }
        if let Ok(outcome) = &result
            && !outcome.audible_recorded
        {
            self.record_audible_run(outcome.start, output.len());
        }
        if result.is_ok() {
            self.flush_session_route_transitions();
        }
        self.publish_audible_position();
        self.flush_stream_outcomes();
        result.map(|_| ())
    }

    pub(in crate::prepared) fn record_audible_run(
        &mut self,
        block: Option<(u64, u64, bool)>,
        frames: usize,
    ) {
        if let Some((position, performance, true)) = block
            && frames != 0
        {
            // A declicked Pause/Stop can end inside the block; only the frames
            // its performance clock advanced were played (#4151).
            let frames = match self.scheduled_transport() {
                Some((_, after, false)) => usize::try_from(after.saturating_sub(performance))
                    .map_or(frames, |played| played.min(frames)),
                _ => frames,
            };
            if frames > 0 {
                let region = self
                    .custody
                    .active
                    .as_ref()
                    .and_then(ActivePublication::current)
                    .and_then(|active| active.playback.audible_timing().1);
                self.transport
                    .audible_clock
                    .push(position, performance, frames, region);
            }
        }
    }

    /// Scheduled position, performance frame and playing state of the current graph.
    pub(in crate::prepared) fn scheduled_transport(&self) -> Option<(u64, u64, bool)> {
        self.custody
            .active
            .as_ref()
            .and_then(ActivePublication::current)
            .map(|active| {
                (
                    active.playback.position(),
                    active.playback.performance_frame(),
                    active.playback.playing(),
                )
            })
    }

    pub(in crate::prepared) fn publish_audible_position(&self) {
        if let Some(active) = self
            .custody
            .active
            .as_ref()
            .and_then(ActivePublication::current)
        {
            let playback = &active.playback;
            let (latency, _) = playback.audible_timing();
            self.transport.status.audible_position.store(
                self.transport.audible_clock.audible(
                    playback.position(),
                    playback.performance_frame(),
                    latency,
                ),
                Relaxed,
            );
        }
    }
    /// Returns whether a split seek recorded its own suffix and the clock used
    /// for ordinary bookkeeping, adjusted for a pre-render streamed section.
    pub(in crate::prepared) fn render_inner(
        &mut self,
        output: &mut [Frame],
        initial: Option<(u64, u64, bool)>,
    ) -> Result<RenderOutcome, Invalid> {
        if self.transport.status.device_fault.load(Acquire) {
            if !self.transport.status.closing.load(Acquire)
                && !self.transport.device_fault_fenced_in_block
            {
                self.fence_device_fault();
            }
            output.fill([0.0; 2]);
            return Ok(RenderOutcome {
                audible_recorded: false,
                start: initial,
            });
        }
        let yield_successor = self.custody.yield_stream_successor_once;
        let scheduled_revision =
            self.custody
                .deferred
                .as_ref()
                .and_then(|deferred| match deferred {
                    DeferredPublication::Legacy(next) => matches!(
                        next.policy,
                        PublicationPolicy::InstallQuantizedSeekWhenReady { .. }
                            | PublicationPolicy::InheritAtTempoCut(_)
                    )
                    .then_some(next.revision),
                    DeferredPublication::Eligible(next) => {
                        next.tempo_cut().is_some().then_some(next.revision())
                    }
                });
        if !output.is_empty() {
            self.custody.yield_stream_successor_once = false;
        }
        if !yield_successor && !self.transport.status.closing.load(Acquire) {
            match self.custody.deferred.as_ref() {
                Some(DeferredPublication::Legacy(next)) if next.streams.is_some() => {
                    self.advance_legacy_publication(Some(output.len()));
                }
                Some(DeferredPublication::Eligible(next)) if next.streaming_enabled() => {
                    self.advance_eligible_publication(Some(output.len()));
                }
                _ => {}
            }
        }
        if !output.is_empty() {
            self.prepare_midi_recording_quantum(output.len());
        }
        // A replacement may clear the fault above. Until then, no failed graph
        // or its device chain is rendered, including while transport is stopped.
        // Take and live-input quanta still run so a racing take or gesture
        // receives its `OutputFailed` terminal instead of waiting on silence.
        if self.transport.status.render_fault.load(Acquire) {
            self.reject_paused_monitors(input_monitor::MonitorStatus::OutputFault);
            self.capture
                .sample_recording
                .end(crate::sample_recording::End::OutputFailed);
            // Service retirement even though this block cannot supply PCM.
            self.capture
                .rolling_recorder
                .begin(0, None, self.transport.rate);
            if !output.is_empty() {
                self.prepare_gain_recording_quantum();
                self.prepare_native_parameter_quantum();
            }
            output.fill([0.0; 2]);
            return Ok(RenderOutcome {
                audible_recorded: false,
                start: initial,
            });
        }
        let rolling_generation = self
            .custody
            .active
            .as_ref()
            .and_then(ActivePublication::current)
            .map(|active| active.control_context_generation);
        if self.plugins.output_transport.is_some() {
            self.reject_paused_monitors(input_monitor::MonitorStatus::Unsupported);
            self.capture
                .sample_recording
                .end(crate::sample_recording::End::UnsupportedOutput);
            // Service retirement even though this block cannot supply PCM.
            self.capture
                .rolling_recorder
                .begin(0, None, self.transport.rate);
        } else {
            self.capture.sample_recording.begin(output.len());
            self.capture.rolling_recorder.begin(
                output.len(),
                rolling_generation,
                self.transport.rate,
            );
        }
        if !yield_successor {
            self.prewarm_cold_device_fade(output.len());
        }
        // A ready streamed section can install above, before any frames
        // render. Only that transition replaces the original block start.
        let render_start = if scheduled_revision.is_some_and(|revision| {
            self.custody
                .active
                .as_ref()
                .and_then(ActivePublication::current)
                .is_some_and(|active| active.revision == revision)
        }) {
            self.scheduled_transport()
        } else {
            initial
        };
        let scheduled = if self.transport.status.closing.load(Acquire) {
            section_launch::ScheduledCutRender::NotHandled
        } else {
            self.render_scheduled_cut(output)?
        };
        if matches!(scheduled, section_launch::ScheduledCutRender::NotHandled) {
            self.render_project(output, 0)?;
        }
        if self.capture.rolling_recorder.wants_main() {
            self.capture.rolling_recorder.observe_main(output);
        }
        self.capture.rolling_recorder.finish(
            !self.transport.status.closing.load(Acquire)
                && !self.transport.status.render_fault.load(Acquire),
        );
        self.report_sampler_keyboard_rejection();
        if !self.transport.status.closing.load(Acquire) {
            self.capture.sample_preview.mix(output);
        }
        Ok(RenderOutcome {
            audible_recorded: matches!(scheduled, section_launch::ScheduledCutRender::Switched),
            start: render_start,
        })
    }

    pub(in crate::prepared) fn render_project(
        &mut self,
        output: &mut [Frame],
        capture_offset: usize,
    ) -> Result<(), Invalid> {
        if self.native_effects_revoked() {
            self.reject_paused_monitors(input_monitor::MonitorStatus::OutputFault);
            output.fill([0.0; 2]);
            return if self.transport.status.playing.load(Relaxed) {
                Err(Invalid("native effect callback is revoked"))
            } else {
                Ok(())
            };
        }
        self.read_sampler_keyboard();
        if !output.is_empty() {
            self.prepare_gain_recording_quantum();
            self.prepare_native_parameter_quantum();
        }
        self.reconcile_processor_audition();
        self.begin_project_spectrum(output.len());
        let active = self
            .custody
            .active
            .as_ref()
            .and_then(ActivePublication::current);
        let targets = self
            .capture
            .spectrum_capture
            .as_ref()
            .and(self.capture.spectrum_target.current_targets());
        self.capture.spectrum_stages.begin(
            targets,
            self.capture.spectrum_target.current_epoch(),
            output.len(),
            |target| {
                active.as_ref().is_some_and(|active| {
                    active.control_context_generation == target.project_generation
                        && active.revision >= target.activation_floor
                        && active.playback.sample_rate() == target.sample_rate_hz
                        && target.sample_rate_hz == self.transport.rate
                })
            },
        );
        let node_observed = self.capture.spectrum_stages.observing();
        let project_observed = self
            .capture
            .spectrum_capture
            .as_ref()
            .and_then(|c| c.project.as_ref())
            .is_some_and(|p| p.observing());
        let recording_source = self.recording_source();
        if self
            .capture
            .sample_recording
            .selection()
            .is_some_and(|layout| {
                self.transport.status.closing.load(Acquire)
                    || layout
                        .expected_source
                        .is_some_and(|source| Some(source) != recording_source)
                    || active.as_ref().is_none_or(|active| {
                        active.control_context_generation != layout.generation
                            || active.playback.sample_rate() != self.transport.rate
                            || !active.playback.project_sample_sources_supported(layout)
                    })
            })
        {
            self.capture
                .sample_recording
                .end(crate::sample_recording::End::SourceChanged);
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if self.capture.input_monitor.has_paused_binding() {
            self.plugins
                .paused_notes
                .reject_paused(input_monitor::MonitorStatus::Unsupported);
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if self.plugins.paused_notes.has_paused_source_binding() {
            let playback = self
                .custody
                .active
                .as_mut()
                .and_then(ActivePublication::legacy_mut)
                .filter(|graph| {
                    capture_offset == 0
                        && !self.transport.status.closing.load(Acquire)
                        && self.plugins.output_transport.is_none()
                        && self.transport.recovery_seek_pending.is_none()
                        && self.custody.stream_pending_play.is_none()
                        && self.custody.transport_fade.is_none()
                        && graph
                            .streams
                            .as_ref()
                            .is_none_or(|streams| streams.permits_paused_monitor())
                })
                .map(|graph| graph.playback.as_mut());
            let stages = &mut self.capture.spectrum_stages;
            let mut observe = |identity: hex_engine::PostNodeIdentity,
                               phase: hex_engine::NodeSignalPhase,
                               offset: usize,
                               frames: &[Frame]| {
                stages.observe_signal(targets, identity, phase, offset, frames)
            };
            let observer: Option<&mut hex_engine::NodeSignalObserver<'_>> =
                node_observed.then_some(&mut observe);
            if self.plugins.paused_notes.render_paused_source(
                recording_source,
                self.transport.status.transport_epoch.load(Acquire),
                playback,
                output,
                observer,
                self.plugins.paused_monitor_host_frames.map(|frames| {
                    native_effects::PausedNoteBanks::new(
                        &mut self.plugins.native_sources,
                        &mut self.plugins.paused_native_sources,
                        frames,
                    )
                }),
            ) {
                self.publish_transport();
                self.publish_active_routes(false);
                return Ok(());
            }
        }
        let active = self
            .custody
            .active
            .as_ref()
            .and_then(ActivePublication::current);
        let resident = self
            .custody
            .active
            .as_ref()
            .is_some_and(|active| !active.streaming_enabled());
        let mut recording = self.capture.sample_recording.observation();
        if self.capture.input_monitor.has_paused_binding() {
            let paused_playback = self
                .custody
                .active
                .as_ref()
                .and_then(ActivePublication::legacy)
                .filter(|graph| {
                    !node_observed
                        && !project_observed
                        && recording.is_none()
                        && !self.transport.status.closing.load(Acquire)
                        && self.transport.recovery_seek_pending.is_none()
                        && self.custody.stream_pending_play.is_none()
                        && self.custody.transport_fade.is_none()
                        && graph
                            .streams
                            .as_ref()
                            .is_none_or(|streams| streams.permits_paused_monitor())
                })
                .map(|active| active.playback.as_ref());
            if self.capture.input_monitor.render_paused(
                recording_source,
                self.transport.status.transport_epoch.load(Acquire),
                paused_playback,
                output,
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                self.plugins
                    .paused_monitor_host_frames
                    .map(|frames| (&mut self.plugins.paused_native_sources, frames)),
            ) {
                self.publish_transport();
                self.publish_active_routes(false);
                return Ok(());
            }
        }
        let monitor_track = self.capture.input_monitor.target();
        let monitor_supported = output.len() <= 256
            && resident
            && !project_observed
            && recording
                .as_ref()
                .is_none_or(|(layout, _)| layout.timing_only)
            && active.as_ref().is_some_and(|active| {
                monitor_track.is_some_and(|target| match target {
                    hex_engine::OutputCaptureId::Track(track) => {
                        active.playback.project_output_supported(&[track.value()])
                    }
                    _ => false,
                })
            });
        let playing = active
            .as_ref()
            .is_some_and(|active| active.playback.playing());
        let mut live_input = monitor_track.map(|_| [[0.0; 2]; 256]);
        let live_len = output.len().min(256);
        let monitor = live_input.as_mut().and_then(|input| {
            self.capture.input_monitor.read(
                recording_source,
                monitor_supported,
                playing,
                &mut input[..live_len],
            )
        });
        let mut rolling_track = self.capture.rolling_recorder.track_target();
        if let Some(track_id) = rolling_track
            && active
                .as_ref()
                .is_none_or(|active| !active.playback.project_output_supported(&[track_id]))
        {
            self.capture.rolling_recorder.discard_stage();
            rolling_track = None;
        }
        let rolling_track_slice = rolling_track.map(|id| [id]);
        if !node_observed
            && !project_observed
            && recording.is_none()
            && monitor.is_none()
            && rolling_track.is_none()
        {
            return self.render_unobserved(output, capture_offset);
        }
        if self.transport.status.closing.load(Acquire) {
            output.fill([0.0; 2]);
            return Ok(());
        }
        let stages = &mut self.capture.spectrum_stages;
        let targets = self.capture.spectrum_target.current_targets();
        let mut observe = |identity: hex_engine::PostNodeIdentity,
                           phase: hex_engine::NodeSignalPhase,
                           offset: usize,
                           frames: &[Frame]| {
            stages.observe_signal(targets, identity, phase, offset, frames)
        };
        let mut project_capture = self
            .capture
            .spectrum_capture
            .as_mut()
            .and_then(|c| c.project.as_mut());
        let selection = project_capture
            .as_ref()
            .and_then(|p| p.selection())
            .filter(|_| project_observed);
        let (record_tracks, returns) = recording
            .as_ref()
            .map_or((&[][..], &[][..]), |(layout, _)| {
                (layout.tracks.as_ref(), layout.returns.as_ref())
            });
        let spectrum_tracks = selection.as_ref().map_or(&[][..], |s| s.tracks());
        let mut joined_base = [0; crate::sample_recording::TRACKS];
        let base_tracks =
            crate::sample_recording::merge_tracks(spectrum_tracks, record_tracks, &mut joined_base);
        let mut joined = [0; crate::sample_recording::TRACKS];
        let tracks = match (base_tracks, rolling_track_slice.as_ref()) {
            (Some(base), Some(rolling)) => {
                crate::sample_recording::merge_tracks(base, rolling, &mut joined)
            }
            (base, None) => base,
            (None, Some(_)) => None,
        };
        // A failed selection merge must invalidate recording even when its
        // timing-only layout no longer relies on a Main PCM observation.
        if project_observed
            && tracks.is_none()
            && let Some((layout, stage)) = recording.as_mut()
        {
            stage.observe(layout, hex_engine::ProjectSignal::Unavailable, 0, &[]);
        }
        let recording_observed = recording.is_some();
        let rolling_observed = rolling_track.is_some();
        let timing_only_recording = recording
            .as_ref()
            .is_some_and(|(layout, _)| layout.timing_only);
        let recording = std::cell::RefCell::new(recording);
        let rolling_recorder = &mut self.capture.rolling_recorder;
        let mut observe_project = |signal, offset, frames: &[Frame]| {
            if let Some(project) = project_capture.as_mut()
                && match signal {
                    hex_engine::ProjectSignal::Track(id) => {
                        spectrum_tracks.binary_search(&id).is_ok()
                    }
                    hex_engine::ProjectSignal::Return(_) => false,
                    _ => true,
                }
            {
                project.observe(signal, offset, frames);
            }
            if recording_observed
                && let Ok(mut recording) = recording.try_borrow_mut()
                && let Some((layout, stage)) = recording.as_mut()
            {
                stage.observe(layout, signal, capture_offset + offset, frames);
            }
            if rolling_observed {
                rolling_recorder.observe_track(signal, capture_offset + offset, frames);
            }
        };
        let mut observe_timing = |offset, start, frames, map: &hex_engine::PreparedTempoMap| {
            if let Ok(mut recording) = recording.try_borrow_mut()
                && let Some((_, stage)) = recording.as_mut()
            {
                stage.observe_timing(capture_offset + offset, start, frames, map);
            }
        };
        let mut project = if timing_only_recording && !project_observed && !rolling_observed {
            Some(hex_engine::ProjectOutputTap::timing_only(
                &mut observe_timing,
                &mut observe_project,
            ))
        } else {
            tracks
                .filter(|_| project_observed || recording_observed || rolling_observed)
                .and_then(|tracks| {
                    let tap = hex_engine::ProjectOutputTap::with_returns(
                        tracks,
                        returns,
                        &mut observe_project,
                    )?;
                    Some(if recording_observed {
                        tap.with_timing(&mut observe_timing)
                    } else {
                        tap
                    })
                })
        };
        let node: Option<&mut hex_engine::NodeSignalObserver<'_>> = if node_observed {
            Some(&mut observe)
        } else {
            None
        };
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let has_endpoints = self.plugins.native_sources.has_endpoints();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let mut foreign_window =
            NativeEffectWindow::new(&mut self.plugins.native_sources, capture_offset);
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let foreign: Option<&mut dyn hex_lattice::foreign::ForeignProcessors> =
            has_endpoints.then_some(&mut foreign_window);
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let foreign = None;
        if let Some(mut active) = self
            .custody
            .active
            .as_mut()
            .and_then(ActivePublication::stream_view)
        {
            let (outcome, action_pending, capacity_conflict) = Self::render_streamed_block(
                &mut active,
                StreamedBlockContext {
                    domain_pages: &mut self.custody.domain_pages,
                    wave_pool: &mut self.transport.wave_pool,
                    pending_play: self.custody.stream_pending_play.is_some(),
                    stream_prefix: self.custody.stream_prefix,
                },
                output,
                StreamedBlockTaps {
                    node,
                    project: project.as_mut(),
                    foreign,
                },
            );
            self.finish_streamed_render(
                capture_offset,
                output.len(),
                outcome,
                action_pending,
                capacity_conflict,
                false,
            )?;
        } else if let Some(mut active) = self
            .custody
            .active
            .as_mut()
            .and_then(ActivePublication::current_mut)
        {
            if let (Some(track), Some(input)) = (monitor, live_input.as_ref()) {
                active.playback.render_with_live_track_audio(
                    output,
                    track,
                    &input[..live_len],
                    node,
                    project.as_mut(),
                    foreign,
                )?;
            } else {
                let wave = self
                    .transport
                    .wave_pool
                    .as_mut()
                    .map(|pool| pool as &mut dyn hex_engine::WaveExecutor);
                active.playback.render_with_signal_observers(
                    output,
                    node,
                    project.as_mut(),
                    foreign,
                    wave,
                )?;
            }
        } else {
            output.fill([0.0; 2]);
        }
        self.publish_transport();
        self.publish_active_routes(false);
        Ok(())
    }

    fn render_streamed_block(
        active: &mut crate::candidate_custody::StreamActiveView<'_>,
        context: StreamedBlockContext<'_>,
        output: &mut [Frame],
        taps: StreamedBlockTaps<'_, '_, '_>,
    ) -> (crate::candidate_custody::StreamOutcome, bool, bool) {
        let wave = context
            .wave_pool
            .as_mut()
            .map(|pool| pool as &mut dyn hex_engine::WaveExecutor);
        let outcome = active.render_streamed_with_foreign(
            context.domain_pages,
            context.pending_play,
            context.stream_prefix,
            output,
            taps.node,
            taps.project,
            taps.foreign,
            wave,
        );
        let action_pending = active.has_stream_action();
        let capacity_conflict = active.capacity_conflict();
        (outcome, action_pending, capacity_conflict)
    }

    fn finish_streamed_render(
        &mut self,
        capture_offset: usize,
        frames: usize,
        mut outcome: crate::candidate_custody::StreamOutcome,
        action_pending: bool,
        capacity_conflict: bool,
        publish_before_stage: bool,
    ) -> Result<(), Invalid> {
        streaming::count_starvation(
            &self.transport.status,
            self.custody.stream_pending_play.is_some(),
            action_pending,
            &outcome,
        );
        self.resolve_recovery_seek(action_pending, outcome.action_rejection);
        if capacity_conflict && self.yield_pending_stream_successor() {
            outcome.readiness_refused = false;
        }
        self.end_native_staging_at_stream_hold(capture_offset, frames, &outcome);
        let streaming::RecordedStreamOutcome {
            applied_play,
            applied_action,
            rejected_action,
            fault,
        } = streaming::record_outcome(
            &self.transport.status,
            &mut self.custody.stream_pending_play,
            self.custody.stream_prefix,
            action_pending,
            outcome,
        );
        if publish_before_stage {
            self.publish_transport();
            self.publish_active_routes(false);
        }
        if let Some((ticket, reason)) = rejected_action {
            self.stage_stream_outcome(ticket, action_outcomes::Outcome::Rejected(reason));
        }
        if let Some(ticket) = applied_action {
            self.stage_stream_outcome(ticket, action_outcomes::Outcome::Applied);
        }
        if let Some(ticket) = applied_play {
            self.stage_stream_outcome(ticket, action_outcomes::Outcome::Applied);
        }
        if let Some(error) = fault {
            return Err(error);
        }
        Ok(())
    }

    pub(in crate::prepared) fn render_unobserved(
        &mut self,
        output: &mut [Frame],
        capture_offset: usize,
    ) -> Result<(), Invalid> {
        if self.transport.status.closing.load(Acquire) {
            output.fill([0.0; 2]);
            return Ok(());
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let has_endpoints = self.plugins.native_sources.has_endpoints();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let mut foreign_window =
            NativeEffectWindow::new(&mut self.plugins.native_sources, capture_offset);
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let foreign: Option<&mut dyn hex_lattice::foreign::ForeignProcessors> =
            has_endpoints.then_some(&mut foreign_window);
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let foreign = {
            let _ = capture_offset;
            None
        };
        if let Some(mut active) = self
            .custody
            .active
            .as_mut()
            .and_then(ActivePublication::stream_view)
        {
            let (outcome, action_pending, capacity_conflict) = Self::render_streamed_block(
                &mut active,
                StreamedBlockContext {
                    domain_pages: &mut self.custody.domain_pages,
                    wave_pool: &mut self.transport.wave_pool,
                    pending_play: self.custody.stream_pending_play.is_some(),
                    stream_prefix: self.custody.stream_prefix,
                },
                output,
                StreamedBlockTaps {
                    node: None,
                    project: None,
                    foreign,
                },
            );
            self.finish_streamed_render(
                capture_offset,
                output.len(),
                outcome,
                action_pending,
                capacity_conflict,
                true,
            )?;
            return Ok(());
        }
        if self.custody.active.is_none()
            && self
                .custody
                .deferred
                .as_ref()
                .is_some_and(|deferred| match deferred {
                    DeferredPublication::Legacy(next) => next.streams.is_some(),
                    DeferredPublication::Eligible(next) => next.streaming_enabled(),
                })
        {
            output.fill([0.0; 2]);
            let fault = streaming::record_outcome(
                &self.transport.status,
                &mut self.custody.stream_pending_play,
                self.custody.stream_prefix,
                false,
                crate::candidate_custody::StreamOutcome {
                    progress: crate::candidate_custody::StreamProgress::Buffering {
                        committed_frames: 0,
                    },
                    play_applied: false,
                    readiness_refused: false,
                    source_changed: false,
                    read_failed: false,
                    fault: None,
                    action_rejection: None,
                    action_applied: None,
                    activated: None,
                },
            )
            .fault;
            if let Some(error) = fault {
                return Err(error);
            }
            return Ok(());
        }
        if let Some(mut active) = self
            .custody
            .active
            .as_mut()
            .and_then(ActivePublication::current_mut)
        {
            let wave = self
                .transport
                .wave_pool
                .as_mut()
                .map(|pool| pool as &mut dyn hex_engine::WaveExecutor);
            active
                .playback
                .render_with_signal_observers(output, None, None, foreign, wave)?;
        } else {
            output.fill([0.0; 2]);
        }
        self.publish_transport();
        self.publish_active_routes(false);
        Ok(())
    }
}
