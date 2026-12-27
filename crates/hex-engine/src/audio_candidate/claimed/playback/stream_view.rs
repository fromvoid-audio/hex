//! Borrowed stream operations on an existing musical runtime. This facade owns
//! no graph, resource, source, endpoint or readiness authority. Ordinary callers
//! supply correlation metadata from their publication; constructor callers retain
//! their original phase checks and closed-class restrictions. Nothing extracts
//! a Playback from constructor custody or adopts one into it.
use super::*;
use crate::{
    AudioSourceContext, Invalid, PlaybackAction, PlaybackActionError, PlaybackHandoffError,
    PreparedStreamAction, StreamChunkWindow, StreamResourceExtent,
};

enum Runtime<'a> {
    Constructor(&'a mut ClaimedAudioCandidateRuntime),
    Ordinary(&'a mut Playback, AudioSourceContext),
}
/// Stack-only operations shared by native page-readiness consumers. Correlation
/// is not authorization: the host must separately retain actual resource/domain
/// custody and exact protected pages before any render or publication commit.
pub struct StreamPlayback<'a> {
    runtime: Runtime<'a>,
}
impl ClaimedAudioCandidateRuntime {
    pub fn stream_playback(&mut self) -> StreamPlayback<'_> {
        StreamPlayback {
            runtime: Runtime::Constructor(self),
        }
    }
}
impl Playback {
    pub fn stream_playback(&mut self, context: AudioSourceContext) -> StreamPlayback<'_> {
        StreamPlayback {
            runtime: Runtime::Ordinary(self, context),
        }
    }
}
impl StreamPlayback<'_> {
    /// Ordinary paused monitoring still runs its existing keyboard/DSP kernel,
    /// with no clip-page demand or transport-clock advance. Constructor runtimes
    /// keep their closed-class paused behavior and never gain ordinary custody.
    pub fn renders_when_paused(&self) -> bool {
        matches!(self.runtime, Runtime::Ordinary(..))
    }

    pub fn source_context(&self) -> Option<AudioSourceContext> {
        match &self.runtime {
            Runtime::Constructor(r) => r.source_context(),
            Runtime::Ordinary(_, context) => Some(*context),
        }
    }
    pub fn sample_rate(&self) -> Option<u32> {
        match &self.runtime {
            Runtime::Constructor(r) => r.sample_rate(),
            Runtime::Ordinary(r, _) => Some(r.sample_rate()),
        }
    }
    pub fn transport_fade_frames(&self) -> Option<u32> {
        match &self.runtime {
            Runtime::Constructor(r) => r.transport_fade_frames(),
            Runtime::Ordinary(r, _) => Some(r.transport_fade_frames()),
        }
    }
    /// Whether this graph still has to fade out a removed device's stage.
    /// Constructor runtimes never remove a stage.
    pub fn native_removal_pending(&self) -> bool {
        match &self.runtime {
            Runtime::Constructor(_) => false,
            Runtime::Ordinary(r, _) => r.native_removal_pending(),
        }
    }
    pub fn begin_transport_fade_in(&mut self, frames: u32) {
        match &mut self.runtime {
            Runtime::Constructor(r) => r.begin_transport_fade_in(frames),
            Runtime::Ordinary(r, _) => r.begin_transport_fade_in(frames),
        }
    }
    pub fn status(&self) -> Option<AudioCandidateRuntimeStatus> {
        match &self.runtime {
            Runtime::Constructor(r) => r.status(),
            Runtime::Ordinary(r, _) => Some(AudioCandidateRuntimeStatus {
                position: r.position(),
                performance_frame: r.performance_frame(),
                playing: r.playing(),
                arrangement_loop_state: r.arrangement_loop_state(),
                metronome_enabled: r.metronome_enabled(),
                session_capability: r.session_capability_status(),
                sampler_console: false,
                route_state_generation: r.session_route_state_generation(),
                route_count: r.session_route_count(),
                main_output_latency_frames: r.main_output_latency_frames(),
                content_loop: r.automation_capture_loop(),
            }),
        }
    }
    pub fn session_route_status(&self, index: usize) -> Option<crate::SessionRouteStatus> {
        match &self.runtime {
            Runtime::Constructor(r) => r.session_route_status(index),
            Runtime::Ordinary(r, _) => r.session_route_status(index),
        }
    }
    pub fn drain_applied_session_route_transitions(
        &mut self,
        visit: impl FnMut(crate::AppliedSessionRouteTransition),
    ) -> bool {
        match &mut self.runtime {
            Runtime::Constructor(r) => r.drain_applied_session_route_transitions(visit),
            Runtime::Ordinary(r, _) => r.drain_applied_session_route_transitions(visit),
        }
    }
    pub fn apply_action(&mut self, action: PlaybackAction) -> Result<(), PlaybackActionError> {
        match &mut self.runtime {
            Runtime::Constructor(r) => r.apply_action(action),
            Runtime::Ordinary(r, _) => r.try_apply_action(action),
        }
    }
    /// `apply_action` with the transport declick, so a ready streamed Play
    /// from a paused position ramps in like the resident path.
    pub fn apply_declicked_action(
        &mut self,
        action: PlaybackAction,
    ) -> Result<(), PlaybackActionError> {
        match &mut self.runtime {
            Runtime::Constructor(r) => r.apply_declicked_action(action),
            Runtime::Ordinary(r, _) => r.try_apply_declicked_action(action),
        }
    }
    pub fn prepare_stream_action(
        &mut self,
        action: PlaybackAction,
    ) -> Result<PreparedStreamAction, PlaybackActionError> {
        match &mut self.runtime {
            Runtime::Constructor(r) => r.prepare_stream_action(action),
            Runtime::Ordinary(r, context) => {
                let mut prepared = r.prepare_ordinary_stream_action(action)?;
                prepared.bind_ordinary_context(*context);
                Ok(prepared)
            }
        }
    }
    pub fn stream_action_targets_track(
        &mut self,
        prepared: &PreparedStreamAction,
        track: Option<hex_project::TrackId>,
    ) -> Result<bool, PlaybackActionError> {
        match &mut self.runtime {
            Runtime::Constructor(r) => r.stream_action_targets_track(prepared, track),
            Runtime::Ordinary(r, context) => {
                prepared.check_ordinary_context(*context)?;
                r.stream_action_targets_track(prepared, track)
            }
        }
    }
    pub fn commit_stream_action(
        &mut self,
        prepared: PreparedStreamAction,
    ) -> Result<(), PlaybackActionError> {
        let start_fade = if self.status().is_some_and(|status| !status.playing)
            && prepared.playing_after_commit()
        {
            crate::playback::transport_fade::start_fade(prepared.action())
        } else {
            None
        };
        match &mut self.runtime {
            Runtime::Constructor(r) => {
                r.commit_stream_action(prepared)?;
                if let Some(fade) = start_fade
                    && let Some(playback) = r.current_playback_mut()
                {
                    playback.begin_arrangement_start(fade);
                }
            }
            Runtime::Ordinary(r, context) => {
                prepared.check_ordinary_context(*context)?;
                r.commit_stream_action(prepared)?;
                if let Some(fade) = start_fade {
                    r.begin_arrangement_start(fade);
                }
            }
        }
        Ok(())
    }
    pub fn visit_prepared_stream_action(
        &mut self,
        prepared: &PreparedStreamAction,
        maximum_frames: usize,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<StreamChunkWindow, Invalid> {
        match &mut self.runtime {
            Runtime::Constructor(r) => {
                r.visit_prepared_stream_action(prepared, maximum_frames, visit)
            }
            Runtime::Ordinary(r, context) => {
                prepared
                    .check_ordinary_context(*context)
                    .map_err(|_| Invalid("stream action context differs"))?;
                r.visit_prepared_stream_action(prepared, maximum_frames, visit)
            }
        }
    }
    pub fn visit_pending_stream_chunk(
        &mut self,
        due: u64,
        maximum_frames: usize,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<StreamChunkWindow, Invalid> {
        match &mut self.runtime {
            Runtime::Constructor(r) => r.visit_pending_stream_chunk(due, maximum_frames, visit),
            Runtime::Ordinary(r, _) => {
                r.visit_ordinary_pending_stream_chunk(due, maximum_frames, visit)
            }
        }
    }
    pub fn visit_next_stream_chunk(
        &self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<StreamChunkWindow, Invalid> {
        match &self.runtime {
            Runtime::Constructor(r) => r.visit_next_stream_chunk(maximum_frames, playing, visit),
            Runtime::Ordinary(r, _) => {
                r.visit_ordinary_stream_chunk(maximum_frames, playing, visit)
            }
        }
    }
    /// Visit stream demand for at most 256 upcoming frames and return the
    /// covered width. A longer callback is only partially covered. This is a
    /// speculative observation, not a readiness receipt or transport commit.
    pub fn visit_current_stream_quantum(
        &mut self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<usize, Invalid> {
        match &mut self.runtime {
            Runtime::Constructor(r) => {
                r.visit_current_stream_quantum(maximum_frames, playing, visit)
            }
            Runtime::Ordinary(r, _) => {
                r.visit_current_stream_quantum(maximum_frames, playing, true, visit)
            }
        }
    }
    /// Visit at most 256 frames at an offset from the current clock. This does
    /// not advance playback or establish readiness for the visited resources.
    pub fn visit_current_stream_quantum_at(
        &mut self,
        start_offset: u64,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<usize, crate::playback::StreamQuantumProjectionError> {
        match &mut self.runtime {
            Runtime::Constructor(r) => {
                r.visit_current_stream_quantum_at(start_offset, maximum_frames, playing, visit)
            }
            Runtime::Ordinary(r, _) => r.visit_current_stream_quantum_at(
                start_offset,
                maximum_frames,
                playing,
                true,
                visit,
            ),
        }
    }
    pub fn preview_stream_handoff(
        &mut self,
        previous: &mut StreamPlayback<'_>,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<StreamChunkWindow, PlaybackHandoffError> {
        self.preview_stream_handoff_with_report(previous, maximum_frames, playing, visit)
            .map(|(window, _)| window)
    }

    /// Enumerate the successor's first running chunk at a confirmed cut
    /// without changing either committed runtime or its owner.
    pub fn preview_device_insert(
        &mut self,
        previous: &mut StreamPlayback<'_>,
        fade_remaining: u32,
        maximum_frames: usize,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<StreamChunkWindow, PlaybackHandoffError> {
        match (&mut self.runtime, &mut previous.runtime) {
            (Runtime::Ordinary(next, _), Runtime::Ordinary(old, _)) => {
                next.preview_stream_device_insert(old, fade_remaining, maximum_frames, true, visit)
            }
            (Runtime::Constructor(next), Runtime::Constructor(old))
                if next.identity() != old.identity() =>
            {
                let stale = PlaybackHandoffError::RuntimeFenceChanged;
                let next = next.device_insert_runtime().ok_or(stale)?;
                let old = old.device_insert_runtime().ok_or(stale)?;
                next.preview_stream_device_insert(old, fade_remaining, maximum_frames, false, visit)
            }
            _ => Err(PlaybackHandoffError::RuntimeFenceChanged),
        }
    }
    /// Preview stream demand and the running-audio handoff classification.
    /// The report does not authorize admission or a later publication.
    pub fn preview_stream_handoff_with_report(
        &mut self,
        previous: &mut StreamPlayback<'_>,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<(StreamChunkWindow, crate::SessionHandoffReport), PlaybackHandoffError> {
        // Constructor/constructor retains its exact existing identity and class
        // preflight. Mixed ownership can only borrow closed Current runtimes;
        // it never changes their owner, anchors, phase or publication eligibility.
        if let (Runtime::Constructor(next), Runtime::Constructor(old)) =
            (&mut self.runtime, &mut previous.runtime)
        {
            return next.preview_stream_handoff_with_report(old, maximum_frames, playing, visit);
        }
        fn musical_runtime<'a>(
            runtime: &'a mut Runtime<'_>,
        ) -> Result<&'a mut Playback, PlaybackHandoffError> {
            match runtime {
                Runtime::Ordinary(r, _) => Ok(r),
                Runtime::Constructor(r) => {
                    if r.inner
                        .runtime
                        .as_ref()
                        .is_some_and(|r| r.sampler_sources.is_some())
                    {
                        return Err(PlaybackHandoffError::Session(
                            crate::SessionPlaybackError::InvalidCommand,
                        ));
                    }
                    r.current_playback_mut()
                        .ok_or(PlaybackHandoffError::Session(
                            crate::SessionPlaybackError::InvalidCommand,
                        ))
                }
            }
        }
        let ordinary = matches!(self.runtime, Runtime::Ordinary(..));
        let next = musical_runtime(&mut self.runtime)?;
        let old = musical_runtime(&mut previous.runtime)?;
        next.preview_stream_handoff_with_report(
            old,
            maximum_frames,
            playing,
            visit,
            ordinary,
            false,
        )
    }
    /// Preview an ordinary graph continuation using an exact borrowed matcher.
    /// The host must separately authenticate the actual endpoint, source,
    /// predecessor, candidate, transport and custody at preview and commit.
    /// This projection does not admit a graph or transfer any resource.
    #[cfg(test)]
    pub(crate) fn preview_ordinary_with_foreign_continuation(
        &mut self,
        previous: &mut StreamPlayback<'_>,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
        continuation: &hex_lattice::ForeignConfigurationContinuation<'_>,
    ) -> Result<StreamChunkWindow, PlaybackHandoffError> {
        match (&mut self.runtime, &mut previous.runtime) {
            (Runtime::Ordinary(next, _), Runtime::Ordinary(old, _)) => next
                .preview_stream_handoff_with_continuation_and_report(
                    old,
                    crate::session_playback::HandoffPreviewSpec {
                        maximum_frames,
                        playing,
                        ordinary: true,
                        fenced_restart: false,
                        continuation: Some(continuation),
                        anchor: None,
                    },
                    visit,
                )
                .map(|(window, _)| window),
            _ => Err(PlaybackHandoffError::RuntimeFenceChanged),
        }
    }

    /// Forecast Arrangement demand on the exact revisions before the named
    /// cut. This may warm pages and grants no authority to commit.
    pub fn forecast_tempo_cut(
        &mut self,
        previous: &mut StreamPlayback<'_>,
        maximum_frames: usize,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
        anchor: &crate::session_playback::PreparedTempoAnchor,
    ) -> Result<StreamChunkWindow, PlaybackHandoffError> {
        let (next, old, claimed) = self.tempo_cut_pair(previous)?;
        next.forecast_tempo_cut(old, maximum_frames, visit, anchor, claimed)
    }

    /// Plan the first page window at the exact prepared tempo cut. The donor
    /// must already be at the named running frame and loop pass. This checks
    /// revision identities but leaves transport, DSP and page custody unchanged.
    pub fn preview_tempo_cut(
        &mut self,
        previous: &mut StreamPlayback<'_>,
        maximum_frames: usize,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
        anchor: &crate::session_playback::PreparedTempoAnchor,
    ) -> Result<StreamChunkWindow, PlaybackHandoffError> {
        let (next, old, claimed) = self.tempo_cut_pair(previous)?;
        next.preview_tempo_cut(old, maximum_frames, visit, anchor, claimed)
    }

    fn tempo_cut_pair<'next, 'old>(
        &'next mut self,
        previous: &'old mut StreamPlayback<'_>,
    ) -> Result<
        (
            &'next mut Playback,
            &'old mut Playback,
            Option<crate::session_playback::ClaimedTempoPair>,
        ),
        PlaybackHandoffError,
    > {
        let unavailable = PlaybackHandoffError::RuntimeFenceChanged;
        match (&mut self.runtime, &mut previous.runtime) {
            (Runtime::Ordinary(next, _), Runtime::Ordinary(old, _)) => Ok((next, old, None)),
            (Runtime::Constructor(next), Runtime::Constructor(old))
                if next.identity() != old.identity() =>
            {
                let pair = crate::session_playback::ClaimedTempoPair {
                    previous: old.identity(),
                    candidate: next.identity(),
                };
                let next = next
                    .current_runtime_mut()
                    .filter(|runtime| runtime.sampler_sources.is_none())
                    .ok_or(unavailable)?;
                let old = old
                    .current_runtime_mut()
                    .filter(|runtime| runtime.sampler_sources.is_none())
                    .ok_or(unavailable)?;
                Ok((&mut next.playback, &mut old.playback, Some(pair)))
            }
            _ => Err(unavailable),
        }
    }

    /// Preview with state retained by this ordinary candidate. The host must
    /// independently validate the source and transaction at preview and commit.
    pub fn preview_ordinary_with_stored_foreign_continuation(
        &mut self,
        previous: &mut StreamPlayback<'_>,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<StreamChunkWindow, PlaybackHandoffError> {
        match (&mut self.runtime, &mut previous.runtime) {
            (Runtime::Ordinary(next, _), Runtime::Ordinary(old, _)) => next
                .preview_stream_handoff_with_stored_foreign_continuation(
                    old,
                    maximum_frames,
                    playing,
                    visit,
                ),
            _ => Err(PlaybackHandoffError::RuntimeFenceChanged),
        }
    }

    /// Preview only: the publication owner must validate the actual live fence
    /// and protect these pages before committing the corresponding reset.
    pub fn preview_ordinary_fenced_restart(
        &mut self,
        previous: &mut StreamPlayback<'_>,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<StreamChunkWindow, PlaybackHandoffError> {
        self.preview_ordinary_fenced_restart_with_report(previous, maximum_frames, playing, visit)
            .map(|(window, _)| window)
    }
    /// Classify a fenced ordinary restart without committing its fence or pages.
    pub fn preview_ordinary_fenced_restart_with_report(
        &mut self,
        previous: &mut StreamPlayback<'_>,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<(StreamChunkWindow, crate::SessionHandoffReport), PlaybackHandoffError> {
        match (&mut self.runtime, &mut previous.runtime) {
            (Runtime::Ordinary(next, _), Runtime::Ordinary(old, _)) => next
                .preview_stream_handoff_with_report(
                    old,
                    maximum_frames,
                    playing,
                    visit,
                    true,
                    true,
                ),
            _ => Err(PlaybackHandoffError::RuntimeFenceChanged),
        }
    }
    /// Borrow live track input through the current streamed runtime.
    pub fn render_with_live_track_audio(
        &mut self,
        output: &mut [crate::Frame],
        live: crate::LiveTrackAudioInput<'_>,
        pages: Option<&mut dyn crate::MediaPages>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), Invalid> {
        match &mut self.runtime {
            Runtime::Constructor(runtime) => runtime
                .render_with_live_track_audio(output, live, pages, observer, project, foreign),
            Runtime::Ordinary(runtime, _) => runtime
                .render_with_live_track_audio(output, live, pages, observer, project, foreign),
        }
    }
    /// Borrow the existing admitted foreign endpoints through the same runtime
    /// facade. Neither this view nor page facts grant endpoint authority.
    pub fn render_with_foreign_processors(
        &mut self,
        output: &mut [crate::Frame],
        pages: Option<&mut dyn crate::MediaPages>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), Invalid> {
        self.render_with_foreign_processors_and_wave(
            output, pages, observer, project, foreign, None,
        )
    }
    /// Borrow admitted foreign endpoints while dispatching eligible independent
    /// native waves through `wave`.
    pub fn render_with_foreign_processors_and_wave(
        &mut self,
        output: &mut [crate::Frame],
        pages: Option<&mut dyn crate::MediaPages>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
        wave: Option<&mut dyn crate::wave_executor::WaveExecutor>,
    ) -> Result<(), Invalid> {
        match &mut self.runtime {
            Runtime::Constructor(runtime) => runtime.render_with_foreign_processors_and_wave(
                output, pages, observer, project, foreign, wave,
            ),
            Runtime::Ordinary(runtime, _) => runtime.render_with_foreign_processors_and_wave(
                output, pages, observer, project, foreign, wave,
            ),
        }
    }
    pub fn render_with_pages_and_signal_observers<P: crate::MediaPages + ?Sized>(
        &mut self,
        output: &mut [crate::Frame],
        pages: &mut P,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
    ) -> Result<(), Invalid> {
        self.render_with_pages_and_signal_observers_and_wave(output, pages, observer, project, None)
    }
    pub fn render_with_pages_and_signal_observers_and_wave<P: crate::MediaPages + ?Sized>(
        &mut self,
        output: &mut [crate::Frame],
        pages: &mut P,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        wave: Option<&mut dyn crate::wave_executor::WaveExecutor>,
    ) -> Result<(), Invalid> {
        match &mut self.runtime {
            Runtime::Constructor(r) => r.render_with_pages_and_signal_observers_and_wave(
                output, pages, observer, project, wave,
            ),
            Runtime::Ordinary(r, _) => r.render_with_pages_and_signal_observers_and_wave(
                output, pages, observer, project, wave,
            ),
        }
    }
}
