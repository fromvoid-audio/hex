//! Public and crate-internal `SessionPlayback` render entrypoints and live-audio validation.

use super::*;

impl SessionPlayback {
    /// Restore the chain loaned to a worker by this same, still-current graph.
    /// Wave owner indices are tracks, then returns, then Main. The failed
    /// block rolled back every chain except the one still owned by the worker.
    pub(crate) fn restore_late_wave_task(
        &mut self,
        task: &mut crate::wave_executor::WaveTaskSlot,
    ) -> bool {
        let index = task.owner_index;
        let tracks = self.device_chains.len();
        let returns = self.return_chains.len();
        let destination = if index < tracks {
            &mut self.device_chains[index]
        } else if index - tracks < returns {
            &mut self.return_chains[index - tracks]
        } else if index - tracks == returns {
            &mut self.main_chain
        } else {
            return false;
        };
        if !destination.is_empty() || task.error.is_some() {
            return false;
        }
        if self.clocks.playing {
            task.chain.rollback_block();
        } else {
            // A priority Stop may have reset this chain's empty placeholder.
            task.chain.reset();
        }
        std::mem::swap(destination, &mut task.chain);
        task.frames = 0;
        true
    }

    pub fn render(&mut self, output: &mut [Frame]) -> Result<(), SessionPlaybackError> {
        self.render_with_post_node_observer(output, None)
    }

    /// Render a complete block transactionally using `wave` to execute
    /// independent topological waves of native processor chains in parallel.
    pub fn render_with_wave_executor(
        &mut self,
        output: &mut [Frame],
        wave: &mut dyn crate::wave_executor::WaveExecutor,
    ) -> Result<(), SessionPlaybackError> {
        self.render_with_signal_observers_and_wave(output, None, None, Some(wave))
    }

    /// Test-only comparison with the project tap for ordered resident track
    /// windows. Callers pass every canonical track in prepared order, with
    /// preallocated output for one render window. No worker or history moves.
    #[cfg(feature = "instrument-test-support")]
    #[doc(hidden)]
    pub fn render_prepared_track_windows_probe<const N: usize>(
        &mut self,
        ids: &[u64],
        tracks: &mut [[Frame; N]],
        output: &mut [Frame; N],
    ) -> Result<(), SessionPlaybackError> {
        let layout = self.revision.arrangement().tracks();
        if N == 0
            || N > 256
            || tracks.len() != ids.len()
            || ids.len() != layout.len()
            || layout
                .iter()
                .zip(ids)
                .any(|(track, id)| track.track_id.map(|canonical| canonical.value()) != Some(*id))
        {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        tracks.fill([[0.0; 2]; N]);
        let mut capture = super::super::capture::window_probe::TrackWindowProbe { ids, tracks };
        self.render_internal::<dyn MediaPages>(output, None, None, Some(&mut capture), None)
    }

    /// Mix borrowed live input into one track before its device chain while
    /// playing. The input and output lengths must match and may not exceed
    /// `MAX_OUTPUT_CAPTURE_FRAMES`. PCM project taps are refused; a timing-only
    /// tap is admitted. This public entry has no sampler resource scope.
    pub fn render_with_live_track_audio(
        &mut self,
        output: &mut [Frame],
        live_audio: LiveTrackAudio<'_>,
        pages: Option<&mut dyn MediaPages>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        self.render_live_audio(
            output,
            LiveAudioInputs {
                live_audio,
                sources: None,
            },
            pages,
            observer,
            project,
            foreign,
        )
    }

    pub(crate) fn render_live_audio<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        inputs: LiveAudioInputs<'_>,
        pages: Option<&mut P>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        mut project: Option<&mut ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        let LiveAudioInputs {
            live_audio,
            sources,
        } = inputs;
        if self
            .validate_live_audio(
                live_audio.track,
                live_audio.frames,
                output.len(),
                project.as_ref().is_some_and(|tap| !tap.is_timing_only()),
                sources,
            )
            .is_err()
        {
            output.fill([0.0; 2]);
            foreign.reject_callback();
            return Err(SessionPlaybackError::InvalidCommand);
        }
        self.handoff_policy.candidate_admission_open = false;
        let capture = project
            .as_mut()
            .map(|tap| &mut **tap as &mut dyn CaptureSink);
        self.render_internal_with_live_audio(
            output,
            pages,
            super::dispatch::RenderHost {
                observer,
                capture,
                foreign,
                wave: None,
            },
            RenderBlockInputs {
                sources,
                live_audio: Some(live_audio),
                pending_monitor_pcm: false,
            },
        )
    }

