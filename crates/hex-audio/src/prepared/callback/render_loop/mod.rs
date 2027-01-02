//! Callback rendering entry points and audible position publication.
mod project;

use super::CaptureRenderParts;
use crate::prepared::*;
use hex_engine::playback::METRONOME_BLOCK_FRAMES;

struct StreamedBlockContext<'a> {
    protect_clock: bool,
    domain_pages: &'a mut [Option<crate::candidate_custody::DomainEnvelope>; 2],
    wave_pool: &'a mut Option<crate::worker_pool::AudioWorkerPool>,
    pending_play: bool,
    stream_prefix: u64,
}

struct StreamedBlockTaps<'a, 'b, 'c> {
    live: Option<hex_engine::LiveTrackAudioInput<'a>>,
    node: Option<&'a mut hex_engine::NodeSignalObserver<'b>>,
    project: Option<&'a mut hex_engine::ProjectOutputTap<'b, 'c>>,
    foreign: Option<&'a mut dyn hex_lattice::foreign::ForeignProcessors>,
}

impl Callback {
    pub fn render(&mut self, output: &mut [Frame]) -> Result<(), Invalid> {
        let _rt_guard = hex_lattice_contract::enter_realtime_callback();
        // Latch once for the graph and independent monitor across all cuts.
        self.scene_metronome.settings = self.transport.status().metronome_settings();
        // The device already delivers bounded quanta. Keep larger direct
        // renders on the same path when a separate built-in click is needed.
        if output.len() > METRONOME_BLOCK_FRAMES && self.builtin_click_enabled() {
            for block in output.chunks_mut(METRONOME_BLOCK_FRAMES) {
                self.render_quantum(block)?;
            }
            return Ok(());
        }
        self.render_quantum(output)
    }

    fn builtin_click_enabled(&self) -> bool {
        self.custody
            .active()
            .and_then(ActivePublication::current)
            .is_some_and(|active| active.playback.metronome_enabled())
            && self.scene_metronome.settings.sound != hex_engine::playback::MetronomeSound::Custom
    }

    fn render_quantum(&mut self, output: &mut [Frame]) -> Result<(), Invalid> {
        let entry = self.transport.host_callback_entry();
        if let Some(pool) = self.transport.wave_pool_mut() {
            if pool.awaiting_tasks() {
                output.fill([0.0; 2]);
                let result = pool.recovery_status();
                self.release_current_quantum_pins();
                return result;
            }
            pool.begin_render(entry.unwrap_or_else(Instant::now));
        }
        let block = self.scheduled_transport();
        let result = self.render_inner(output, block);
        if matches!(
            &result,
            Err(Invalid(hex_engine::wave_executor::PROCESSING_STALLED))
        ) && self
            .transport
            .wave_pool()
            .is_some_and(|pool| pool.awaiting_tasks())
        {
            output.fill([0.0; 2]);
            self.release_current_quantum_pins();
            self.flush_stream_outcomes();
            return Ok(());
        }
        self.smooth_audition_stop(output, result.is_ok());
        self.release_current_quantum_pins();
        if result.is_ok()
            && let Some((_, before, _)) = block
            && let Some(active) = self.custody.active().and_then(ActivePublication::current)
            && active.playback.device_insert_held()
            && let Some(rendered) = active.playback.performance_frame().checked_sub(before)
            && let Ok(frame) = usize::try_from(rendered)
            && frame < output.len()
        {
            self.capture
                .sample_recording_mut()
                .observe_insert_hold(frame, output.len());
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            if matches!(block, Some((_, _, true))) {
                self.plugins
                    .native_sources_mut()
                    .end_staging_at_rendered_prefix(frame);
            }
        }
        if self.custody.transport_fade().is_some() && !self.transport_fade_pending() {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            if result.is_ok()
                && self.transport_fade_is_pause()
                && let Some((_, before, true)) = block
                && let Some((_, after, false)) = self.scheduled_transport()
                && let Ok(frame) = usize::try_from(after.saturating_sub(before))
                && frame < output.len()
            {
                self.plugins
                    .native_sources_mut()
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
            let preview = self.capture.sample_preview().requires_sync();
            let settings = self.scene_metronome.settings;
            let custom = settings.sound == hex_engine::playback::MetronomeSound::Custom
                && !self.transport.status().device_fault.load(Acquire)
                && !self.transport.status().render_fault.load(Acquire)
                && !self.native_effects_revoked();
            if (preview || custom) && !self.transport.status().closing.load(Acquire) {
                let runtime = self
                    .custody
                    .active()
                    .and_then(ActivePublication::current)
                    .map(|active| active.playback)
                    .filter(|p| p.playing());
                let (end, latency) =
                    runtime.map_or((0, 0), |p| (p.performance_frame(), p.audible_timing().0));
                let frames = output.len();
                let beats = || {
                    self.transport
                        .audible_clock()
                        .output_frames(end, frames, latency)
                        .map(|frame| frame.and_then(|at| runtime?.arrangement_beat_q32_at(at)))
                };
                if preview {
                    self.capture.sample_preview_mut().mix_synced(
                        output,
                        runtime.is_some(),
                        beats(),
                    );
                }
                // Outside the project graph, its recording taps and Main latency.
                if custom && runtime.is_some_and(|p| p.metronome_enabled()) {
                    self.scene_metronome.mix(output, beats(), settings.gain());
                } else {
                    self.scene_metronome.reset_gain();
                }
            } else {
                self.scene_metronome.reset_gain();
            }
            let monitoring = self
                .custody
                .active()
                .and_then(ActivePublication::current)
                .is_some_and(|active| {
                    (active.playback.playing() || matches!(block, Some((_, _, true))))
                        && active.playback.metronome_enabled()
                });
            self.monitor_ceiling.set_enabled(monitoring);
            // A bridged output is limited after its final processor instead.
            if self.output_transport_quantum().is_none() {
                self.monitor_ceiling.process(output);
            }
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
                    .active()
                    .and_then(ActivePublication::current)
                    .and_then(|active| active.playback.audible_timing().1);
                self.transport
                    .audible_clock_mut()
                    .push(position, performance, frames, region);
            }
        }
    }

