//! Playback block rendering, paused monitors, signal observers, and streamed page paths.
mod paused_monitor;
use super::*;

pub(crate) struct LiveAudioRenderInputs<'a> {
    pub(crate) track: hex_project::TrackId,
    pub(crate) input: &'a [Frame],
    pub(crate) sources:
        Option<&'a crate::native_device_resources::current_sampler::CurrentSamplerSources>,
}

impl Playback {
    pub fn render(&mut self, output: &mut [Frame]) -> Result<(), Invalid> {
        self.render_with_post_node_observer(output, None)
    }

    /// Render one block using `wave` to execute eligible independent native
    /// processor chains across topological waves in parallel.
    pub fn render_with_wave_executor(
        &mut self,
        output: &mut [Frame],
        wave: &mut dyn crate::wave_executor::WaveExecutor,
    ) -> Result<(), Invalid> {
        self.render_with_signal_observers_and_wave(output, None, None, Some(wave))
    }

    /// Render one bounded physical callback with a borrowed live track block.
    /// Track input follows transport fades; only timing-only project taps are admitted.
    pub fn render_with_live_track_audio(
        &mut self,
        output: &mut [Frame],
        live: crate::LiveTrackAudioInput<'_>,
        pages: Option<&mut dyn MediaPages>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), Invalid> {
        self.render_live_audio(
            output,
            LiveAudioRenderInputs {
                track: live.track,
                input: live.input,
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
        inputs: LiveAudioRenderInputs<'_>,
        mut pages: Option<&mut P>,
        mut observer: Option<&mut crate::NodeSignalObserver<'_>>,
        mut project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), Invalid> {
        let LiveAudioRenderInputs {
            track,
            input,
            sources,
        } = inputs;
        let source_ref = sources.map(crate::native_device_resources::SamplerSourcesRef::Current);
        let valid = self.runtime.session().is_some_and(|runtime| {
            runtime
                .validate_live_audio(
                    track,
                    input,
                    output.len(),
                    project.as_ref().is_some_and(|tap| tap.captures_pcm()),
                    source_ref,
                )
                .is_ok()
        });
        if !valid {
            output.fill([0.0; 2]);
            foreign.reject_callback();
            return Err(Invalid("invalid live track audio request"));
        }
        self.render_declicked(output, |playback, output, offset| {
            let mut shifted = ShiftedForeign {
                inner: &mut *foreign,
                offset,
            };
            let result = playback
                .runtime
                .session_mut()
                .ok_or(Invalid(
                    "live track audio requires a prepared session runtime",
                ))
                .and_then(|runtime| {
                    with_part_offset(project.as_deref_mut(), offset, |project| {
                        with_shifted_observer(observer.as_deref_mut(), offset, |observer| {
                            if runtime.playing() {
                                runtime.render_live_audio(
                                    output,
                                    crate::session_playback::LiveAudioInputs {
                                        live_audio: crate::session_playback::LiveTrackAudio {
                                            track,
                                            frames: &input[offset..offset + output.len()],
                                        },
                                        sources: source_ref,
                                    },
                                    pages.as_deref_mut(),
                                    observer,
                                    project,
                                    &mut shifted,
                                )
                            } else if let Some(sources) = sources {
                                runtime.render_current_sampler_with_foreign(
                                    output,
                                    pages.as_deref_mut(),
                                    observer,
                                    project,
                                    sources,
                                    &mut shifted,
                                )
                            } else {
                                runtime.render_internal_without_live_audio(
                                    output,
                                    pages.as_deref_mut(),
                                    observer,
                                    project,
                                    &mut shifted,
                                )
                            }
                            .map_err(|error| Invalid(error.diagnostic_message()))
                        })
                    })
                });
            if result.is_err() {
                foreign.reject_callback();
                output.fill([0.0; 2]);
            }
            result
        })
    }

    /// The normal canonical renderer with the audio owner's already retained
    /// foreign endpoints. No finite fallback may omit a required native effect.
    /// Staged input is still uncommitted: only the audio owner can accept it
    /// after final host conversion. Monitor audio remains after the project tap.
    pub fn render_with_foreign_processors(
        &mut self,
        output: &mut [Frame],
        pages: Option<&mut dyn MediaPages>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), Invalid> {
        self.render_with_foreign_processors_and_wave(
            output, pages, observer, project, foreign, None,
        )
    }

    /// Foreign-processor render entry that also executes eligible independent
    /// native waves through `wave`.
    pub fn render_with_foreign_processors_and_wave(
        &mut self,
        output: &mut [Frame],
        pages: Option<&mut dyn MediaPages>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
        wave: Option<&mut dyn crate::wave_executor::WaveExecutor>,
    ) -> Result<(), Invalid> {
        let mut pages = pages;
        let mut observer = observer;
        let mut project = project;
        let mut wave = wave;
        self.render_declicked(output, |playback, output, offset| {
            let mut shifted = ShiftedForeign {
                inner: &mut *foreign,
                offset,
            };
            let result = playback
                .runtime
                .session_mut()
                .ok_or(Invalid(
                    "foreign effects require a prepared session runtime",
                ))
                .and_then(|runtime| {
                    with_part_offset(project.as_deref_mut(), offset, |project| {
                        with_shifted_observer(observer.as_deref_mut(), offset, |observer| {
                            runtime
                                .render_with_foreign_processors_and_wave(
                                    output,
                                    pages
                                        .as_mut()
                                        .map(|pages| &mut **pages as &mut dyn MediaPages),
                                    observer,
                                    project,
                                    &mut shifted,
                                    wave.as_mut().map(|exec| {
                                        &mut **exec as &mut dyn crate::wave_executor::WaveExecutor
                                    }),
                                )
                                .map_err(|error| Invalid(error.diagnostic_message()))
                        })
                    })
                });
            if result.is_err() {
                foreign.reject_callback();
                output.fill([0.0; 2]);
            }
            result
        })
    }

    /// Render while exposing bounded borrowed output from each processed
    /// native device node. The observer is audio-thread code when used by
    /// `hex-audio`: it must not allocate, block or retain the slice.
    pub fn render_with_post_node_observer(
        &mut self,
        output: &mut [Frame],
        observer: Option<&mut crate::PostNodeObserver<'_>>,
    ) -> Result<(), Invalid> {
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
    ) -> Result<(), Invalid> {
        self.render_with_signal_observers(output, observer, None)
    }

    /// Observe the actual project mix before monitor-only metronome audio.
    /// An unavailable Session runtime reports Unavailable through the project
    /// tap and returns an error without mutating output or transport state.
    pub fn render_with_signal_observers(
        &mut self,
        output: &mut [Frame],
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
    ) -> Result<(), Invalid> {
        self.render_with_signal_observers_and_wave(output, observer, project, None)
    }

    /// Return a late task from the failed wave before any further render or
    /// graph change. The caller must retain the original graph until recovery.
    pub fn restore_late_wave_task(
        &mut self,
        task: &mut crate::wave_executor::WaveTaskSlot,
    ) -> bool {
        self.runtime
            .session_mut()
            .is_some_and(|runtime| runtime.restore_late_wave_task(task))
    }

    /// Signal-observer render entry that also executes eligible independent
    /// native waves through `wave`.
    pub fn render_with_signal_observers_and_wave(
        &mut self,
        output: &mut [Frame],
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        wave: Option<&mut dyn crate::wave_executor::WaveExecutor>,
    ) -> Result<(), Invalid> {
        let mut observer = observer;
        let mut project = project;
        let mut wave = wave;
        self.render_declicked(output, |playback, output, offset| {
            playback.render_signal_part(
                output,
                offset,
                observer.as_deref_mut(),
                project.as_deref_mut(),
                wave.as_mut()
                    .map(|exec| &mut **exec as &mut dyn crate::wave_executor::WaveExecutor),
            )
        })
    }

    pub(super) fn render_signal_part(
        &mut self,
        output: &mut [Frame],
        offset: usize,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        mut project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        wave: Option<&mut dyn crate::wave_executor::WaveExecutor>,
    ) -> Result<(), Invalid> {
        match &mut self.runtime {
            PlaybackRuntime::Session(runtime) => with_part_offset(project, offset, |project| {
                with_shifted_observer(observer, offset, |observer| {
                    runtime
                        .render_with_signal_observers_and_wave(output, observer, project, wave)
                        .map_err(|error| Invalid(error.diagnostic_message()))
                })
            }),
            PlaybackRuntime::Unavailable(error) => {
                if let Some(project) = project.as_mut() {
                    project.unavailable();
                }
                Err(Invalid(error.diagnostic_message()))
            }
        }
    }

    pub(crate) fn session_runtime_mut_for_stream_action(
        &mut self,
    ) -> Result<&mut SessionPlayback, PlaybackActionError> {
        match &mut self.runtime {
            PlaybackRuntime::Session(runtime) => Ok(runtime),
            PlaybackRuntime::Unavailable(error) => {
                Err(PlaybackActionError::SessionUnavailable(*error))
            }
        }
    }
    pub(crate) fn visit_next_stream_chunk(
        &self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(crate::StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<crate::StreamChunkWindow, Invalid> {
        self.runtime
            .session()
            .ok_or(Invalid("candidate session runtime unavailable"))?
            .visit_next_stream_chunk(maximum_frames, playing, visit)
    }
    pub(crate) fn visit_ordinary_stream_chunk(
        &self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(crate::StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<crate::StreamChunkWindow, Invalid> {
        self.runtime
            .session()
            .ok_or(Invalid("ordinary session runtime unavailable"))?
            .visit_ordinary_stream_chunk(maximum_frames, playing, visit)
    }
    pub(crate) fn visit_current_stream_quantum(
        &mut self,
        maximum_frames: usize,
        playing: Option<bool>,
        ordinary: bool,
        visit: &mut impl FnMut(crate::StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<usize, Invalid> {
        self.runtime
            .session_mut()
            .ok_or(Invalid("session runtime unavailable"))?
            .visit_current_stream_quantum(maximum_frames, playing, ordinary, visit)
    }
    pub(crate) fn visit_current_stream_quantum_at(
        &mut self,
        start_offset: u64,
        maximum_frames: usize,
        playing: Option<bool>,
        ordinary: bool,
        visit: &mut impl FnMut(crate::StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<usize, crate::playback::StreamQuantumProjectionError> {
        self.runtime
            .session_mut()
            .ok_or(crate::playback::StreamQuantumProjectionError::Projection(
                Invalid("session runtime unavailable"),
            ))?
            .visit_current_stream_quantum_at(start_offset, maximum_frames, playing, ordinary, visit)
    }
    pub(crate) fn preview_stream_handoff_with_report(
        &mut self,
        previous: &mut Self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(crate::StreamResourceExtent) -> Result<(), Invalid>,
        ordinary: bool,
        fenced_restart: bool,
    ) -> Result<(crate::StreamChunkWindow, crate::SessionHandoffReport), PlaybackHandoffError> {
        self.preview_stream_handoff_with_continuation_and_report(
            previous,
            crate::session_playback::HandoffPreviewSpec {
                maximum_frames,
                playing,
                ordinary,
                fenced_restart,
                continuation: None,
                anchor: None,
            },
            visit,
        )
    }
    pub(crate) fn preview_stream_handoff_with_continuation_and_report(
        &mut self,
        previous: &mut Self,
        spec: crate::session_playback::HandoffPreviewSpec<'_>,
        visit: &mut impl FnMut(crate::StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<(crate::StreamChunkWindow, crate::SessionHandoffReport), PlaybackHandoffError> {
        if spec.fenced_restart && !self.live_restart_requested() {
            return Err(PlaybackHandoffError::RuntimeFenceChanged);
        }
        let invalid = || PlaybackHandoffError::Session(crate::SessionPlaybackError::InvalidCommand);
        if spec.ordinary
            && !spec.fenced_restart
            && spec.continuation.is_none()
            && spec.anchor.is_none()
            && self.can_switch_keyboard_from(previous)
        {
            return previous
                .runtime
                .session()
                .ok_or_else(invalid)?
                .preview_keyboard_selection(spec.maximum_frames, spec.playing, visit)
                .map_err(PlaybackHandoffError::Session);
        }
        let next = self.runtime.session_mut().ok_or_else(invalid)?;
        let old = previous.runtime.session_mut().ok_or_else(invalid)?;
        next.preview_stream_handoff_with_continuation_and_report(old, spec, visit)
            .map_err(PlaybackHandoffError::Session)
    }
    pub(crate) fn forecast_tempo_cut(
        &self,
        previous: &Self,
        maximum_frames: usize,
        visit: &mut impl FnMut(crate::StreamResourceExtent) -> Result<(), Invalid>,
        anchor: &crate::session_playback::PreparedTempoAnchor,
        claimed: Option<crate::session_playback::ClaimedTempoPair>,
    ) -> Result<crate::StreamChunkWindow, PlaybackHandoffError> {
        let invalid = || PlaybackHandoffError::Session(crate::SessionPlaybackError::InvalidCommand);
        let next = self.runtime.session().ok_or_else(invalid)?;
        let old = previous.runtime.session().ok_or_else(invalid)?;
        next.forecast_tempo_cut(old, maximum_frames, visit, anchor, claimed)
            .map_err(PlaybackHandoffError::Session)
    }

    pub(crate) fn preview_tempo_cut(
        &mut self,
        previous: &mut Self,
        maximum_frames: usize,
        visit: &mut impl FnMut(crate::StreamResourceExtent) -> Result<(), Invalid>,
        anchor: &crate::session_playback::PreparedTempoAnchor,
        claimed: Option<crate::session_playback::ClaimedTempoPair>,
    ) -> Result<crate::StreamChunkWindow, PlaybackHandoffError> {
        let invalid = || PlaybackHandoffError::Session(crate::SessionPlaybackError::InvalidCommand);
        let next = self.runtime.session_mut().ok_or_else(invalid)?;
        let old = previous.runtime.session_mut().ok_or_else(invalid)?;
        next.preview_tempo_cut(old, maximum_frames, visit, anchor, claimed)
            .map_err(PlaybackHandoffError::Session)
    }

    pub(crate) fn preview_stream_handoff_with_stored_foreign_continuation(
        &mut self,
        previous: &mut Self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(crate::StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<crate::StreamChunkWindow, PlaybackHandoffError> {
        let invalid = || PlaybackHandoffError::Session(crate::SessionPlaybackError::InvalidCommand);
        let next = self.runtime.session_mut().ok_or_else(invalid)?;
        let old = previous.runtime.session_mut().ok_or_else(invalid)?;
        let Some(states) = next.handoff_policy.foreign_continuation.take() else {
            return Err(PlaybackHandoffError::RuntimeFenceChanged);
        };
        let result = match states.matcher() {
            Ok(matcher) => next
                .preview_stream_handoff_with_continuation_and_report(
                    old,
                    crate::session_playback::HandoffPreviewSpec {
                        maximum_frames,
                        playing,
                        ordinary: true,
                        fenced_restart: false,
                        continuation: Some(&matcher),
                        anchor: None,
                    },
                    visit,
                )
                .map(|(window, _)| window)
                .map_err(PlaybackHandoffError::Session),
            Err(_) => Err(PlaybackHandoffError::RuntimeFenceChanged),
        };
        next.handoff_policy.foreign_continuation = Some(states);
        result
    }

    /// Render through the same Arrangement loop segmentation or mixed Session
    /// route kernel while borrowing streamed pages from the caller.
    pub fn render_with_pages<P: MediaPages>(
        &mut self,
        output: &mut [Frame],
        pages: &mut P,
    ) -> Result<(), Invalid> {
        self.render_declicked(output, |playback, output, _| match &mut playback.runtime {
            PlaybackRuntime::Session(runtime) => runtime
                .render_with_pages(output, pages)
                .map_err(|error| Invalid(error.diagnostic_message())),
            PlaybackRuntime::Unavailable(error) => Err(Invalid(error.diagnostic_message())),
        })
    }

    /// Borrow pages and optional post-node observation for one block. Neither
    /// borrow is retained; the observer must not allocate, block, clone owners
    /// or retain samples. Observations commit only after successful block and
    /// final output validation. Refusal leaves output, clocks, page provider
    /// and playback state unchanged.
    pub fn render_with_pages_and_post_node_observer<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: &mut P,
        observer: Option<&mut crate::PostNodeObserver<'_>>,
    ) -> Result<(), Invalid> {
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
    ) -> Result<(), Invalid> {
        self.render_with_pages_and_signal_observers(output, pages, observer, None)
    }

    /// Page-backed project/device observations from one actual render pass.
    pub fn render_with_pages_and_signal_observers<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: &mut P,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
    ) -> Result<(), Invalid> {
        self.render_with_pages_and_signal_observers_and_wave(output, pages, observer, project, None)
    }

    /// Page-backed project/device observations that also execute eligible
    /// independent native waves through `wave`.
    pub fn render_with_pages_and_signal_observers_and_wave<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: &mut P,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        wave: Option<&mut dyn crate::wave_executor::WaveExecutor>,
    ) -> Result<(), Invalid> {
        let mut observer = observer;
        let mut project = project;
        let mut wave = wave;
        self.render_declicked(output, |playback, output, offset| {
            let runtime = match &mut playback.runtime {
                PlaybackRuntime::Session(runtime) => runtime,
                PlaybackRuntime::Unavailable(error) => {
                    if let Some(project) = project.as_deref_mut() {
                        project.unavailable();
                    }
                    return Err(Invalid(error.diagnostic_message()));
                }
            };
            with_part_offset(project.as_deref_mut(), offset, |project| {
                with_shifted_observer(observer.as_deref_mut(), offset, |observer| {
                    runtime
                        .render_with_pages_and_signal_observers_and_wave(
                            output,
                            pages,
                            observer,
                            project,
                            wave.as_mut().map(|exec| {
                                &mut **exec as &mut dyn crate::wave_executor::WaveExecutor
                            }),
                        )
                        .map_err(|error| Invalid(error.diagnostic_message()))
                })
            })
        })
    }

    /// Bounded current canonical identity check, intended once per selection or
    /// active revision change rather than once per captured sample.
    pub fn project_output_supported(&self, tracks: &[u64]) -> bool {
        self.runtime.session().is_some() && self.project.project_track_ids.contains(tracks, || {})
    }

    /// Remaining delay from a validated project track tap to the Main input.
    /// A graph without compensation has no intervening alignment delay.
    pub fn capture_to_pre_main_frames(&self, track: u64) -> u32 {
        self.runtime
            .session()
            .and_then(|runtime| runtime.retained_signal_graph())
            .or(self.project.signal_graph.as_deref())
            .and_then(|graph| graph.capture_to_pre_main_frames(track))
            .unwrap_or(0)
    }

    /// Frames from a live source to its track tap, including the first
    /// compensated output edge in the currently installed graph.
    pub fn track_capture_arrival_frames(&self, track: u64) -> Option<u32> {
        let graph = self
            .runtime
            .session()
            .and_then(|runtime| runtime.retained_signal_graph())
            .or(self.project.signal_graph.as_deref());
        match graph {
            Some(g) => g
                .main_latency()
                .checked_sub(g.capture_to_pre_main_frames(track)?),
            None => Some(0),
        }
    }

    /// Check selected sources against the current canonical render graph.
    pub fn project_sample_sources_supported(
        &self,
        tracks: &[u64],
        returns: &[crate::ReturnId],
    ) -> bool {
        self.project_output_supported(tracks)
            && returns.len() <= crate::MAX_RETURN_TRACKS
            && returns
                .iter()
                .all(|id| self.project.return_buses().iter().any(|bus| bus.id == *id))
    }

    /// Render one callback as parts split at a pending fade end.
    /// Each part is followed by its declick gain and then monitor-only metronome
    /// and tuning audio. A refused first part keeps the renderer's own atomic
    /// refusal (the output is left as the renderer left it). A part refused
    /// after an earlier part rendered silences the whole callback; rendered
    /// parts keep their committed clock, as consecutive callbacks would.
    /// Without a pending fade end this is exactly one part.
    pub(super) fn render_declicked(
        &mut self,
        output: &mut [Frame],
        mut part: impl FnMut(&mut Self, &mut [Frame], usize) -> Result<(), Invalid>,
    ) -> Result<(), Invalid> {
        let frames = transport_fade::fade_frames(self.sample_rate());
        let mut offset = 0;
        loop {
            if self.transport_fade.device_insert_held() {
                output[offset..].fill([0.0; 2]);
                return Ok(());
            }
            let start = self.position();
            let playing = self.playing();
            let part_len = self.transport_fade.part_len(output.len() - offset, frames);
            let end = offset + part_len;
            let chunk = &mut output[offset..end];
            if let Err(error) = part(self, chunk, offset) {
                if offset > 0 {
                    output.fill([0.0; 2]);
                }
                return Err(error);
            }
            let completed = self.transport_fade.apply(chunk, frames);
            self.mix_metronome(start, playing, chunk);
            self.mix_tuning_audition(chunk);
            if completed {
                self.complete_transport_fade();
            }
            let click = self
                .metronome
                .as_mut()
                .and_then(|m| m.monitor_part(part_len))
                .unwrap_or_default();
            if self
                .transport_fade
                .apply_device_insert_cut(chunk, frames, click)
                && let Some(runtime) = self.runtime.session_mut()
            {
                runtime.set_playing_at_device_insert_cut(false);
            }
            offset = end;
            if offset >= output.len() {
                return Ok(());
            }
        }
    }
}

/// Report a render part's node signals at their callback-relative offset.
mod shifted;
pub(super) use shifted::{
    ShiftedForeign, remapped_linear_position, with_part_offset, with_shifted_observer,
};
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_render_outputs_silence_for_empty_project_and_advances_when_playing() {
        let project = Project::new(48_000, Vec::new()).unwrap();
        let mut playback = Playback::new(project);
        playback
            .try_apply_action(PlaybackAction::Transport(PlaybackCommand::PlayFrom(64)))
            .unwrap();
        let mut out = [[1.0; 2]; 16];
        playback.render(&mut out).unwrap();
        assert_eq!(out, [[0.0; 2]; 16]);
        assert_eq!(playback.position(), 80);
    }
}