    pub(crate) fn validate_live_audio(
        &self,
        track: TrackId,
        input: &[Frame],
        output_len: usize,
        has_project_tap: bool,
        sources: Option<crate::native_device_resources::SamplerSourcesRef<'_>>,
    ) -> Result<(), SessionPlaybackError> {
        if !self.clocks.playing
            || has_project_tap
            || output_len != input.len()
            || input.len() > MAX_OUTPUT_CAPTURE_FRAMES
            || !self
                .route_state
                .routes
                .iter()
                .any(|route| route.id == track)
            || input.iter().flatten().any(|sample| !sample.is_finite())
            || (self.revision.resource_scope.is_some()
                && self.revision.resource_scope != sources.map(|source| source.id()))
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        Ok(())
    }

    /// True when the track at `index` is actively playing an Arrangement or Session clip
    /// at `arrangement_frame`. Used by `InputMonitoring::Auto` to inhibit live monitoring
    /// while clips are sounding.
    pub(in crate::session_playback) fn track_monitors_live_audio_for(
        track: &crate::Track,
        route_owner: RouteOwner,
        arrangement_frame: u64,
        playing: bool,
    ) -> bool {
        let mode = track.input_monitoring();
        let clip_playing = mode == hex_project::InputMonitoring::Auto
            && playing
            && match route_owner {
                RouteOwner::Arrangement => {
                    let has_audio = crate::clip_index::covers_frame(
                        &track.clip_index,
                        &track.clips,
                        arrangement_frame,
                        |clip| clip.active.then(|| clip.index_bounds()),
                    );
                    has_audio
                        || track.instrument.as_ref().is_some_and(|inst| {
                            let mut active = false;
                            inst.for_each_intersecting(
                                arrangement_frame,
                                arrangement_frame.saturating_add(1),
                                None,
                                |span| {
                                    active |= arrangement_frame < span.gate_end;
                                },
                            );
                            active
                        })
                }
                RouteOwner::Session { .. } | RouteOwner::SessionAudio { .. } => true,
                RouteOwner::Silence => false,
            };
        crate::monitoring_passes_input(mode, true, clip_playing)
    }

    /// Whether live audio input supplied to track `index` should be mixed into its
    /// pre-effect input at `arrangement_frame` under the track's canonical monitoring mode.
    pub(in crate::session_playback) fn track_monitors_live_audio(
        &self,
        index: usize,
        arrangement_frame: u64,
        playing: bool,
    ) -> bool {
        let (Some(track), Some(route)) = (
            self.revision.arrangement().tracks().get(index),
            self.scratch.routes.get(index),
        ) else {
            return false;
        };
        Self::track_monitors_live_audio_for(track, route.owner, arrangement_frame, playing)
    }

    /// Only the separate paused input owner calls this after binding and
    /// validating the borrowed quantum. The ordinary live track entry stays
    /// restricted to the playing Arrangement runtime.
    #[cfg(test)]
    pub(in crate::session_playback) fn render_paused_pcm(
        &mut self,
        track: TrackId,
        input: &[Frame],
        output: &mut [Frame],
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        self.render_paused_pcm_with_tap(track, input, output, None, foreign)
    }

    pub(in crate::session_playback) fn render_paused_pcm_with_tap(
        &mut self,
        track: TrackId,
        input: &[Frame],
        output: &mut [Frame],
        mut project: Option<&mut ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        if self.clocks.playing
            || self
                .handoff_policy
                .stopped_input
                .is_none_or(|scope| scope.track != track)
        {
            output.fill([0.0; 2]);
            return Err(SessionPlaybackError::InvalidCommand);
        }
        let capture = project
            .as_mut()
            .map(|tap| &mut **tap as &mut dyn CaptureSink);
        self.render_internal_with_live_audio::<dyn MediaPages>(
            output,
            None,
            super::dispatch::RenderHost {
                observer: None,
                capture,
                foreign,
                wave: None,
            },
            RenderBlockInputs {
                sources: None,
                live_audio: Some(LiveTrackAudio {
                    track,
                    frames: input,
                }),
                pending_monitor_pcm: false,
            },
        )?;
        if let Some(project) = project {
            project.main(output);
        }
        if !input.is_empty()
            && let Some(scope) = &mut self.handoff_policy.stopped_input
        {
            scope.rendered = true;
        }
        Ok(())
    }

