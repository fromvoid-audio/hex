//! Private borrowed operations on the one active musical owner. This cannot
//! adopt, clone, extract or expose a Playback from a constructor runtime.
use super::*;
use hex_engine::{AudioCandidateRuntimeStatus, ClaimedAudioCandidateRuntime};
#[derive(Clone, Copy)]
pub(super) enum RuntimeRef<'a> {
    Ordinary(&'a Playback),
    Eligible(&'a ClaimedAudioCandidateRuntime),
}
pub(super) enum RuntimeMut<'a> {
    Ordinary(&'a mut Playback),
    Eligible(&'a mut ClaimedAudioCandidateRuntime),
}
pub(super) struct ActiveRef<'a> {
    pub(super) revision: u64,
    pub(super) control_context_generation: u64,
    pub(super) playback: RuntimeRef<'a>,
}
pub(super) struct ActiveMut<'a> {
    pub(super) revision: u64,
    pub(super) control_context_generation: u64,
    pub(super) playback: RuntimeMut<'a>,
}
impl ActivePublication {
    pub(super) fn permits_paused_monitor(&self) -> bool {
        match self {
            Self::Ordinary(active) => active
                .streams
                .as_ref()
                .is_none_or(|streams| streams.permits_paused_monitor()),
            Self::Eligible(active) => active.permits_paused_monitor(),
        }
    }
    pub(super) fn current(&self) -> Option<ActiveRef<'_>> {
        match self {
            Self::Ordinary(active) => Some(ActiveRef {
                revision: active.revision,
                control_context_generation: active.control_context_generation,
                playback: RuntimeRef::Ordinary(&active.playback),
            }),
            Self::Eligible(active) => {
                let runtime = active.runtime()?;
                runtime.status()?;
                Some(ActiveRef {
                    revision: active.revision(),
                    control_context_generation: active.context_generation(),
                    playback: RuntimeRef::Eligible(runtime),
                })
            }
        }
    }
    pub(super) fn current_mut(&mut self) -> Option<ActiveMut<'_>> {
        match self {
            Self::Ordinary(active) => Some(ActiveMut {
                revision: active.revision,
                control_context_generation: active.control_context_generation,
                playback: RuntimeMut::Ordinary(&mut active.playback),
            }),
            Self::Eligible(active) => {
                let revision = active.revision();
                let context = active.context_generation();
                let runtime = active.runtime_mut()?;
                runtime.status()?;
                Some(ActiveMut {
                    revision,
                    control_context_generation: context,
                    playback: RuntimeMut::Eligible(runtime),
                })
            }
        }
    }
}
impl RuntimeRef<'_> {
    pub(super) fn main_mono(&self) -> bool {
        match self {
            Self::Ordinary(p) => p.main_mono(),
            Self::Eligible(p) => p.main_mono(),
        }
    }

    pub(super) fn priority_stop_fade_frames(&self) -> u32 {
        match self {
            Self::Ordinary(p) => p.priority_stop_fade_frames(),
            Self::Eligible(p) => p.priority_stop_fade_frames(),
        }
    }

    pub(super) fn project_sample_sources_supported(
        &self,
        layout: &crate::sample_recording::Layout,
    ) -> bool {
        match self {
            Self::Ordinary(p) => {
                p.project_sample_sources_supported(&layout.tracks, &layout.returns)
            }
            Self::Eligible(p) => {
                p.project_sample_sources_supported(&layout.tracks, &layout.returns)
            }
        }
    }

    pub(super) fn track_capture_arrival_frames(&self, track: u64) -> Option<u32> {
        match self {
            Self::Ordinary(p) => p.track_capture_arrival_frames(track),
            Self::Eligible(p) => p.track_capture_arrival_frames(track),
        }
    }
    pub(super) fn capture_to_pre_main_frames(&self, track: u64) -> u32 {
        match self {
            Self::Ordinary(p) => p.capture_to_pre_main_frames(track),
            Self::Eligible(p) => p.capture_to_pre_main_frames(track),
        }
    }
    pub(super) fn project_output_supported(&self, tracks: &[u64]) -> bool {
        match self {
            Self::Ordinary(p) => p.project_output_supported(tracks),
            Self::Eligible(p) => p.project_output_supported(tracks),
        }
    }
    pub(super) fn render_with_paused_track_monitor_and_tap(
        &self,
        monitor: &mut hex_engine::PausedTrackMonitor,
        input: &[Frame],
        output: &mut [Frame],
        project: Option<&mut hex_engine::ProjectOutputTap<'_, '_>>,
    ) -> Result<(), Invalid> {
        match self {
            Self::Ordinary(p) => {
                p.render_with_paused_track_monitor_and_tap(monitor, input, output, project)
            }
            Self::Eligible(p) => {
                p.render_with_paused_track_monitor_and_tap(monitor, input, output, project)
            }
        }
    }
    pub(super) fn drain_paused_track_monitor_and_tap(
        &self,
        monitor: &mut hex_engine::PausedTrackMonitor,
        output: &mut [Frame],
        project: Option<&mut hex_engine::ProjectOutputTap<'_, '_>>,
    ) -> Result<bool, Invalid> {
        match self {
            Self::Ordinary(p) => p.drain_paused_track_monitor_and_tap(monitor, output, project),
            Self::Eligible(p) => p.drain_paused_track_monitor_and_tap(monitor, output, project),
        }
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn render_paused_track_monitor_with_foreign_and_tap(
        &self,
        monitor: &mut hex_engine::PausedTrackMonitor,
        input: &[Frame],
        output: &mut [Frame],
        project: Option<&mut hex_engine::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), Invalid> {
        match self {
            Self::Ordinary(p) => p.render_paused_track_monitor_with_foreign_and_tap(
                monitor, input, output, project, foreign,
            ),
            Self::Eligible(p) => p.render_paused_track_monitor_with_foreign_and_tap(
                monitor, input, output, project, foreign,
            ),
        }
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn drain_paused_track_monitor_with_foreign_and_tap(
        &self,
        monitor: &mut hex_engine::PausedTrackMonitor,
        output: &mut [Frame],
        project: Option<&mut hex_engine::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<bool, Invalid> {
        match self {
            Self::Ordinary(p) => {
                p.drain_paused_track_monitor_with_foreign_and_tap(monitor, output, project, foreign)
            }
            Self::Eligible(p) => {
                p.drain_paused_track_monitor_with_foreign_and_tap(monitor, output, project, foreign)
            }
        }
    }
    fn status(&self) -> Option<AudioCandidateRuntimeStatus> {
        match self {
            Self::Eligible(runtime) => runtime.status(),
            Self::Ordinary(p) => Some(AudioCandidateRuntimeStatus {
                position: p.position(),
                performance_frame: p.performance_frame(),
                playing: p.playing(),
                arrangement_loop_state: p.arrangement_loop_state(),
                metronome_enabled: p.metronome_enabled(),
                session_capability: p.session_capability_status(),
                sampler_console: false,
                route_state_generation: p.session_route_state_generation(),
                route_count: p.session_route_count(),
                main_output_latency_frames: p.main_output_latency_frames(),
                content_loop: p.automation_capture_loop(),
            }),
        }
    }
    pub(super) fn transport(
        &self,
    ) -> Option<(
        u64,
        u64,
        bool,
        Option<hex_engine::session_playback::ArrangementLoopState>,
    )> {
        match self {
            Self::Ordinary(playback) => Some((
                playback.position(),
                playback.performance_frame(),
                playback.playing(),
                playback.arrangement_loop_state(),
            )),
            Self::Eligible(runtime) => runtime.status().map(|status| {
                (
                    status.position,
                    status.performance_frame,
                    status.playing,
                    status.arrangement_loop_state,
                )
            }),
        }
    }
    pub(super) fn sample_rate(&self) -> u32 {
        match self {
            Self::Ordinary(p) => p.sample_rate(),
            Self::Eligible(p) => p.sample_rate().unwrap_or(0),
        }
    }
    pub(super) fn main_output_latency_frames(&self) -> Option<u32> {
        self.status()
            .map(|status| status.main_output_latency_frames)
    }
    pub(super) fn position(&self) -> u64 {
        self.status().map_or(0, |s| s.position)
    }
    pub(super) fn performance_frame(&self) -> u64 {
        self.status().map_or(0, |s| s.performance_frame)
    }
    pub(super) fn playing(&self) -> bool {
        self.status().is_some_and(|s| s.playing)
    }
    /// The current graph has finished its de-click and holds the musical cut.
    pub(super) fn device_insert_held(&self) -> bool {
        match self {
            Self::Ordinary(playback) => playback.device_insert_held(),
            Self::Eligible(runtime) => runtime.device_insert_held(),
        }
    }
    /// The console scene that is morphing and how far it is. An eligible
    /// runtime admits no scene recall.
    pub(super) fn scene_morph(&self) -> Option<(u64, f32)> {
        match self {
            Self::Ordinary(playback) => playback
                .scene_morph()
                .map(|(scene, progress)| (scene.value(), progress)),
            Self::Eligible(_) => None,
        }
    }
    pub(super) fn metronome_enabled(&self) -> bool {
        self.status().is_some_and(|s| s.metronome_enabled)
    }
    pub(super) fn arrangement_beat_q32_at(self, frame: u64) -> Option<u64> {
        match self {
            Self::Ordinary(p) => p.arrangement_beat_at(frame).map(|beat| beat.raw()),
            Self::Eligible(p) => p.arrangement_beat_at(frame).map(|beat| beat.raw()),
        }
    }

    /// Audible-playhead facts: Main output latency and the enabled content
    /// loop as half-open `(start, end)` frames.
    pub(super) fn audible_timing(&self) -> (u32, Option<(u64, u64)>) {
        self.status().map_or((0, None), |s| {
            (
                s.main_output_latency_frames,
                s.content_loop
                    .filter(|region| region.enabled())
                    .map(|region| (region.start(), region.end())),
            )
        })
    }
    pub(super) fn session_capability_status(&self) -> SessionCapabilityStatus {
        self.status()
            .map_or(SessionCapabilityStatus::RuntimeUnavailable, |s| {
                s.session_capability
            })
    }
    pub(super) fn sampler_console_available(&self) -> bool {
        self.status().is_some_and(|s| s.sampler_console)
    }
    pub(super) fn session_route_state_generation(&self) -> u64 {
        self.status().map_or(0, |s| s.route_state_generation)
    }
    pub(super) fn session_route_count(&self) -> usize {
        self.status().map_or(0, |s| s.route_count)
    }
    pub(super) fn session_clock_anchor(&self) -> Option<hex_engine::SessionClockAnchor> {
        match self {
            Self::Ordinary(p) => p.session_clock_anchor(),
            Self::Eligible(p) => p.session_clock_anchor(),
        }
    }
    pub(super) fn recording_start(
        &self,
        start: hex_engine::session_playback::recording_clock::Start,
        epoch: u64,
    ) -> Option<hex_engine::session_playback::recording_clock::Boundary> {
        match self {
            Self::Ordinary(p) => p.recording_start(start, epoch),
            Self::Eligible(p) => p.recording_start(start, epoch),
        }
    }
    pub(super) fn launch_boundary(
        &self,
        grid: hex_engine::LaunchQuantization,
    ) -> Option<(u64, u64)> {
        let (frame, beat) = match self {
            Self::Ordinary(p) => p.launch_boundary(grid).ok(),
            Self::Eligible(p) => p.launch_boundary(grid),
        }?;
        Some((frame, beat.raw()))
    }
    pub(super) fn session_route_status(
        &self,
        index: usize,
    ) -> Option<hex_engine::SessionRouteStatus> {
        match self {
            Self::Ordinary(p) => p.session_route_status(index),
            Self::Eligible(p) => p.session_route_status(index),
        }
    }
    pub(super) fn midi_capture_render(
        &self,
        take_id: u64,
    ) -> Result<Option<hex_engine::midi_capture::MidiCaptureRender<'_>>, Invalid> {
        match self {
            Self::Ordinary(p) => p.midi_capture_render(take_id),
            Self::Eligible(p) => p.midi_capture_render(take_id),
        }
    }
    pub(super) fn midi_capture_finish_fault(
        &self,
        take_id: u64,
    ) -> Option<hex_engine::midi_capture::MidiCaptureFault> {
        match self {
            Self::Ordinary(p) => p.midi_capture_finish_fault(take_id),
            Self::Eligible(p) => p.midi_capture_finish_fault(take_id),
        }
    }
    pub(super) fn midi_capture_carries(&self, take_id: u64) -> bool {
        match self {
            Self::Ordinary(p) => p.midi_capture_carries(take_id),
            Self::Eligible(p) => p.midi_capture_carries(take_id),
        }
    }
    pub(super) fn midi_capture_fault(
        &self,
        take_id: u64,
    ) -> Option<hex_engine::midi_capture::MidiCaptureFault> {
        match self {
            Self::Ordinary(p) => p.midi_capture_fault(take_id),
            Self::Eligible(p) => p.midi_capture_fault(take_id),
        }
    }
    pub(super) fn supports_native_parameter_input(
        &self,
        target: hex_engine::NativeParameterInputTarget,
    ) -> bool {
        match self {
            Self::Ordinary(p) => p.supports_native_parameter_input(target),
            Self::Eligible(p) => p.supports_native_parameter_input(target),
        }
    }
    pub(super) fn gain_recording_track(&self) -> Option<u64> {
        match self {
            Self::Ordinary(p) => p
                .prepared_revision()?
                .gain_recording_track()
                .map(|t| t.value()),
            Self::Eligible(p) => p.gain_recording_track(),
        }
    }
    pub(super) fn gain_recording_clock(&self, track: u64) -> Option<(u64, u64, u64)> {
        match self {
            Self::Ordinary(p) => p.gain_recording_clock(track),
            Self::Eligible(p) => p.gain_recording_clock(track),
        }
    }
    pub(super) fn mixer_recording_clock(
        &self,
        track: u64,
        control: hex_engine::MixerRecordingControl,
    ) -> Option<(u64, u64, u64)> {
        match self {
            Self::Ordinary(p) => p.mixer_recording_clock(track, control),
            Self::Eligible(p) => p.mixer_recording_clock(track, control),
        }
    }
}
impl RuntimeMut<'_> {
    pub(super) fn set_metronome_settings(
        &mut self,
        settings: hex_engine::playback::MetronomeSettings,
    ) {
        match self {
            Self::Ordinary(p) => p.set_metronome_settings(settings),
            Self::Eligible(p) => p.set_metronome_settings(settings),
        }
    }
    pub(super) fn begin_monitor_click(&mut self, frames: usize) -> bool {
        match self {
            Self::Ordinary(p) => p.begin_monitor_click(frames),
            Self::Eligible(p) => p.begin_monitor_click(frames),
        }
    }
    pub(super) fn finish_monitor_click(&mut self, output: &mut [f32]) {
        match self {
            Self::Ordinary(p) => p.finish_monitor_click(output),
            Self::Eligible(p) => p.finish_monitor_click(output),
        }
    }
    pub(super) fn read(&self) -> RuntimeRef<'_> {
        match self {
            Self::Ordinary(p) => RuntimeRef::Ordinary(p),
            Self::Eligible(p) => RuntimeRef::Eligible(p),
        }
    }
    pub(super) fn supports_native_parameter_input(
        &self,
        target: hex_engine::NativeParameterInputTarget,
    ) -> bool {
        self.read().supports_native_parameter_input(target)
    }
    pub(super) fn set_native_parameter_input_for_target(
        &mut self,
        target: hex_engine::NativeParameterInputTarget,
        operation: hex_lattice::NativeTransientOperation,
    ) -> Result<(), Invalid> {
        match self {
            Self::Ordinary(p) => p.set_native_parameter_input_for_target(target, operation),
            Self::Eligible(p) => p.set_native_parameter_input_for_target(target, operation),
        }
    }
    pub(super) fn set_native_parameter_override(
        &mut self,
        target: hex_engine::NativeParameterInputTarget,
        operation: hex_lattice::NativeTransientOperation,
        release: hex_engine::LiveOverrideRelease,
    ) -> Result<(), Invalid> {
        match self {
            Self::Ordinary(p) => p.set_native_parameter_override(target, operation, release),
            Self::Eligible(p) => p.set_native_parameter_override(target, operation, release),
        }
    }
    pub(super) fn flush_native_parameter_override(
        &mut self,
        target: hex_engine::NativeParameterInputTarget,
    ) {
        match self {
            Self::Ordinary(p) => p.flush_native_parameter_override(target),
            Self::Eligible(p) => {
                let _ = p.flush_native_parameter_override(target);
            }
        }
    }
    pub(super) fn flush_all_native_parameter_overrides(&mut self) {
        match self {
            Self::Ordinary(p) => p.flush_all_native_parameter_overrides(),
            Self::Eligible(p) => {
                let _ = p.flush_all_native_parameter_overrides();
            }
        }
    }
    pub(super) fn invalidate_native_parameter_input(&mut self) {
        match self {
            Self::Ordinary(p) => p.invalidate_native_parameter_input(),
            Self::Eligible(p) => p.invalidate_native_parameter_input(),
        }
    }
    pub(super) fn finish_native_parameter_input(&mut self) {
        match self {
            Self::Ordinary(p) => p.finish_native_parameter_input(),
            Self::Eligible(p) => p.finish_native_parameter_input(),
        }
    }
    pub(super) fn set_live_parameter_preview(
        &mut self,
        batch: crate::live_parameter_preview::Value,
    ) -> Result<(), Invalid> {
        use crate::live_parameter_preview::Value;
        match (self, batch) {
            (Self::Ordinary(p), Value::Device(batch)) => p.set_live_parameter_preview(batch),
            (Self::Eligible(p), Value::Device(batch)) => p.set_live_parameter_preview(batch),
            (Self::Ordinary(p), Value::Curve(patch)) => p.set_curve_preview(patch),
            (Self::Eligible(p), Value::Curve(patch)) => p.set_curve_preview(patch),
            (Self::Ordinary(p), Value::TrackGain(gain)) => p.set_track_gain_preview(gain),
            (Self::Eligible(p), Value::TrackGain(gain)) => p.set_track_gain_preview(gain),
        }
    }
    pub(super) fn release_live_parameter_preview(&mut self) {
        match self {
            Self::Ordinary(p) => p.release_live_parameter_preview(),
            Self::Eligible(p) => p.release_live_parameter_preview(),
        }
    }
    pub(super) fn clear_live_parameter_preview(&mut self) {
        match self {
            Self::Ordinary(p) => p.clear_live_parameter_preview(),
            Self::Eligible(p) => p.clear_live_parameter_preview(),
        }
    }
    pub(super) fn take_native_parameter_application(
        &mut self,
    ) -> Option<hex_engine::NativeParameterApplication> {
        match self {
            Self::Ordinary(p) => p.take_native_parameter_application(),
            Self::Eligible(p) => p.take_native_parameter_application(),
        }
    }
    pub(super) fn position(&self) -> u64 {
        self.read().position()
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn project_output_supported(&self, tracks: &[u64]) -> bool {
        self.read().project_output_supported(tracks)
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn render_paused_source_monitor_with_foreign_and_tap(
        &mut self,
        monitor: &mut hex_engine::PausedSourceMonitor,
        output: &mut [Frame],
        observer: Option<&mut hex_engine::NodeSignalObserver<'_>>,
        project: Option<&mut hex_engine::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), Invalid> {
        match self {
            Self::Ordinary(p) => p.render_paused_source_monitor_with_foreign_and_tap(
                monitor, output, observer, project, foreign,
            ),
            Self::Eligible(p) => p.render_paused_source_monitor_with_foreign_and_tap(
                monitor, output, observer, project, foreign,
            ),
        }
    }
    pub(super) fn main_output_latency_frames(&self) -> Option<u32> {
        self.read()
            .status()
            .map(|status| status.main_output_latency_frames)
    }
    /// Advance the last applied device origin to the pre-stop performance
    /// boundary. A gesture that has yet to render has no device origin.
    pub(super) fn native_release_clock(
        &self,
        origin: Option<crate::native_parameter_input::ApplicationClock>,
    ) -> Option<(u64, u64, u64)> {
        let performance = self.performance_frame();
        let pass = match self {
            Self::Ordinary(p) => p.arrangement_loop_pass(),
            Self::Eligible(p) => p.arrangement_loop_pass(),
        };
        let Some(origin) = origin else {
            return Some((self.position(), pass, performance));
        };
        let elapsed = performance.checked_sub(origin.performance_frame)?;
        let wraps = pass.checked_sub(origin.loop_pass)?;
        if wraps == 0 {
            return Some((
                origin.arrangement_frame.checked_add(elapsed)?,
                pass,
                performance,
            ));
        }
        // A delayed device may not yet have reached the last transport wrap.
        // Conversely, with Loop now off its final pass can run past the end.
        let (start, end) = self.read().audible_timing().1.or_else(|| match self {
            Self::Ordinary(p) => p
                .prepared_revision()?
                .arrangement()
                .loop_region()
                .map(|r| (r.start(), r.end())),
            Self::Eligible(_) => None,
        })?;
        let width = end.checked_sub(start)?;
        let first = end.checked_sub(origin.arrangement_frame)?;
        let last = first.checked_add((wraps - 1).checked_mul(width)?)?;
        if let Some(tail) = elapsed.checked_sub(last) {
            return Some((start.checked_add(tail)?, pass, performance));
        }
        let (frame, device_pass) = hex_engine::midi_capture::advance_midi_capture_clock(
            origin.arrangement_frame,
            origin.loop_pass,
            elapsed,
            Some((start, end)),
        )?;
        Some((frame, device_pass, performance))
    }

    pub(super) fn midi_capture_clock(
        &self,
        route: hex_engine::midi_capture::MidiCaptureRoute,
    ) -> hex_engine::midi_capture::MidiCaptureClock {
        match self {
            Self::Ordinary(p) => p.midi_capture_clock(route),
            Self::Eligible(p) => p.midi_capture_clock(route),
        }
    }
    pub(super) fn arm_midi_capture(
        &mut self,
        binding: hex_engine::midi_capture::MidiCaptureBinding,
        clock: &hex_live_input::KeyboardActivationClock,
    ) -> Result<hex_engine::midi_capture::MidiCaptureClock, Invalid> {
        match self {
            Self::Ordinary(p) => p.arm_midi_capture(binding, clock),
            Self::Eligible(p) => p.arm_midi_capture(binding, clock),
        }
    }
    pub(super) fn begin_midi_capture_quantum(&mut self) {
        match self {
            Self::Ordinary(p) => p.begin_midi_capture_quantum(),
            Self::Eligible(p) => p.begin_midi_capture_quantum(),
        }
    }
    pub(super) fn finish_midi_capture(
        &mut self,
        take_id: u64,
    ) -> Result<hex_engine::midi_capture::MidiCaptureClock, Invalid> {
        match self {
            Self::Ordinary(p) => p.finish_midi_capture(take_id),
            Self::Eligible(p) => p.finish_midi_capture(take_id),
        }
    }
    pub(super) fn drain_applied_session_route_transitions(
        &mut self,
        visit: impl FnMut(hex_engine::AppliedSessionRouteTransition),
    ) -> bool {
        match self {
            Self::Ordinary(p) => p.drain_applied_session_route_transitions(visit),
            Self::Eligible(p) => p.drain_applied_session_route_transitions(visit),
        }
    }
    pub(super) fn sample_rate(&self) -> u32 {
        self.read().sample_rate()
    }
    pub(super) fn playing(&self) -> bool {
        self.read().playing()
    }
    pub(super) fn performance_frame(&self) -> u64 {
        self.read().performance_frame()
    }
    pub(super) fn mixer_recording_clock(
        &self,
        track: u64,
        control: hex_engine::MixerRecordingControl,
    ) -> Option<(u64, u64, u64)> {
        self.read().mixer_recording_clock(track, control)
    }
    pub(super) fn try_apply_action(
        &mut self,
        action: PlaybackAction,
    ) -> Result<(), hex_engine::PlaybackActionError> {
        match self {
            Self::Ordinary(p) => p.try_apply_action(action),
            Self::Eligible(p) => p.apply_action(action),
        }
    }
    pub(super) fn transfer_recording_routes(
        &mut self,
        tracks: &[u64],
        start: hex_engine::session_playback::recording_clock::Start,
    ) -> Result<(), hex_engine::PlaybackActionError> {
        match self {
            Self::Ordinary(p) => p.transfer_recording_routes(tracks, start),
            Self::Eligible(p) => p.transfer_recording_routes(tracks, start),
        }
    }

    /// Pause/Stop while playing fade out before applying (Pulse #4138).
    pub(super) fn try_apply_declicked_action(
        &mut self,
        action: PlaybackAction,
    ) -> Result<(), hex_engine::PlaybackActionError> {
        match self {
            Self::Ordinary(p) => p.try_apply_declicked_action(action),
            Self::Eligible(p) => p.apply_declicked_action(action),
        }
    }
    pub(super) fn finish_transport_fade(&mut self) {
        match self {
            Self::Ordinary(p) => p.finish_transport_fade(),
            Self::Eligible(p) => p.finish_transport_fade(),
        }
    }
    pub(super) fn pending_transport_fade(&self) -> Option<PlaybackAction> {
        match self {
            Self::Ordinary(p) => p.pending_transport_fade(),
            Self::Eligible(p) => p.pending_transport_fade(),
        }
    }
    pub(super) fn take_transport_fade_failure(
        &mut self,
    ) -> Option<hex_engine::PlaybackActionRejection> {
        match self {
            Self::Ordinary(p) => p.take_transport_fade_failure(),
            Self::Eligible(p) => p.take_transport_fade_failure(),
        }
    }
    pub(super) fn apply_priority_stop(
        &mut self,
        clock: &hex_live_input::KeyboardActivationClock,
    ) -> Result<(), hex_engine::PlaybackActionError> {
        match self {
            Self::Ordinary(p) => {
                p.apply_priority_stop(clock);
                Ok(())
            }
            Self::Eligible(p) => p.apply_priority_stop(clock),
        }
    }
    pub(super) fn apply(
        &mut self,
        command: PlaybackCommand,
    ) -> Result<(), hex_engine::PlaybackActionError> {
        match self {
            Self::Ordinary(p) => {
                p.apply(command);
                Ok(())
            }
            Self::Eligible(p) => p.apply_action(PlaybackAction::Transport(command)),
        }
    }
    pub(super) fn render_with_signal_observers(
        &mut self,
        output: &mut [Frame],
        observer: Option<&mut hex_engine::NodeSignalObserver<'_>>,
        project: Option<&mut hex_engine::ProjectOutputTap<'_, '_>>,
        foreign: Option<&mut dyn hex_lattice::foreign::ForeignProcessors>,
        wave: Option<&mut dyn hex_engine::WaveExecutor>,
    ) -> Result<(), Invalid> {
        match (self, foreign) {
            (Self::Ordinary(p), Some(foreign)) => p.render_with_foreign_processors_and_wave(
                output, None, observer, project, foreign, wave,
            ),
            (Self::Eligible(p), Some(foreign)) => p.render_with_foreign_processors_and_wave(
                output, None, observer, project, foreign, wave,
            ),
            (Self::Ordinary(p), None) => {
                p.render_with_signal_observers_and_wave(output, observer, project, wave)
            }
            (Self::Eligible(p), None) => {
                p.render_with_signal_observers_and_wave(output, observer, project, wave)
            }
        }
    }
    pub(super) fn render_with_live_track_audio(
        &mut self,
        output: &mut [Frame],
        track: hex_engine::OutputCaptureId,
        input: &[Frame],
        observer: Option<&mut hex_engine::NodeSignalObserver<'_>>,
        project: Option<&mut hex_engine::ProjectOutputTap<'_, '_>>,
        foreign: Option<&mut dyn hex_lattice::foreign::ForeignProcessors>,
    ) -> Result<(), Invalid> {
        let hex_engine::OutputCaptureId::Track(track) = track else {
            return Err(Invalid("input monitor target must be a track"));
        };
        let mut refuse = hex_lattice::foreign::RefuseForeign;
        let foreign = foreign.unwrap_or(&mut refuse);
        let live = hex_engine::LiveTrackAudioInput { track, input };
        match self {
            Self::Ordinary(p) => {
                p.render_with_live_track_audio(output, live, None, observer, project, foreign)
            }
            Self::Eligible(p) => {
                p.render_with_live_track_audio(output, live, None, observer, project, foreign)
            }
        }
    }
    /// Clears any active gain-recording override on the current runtime.
    /// Returns `false` only if an `Eligible` runtime is no longer `Current`
    /// (`ActivePublication::current_mut` validates `Current` on entry).
    pub(super) fn clear_gain_recording_override(&mut self) -> bool {
        match self {
            Self::Ordinary(p) => {
                p.clear_gain_recording_override();
                true
            }
            Self::Eligible(p) => p.clear_gain_recording_override(),
        }
    }
    pub(super) fn release_gain_recording_override(&mut self) {
        match self {
            Self::Ordinary(p) => p.release_gain_recording_override(),
            Self::Eligible(p) => {
                let _ = p.release_gain_recording_override();
            }
        }
    }
    pub(super) fn set_mixer_recording_override_with_release(
        &mut self,
        track: u64,
        control: hex_engine::MixerRecordingControl,
        value: f32,
        release: hex_engine::LiveOverrideRelease,
    ) -> Result<(), Invalid> {
        match self {
            Self::Ordinary(p) => {
                p.set_mixer_recording_override_with_release(track, control, value, release)
            }
            Self::Eligible(p) => {
                p.set_mixer_recording_override_with_release(track, control, value, release)
            }
        }
    }
    pub(super) fn release_mixer_recording_override_target(
        &mut self,
        track: u64,
        control: hex_engine::MixerRecordingControl,
    ) {
        match self {
            Self::Ordinary(p) => p.release_mixer_recording_override_target(track, control),
            Self::Eligible(p) => {
                let _ = p.release_mixer_recording_override_target(track, control);
            }
        }
    }
    pub(super) fn flush_mixer_recording_override_target(
        &mut self,
        track: u64,
        control: hex_engine::MixerRecordingControl,
    ) {
        match self {
            Self::Ordinary(p) => p.flush_mixer_recording_override_target(track, control),
            Self::Eligible(p) => {
                let _ = p.flush_mixer_recording_override_target(track, control);
            }
        }
    }
    pub(super) fn flush_all_mixer_recording_overrides(&mut self) {
        match self {
            Self::Ordinary(p) => p.flush_all_mixer_recording_overrides(),
            Self::Eligible(p) => {
                let _ = p.flush_all_mixer_recording_overrides();
            }
        }
    }
    #[cfg(test)]
    pub(super) fn set_gain_recording_override(
        &mut self,
        track: u64,
        gain: f32,
    ) -> Result<(), Invalid> {
        match self {
            Self::Ordinary(p) => p.set_gain_recording_override(track, gain),
            Self::Eligible(p) => p.set_gain_recording_override(track, gain),
        }
    }
    /// Apply one desired input without clearing a still-active override.
    #[cfg(test)]
    pub(super) fn set_gain_recording_input(
        &mut self,
        input: Option<(u64, f32)>,
    ) -> Result<(), Invalid> {
        match input {
            Some((track, gain)) => self.set_gain_recording_override(track, gain),
            None => match self {
                Self::Ordinary(p) => {
                    p.release_gain_recording_override();
                    Ok(())
                }
                Self::Eligible(p) => p
                    .release_gain_recording_override()
                    .then_some(())
                    .ok_or(Invalid("candidate runtime is not current")),
            },
        }
    }
    pub(super) fn select_processor_audition(
        &mut self,
        identity: PostNodeIdentity,
        selection: Option<hex_engine::ProcessorAuditionSelection>,
    ) -> bool {
        match self {
            Self::Ordinary(p) => p.select_processor_audition(identity, selection),
            Self::Eligible(p) => p.select_processor_audition(identity, selection),
        }
    }
    pub(super) fn cancel_processor_audition(&mut self, identity: PostNodeIdentity) -> bool {
        match self {
            Self::Ordinary(p) => p.cancel_processor_audition(identity),
            Self::Eligible(p) => p.cancel_processor_audition(identity),
        }
    }
    pub(super) fn processor_audition_is_active(
        &mut self,
        identity: PostNodeIdentity,
        selection: hex_engine::ProcessorAuditionSelection,
    ) -> bool {
        match self {
            Self::Ordinary(p) => p.processor_audition_is_active(identity, selection),
            Self::Eligible(p) => p.processor_audition_is_active(identity, selection),
        }
    }
    /// Cancels all active processor auditions on the current runtime.
    /// Returns `false` only if an `Eligible` runtime is no longer `Current`
    /// (`ActivePublication::current_mut` validates `Current` on entry).
    pub(super) fn cancel_all_processor_auditions(&mut self) -> bool {
        match self {
            Self::Ordinary(p) => {
                p.cancel_all_processor_auditions();
                true
            }
            Self::Eligible(p) => p.cancel_all_processor_auditions(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eligible_runtime_view_propagates_priority_stop_and_transport_errors_without_allocating() {
        let Some(mut owner) = super::super::candidate_tests::candidate() else {
            return;
        };
        owner
            .seal_constructor_on_control(hex_engine::AudioStorageLedgerReservation {
                data_rows: 4096,
                handle_rows: 2048,
                root_rows: 4,
                max_retained_bytes: 64 * 1024 * 1024,
                max_construction_peak_bytes: 64 * 1024 * 1024,
            })
            .unwrap();
        let (mut runtime, mut anchor) = owner.split_constructor_on_control().ok().unwrap();
        let clock = hex_live_input::KeyboardActivationClock::default();

        // On a Current Eligible runtime, priority Stop and Stop transport commands succeed
        // with zero callback allocations.
        let mut ok_probe = || {
            let mut view = RuntimeMut::Eligible(&mut runtime);
            assert!(view.apply_priority_stop(&clock).is_ok());
            assert!(view.apply(PlaybackCommand::Stop).is_ok());
            assert!(view.set_gain_recording_input(None).is_ok());
            assert!(view.clear_gain_recording_override());
            assert!(view.cancel_all_processor_auditions());
        };
        #[cfg(feature = "allocation-probe")]
        {
            let info = allocation_counter::measure(&mut ok_probe);
            assert_eq!(
                (
                    info.count_total,
                    info.bytes_total,
                    info.count_current,
                    info.bytes_current
                ),
                (0, 0, 0, 0)
            );
        }
        #[cfg(not(feature = "allocation-probe"))]
        ok_probe();

        // Dispose the runtime so it is no longer Current; control methods must surface
        // failures explicitly instead of silently discarding them, with zero allocations.
        let proof = runtime.dispose_on_control().unwrap();
        let mut err_probe = || {
            let mut view = RuntimeMut::Eligible(&mut runtime);
            assert_eq!(
                view.apply_priority_stop(&clock),
                Err(hex_engine::PlaybackActionError::SessionNotPrepared)
            );
            assert_eq!(
                view.apply(PlaybackCommand::Stop),
                Err(hex_engine::PlaybackActionError::SessionNotPrepared)
            );
            assert!(view.set_gain_recording_input(None).is_err());
            assert!(view.finish_midi_capture(1).is_err());
            assert!(!view.clear_gain_recording_override());
            assert!(!view.cancel_all_processor_auditions());
        };
        #[cfg(feature = "allocation-probe")]
        {
            let info = allocation_counter::measure(&mut err_probe);
            assert_eq!(
                (
                    info.count_total,
                    info.bytes_total,
                    info.count_current,
                    info.bytes_current
                ),
                (0, 0, 0, 0)
            );
        }
        #[cfg(not(feature = "allocation-probe"))]
        err_probe();

        let mut anchors = [Some(anchor)];
        proof.record_anchor_cells_on_control(&mut anchors).unwrap();
        anchor = anchors[0].take().unwrap();
        anchor.finish_disposal_on_control().unwrap();
    }

    #[test]
    fn eligible_paused_monitor_renders_and_drains_through_unified_runtime_ref() {
        use hex_engine::{AudioCandidateOwner, AudioStorageLedgerReservation, NativeDeviceClass};
        use hex_lattice_contract::DeviceTypeId;
        use hex_project::{Command, Created, Editor, Project};

        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "input".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::Asset(asset) = editor
            .execute(Command::from(hex_project::ClipCommand::AddAsset {
                path: "audio.wav".into(),
                sample_rate: 48_000,
                frames: 8,
            }))
            .unwrap()
        else {
            panic!("asset");
        };
        editor
            .execute(Command::from(hex_project::ClipCommand::PlaceClip {
                track,
                asset,
                start: 0,
                duration: 8,
                source_offset: 0,
                source_length: 8,
                looping: false,
            }))
            .unwrap();
        let utility = hex_engine::default_native_device_state_for_class(
            NativeDeviceClass::Effect,
            DeviceTypeId::from_static("hex.utility"),
        )
        .unwrap();
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: utility,
            }))
            .unwrap();
        let project = editor.project();
        if !hex_engine::audio_storage_constructor_layout_supported() {
            return;
        }
        let source = hex_engine::OwnedAudioSource::try_resident(48_000, vec![[0.25f32; 2]; 8])
            .ok()
            .unwrap();
        let bank = hex_engine::OwnedAudioInputs::try_new(
            vec![(asset, source)],
            hex_engine::AudioStorageReservation {
                allocation_items: 64,
                handle_obligations: 256,
                max_prepared_data_bytes: usize::MAX,
                max_construction_data_bytes: usize::MAX,
                caller_retained_bytes: 0,
                caller_construction_bytes: 0,
            },
        )
        .ok()
        .unwrap();
        let mut custody = hex_engine::AudioPreparationCustody::try_new_on_control().unwrap();
        let input = hex_engine::AudioArrangementInput::new(project, 11, bank)
            .with_audio_prepared_revision()
            .with_source_context(hex_engine::AudioSourceContext {
                project_generation: 1,
                editor_revision: 1,
            });
        let token = custody.begin_input_on_control(input).ok().unwrap();
        let mut owner = match AudioCandidateOwner::try_new_on_control(custody, token) {
            Ok(owner) => owner,
            Err(refusal) => panic!("candidate refused: {:?}", refusal.reason),
        };
        owner
            .seal_constructor_on_control(AudioStorageLedgerReservation {
                data_rows: 4096,
                handle_rows: 2048,
                root_rows: 4,
                max_retained_bytes: 64 * 1024 * 1024,
                max_construction_peak_bytes: 64 * 1024 * 1024,
            })
            .unwrap();
        let mut monitor = owner
            .prepare_paused_track_monitor_on_control(None, track, 32 * 1024 * 1024)
            .expect("prepare paused track monitor for Eligible candidate");
        let (mut runtime, mut anchor) = owner.split_constructor_on_control().ok().unwrap();

        let view = RuntimeRef::Eligible(&runtime);
        let input = [[0.5f32, -0.5f32]; 64];
        let mut out = [[0.0f32; 2]; 64];
        view.render_with_paused_track_monitor_and_tap(&mut monitor, &input, &mut out, None)
            .expect("Eligible runtime must render paused track monitor");
        let mut tail = [[0.0f32; 2]; 64];
        let _ = view
            .drain_paused_track_monitor_and_tap(&mut monitor, &mut tail, None)
            .expect("Eligible runtime must drain paused track monitor");
        assert!(
            out.iter()
                .chain(tail.iter())
                .flatten()
                .any(|sample| sample.abs() > 1e-4),
            "paused monitor on Eligible runtime must pass audio"
        );
        drop(monitor);

        let proof = runtime.dispose_on_control().unwrap();
        let mut anchors = [Some(anchor)];
        proof.record_anchor_cells_on_control(&mut anchors).unwrap();
        anchor = anchors[0].take().unwrap();
        anchor.finish_disposal_on_control().unwrap();
    }

    #[cfg(feature = "allocation-probe")]
    #[test]
    fn eligible_priority_stop_in_streaming_callback_preserves_output_bound_keyboard_and_stops() {
        use super::super::candidate_tests::{
            anchored, candidate, finish, recover, serial, stage_eligible_for_test,
        };

        let Some(owner) = candidate() else {
            return;
        };
        let _serial = serial();
        let (mut control, mut data, errors, mut retirement) = anchored();
        let ticket = stage_eligible_for_test(&mut control, owner);
        data.owner_mut().unwrap().run(|callback, _| {
            callback.begin_block();
            callback.render(&mut [[0.0; 2]; 64]).unwrap();
            assert!(matches!(
                callback.custody.active(),
                Some(ActivePublication::Eligible(_))
            ));
            assert!(
                callback
                    .custody
                    .active()
                    .is_some_and(ActivePublication::permits_paused_monitor),
                "idle Eligible publication without active stream loans must permit paused monitors"
            );
        });
        assert!(control.status.applied_revision.load(Acquire) > 0);

        // Start playback and then issue an urgent Priority Stop (`control.stop()`),
        // exercising `consume_stream_commands_through` on an active `Eligible` publication.
        use hex_engine::playback::{MetronomeSettings, MetronomeSound};
        control
            .status
            .set_metronome_settings(MetronomeSettings::new(MetronomeSound::KickHat, 50));
        control
            .action_with_ticket(PlaybackAction::SetMetronome(true))
            .unwrap();
        control.command(PlaybackCommand::Play).unwrap();
        data.owner_mut().unwrap().run(|callback, _| {
            callback.begin_block();
            let mut output = [[0.0; 2]; 64];
            callback.render(&mut output).unwrap();
            // The first resident sample and half-level downbeat share the frame.
            assert_eq!(output[0], [0.25 + 0.09; 2]);
        });
        assert!(control.status.playing.load(Acquire));

        control.stop();
        data.owner_mut().unwrap().run(|callback, _| {
            callback.begin_block();
            callback.render(&mut [[0.0; 2]; 64]).unwrap();
        });
        assert!(!control.status.playing.load(Acquire));
        assert_eq!(control.status.position.load(Acquire), 0);
        assert_eq!(
            control.status.rejected_action(),
            None,
            "Eligible Priority Stop must succeed cleanly without publishing a rejection"
        );

        let mut retirement = std::thread::spawn(move || {
            let mut backend = Some(());
            let mut pending = false;
            let mut disposed = false;
            let _ = crate::lifecycle::test_dispose_backend(
                &mut backend,
                &mut pending,
                &mut disposed,
                &mut retirement,
                |_| Ok(()),
            )
            .unwrap();
            retirement
        })
        .join()
        .unwrap();
        drop(data);
        drop(errors);
        let _ = retirement.advance().unwrap();
        let ready = recover(&mut control, &ticket);
        drop(ready);
        drop(control);
        finish(&mut retirement);
    }
}
