//! Bounded operations on the same closed constructor runtime. No Playback,
//! owning root handle or mutable DSP provider escapes through this facade.
use super::*;
mod stream_view;
pub use stream_view::StreamPlayback;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioCandidateRuntimeStatus {
    pub position: u64,
    pub performance_frame: u64,
    pub playing: bool,
    /// Session Arrangement loop pass and active region, if supported.
    pub arrangement_loop_state: Option<crate::session_playback::ArrangementLoopState>,
    pub metronome_enabled: bool,
    pub session_capability: crate::SessionCapabilityStatus,
    /// True only for a successfully admitted, installed private CURRENT runtime.
    pub sampler_console: bool,
    pub route_state_generation: u64,
    pub route_count: usize,
    /// Frames by which Main output trails `position`.
    pub main_output_latency_frames: u32,
    /// Content-clock loop law that wraps `position`.
    pub content_loop: Option<hex_project::LoopRegion>,
}
impl ClaimedAudioCandidateRuntime {
    fn current_playback(&self) -> Option<&Playback> {
        (self.inner.phase == ClaimedPhase::Current)
            .then_some(())
            .and_then(|()| self.inner.runtime.as_ref().map(|r| &r.playback))
    }
    fn current_playback_mut(&mut self) -> Option<&mut Playback> {
        (self.inner.phase == ClaimedPhase::Current)
            .then_some(())
            .and_then(|()| self.inner.runtime.as_mut().map(|r| &mut r.playback))
    }
    pub(super) fn current_runtime_mut(&mut self) -> Option<&mut RuntimeOwner> {
        if self.inner.phase != ClaimedPhase::Current {
            return None;
        }
        self.inner.runtime.as_deref_mut()
    }
    /// Read one arrangement beat only while this runtime is current. No
    /// reference to the clock or its prepared revision leaves the runtime.
    pub fn arrangement_beat_at(&self, frame: u64) -> Option<hex_project::BeatTime> {
        self.current_playback()?.arrangement_beat_at(frame)
    }
    pub fn status(&self) -> Option<AudioCandidateRuntimeStatus> {
        let playback = self.current_playback()?;
        Some(AudioCandidateRuntimeStatus {
            position: playback.position(),
            performance_frame: playback.performance_frame(),
            playing: playback.playing(),
            arrangement_loop_state: playback.arrangement_loop_state(),
            metronome_enabled: playback.metronome_enabled(),
            session_capability: playback.session_capability_status(),
            sampler_console: self
                .inner
                .runtime
                .as_ref()
                .is_some_and(|r| r.sampler_console_available()),
            route_state_generation: playback.session_route_state_generation(),
            route_count: playback.session_route_count(),
            main_output_latency_frames: playback.main_output_latency_frames(),
            content_loop: playback.automation_capture_loop(),
        })
    }
    /// Scalar effective clock metadata from the current admitted runtime only.
    pub fn session_clock_anchor(&self) -> Option<crate::SessionClockAnchor> {
        self.current_playback()?.session_clock_anchor()
    }
    pub fn scene_morph(&self) -> Option<(hex_project::SceneId, f32)> {
        self.current_playback()?.scene_morph()
    }
    pub fn recording_start(
        &self,
        start: impl Into<crate::session_playback::recording_clock::Start>,
        epoch: u64,
    ) -> Option<crate::session_playback::recording_clock::Boundary> {
        self.current_playback()?.recording_start(start, epoch)
    }
    /// Transfer only on the current render owner, with the same sampler
    /// admission as an individual Console stop.
    pub fn transfer_recording_routes(
        &mut self,
        tracks: &[u64],
        start: impl Into<crate::session_playback::recording_clock::Start>,
    ) -> Result<(), crate::PlaybackActionError> {
        let runtime = self
            .current_runtime_mut()
            .ok_or(crate::PlaybackActionError::SessionNotPrepared)?;
        if runtime.sampler_sources.is_some() && !runtime.sampler_console_available() {
            return Err(crate::PlaybackActionError::Session(
                crate::SessionPlaybackError::InvalidCommand,
            ));
        }
        runtime.playback.transfer_recording_routes(tracks, start)
    }
    pub fn launch_boundary(
        &self,
        grid: crate::LaunchQuantization,
    ) -> Option<(u64, hex_project::BeatTime)> {
        self.current_playback()?.launch_boundary(grid).ok()
    }
    pub fn session_route_status(&self, index: usize) -> Option<crate::SessionRouteStatus> {
        self.current_playback()?.session_route_status(index)
    }
    pub fn drain_applied_session_route_transitions(
        &mut self,
        visit: impl FnMut(crate::AppliedSessionRouteTransition),
    ) -> bool {
        self.current_runtime_mut().is_some_and(|runtime| {
            runtime
                .playback
                .drain_applied_session_route_transitions(visit)
        })
    }
    /// Read displaced VST3 bindings on the returned graph so control can
    /// release their gates before worker retirement.
    pub fn retired_foreign_instruments(
        &self,
    ) -> impl Iterator<Item = hex_lattice_contract::ForeignProcessorBinding> + '_ {
        self.inner
            .runtime
            .iter()
            .flat_map(|runtime| runtime.playback.retired_foreign_instruments())
    }
    /// Classify this insert under the same continuity law at preview and commit.
    pub fn require_continuous_device_insert(&mut self) -> bool {
        let Some(runtime) = self.device_insert_runtime() else {
            return false;
        };
        runtime.require_continuous_device_insert();
        true
    }
    /// Start the fade on this current graph after the host validates consent
    /// and protects the predecessor's pages and the projected successor.
    pub fn begin_device_insert_cut(&mut self) -> bool {
        self.device_insert_runtime()
            .is_some_and(Playback::begin_device_insert_cut)
    }
    /// Restore this graph after aborting a confirmed cut.
    pub fn release_device_insert_cut(&mut self) {
        if let Some(runtime) = self.device_insert_runtime() {
            runtime.release_device_insert_cut();
        }
    }
    pub fn device_insert_cut_pending(&self) -> bool {
        self.current_playback()
            .is_some_and(Playback::device_insert_cut_pending)
    }
    pub fn device_insert_held(&self) -> bool {
        self.current_playback()
            .is_some_and(Playback::device_insert_held)
    }
    pub fn device_insert_fade_frames(&self) -> Option<u32> {
        self.current_playback()
            .map(Playback::device_insert_fade_frames)
    }
    /// Mirror the installed main mix for downstream reference monitoring.
    pub fn main_mono(&self) -> bool {
        self.current_playback().is_some_and(Playback::main_mono)
    }

    /// Output bridge length for a priority Stop on the installed graph.
    pub fn priority_stop_fade_frames(&self) -> u32 {
        self.current_playback()
            .map_or(0, Playback::priority_stop_fade_frames)
    }
    pub fn transport_fade_frames(&self) -> Option<u32> {
        self.current_playback().map(Playback::transport_fade_frames)
    }
    pub fn begin_transport_fade_in(&mut self, frames: u32) {
        if let Some(playback) = self.current_playback_mut() {
            playback.begin_transport_fade_in(frames);
        }
    }
    fn device_insert_runtime(&mut self) -> Option<&mut Playback> {
        self.current_runtime_mut()
            .filter(|runtime| runtime.sampler_sources.is_none())
            .map(|runtime| &mut runtime.playback)
    }

    /// Classify one fitting stage removal on these claimed graph owners.
    /// Publication must validate the receipt and prove both render windows
    /// before it advances the running stage.
    pub fn plan_native_removal_from(
        &mut self,
        previous: &mut Self,
    ) -> Result<bool, crate::PlaybackHandoffError> {
        if self.identity() == previous.identity() {
            return Err(crate::PlaybackHandoffError::RuntimeFenceChanged);
        }
        let Some(next) = self.device_insert_runtime() else {
            return Ok(false);
        };
        let Some(old) = previous.device_insert_runtime() else {
            return Ok(false);
        };
        if (0..old.session_route_count()).any(|index| {
            old.session_route_status(index)
                .is_some_and(|route| route.pending.is_some())
        }) {
            return Ok(false);
        }
        next.plan_native_removal_from(old)
    }

    /// Advance this exact stage only after page and publication preflight.
    pub fn advance_native_removal_from(
        &mut self,
        previous: &mut Self,
    ) -> Result<crate::session_playback::NativeRemovalProgress, crate::PlaybackHandoffError> {
        let (Some(next), Some(old)) = (
            self.device_insert_runtime(),
            previous.device_insert_runtime(),
        ) else {
            return Err(crate::PlaybackHandoffError::RuntimeFenceChanged);
        };
        next.advance_planned_native_removal_from(old)
    }

    /// Plan and advance a short pre-commit fade-out for tracks transitioning
    /// from unmuted to muted during live playback.
    pub fn advance_mute_fade_from(
        &mut self,
        previous: &mut Self,
    ) -> Result<crate::session_playback::NativeRemovalProgress, crate::PlaybackHandoffError> {
        if self.identity() == previous.identity() {
            return Err(crate::PlaybackHandoffError::RuntimeFenceChanged);
        }
        let (Some(next), Some(old)) = (
            self.device_insert_runtime(),
            previous.device_insert_runtime(),
        ) else {
            return Ok(crate::session_playback::NativeRemovalProgress::NotApplicable);
        };
        next.advance_mute_fade_from(old)
    }

    /// A returned candidate with an armed removal must restore its predecessor.
    pub fn native_removal_pending(&self) -> bool {
        self.current_playback()
            .is_some_and(Playback::native_removal_pending)
    }

    pub fn native_removal_started(&self) -> bool {
        self.current_playback()
            .is_some_and(Playback::native_removal_started)
    }

    /// Return a refused candidate to control after restoring its donor.
    pub fn cancel_native_removal_from(&mut self, previous: &mut Self) {
        if let (Some(next), Some(old)) = (
            self.device_insert_runtime(),
            previous.device_insert_runtime(),
        ) {
            next.cancel_native_removal_from(old);
        }
    }

    pub fn render_with_post_node_observer(
        &mut self,
        output: &mut [crate::Frame],
        observer: Option<&mut crate::PostNodeObserver<'_>>,
    ) -> Result<(), crate::Invalid> {
        if let Some(observer) = observer {
            let mut adapter = crate::PostNodeSignalAdapter(observer);
            self.render_with_node_signal_observer(output, Some(&mut adapter))
        } else {
            self.render_with_node_signal_observer(output, None)
        }
    }
    pub fn render_with_node_signal_observer(
        &mut self,
        output: &mut [crate::Frame],
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
    ) -> Result<(), crate::Invalid> {
        self.render_with_signal_observers(output, observer, None)
    }
    pub fn render_with_signal_observers(
        &mut self,
        output: &mut [crate::Frame],
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
    ) -> Result<(), crate::Invalid> {
        self.render_with_signal_observers_and_wave(output, observer, project, None)
    }
    /// Rejoin only the current graph that dispatched the failed wave.
    pub fn restore_late_wave_task(
        &mut self,
        task: &mut crate::wave_executor::WaveTaskSlot,
    ) -> bool {
        self.current_playback_mut()
            .is_some_and(|playback| playback.restore_late_wave_task(task))
    }

    pub fn render_with_signal_observers_and_wave(
        &mut self,
        output: &mut [crate::Frame],
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        wave: Option<&mut dyn crate::wave_executor::WaveExecutor>,
    ) -> Result<(), crate::Invalid> {
        self.current_runtime_mut()
            .ok_or(crate::Invalid("candidate runtime is not current"))?
            .render_with_signal_observers_and_wave(output, observer, project, wave)
    }
    /// Render live input through the current closed runtime and retained resources.
    pub fn render_with_live_track_audio(
        &mut self,
        output: &mut [crate::Frame],
        live: crate::LiveTrackAudioInput<'_>,
        pages: Option<&mut dyn crate::MediaPages>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), crate::Invalid> {
        let Some(runtime) = self.current_runtime_mut() else {
            foreign.reject_callback();
            output.fill([0.0; 2]);
            return Err(crate::Invalid("candidate runtime is not current"));
        };
        runtime.render_with_live_track_audio(output, live, pages, observer, project, foreign)
    }
    /// Stage native effects through the original closed runtime and sampler
    /// sources. Success is not output acceptance; the audio owner alone accepts
    /// the complete converted physical callback. No finite renderer fallback.
    pub fn render_with_foreign_processors(
        &mut self,
        output: &mut [crate::Frame],
        pages: Option<&mut dyn crate::MediaPages>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), crate::Invalid> {
        self.render_with_foreign_processors_and_wave(
            output, pages, observer, project, foreign, None,
        )
    }
    pub fn render_with_foreign_processors_and_wave(
        &mut self,
        output: &mut [crate::Frame],
        pages: Option<&mut dyn crate::MediaPages>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
        wave: Option<&mut dyn crate::wave_executor::WaveExecutor>,
    ) -> Result<(), crate::Invalid> {
        let Some(runtime) = self.current_runtime_mut() else {
            foreign.reject_callback();
            output.fill([0.0; 2]);
            return Err(crate::Invalid("candidate runtime is not current"));
        };
        runtime.render_with_foreign_processors_and_wave(
            output, pages, observer, project, foreign, wave,
        )
    }
    pub fn track_capture_arrival_frames(&self, track: u64) -> Option<u32> {
        self.current_playback()?.track_capture_arrival_frames(track)
    }
    pub fn capture_to_pre_main_frames(&self, track: u64) -> u32 {
        self.current_playback()
            .map_or(0, |p| p.capture_to_pre_main_frames(track))
    }
    pub fn project_output_supported(&self, tracks: &[u64]) -> bool {
        self.current_playback()
            .is_some_and(|p| p.project_output_supported(tracks))
    }
    pub fn project_sample_sources_supported(
        &self,
        tracks: &[u64],
        returns: &[crate::ReturnId],
    ) -> bool {
        self.current_playback()
            .is_some_and(|p| p.project_sample_sources_supported(tracks, returns))
    }
    pub fn render_with_pages_and_post_node_observer<P: crate::MediaPages + ?Sized>(
        &mut self,
        output: &mut [crate::Frame],
        pages: &mut P,
        observer: Option<&mut crate::PostNodeObserver<'_>>,
    ) -> Result<(), crate::Invalid> {
        if let Some(observer) = observer {
            let mut adapter = crate::PostNodeSignalAdapter(observer);
            self.render_with_pages_and_node_signal_observer(output, pages, Some(&mut adapter))
        } else {
            self.render_with_pages_and_node_signal_observer(output, pages, None)
        }
    }
    pub fn render_with_pages_and_node_signal_observer<P: crate::MediaPages + ?Sized>(
        &mut self,
        output: &mut [crate::Frame],
        pages: &mut P,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
    ) -> Result<(), crate::Invalid> {
        self.render_with_pages_and_signal_observers(output, pages, observer, None)
    }
    pub fn render_with_pages_and_signal_observers<P: crate::MediaPages + ?Sized>(
        &mut self,
        output: &mut [crate::Frame],
        pages: &mut P,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
    ) -> Result<(), crate::Invalid> {
        self.render_with_pages_and_signal_observers_and_wave(output, pages, observer, project, None)
    }
    pub fn render_with_pages_and_signal_observers_and_wave<P: crate::MediaPages + ?Sized>(
        &mut self,
        output: &mut [crate::Frame],
        pages: &mut P,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        wave: Option<&mut dyn crate::wave_executor::WaveExecutor>,
    ) -> Result<(), crate::Invalid> {
        self.current_runtime_mut()
            .ok_or(crate::Invalid("candidate runtime is not current"))?
            .render_with_pages_and_signal_observers_and_wave(output, pages, observer, project, wave)
    }
    /// Match cancellation against the same prepared action/runtime's route targets.
    pub fn stream_action_targets_track(
        &mut self,
        prepared: &crate::PreparedStreamAction,
        track: Option<hex_project::TrackId>,
    ) -> Result<bool, crate::PlaybackActionError> {
        if !prepared.matches_owner(self.identity(), self.source_context()) {
            return Err(crate::PlaybackActionError::Session(
                crate::SessionPlaybackError::InvalidCommand,
            ));
        }
        self.current_playback_mut()
            .ok_or(crate::PlaybackActionError::SessionNotPrepared)?
            .stream_action_targets_track(prepared, track)
    }
    /// Prepare a correlated action without committing any runtime state.
    /// Page/custody and native command/device checks remain with the host.
    pub fn prepare_stream_action(
        &mut self,
        action: crate::PlaybackAction,
    ) -> Result<crate::PreparedStreamAction, crate::PlaybackActionError> {
        if self
            .inner
            .runtime
            .as_ref()
            .is_some_and(|r| r.sampler_sources.is_some())
        {
            return Err(crate::PlaybackActionError::Session(
                crate::SessionPlaybackError::InvalidCommand,
            ));
        }
        let identity = self.identity();
        let context = self.source_context();
        let mut prepared = self
            .current_playback_mut()
            .ok_or(crate::PlaybackActionError::SessionNotPrepared)?
            .prepare_stream_action(action)?;
        prepared.bind_owner(identity, context);
        Ok(prepared)
    }
    pub fn visit_prepared_stream_action(
        &mut self,
        prepared: &crate::PreparedStreamAction,
        maximum_frames: usize,
        visit: &mut impl FnMut(crate::StreamResourceExtent) -> Result<(), crate::Invalid>,
    ) -> Result<crate::StreamChunkWindow, crate::Invalid> {
        if !prepared.matches_owner(self.identity(), self.source_context()) {
            return Err(crate::Invalid("stream action owner differs"));
        }
        self.current_playback_mut()
            .ok_or(crate::Invalid("stream current owner missing"))?
            .visit_prepared_stream_action(prepared, maximum_frames, visit)
    }
    pub fn visit_pending_stream_chunk(
        &mut self,
        due: u64,
        maximum_frames: usize,
        visit: &mut impl FnMut(crate::StreamResourceExtent) -> Result<(), crate::Invalid>,
    ) -> Result<crate::StreamChunkWindow, crate::Invalid> {
        self.current_playback_mut()
            .ok_or(crate::Invalid("stream current owner missing"))?
            .visit_pending_stream_chunk(due, maximum_frames, visit)
    }
    /// Recheck the exact original owner/clocks/routes, then run existing typed
    /// semantics once. The move-only plan is consumed even on stale refusal.
    pub fn commit_stream_action(
        &mut self,
        prepared: crate::PreparedStreamAction,
    ) -> Result<(), crate::PlaybackActionError> {
        if !prepared.matches_owner(self.identity(), self.source_context()) {
            return Err(crate::PlaybackActionError::Session(
                crate::SessionPlaybackError::InvalidCommand,
            ));
        }
        self.current_playback_mut()
            .ok_or(crate::PlaybackActionError::SessionNotPrepared)?
            .commit_stream_action(prepared)
    }
    /// Apply monitor choices only to the currently installed graph.
    pub fn set_metronome_settings(&mut self, settings: crate::playback::MetronomeSettings) {
        if let Some(playback) = self.current_playback_mut() {
            playback.set_metronome_settings(settings);
        }
    }
    pub fn begin_monitor_click(&mut self, frames: usize) -> bool {
        self.current_playback_mut()
            .is_some_and(|p| p.begin_monitor_click(frames))
    }
    pub fn finish_monitor_click(&mut self, output: &mut [f32]) {
        if let Some(playback) = self.current_playback_mut() {
            playback.finish_monitor_click(output);
        }
    }
    pub fn set_device_metering(&mut self, enabled: bool) -> bool {
        let Some(playback) = self.current_playback_mut() else {
            return false;
        };
        playback.set_device_metering(enabled);
        true
    }
    pub fn arrangement_loop_pass(&self) -> u64 {
        self.current_playback()
            .map_or(0, |playback| playback.arrangement_loop_pass())
    }
    pub fn midi_capture_clock(
        &self,
        route: crate::midi_capture::MidiCaptureRoute,
    ) -> crate::midi_capture::MidiCaptureClock {
        self.current_playback().map_or(
            crate::midi_capture::MidiCaptureClock {
                content_frame: 0,
                performance_frame: 0,
                loop_pass: 0,
            },
            |playback| playback.midi_capture_clock(route),
        )
    }
    pub fn arm_midi_capture(
        &mut self,
        binding: crate::midi_capture::MidiCaptureBinding,
        clock: &crate::live_keyboard_runtime::KeyboardActivationClock,
    ) -> Result<crate::midi_capture::MidiCaptureClock, crate::Invalid> {
        self.current_playback_mut()
            .ok_or(crate::Invalid("candidate runtime is not current"))?
            .arm_midi_capture(binding, clock)
    }
    /// Join the following renders into one delivered capture quantum.
    pub fn begin_midi_capture_quantum(&mut self) {
        if let Some(playback) = self.current_playback_mut() {
            playback.begin_midi_capture_quantum();
        }
    }
    pub fn midi_capture_finish_fault(
        &self,
        take_id: u64,
    ) -> Option<crate::midi_capture::MidiCaptureFault> {
        self.current_playback()?.midi_capture_finish_fault(take_id)
    }
    /// Whether this graph holds the running take `take_id`.
    pub fn midi_capture_carries(&self, take_id: u64) -> bool {
        self.current_playback()
            .is_some_and(|playback| playback.midi_capture_carries(take_id))
    }
    pub fn midi_capture_fault(
        &self,
        take_id: u64,
    ) -> Option<crate::midi_capture::MidiCaptureFault> {
        self.current_playback()?.midi_capture_fault(take_id)
    }
    pub fn finish_midi_capture(
        &mut self,
        take_id: u64,
    ) -> Result<crate::midi_capture::MidiCaptureClock, crate::Invalid> {
        self.current_playback_mut()
            .ok_or(crate::Invalid("candidate runtime is not current"))?
            .finish_midi_capture(take_id)
    }
    pub fn midi_capture_render(
        &self,
        take_id: u64,
    ) -> Result<Option<crate::midi_capture::MidiCaptureRender<'_>>, crate::Invalid> {
        self.current_playback()
            .ok_or(crate::Invalid("candidate runtime is not current"))?
            .midi_capture_render(take_id)
    }
    pub fn native_parameter_input_target(&self) -> Option<crate::NativeParameterInputTarget> {
        self.current_playback()?.native_parameter_input_target()
    }
    pub fn supports_native_parameter_input(
        &self,
        target: crate::NativeParameterInputTarget,
    ) -> bool {
        self.current_playback()
            .is_some_and(|p| p.supports_native_parameter_input(target))
    }
    pub fn set_native_parameter_input(
        &mut self,
        operation: hex_lattice::NativeTransientOperation,
    ) -> Result<(), crate::Invalid> {
        self.current_playback_mut()
            .ok_or(crate::Invalid("candidate runtime is not current"))?
            .set_native_parameter_input(operation)
    }
    pub fn set_native_parameter_input_for_target(
        &mut self,
        target: crate::NativeParameterInputTarget,
        operation: hex_lattice::NativeTransientOperation,
    ) -> Result<(), crate::Invalid> {
        self.current_playback_mut()
            .ok_or(crate::Invalid("candidate runtime is not current"))?
            .set_native_parameter_input_for_target(target, operation)
    }
    pub fn invalidate_native_parameter_input(&mut self) {
        if let Some(playback) = self.current_playback_mut() {
            playback.invalidate_native_parameter_input();
        }
    }
    pub fn finish_native_parameter_input(&mut self) {
        if let Some(playback) = self.current_playback_mut() {
            playback.finish_native_parameter_input();
        }
    }
    pub fn supports_live_parameter_preview(
        &self,
        batch: hex_lattice::NativeTransientBatch,
    ) -> bool {
        self.current_playback()
            .is_some_and(|playback| playback.supports_live_parameter_preview(batch))
    }

    pub fn set_curve_preview(&mut self, patch: crate::CurvePreview) -> Result<(), crate::Invalid> {
        self.current_playback_mut()
            .ok_or(crate::Invalid(
                "curve preview requires current session playback",
            ))?
            .set_curve_preview(patch)
    }

    pub fn set_track_gain_preview(
        &mut self,
        preview: crate::TrackGainPreview,
    ) -> Result<(), crate::Invalid> {
        self.current_playback_mut()
            .ok_or(crate::Invalid(
                "track gain preview requires current session playback",
            ))?
            .set_track_gain_preview(preview)
    }

    pub fn set_live_parameter_preview(
        &mut self,
        batch: hex_lattice::NativeTransientBatch,
    ) -> Result<(), crate::Invalid> {
        self.current_playback_mut()
            .ok_or(crate::Invalid("candidate runtime is not current"))?
            .set_live_parameter_preview(batch)
    }
    pub fn release_live_parameter_preview(&mut self) {
        if let Some(runtime) = self.current_playback_mut() {
            runtime.release_live_parameter_preview();
        }
    }
    pub fn clear_live_parameter_preview(&mut self) {
        if let Some(playback) = self.current_playback_mut() {
            playback.clear_live_parameter_preview();
        }
    }
    pub fn live_parameter_preview(&self) -> Option<hex_lattice::NativeTransientBatch> {
        self.current_playback()?.live_parameter_preview()
    }
    pub fn take_native_parameter_application(
        &mut self,
    ) -> Option<crate::NativeParameterApplication> {
        self.current_playback_mut()?
            .take_native_parameter_application()
    }
    pub fn gain_recording_ready(&self, track: u64) -> bool {
        self.current_playback()
            .is_some_and(|p| p.gain_recording_ready(track))
    }
    pub fn gain_recording_track(&self) -> Option<u64> {
        self.current_playback()?
            .prepared_revision()?
            .gain_recording_track()
            .map(|t| t.value())
    }
    pub fn set_gain_recording_override(
        &mut self,
        track: u64,
        gain: f32,
    ) -> Result<(), crate::Invalid> {
        self.current_playback_mut()
            .ok_or(crate::Invalid("candidate runtime is not current"))?
            .set_gain_recording_override(track, gain)
    }
    pub fn clear_gain_recording_override(&mut self) -> bool {
        let Some(playback) = self.current_playback_mut() else {
            return false;
        };
        playback.clear_gain_recording_override();
        true
    }
    pub fn release_gain_recording_override(&mut self) -> bool {
        let Some(playback) = self.current_playback_mut() else {
            return false;
        };
        playback.release_gain_recording_override();
        true
    }
    pub fn gain_recording_clock(&self, track: u64) -> Option<(u64, u64, u64)> {
        self.current_playback()?.gain_recording_clock(track)
    }
    pub fn mixer_recording_ready(&self, track: u64, control: crate::MixerRecordingControl) -> bool {
        self.current_playback()
            .is_some_and(|p| p.mixer_recording_ready(track, control))
    }
    pub fn mixer_recording_clock(
        &self,
        track: u64,
        control: crate::MixerRecordingControl,
    ) -> Option<(u64, u64, u64)> {
        self.current_playback()?
            .mixer_recording_clock(track, control)
    }
    pub fn set_mixer_recording_override(
        &mut self,
        track: u64,
        control: crate::MixerRecordingControl,
        value: f32,
    ) -> Result<(), crate::Invalid> {
        self.current_playback_mut()
            .ok_or(crate::Invalid("candidate runtime is not current"))?
            .set_mixer_recording_override(track, control, value)
    }
    pub fn set_mixer_recording_override_with_release(
        &mut self,
        track: u64,
        control: crate::MixerRecordingControl,
        value: f32,
        release: crate::LiveOverrideRelease,
    ) -> Result<(), crate::Invalid> {
        self.current_playback_mut()
            .ok_or(crate::Invalid("candidate runtime is not current"))?
            .set_mixer_recording_override_with_release(track, control, value, release)
    }
    pub fn clear_mixer_recording_override(&mut self) -> bool {
        let Some(playback) = self.current_playback_mut() else {
            return false;
        };
        playback.clear_mixer_recording_override();
        true
    }
    pub fn release_mixer_recording_override(&mut self) -> bool {
        let Some(playback) = self.current_playback_mut() else {
            return false;
        };
        playback.release_mixer_recording_override();
        true
    }
    pub fn release_mixer_recording_override_target(
        &mut self,
        track: u64,
        control: crate::MixerRecordingControl,
    ) -> bool {
        let Some(playback) = self.current_playback_mut() else {
            return false;
        };
        playback.release_mixer_recording_override_target(track, control);
        true
    }
    pub fn flush_mixer_recording_override_target(
        &mut self,
        track: u64,
        control: crate::MixerRecordingControl,
    ) -> bool {
        let Some(playback) = self.current_playback_mut() else {
            return false;
        };
        playback.flush_mixer_recording_override_target(track, control);
        true
    }
    pub fn flush_mixer_recording_overrides_for_track(&mut self, track: u64) -> bool {
        let Some(playback) = self.current_playback_mut() else {
            return false;
        };
        playback.flush_mixer_recording_overrides_for_track(track);
        true
    }
    pub fn flush_all_mixer_recording_overrides(&mut self) -> bool {
        let Some(playback) = self.current_playback_mut() else {
            return false;
        };
        playback.flush_all_mixer_recording_overrides();
        true
    }
    pub fn set_native_parameter_override(
        &mut self,
        target: crate::NativeParameterInputTarget,
        operation: hex_lattice::NativeTransientOperation,
        release: crate::LiveOverrideRelease,
    ) -> Result<(), crate::Invalid> {
        self.current_playback_mut()
            .ok_or(crate::Invalid("candidate runtime is not current"))?
            .set_native_parameter_override(target, operation, release)
    }
    pub fn release_native_parameter_override(
        &mut self,
        target: crate::NativeParameterInputTarget,
    ) -> bool {
        let Some(playback) = self.current_playback_mut() else {
            return false;
        };
        playback.release_native_parameter_override(target);
        true
    }
    pub fn flush_native_parameter_override(
        &mut self,
        target: crate::NativeParameterInputTarget,
    ) -> bool {
        let Some(playback) = self.current_playback_mut() else {
            return false;
        };
        playback.flush_native_parameter_override(target);
        true
    }
    pub fn flush_native_parameter_overrides_for_owner(
        &mut self,
        owner: hex_lattice::ProcessorChainOwner,
    ) -> bool {
        let Some(playback) = self.current_playback_mut() else {
            return false;
        };
        playback.flush_native_parameter_overrides_for_owner(owner);
        true
    }
    pub fn flush_all_native_parameter_overrides(&mut self) -> bool {
        let Some(playback) = self.current_playback_mut() else {
            return false;
        };
        playback.flush_all_native_parameter_overrides();
        true
    }
    pub fn select_processor_audition(
        &mut self,
        identity: crate::PostNodeIdentity,
        selection: Option<crate::ProcessorAuditionSelection>,
    ) -> bool {
        self.current_playback_mut()
            .is_some_and(|p| p.select_processor_audition(identity, selection))
    }
    pub fn transfer_processor_audition_from_release_tail(
        &mut self,
        identity: crate::PostNodeIdentity,
        selection: crate::ProcessorAuditionSelection,
    ) -> bool {
        self.current_playback_mut()
            .is_some_and(|p| p.transfer_processor_audition_from_release_tail(identity, selection))
    }
    pub fn processor_audition_is_active(
        &mut self,
        identity: crate::PostNodeIdentity,
        selection: crate::ProcessorAuditionSelection,
    ) -> bool {
        self.current_playback_mut()
            .is_some_and(|p| p.processor_audition_is_active(identity, selection))
    }
    pub fn cancel_processor_audition(&mut self, identity: crate::PostNodeIdentity) -> bool {
        self.current_playback_mut()
            .is_some_and(|p| p.cancel_processor_audition(identity))
    }
    pub fn cancel_all_processor_auditions(&mut self) -> bool {
        let Some(playback) = self.current_playback_mut() else {
            return false;
        };
        playback.cancel_all_processor_auditions();
        true
    }
    pub fn cancel_retired_processor_auditions(&mut self) -> bool {
        let Some(playback) = self.current_playback_mut() else {
            return false;
        };
        playback.cancel_retired_processor_auditions();
        true
    }
    /// Caller already validated the same actual source/context/fence. Only the
    /// monitoring scalar transfers; this cannot mint graph-origin credit.
    pub fn inherit_metronome_for_fresh_seek(&mut self, previous: &Self) -> bool {
        let (Some(playback), Some(previous)) =
            (self.current_playback_mut(), previous.current_playback())
        else {
            return false;
        };
        playback.inherit_metronome_for_fresh_seek(previous);
        true
    }
}