    /// Render using borrowed, already admitted foreign endpoints. This stages
    /// copied input only: the audio owner must separately accept the complete
    /// physical callback after final host conversion. Every refusal revokes
    /// staged foreign work; native state is never rolled back or replayed.
    pub fn render_with_foreign_processors(
        &mut self,
        output: &mut [Frame],
        pages: Option<&mut dyn MediaPages>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        self.render_with_foreign_processors_and_wave(
            output, pages, observer, project, foreign, None,
        )
    }

    /// Capture selected canonical outputs from the same linear pass while
    /// executing borrowed foreign processors. Preflight precedes runtime
    /// mutation; capture buffers are invalidated on any refusal.
    pub fn render_with_foreign_processors_and_capture(
        &mut self,
        output: &mut [Frame],
        pages: Option<&mut dyn MediaPages>,
        capture: &mut OutputCapture<'_, '_>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        if let Err(error) = capture.validate(self, output.len()) {
            output.fill([0.0; 2]);
            capture.invalidate();
            return Err(SessionPlaybackError::Capture(error));
        }
        if pages.is_none()
            && self.clocks.playing
            && !output.is_empty()
            && self.revision.arrangement().contains_streamed_sources()
        {
            output.fill([0.0; 2]);
            capture.invalidate();
            return Err(SessionPlaybackError::MediaPagesUnavailable);
        }
        capture.begin(output.len());
        self.handoff_policy.candidate_admission_open = false;
        let result = self.render_internal_with_foreign_and_wave(
            output,
            pages,
            super::dispatch::RenderHost {
                observer: None,
                capture: Some(capture as &mut dyn CaptureSink),
                foreign,
                wave: None,
            },
            None,
        );
        if result.is_err() {
            capture.invalidate();
        }
        result
    }

    /// Foreign-processor render entry that also executes eligible independent
    /// native waves through `wave`.
    pub fn render_with_foreign_processors_and_wave(
        &mut self,
        output: &mut [Frame],
        pages: Option<&mut dyn MediaPages>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        mut project: Option<&mut ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
        wave: Option<&mut dyn crate::wave_executor::WaveExecutor>,
    ) -> Result<(), SessionPlaybackError> {
        self.handoff_policy.candidate_admission_open = false;
        let capture = project
            .as_mut()
            .map(|tap| &mut **tap as &mut dyn CaptureSink);
        self.render_internal_with_foreign_and_wave(
            output,
            pages,
            super::dispatch::RenderHost {
                observer,
                capture,
                foreign,
                wave,
            },
            None,
        )?;
        if let Some(project) = project {
            project.main(output);
        }
        Ok(())
    }

    pub fn render_control_sampler_export(
        &mut self,
        output: &mut [Frame],
        sources: &crate::native_device_resources::ControlSamplerSources,
    ) -> Result<(), SessionPlaybackError> {
        self.render_internal::<dyn MediaPages>(
            output,
            None,
            None,
            None,
            Some(crate::native_device_resources::SamplerSourcesRef::Control(
                sources,
            )),
        )
    }

