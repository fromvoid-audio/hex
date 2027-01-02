//! Project rendering, streamed-block execution, and unobserved render path on `Callback`.
use super::*;

impl Callback {
    pub(in crate::prepared) fn render_project(
        &mut self,
        output: &mut [Frame],
        capture_offset: usize,
        click: &mut [f32],
    ) -> Result<(), Invalid> {
        // A scheduled cut can install a different graph between render spans.
        // Collect each span before its owner can retire, including on refusal.
        let separate = self
            .custody
            .active_mut()
            .and_then(ActivePublication::current_mut)
            .is_some_and(|mut active| {
                active
                    .playback
                    .set_metronome_settings(self.scene_metronome.settings);
                !click.is_empty() && active.playback.begin_monitor_click(click.len())
            });
        if let Some(active) = self
            .custody
            .active()
            .filter(|_| self.capture.sample_recording().console_active())
            .and_then(ActivePublication::current)
        {
            let playback = &active.playback;
            let frame = playback.performance_frame();
            let epoch = self.transport.status().transport_epoch.load(Acquire);
            self.capture.sample_recording_mut().begin_console(
                active.control_context_generation,
                epoch,
                frame,
                playback.playing(),
                |grid| playback.launch_boundary(grid),
                |track| {
                    (0..playback.session_route_count()).any(|i| {
                        playback.session_route_status(i).is_some_and(|route| {
                            route.track.value() == track
                                && route.owner == hex_engine::SessionPlaybackOwner::Silence
                        })
                    })
                },
            );
            self.capture.sample_recording().check_overdub(
                active.revision,
                |track, (clip, origin)| {
                    (0..playback.session_route_count()).any(|i| {
                        playback.session_route_status(i).is_some_and(|route| {
                            route.track.value() == track
                                && route.owner
                                    == (hex_engine::SessionPlaybackOwner::Session { clip })
                                && route.active_origin == Some(origin)
                        })
                    })
                },
            );
            let midi_id = self
                .capture
                .midi_recording()
                .target()
                .filter(|target| {
                    matches!(
                        target.capture.route,
                        hex_engine::midi_capture::MidiCaptureRoute::SessionCell { .. }
                    )
                })
                .map(|target| target.capture.take_id);
            let plan = self
                .capture
                .sample_recording()
                .console_take()
                .and_then(|take| take.pending_start())
                .map(|start| (start, playback.recording_start(start, epoch)));
            let print_ready = plan.is_none()
                || self
                    .capture
                    .sample_recording_mut()
                    .align_scene_print(|track| {
                        Some((
                            playback.main_output_latency_frames()?,
                            playback.track_capture_arrival_frames(track)?,
                        ))
                    });
            let successor = self
                .capture
                .sample_recording()
                .console_take()
                .and_then(|take| take.successor())
                .map(|next| {
                    let projection = playback
                        .recording_start(next.grid.into(), epoch)
                        .map(|at| (at.frame, at.beat.raw()));
                    let source = next.source_track();
                    let ready = (0..playback.session_route_count()).any(|i| {
                        playback.session_route_status(i).is_some_and(|route| {
                            route.track.value() == source
                                && route.pending.is_none()
                                && route.owner == hex_engine::SessionPlaybackOwner::Silence
                        })
                    });
                    (next, projection, ready)
                });
            let mut transfer = |tracks: &[u64], grid| {
                self.custody
                    .active_mut()
                    .and_then(ActivePublication::current_mut)
                    .is_some_and(|mut active| {
                        active
                            .playback
                            .transfer_recording_routes(tracks, grid)
                            .is_ok()
                    })
            };
            if let Some((next, projection, ready)) = successor
                && let Some((track, at)) = next.advance(
                    frame,
                    output.len(),
                    midi_id,
                    projection,
                    ready,
                    |track, grid| transfer(&[track], grid.into()),
                )
            {
                self.capture
                    .sample_recording()
                    .replace_console_at(track, at);
            }
            if let Some((start, projection)) = plan {
                let captures_audio = self
                    .capture
                    .sample_recording()
                    .console_take()
                    .is_some_and(|t| t.has_audio());
                let ready = print_ready
                    && self.capture.sample_recording_mut().punch_console(
                        frame,
                        capture_offset..capture_offset + output.len(),
                        midi_id,
                        |_| projection.map(|at| (at.frame, at.beat.raw())),
                        |tracks, _| transfer(tracks, start),
                    );
                if !ready {
                    if midi_id.is_some() {
                        self.invalidate_midi_recording(
                            crate::midi_recording::AbortReason::RouteChanged,
                        );
                    }
                    if captures_audio {
                        self.capture
                            .sample_recording_mut()
                            .end(crate::sample_recording::End::SourceChanged);
                    }
                }
            }
            self.capture
                .sample_recording_mut()
                .stage_scene_monitors(frame, output.len());
        }
        let result = self.render_project_span(output, capture_offset);
        if separate
            && let Some(mut active) = self
                .custody
                .active_mut()
                .and_then(ActivePublication::current_mut)
        {
            active.playback.finish_monitor_click(click);
        }
        result
    }