    /// Scheduled position, performance frame and playing state of the current graph.
    pub(in crate::prepared) fn scheduled_transport(&self) -> Option<(u64, u64, bool)> {
        self.custody
            .active()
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
        if let Some(active) = self.custody.active().and_then(ActivePublication::current) {
            let playback = &active.playback;
            let (latency, _) = playback.audible_timing();
            self.transport.status().audible_position.store(
                self.transport.audible_clock().audible(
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
        if self.transport.status().device_fault.load(Acquire) {
            if !self.transport.status().closing.load(Acquire)
                && !self.transport.device_fault_fenced_in_block()
            {
                self.fence_device_fault();
            }
            // Service retirement even when fenced or closing so control can
            // reclaim a stopped rolling session across device_fault callbacks.
            self.capture
                .rolling_recorder_mut()
                .begin(0, None, self.transport.rate());
            if !output.is_empty() {
                self.prepare_live_parameter_preview_quantum();
            }
            output.fill([0.0; 2]);
            return Ok(RenderOutcome {
                audible_recorded: false,
                start: initial,
            });
        }
        let yield_successor = self.custody.yield_stream_successor_once();
        let scheduled_revision = self.custody.deferred().and_then(|deferred| match deferred {
            DeferredPublication::Ordinary(next) => matches!(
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
            self.custody.set_yield_stream_successor_once(false);
        }
        if !yield_successor
            && !self.transport.status().closing.load(Acquire)
            && self.custody.can_return_publication()
        {
            match self.custody.deferred() {
                Some(DeferredPublication::Ordinary(next)) if next.streams.is_some() => {
                    self.advance_ordinary_publication(Some(output.len()));
                }
                Some(DeferredPublication::Eligible(next)) if next.streaming_enabled() => {
                    self.advance_eligible_publication(Some(output.len()));
                }
                _ => {}
            }
        }
        if !output.is_empty() {
            if !self.taps.is_empty()
                && let Ok(slot) = self.return_tap.write_chunk_uninit(1)
                && let Ok((revision, epoch, tap)) = self.taps.pop()
            {
                let player = self
                    .custody
                    .active_mut()
                    .and_then(ActivePublication::current_mut)
                    .filter(|active| {
                        active.revision == revision
                            && self.transport.status().transport_epoch.load(Acquire) == epoch
                            && !self.transport.status().closing.load(Acquire)
                    })
                    .and_then(|active| match active.playback {
                        runtime_view::RuntimeMut::Ordinary(player) => Some(player),
                        _ => None,
                    });
                match tap {
                    LiveTap::Resident(tap) => {
                        if let Some(player) = player {
                            player.trigger_live_paste(tap);
                        }
                    }
                    LiveTap::Window(target, window) => {
                        let mut returned = Some(window);
                        if let Some(player) = player {
                            player.trigger_live_paste_window(
                                target.track,
                                target.start,
                                target.launch_frame,
                                &mut returned,
                            );
                        }
                        if let Some(window) = returned {
                            slot.fill_from_iter(std::iter::once(window));
                        }
                    }
                }
            }
            self.prepare_midi_recording_quantum(output.len());
        }
        // A replacement may clear the fault above. Until then, no failed graph
        // or its device chain is rendered, including while transport is stopped.
        // Take and live-input quanta still run so a racing take or gesture
        // receives its `OutputFailed` terminal instead of waiting on silence.
        let rate = self.transport.rate();
        if self.transport.status().render_fault.load(Acquire) {
            self.reject_paused_monitors(input_monitor::MonitorStatus::OutputFault);
            self.capture
                .sample_recording_mut()
                .end(crate::sample_recording::End::OutputFailed);
            // Service retirement even though this block cannot supply PCM.
            self.capture.rolling_recorder_mut().begin(0, None, rate);
            if !output.is_empty() {
                self.prepare_gain_recording_quantum();
                self.prepare_native_parameter_quantum();
                self.prepare_live_parameter_preview_quantum();
            }
            output.fill([0.0; 2]);
            return Ok(RenderOutcome {
                audible_recorded: false,
                start: initial,
            });
        }
        let rolling_generation = self
            .custody
            .active()
            .and_then(ActivePublication::current)
            .map(|active| active.control_context_generation);
        if self.plugins.output_transport().is_some() {
            self.reject_paused_monitors(input_monitor::MonitorStatus::Unsupported);
            self.capture
                .sample_recording_mut()
                .end(crate::sample_recording::End::UnsupportedOutput);
            // Service retirement even though this block cannot supply PCM.
            self.capture.rolling_recorder_mut().begin(0, None, rate);
        } else {
            self.capture.sample_recording_mut().begin(output.len());
            if let Some((_, performance, true)) = initial {
                self.capture
                    .sample_recording_mut()
                    .trim_interface_count(performance);
            }
            self.capture
                .rolling_recorder_mut()
                .begin(output.len(), rolling_generation, rate);
        }
        if self.hold_recording_start(output.len()) {
            self.capture.rolling_recorder_mut().discard_stage();
            self.publish_transport();
            self.publish_active_routes(false);
            output.fill([0.0; 2]);
            return Ok(RenderOutcome {
                audible_recorded: false,
                start: None,
            });
        }
        if !yield_successor {
            self.prewarm_cold_device_fade(output.len());
        }
        // A ready streamed section can install above, before any frames
        // render. Only that transition replaces the original block start.
        let render_start = if scheduled_revision.is_some_and(|revision| {
            self.custody
                .active()
                .and_then(ActivePublication::current)
                .is_some_and(|active| active.revision == revision)
        }) {
            self.scheduled_transport()
        } else {
            initial
        };
        let mut samples = [0.0; METRONOME_BLOCK_FRAMES];
        let click = if self.builtin_click_enabled() {
            samples.get_mut(..output.len()).unwrap_or_default()
        } else {
            &mut []
        };
        let scheduled = if self.transport.status().closing.load(Acquire) {
            section_launch::ScheduledCutRender::NotHandled
        } else {
            self.render_scheduled_cut(output, click)?
        };
        if matches!(scheduled, section_launch::ScheduledCutRender::NotHandled) {
            self.render_project(output, 0, click)?;
        }
        let valid_output = !self.transport.status().closing.load(Acquire)
            && !self.transport.status().render_fault.load(Acquire)
            && !self.native_effects_revoked();
        if valid_output && self.capture.rolling_recorder().wants_main() {
            self.capture.rolling_recorder_mut().observe_main(output);
        } else if !valid_output {
            self.capture.rolling_recorder_mut().discard_stage();
            click.fill(0.0);
        }
        self.report_sampler_keyboard_rejection();
        if !self.transport.status().closing.load(Acquire) {
            self.render_reference_player(output, click);
            self.capture.sample_preview_mut().mix(output);
        }
        Ok(RenderOutcome {
            audible_recorded: matches!(scheduled, section_launch::ScheduledCutRender::Switched),
            start: render_start,
        })
    }

    fn render_reference_player(&mut self, output: &mut [Frame], click: &mut [f32]) {
        let mut ref_buf = [[0.0_f32; 2]; crate::spectrum_worker::MAX_CAPTURE_FRAMES];
        let mut offset = 0usize;
        while offset < output.len() {
            let chunk_len = (output.len() - offset).min(ref_buf.len());
            let out_chunk = &mut output[offset..offset + chunk_len];
            let ref_chunk = &mut ref_buf[..chunk_len];
            let active = self
                .capture
                .reference_player_mut()
                .render_and_mix_with_click(
                    out_chunk,
                    ref_chunk,
                    click
                        .get_mut(offset..offset + chunk_len)
                        .unwrap_or_default(),
                );
            if active
                && let Some(project) = self
                    .capture
                    .spectrum_capture_mut()
                    .and_then(|c| c.project.as_mut())
            {
                project.observe_reference(offset, ref_chunk);
            }
            offset += chunk_len;
        }

        // The reference joins after main processing. Fold the listening bus after
        // the A/B fade and filters, leaving stereo analysis and reference gain intact.
        let mono = self
            .custody
            .active()
            .and_then(ActivePublication::current)
            .is_some_and(|active| active.playback.main_mono());
        if mono {
            for frame in output {
                *frame = [(frame[0] + frame[1]) * 0.5; 2];
            }
        }
    }
}