    pub(crate) fn render_current_sampler_with_foreign<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: Option<&mut P>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        mut project: Option<&mut ProjectOutputTap<'_, '_>>,
        sources: &crate::native_device_resources::current_sampler::CurrentSamplerSources,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        self.handoff_policy.candidate_admission_open = false;
        let capture = project
            .as_mut()
            .map(|tap| &mut **tap as &mut dyn CaptureSink);
        self.render_internal_with_foreign(
            output,
            pages,
            observer,
            capture,
            Some(crate::native_device_resources::SamplerSourcesRef::Current(
                sources,
            )),
            foreign,
        )?;
        if let Some(project) = project {
            project.main(output);
        }
        Ok(())
    }

    /// Render transactionally while optionally observing stable device IDs at
    /// their post-node output. Observations are speculative until this method
    /// returns `Ok`; callers must publish them only after their final output
    /// validation also succeeds.
    pub fn render_with_post_node_observer(
        &mut self,
        output: &mut [Frame],
        observer: Option<&mut crate::PostNodeObserver<'_>>,
    ) -> Result<(), SessionPlaybackError> {
        if let Some(observer) = observer {
            let mut adapter = crate::PostNodeSignalAdapter(observer);
            self.render_with_node_signal_observer(output, Some(&mut adapter))
        } else {
            self.render_with_node_signal_observer(output, None)
        }
    }

    /// Render with synchronous input/output taps around each whole native entry.
    /// Input precedes host input trim; output follows effect and output trim.
    /// Observations commit only after render and final caller validation succeed.
    pub fn render_with_node_signal_observer(
        &mut self,
        output: &mut [Frame],
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
    ) -> Result<(), SessionPlaybackError> {
        self.render_with_signal_observers(output, observer, None)
    }

    /// Observe native entries and selected direct track/Main signals in one
    /// transactional pass. Neither observer is a hardware acceptance receipt.
    pub fn render_with_signal_observers(
        &mut self,
        output: &mut [Frame],
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut ProjectOutputTap<'_, '_>>,
    ) -> Result<(), SessionPlaybackError> {
        self.render_with_signal_observers_and_wave(output, observer, project, None)
    }

    /// Signal-observer render entry that also executes eligible independent
    /// native waves through `wave`.
    pub fn render_with_signal_observers_and_wave(
        &mut self,
        output: &mut [Frame],
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        mut project: Option<&mut ProjectOutputTap<'_, '_>>,
        wave: Option<&mut dyn crate::wave_executor::WaveExecutor>,
    ) -> Result<(), SessionPlaybackError> {
        self.handoff_policy.candidate_admission_open = false;
        let contains_streamed_sources = if self.handoff_policy.linear_arrangement_export {
            self.revision.arrangement().contains_streamed_sources()
        } else {
            self.revision.contains_streamed_sources()
        };
        if self.clocks.playing && !output.is_empty() && contains_streamed_sources {
            self.fail_midi_capture_render();
            return Err(SessionPlaybackError::MediaPagesUnavailable);
        }
        let capture = project
            .as_mut()
            .map(|tap| &mut **tap as &mut dyn CaptureSink);
        self.render_internal_with_foreign_and_wave::<dyn MediaPages>(
            output,
            None,
            super::dispatch::RenderHost {
                observer,
                capture,
                foreign: &mut hex_lattice::foreign::RefuseForeign,
                wave,
            },
            None,
        )?;
        if let Some(project) = project {
            project.main(output);
        }
        Ok(())
    }

    /// Render with a borrowed page view. Misses silence only the unavailable
    /// source span; other tracks and the performance clock continue.
    pub fn render_with_pages<P: MediaPages>(
        &mut self,
        output: &mut [Frame],
        pages: &mut P,
    ) -> Result<(), SessionPlaybackError> {
        self.handoff_policy.candidate_admission_open = false;
        self.render_internal(output, Some(pages), None, None, None)
    }

    /// Capture selected canonical outputs from the same complete linear pass.
    /// Preflight precedes runtime mutation; buffers are invalid on every error.
    pub fn render_with_capture(
        &mut self,
        output: &mut [Frame],
        capture: &mut OutputCapture<'_, '_>,
    ) -> Result<(), SessionPlaybackError> {
        self.render_captured_with_wave::<dyn MediaPages>(output, None, capture, None)
    }

    /// Capture selected canonical outputs from the same complete linear pass,
    /// executing eligible independent native waves through `wave`.
    pub fn render_with_capture_and_wave(
        &mut self,
        output: &mut [Frame],
        capture: &mut OutputCapture<'_, '_>,
        wave: Option<&mut dyn crate::wave_executor::WaveExecutor>,
    ) -> Result<(), SessionPlaybackError> {
        self.render_captured_with_wave::<dyn MediaPages>(output, None, capture, wave)
    }

    /// Streamed counterpart of `render_with_capture`; page misses keep their
    /// existing source-local silence policy. No second source render occurs.
    pub fn render_with_pages_and_capture<P: MediaPages>(
        &mut self,
        output: &mut [Frame],
        pages: &mut P,
        capture: &mut OutputCapture<'_, '_>,
    ) -> Result<(), SessionPlaybackError> {
        self.render_captured_with_wave(output, Some(pages), capture, None)
    }

    /// Streamed counterpart of `render_with_capture_and_wave`; page misses keep
    /// their existing source-local silence policy. No second source render occurs.
    pub fn render_with_pages_capture_and_wave<P: MediaPages>(
        &mut self,
        output: &mut [Frame],
        pages: &mut P,
        capture: &mut OutputCapture<'_, '_>,
        wave: Option<&mut dyn crate::wave_executor::WaveExecutor>,
    ) -> Result<(), SessionPlaybackError> {
        self.render_captured_with_wave(output, Some(pages), capture, wave)
    }

    pub(super) fn render_captured_with_wave<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: Option<&mut P>,
        capture: &mut OutputCapture<'_, '_>,
        wave: Option<&mut dyn crate::wave_executor::WaveExecutor>,
    ) -> Result<(), SessionPlaybackError> {
        if let Err(error) = capture.validate(self, output.len()) {
            output.fill([0.0; 2]);
            capture.invalidate();
            return Err(SessionPlaybackError::Capture(error));
        }
        if pages.is_none()
            && self.clocks.playing
            && !output.is_empty()
            && self.revision.arrangement().contains_streamed_sources()
        {
            output.fill([0.0; 2]);
            capture.invalidate();
            return Err(SessionPlaybackError::MediaPagesUnavailable);
        }
        capture.begin(output.len());
        self.handoff_policy.candidate_admission_open = false;
        self.render_internal_with_foreign_and_wave(
            output,
            pages,
            super::dispatch::RenderHost {
                observer: None,
                capture: Some(capture),
                foreign: &mut hex_lattice::foreign::RefuseForeign,
                wave,
            },
            None,
        )
    }

    /// Render with borrowed pages and optional borrowed post-node observation.
    /// Neither borrow is retained. Observers must not allocate, block, clone
    /// owners or retain sample slices. Samples are speculative: commit them
    /// only after this block and the caller's final output validation succeed.
    pub fn render_with_pages_and_post_node_observer<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: &mut P,
        observer: Option<&mut crate::PostNodeObserver<'_>>,
    ) -> Result<(), SessionPlaybackError> {
        if let Some(observer) = observer {
            let mut adapter = crate::PostNodeSignalAdapter(observer);
            self.render_with_pages_and_node_signal_observer(output, pages, Some(&mut adapter))
        } else {
            self.render_with_pages_and_node_signal_observer(output, pages, None)
        }
    }

    /// Render with synchronous input/output taps around each whole native entry.
    /// Input precedes host input trim; output follows effect and output trim.
    /// Observations commit only after render and final caller validation succeed.
    pub fn render_with_pages_and_node_signal_observer<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: &mut P,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
    ) -> Result<(), SessionPlaybackError> {
        self.render_with_pages_and_signal_observers(output, pages, observer, None)
    }

    /// Borrowed-page counterpart with the same live output tap and scheduler.
    pub fn render_with_pages_and_signal_observers<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: &mut P,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut ProjectOutputTap<'_, '_>>,
    ) -> Result<(), SessionPlaybackError> {
        self.render_with_pages_and_signal_observers_and_wave(output, pages, observer, project, None)
    }

    /// Borrowed-page counterpart that also dispatches eligible independent
    /// native waves through `wave`.
    pub fn render_with_pages_and_signal_observers_and_wave<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: &mut P,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        mut project: Option<&mut ProjectOutputTap<'_, '_>>,
        wave: Option<&mut dyn crate::wave_executor::WaveExecutor>,
    ) -> Result<(), SessionPlaybackError> {
        self.handoff_policy.candidate_admission_open = false;
        let capture = project
            .as_mut()
            .map(|tap| &mut **tap as &mut dyn CaptureSink);
        self.render_internal_with_foreign_and_wave(
            output,
            Some(pages),
            super::dispatch::RenderHost {
                observer,
                capture,
                foreign: &mut hex_lattice::foreign::RefuseForeign,
                wave,
            },
            None,
        )?;
        if let Some(project) = project {
            project.main(output);
        }
        Ok(())
    }

    /// Observe stereo Main after the existing full render/master/commit path.
    /// Device observations may be speculative during rendering; Main is called
    /// once only after success. Neither is an accepted native callback window.
    /// The caller owns final output validation and must not publish early.
    pub fn render_with_post_node_and_main_observers(
        &mut self,
        output: &mut [Frame],
        post_node: Option<&mut crate::PostNodeObserver<'_>>,
        main: Option<&mut crate::MainOutputObserver<'_>>,
    ) -> Result<(), SessionPlaybackError> {
        self.render_with_post_node_observer(output, post_node)?;
        if let Some(main) = main {
            main(output);
        }
        Ok(())
    }

    /// Borrowed-page counterpart. No second pass, persistent observer state or
    /// callback-window/identity/rollback guarantee is introduced. Real-time
    /// observers must not allocate, block, panic or retain their sample borrow.
    pub fn render_with_pages_post_node_and_main_observers<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: &mut P,
        post_node: Option<&mut crate::PostNodeObserver<'_>>,
        main: Option<&mut crate::MainOutputObserver<'_>>,
    ) -> Result<(), SessionPlaybackError> {
        self.render_with_pages_and_post_node_observer(output, pages, post_node)?;
        if let Some(main) = main {
            main(output);
        }
        Ok(())
    }
}