    fn render_project_span(
        &mut self,
        output: &mut [Frame],
        capture_offset: usize,
    ) -> Result<(), Invalid> {
        if self.native_effects_revoked() {
            self.reject_paused_monitors(input_monitor::MonitorStatus::OutputFault);
            self.capture
                .sample_recording_mut()
                .end(crate::sample_recording::End::OutputFailed);
            if !output.is_empty() {
                self.prepare_gain_recording_quantum();
                self.prepare_native_parameter_quantum();
                self.prepare_live_parameter_preview_quantum();
            }
            self.reconcile_processor_audition();
            output.fill([0.0; 2]);
            return if self.transport.status().playing.load(Relaxed) {
                Err(Invalid("native effect callback is revoked"))
            } else {
                Ok(())
            };
        }
        self.read_sampler_keyboard();
        if !output.is_empty() {
            self.prepare_gain_recording_quantum();
            self.prepare_native_parameter_quantum();
            self.prepare_live_parameter_preview_quantum();
        }
        self.reconcile_processor_audition();
        self.begin_project_spectrum(output.len());
        let rate = self.transport.rate();
        let active = self.custody.active().and_then(ActivePublication::current);
        let (spectrum_stages, spectrum_target, spectrum_capture) =
            self.capture.spectrum_parts_mut();
        let targets = spectrum_capture
            .as_ref()
            .and(spectrum_target.current_targets());
        spectrum_stages.begin(
            targets,
            spectrum_target.current_epoch(),
            output.len(),
            |target| {
                active.as_ref().is_some_and(|active| {
                    active.control_context_generation == target.project_generation
                        && active.revision >= target.activation_floor
                        && active.playback.sample_rate() == target.sample_rate_hz
                        && target.sample_rate_hz == rate
                })
            },
        );
        let node_observed = spectrum_stages.observing();
        let project_observed = spectrum_capture
            .as_ref()
            .and_then(|c| c.project.as_ref())
            .is_some_and(|p| p.observing());
        let recording_source = self.recording_source();
        if self
            .capture
            .sample_recording()
            .selection()
            .is_some_and(|layout| {
                self.transport.status().closing.load(Acquire)
                    || layout
                        .expected_source
                        .is_some_and(|source| Some(source) != recording_source)
                    || active.as_ref().is_none_or(|active| {
                        active.control_context_generation != layout.generation
                            || active.playback.sample_rate() != rate
                            || !active.playback.project_sample_sources_supported(layout)
                    })
            })
        {
            self.capture
                .sample_recording_mut()
                .end(crate::sample_recording::End::SourceChanged);
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if self.capture.input_monitor().has_paused_binding() {
            self.plugins
                .paused_notes_mut()
                .reject_paused(input_monitor::MonitorStatus::Unsupported);
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if self.plugins.paused_notes().has_paused_source_binding() {
            let can_render_paused = capture_offset == 0
                && !self.transport.status().closing.load(Acquire)
                && self.plugins.output_transport().is_none()
                && self.transport.recovery_seek_pending().is_none()
                && self.custody.stream_pending_play().is_none()
                && self.custody.transport_fade().is_none();
            let playback = self
                .custody
                .active_mut()
                .filter(|active| can_render_paused && active.permits_paused_monitor())
                .and_then(ActivePublication::current_mut)
                .map(|active| active.playback);
            let CaptureRenderParts {
                rolling_recorder,
                spectrum_stages: stages,
                spectrum_target,
                ..
            } = self.capture.render_parts_mut();
            let paused_targets = spectrum_target.current_targets();
            let mut observe = hex_engine::FilteredNodeSignalObserver::new(
                move |owner| paused_targets.is_some_and(|targets| targets.observes_owner(owner)),
                move |identity: hex_engine::PostNodeIdentity,
                      phase: hex_engine::NodeSignalPhase,
                      offset: usize,
                      frames: &[Frame]| {
                    stages.observe_signal(paused_targets, identity, phase, offset, frames)
                },
            )
            .with_pad_target(paused_targets.and_then(|set| {
                set.iter()
                    .find_map(|(_, target)| target.identity.pad_filter_target())
            }));
            let observer: Option<&mut hex_engine::NodeSignalObserver<'_>> =
                node_observed.then_some(&mut observe);
            let rolling_track = rolling_recorder.track_target();
            let rolling_supported = rolling_track.filter(|track_id| {
                playback
                    .as_ref()
                    .is_some_and(|playback| playback.project_output_supported(&[*track_id]))
            });
            let rolling_track_slice = rolling_supported.map(|id| [id]);
            let mut observe_rolling = |signal, offset, frames: &[Frame]| {
                rolling_recorder.observe_track(signal, capture_offset + offset, frames);
            };
            let mut rolling_tap = rolling_track_slice
                .as_ref()
                .and_then(|tracks| hex_engine::ProjectOutputTap::new(tracks, &mut observe_rolling));
            let (paused_notes, native_sources, paused_native_sources, paused_monitor_host_frames) =
                self.plugins.paused_note_render_parts_mut();
            let handled = paused_notes.render_paused_source(
                recording_source,
                self.transport.status().transport_epoch.load(Acquire),
                playback,
                output,
                (observer, rolling_tap.as_mut()),
                paused_monitor_host_frames.map(|frames| {
                    native_effects::PausedNoteBanks::new(
                        native_sources,
                        paused_native_sources,
                        frames,
                    )
                }),
            );
            if handled {
                if rolling_track.is_some() && rolling_supported.is_none() {
                    rolling_recorder.discard_stage();
                }
                self.publish_transport();
                self.publish_active_routes(false);
                return Ok(());
            }
        }
        let active = self.custody.active().and_then(ActivePublication::current);
        let midi_capture = self.capture.midi_recording().target().is_some();
        let CaptureRenderParts {
            sample_recording,
            input_monitor,
            rolling_recorder,
            spectrum_stages,
            spectrum_target,
            spectrum_capture,
        } = self.capture.render_parts_mut();
        let (console, mut recording) = sample_recording.console_observation();
        if input_monitor.has_paused_binding() {
            let paused_playback = self
                .custody
                .active()
                .filter(|active| {
                    !node_observed
                        && !project_observed
                        && recording.is_none()
                        && !self.transport.status().closing.load(Acquire)
                        && self.transport.recovery_seek_pending().is_none()
                        && self.custody.stream_pending_play().is_none()
                        && self.custody.transport_fade().is_none()
                        && active.permits_paused_monitor()
                })
                .and_then(ActivePublication::current)
                .map(|active| active.playback);
            let paused_rolling_track = rolling_recorder.track_target();
            let paused_rolling_supported = paused_rolling_track.filter(|track_id| {
                paused_playback
                    .is_some_and(|playback| playback.project_output_supported(&[*track_id]))
            });
            let paused_rolling_slice = paused_rolling_supported.map(|id| [id]);
            let mut observe_paused_rolling = |signal, offset, frames: &[Frame]| {
                rolling_recorder.observe_track(signal, capture_offset + offset, frames);
            };
            let mut paused_rolling_tap = paused_rolling_slice.as_ref().and_then(|tracks| {
                hex_engine::ProjectOutputTap::new(tracks, &mut observe_paused_rolling)
            });
            let handled = input_monitor.render_paused(
                recording_source,
                self.transport.status().transport_epoch.load(Acquire),
                paused_playback,
                output,
                paused_rolling_tap.as_mut(),
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                self.plugins.paused_monitor_sources_mut(),
            );
            if handled {
                if paused_rolling_track.is_some() && paused_rolling_supported.is_none() {
                    rolling_recorder.discard_stage();
                }
                self.publish_transport();
                self.publish_active_routes(false);
                return Ok(());
            }
        }
        let monitor_track = input_monitor.target();
        // The stream and resident paths borrow the same pre-effect input.
        // Only timing or passive taps can accompany a playing monitor.
        let monitor_supported = output.len() <= 256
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
            input_monitor.read(
                recording_source,
                monitor_supported,
                playing,
                &mut input[..live_len],
            )
        });
        let mut rolling_track = rolling_recorder.track_target();
        if let Some(track_id) = rolling_track
            && (monitor.is_some()
                || active
                    .as_ref()
                    .is_none_or(|active| !active.playback.project_output_supported(&[track_id])))
        {
            rolling_recorder.discard_stage();
            rolling_track = None;
        }
        let rolling_track_slice = rolling_track.map(|id| [id]);
        if !node_observed
            && !project_observed
            && recording.is_none()
            && monitor.is_none()
            && console.is_none()
            && rolling_track.is_none()
        {
            return self.render_unobserved(output, capture_offset);
        }
        if self.transport.status().closing.load(Acquire) {
            output.fill([0.0; 2]);
            return Ok(());
        }
        let targets = spectrum_target.current_targets();
        let mut observe = hex_engine::FilteredNodeSignalObserver::new(
            move |owner| targets.is_some_and(|targets| targets.observes_owner(owner)),
            move |identity: hex_engine::PostNodeIdentity,
                  phase: hex_engine::NodeSignalPhase,
                  offset: usize,
                  frames: &[Frame]| {
                spectrum_stages.observe_signal(targets, identity, phase, offset, frames)
            },
        )
        .with_pad_target(targets.and_then(|set| {
            set.iter()
                .find_map(|(_, target)| target.identity.pad_filter_target())
        }));
        let mut project_capture = spectrum_capture.as_mut().and_then(|c| c.project.as_mut());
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
        let (tracks, rolling_observed) = merge_observed_tracks(
            base_tracks,
            rolling_track_slice.as_ref().map(|s| s.as_slice()),
            &mut joined,
        );
        if rolling_track.is_some() && !rolling_observed {
            // Passive rolling capture yields on track-slot overflow so active
            // recording and spectrum observation remain intact.
            rolling_recorder.discard_stage();
        }
        // A failed selection merge must invalidate recording even when its
        // timing-only layout no longer relies on a Main PCM observation.
        if project_observed
            && tracks.is_none()
            && let Some((layout, stage)) = recording.as_mut()
        {
            stage.observe(layout, hex_engine::ProjectSignal::Unavailable, 0, &[]);
        }
        let recording_observed = recording.is_some();
        let timing_only_recording = recording
            .as_ref()
            .is_some_and(|(layout, _)| layout.timing_only);
        let recording = std::cell::RefCell::new(recording);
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
        let project = if (timing_only_recording || (console.is_some() && !recording_observed))
            && !project_observed
            && !rolling_observed
        {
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
                    let tap = if monitor.is_some() && project_observed {
                        tap.with_monitor_observation()
                    } else {
                        tap
                    };
                    Some(if recording_observed {
                        tap.with_timing(&mut observe_timing)
                    } else {
                        tap
                    })
                })
        };
        let tracks = console.as_ref().map(|loops| loops.tracks());
        let mut project = match (project, tracks.as_deref()) {
            (Some(tap), Some(loops)) => Some(
                tap.with_recorded_tracks(loops)
                    .ok_or(Invalid("invalid live loop destinations"))?,
            ),
            (tap, _) => tap,
        };
        let node: Option<&mut hex_engine::NodeSignalObserver<'_>> = if node_observed {
            Some(&mut observe)
        } else {
            None
        };
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let has_endpoints = self.plugins.native_sources().has_endpoints();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let mut foreign_window =
            NativeEffectWindow::new(self.plugins.native_sources_mut(), capture_offset);
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let foreign: Option<&mut dyn hex_lattice::foreign::ForeignProcessors> =
            has_endpoints.then_some(&mut foreign_window);
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let foreign = None;
        // A live input cannot be delivered twice if a worker retains a
        // mutable chain. Own the complete live render on this callback,
        // just as when a hosted endpoint has already consumed its input.
        let protect_clock =
            recording_observed || console.is_some() || monitor.is_some() || midi_capture;
        let (active_slot, domain_pages, pending_play, stream_prefix) =
            self.custody.stream_render_parts_mut();
        if let Some(mut active) = active_slot.and_then(ActivePublication::stream_view) {
            let (outcome, action_pending, capacity_conflict) = Self::render_streamed_block(
                &mut active,
                StreamedBlockContext {
                    protect_clock,
                    domain_pages,
                    wave_pool: self.transport.wave_pool_mut(),
                    pending_play,
                    stream_prefix,
                },
                output,
                StreamedBlockTaps {
                    live: match (monitor, live_input.as_ref()) {
                        (Some(hex_engine::OutputCaptureId::Track(track)), Some(input)) => {
                            Some(hex_engine::LiveTrackAudioInput {
                                track,
                                input: &input[..live_len],
                            })
                        }
                        _ => None,
                    },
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
            )?;
            return Ok(());
        }
        if let Some(result) = Self::maybe_record_deferred_stream_buffering(
            self.transport.status(),
            &mut self.custody,
            output,
        ) {
            return result;
        }
        if let Some(mut active) = self
            .custody
            .active_mut()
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
                    .wave_pool_mut()
                    .as_mut()
                    .filter(|_| !protect_clock)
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
            .filter(|_| !context.protect_clock)
            .map(|pool| pool as &mut dyn hex_engine::WaveExecutor);
        let outcome = active.render_streamed_with_foreign(
            context.domain_pages,
            context.pending_play,
            context.stream_prefix,
            output,
            crate::candidate_custody::StreamRenderLanes {
                protect_clock: context.protect_clock,
                live: taps.live,
                observer: taps.node,
                project: taps.project,
                foreign: taps.foreign,
                wave,
            },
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
    ) -> Result<(), Invalid> {
        streaming::count_starvation(
            self.transport.status(),
            self.custody.stream_pending_play().is_some(),
            action_pending,
            &outcome,
        );
        self.resolve_recovery_seek(action_pending, outcome.action_rejection);
        if capacity_conflict && self.yield_pending_stream_successor() {
            outcome.readiness_refused = false;
        }
        self.end_native_staging_at_stream_hold(capture_offset, frames, &outcome);
        let stream_prefix = self.custody.stream_prefix();
        let streaming::RecordedStreamOutcome {
            applied_play,
            applied_action,
            rejected_action,
            fault,
        } = streaming::record_outcome(
            self.transport.status(),
            self.custody.stream_pending_play_mut(),
            stream_prefix,
            action_pending,
            outcome,
        );
        self.publish_transport();
        self.publish_active_routes(false);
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

    fn maybe_record_deferred_stream_buffering(
        status: &Status,
        custody: &mut crate::prepared::callback::subowners::PublicationCustody,
        output: &mut [Frame],
    ) -> Option<Result<(), Invalid>> {
        if custody.active().is_some()
            || !custody.deferred().is_some_and(|deferred| match deferred {
                DeferredPublication::Ordinary(next) => next.streams.is_some(),
                DeferredPublication::Eligible(next) => next.streaming_enabled(),
            })
        {
            return None;
        }
        output.fill([0.0; 2]);
        let stream_prefix = custody.stream_prefix();
        let fault = streaming::record_outcome(
            status,
            custody.stream_pending_play_mut(),
            stream_prefix,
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
                missed_launch: None,
            },
        )
        .fault;
        if let Some(error) = fault {
            return Some(Err(error));
        }
        Some(Ok(()))
    }

    pub(in crate::prepared) fn render_unobserved(
        &mut self,
        output: &mut [Frame],
        capture_offset: usize,
    ) -> Result<(), Invalid> {
        if self.transport.status().closing.load(Acquire) {
            output.fill([0.0; 2]);
            return Ok(());
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let has_endpoints = self.plugins.native_sources().has_endpoints();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let mut foreign_window =
            NativeEffectWindow::new(self.plugins.native_sources_mut(), capture_offset);
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let foreign: Option<&mut dyn hex_lattice::foreign::ForeignProcessors> =
            has_endpoints.then_some(&mut foreign_window);
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let foreign = {
            let _ = capture_offset;
            None
        };
        let protect_clock = self.capture.midi_recording().target().is_some();
        let (active_slot, domain_pages, pending_play, stream_prefix) =
            self.custody.stream_render_parts_mut();
        if let Some(mut active) = active_slot.and_then(ActivePublication::stream_view) {
            let (outcome, action_pending, capacity_conflict) = Self::render_streamed_block(
                &mut active,
                StreamedBlockContext {
                    protect_clock,
                    domain_pages,
                    wave_pool: self.transport.wave_pool_mut(),
                    pending_play,
                    stream_prefix,
                },
                output,
                StreamedBlockTaps {
                    live: None,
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
            )?;
            return Ok(());
        }
        if let Some(result) = Self::maybe_record_deferred_stream_buffering(
            self.transport.status(),
            &mut self.custody,
            output,
        ) {
            return result;
        }
        if let Some(mut active) = self
            .custody
            .active_mut()
            .and_then(ActivePublication::current_mut)
        {
            let wave = self
                .transport
                .wave_pool_mut()
                .as_mut()
                .filter(|_| !protect_clock)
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

/// Merge passive rolling-recorder track observation into active project/recording
/// track slots. Returns `(tracks, rolling_observed)`: when adding the passive
/// rolling track would overflow `sample_recording::TRACKS`, rolling yields
/// (`rolling_observed = false`) while active `base_tracks` are preserved.
fn merge_observed_tracks<'a>(
    base_tracks: Option<&'a [u64]>,
    rolling_track: Option<&'a [u64]>,
    joined: &'a mut [u64; crate::sample_recording::TRACKS],
) -> (Option<&'a [u64]>, bool) {
    match (base_tracks, rolling_track) {
        (Some(base), Some(rolling)) => {
            match crate::sample_recording::merge_tracks(base, rolling, joined) {
                Some(merged) => (Some(merged), true),
                None => (Some(base), false),
            }
        }
        (base, None) => (base, false),
        (None, Some(_)) => (None, false),
    }
}

#[cfg(test)]
mod merge_tests {
    use super::*;

    #[test]
    fn rolling_track_yields_on_slot_overflow_without_dropping_base_tracks() {
        let mut base = [0_u64; crate::sample_recording::TRACKS];
        for (i, slot) in base.iter_mut().enumerate() {
            *slot = (i as u64) + 2;
        }
        let mut joined = [0_u64; crate::sample_recording::TRACKS];

        // Overflow: base already fills all TRACKS slots and rolling requests a distinct ID (1).
        let (tracks, rolling_observed) =
            merge_observed_tracks(Some(&base), Some(&[1]), &mut joined);
        assert!(!rolling_observed);
        assert_eq!(tracks, Some(base.as_slice()));

        // Existing track ID in base does not overflow and stays observed.
        let (tracks, rolling_observed) =
            merge_observed_tracks(Some(&base), Some(&[2]), &mut joined);
        assert!(rolling_observed);
        assert_eq!(tracks, Some(base.as_slice()));

        // Non-full base merges distinct rolling track cleanly.
        let small = [2_u64, 5_u64];
        let (tracks, rolling_observed) =
            merge_observed_tracks(Some(&small), Some(&[1]), &mut joined);
        assert!(rolling_observed);
        assert_eq!(tracks, Some([1_u64, 2, 5].as_slice()));

        // Failed base merge still returns None and yields rolling.
        let (tracks, rolling_observed) = merge_observed_tracks(None, Some(&[1]), &mut joined);
        assert!(!rolling_observed);
        assert_eq!(tracks, None);
    }
}
