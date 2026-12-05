//! Runtime fence capture, plugin callback quantum binding, and control-side diagnostics.

use super::super::*;
use super::PublicationControl;

pub(in crate::prepared) fn capture_runtime_fence(status: &Status) -> Option<FreshRuntimeFence> {
    let mut routes = [SessionRouteEntry::default(); SESSION_ROUTE_CAPACITY];
    status
        .capture_fresh_runtime_routes(&mut routes)
        .map(|(_, fence)| fence)
}

impl Status {
    /// Capture the runtime fence with the exact track routes that supplied its source
    /// revision and generation. Only consume the route entries on success.
    pub fn capture_fresh_runtime_routes(
        &self,
        routes: &mut [SessionRouteEntry],
    ) -> Option<(SessionRouteSnapshot, FreshRuntimeFence)> {
        let consumed_stop_generation = self.consumed_stop_generation.load(Acquire);
        if consumed_stop_generation & 1 != 0
            || self.pending_stop_marker.load(Acquire) != 0
            || self.render_fault.load(Acquire)
            || self.device_fault.load(Acquire)
        {
            return None;
        }
        let output_fault_epoch = self.last_output_fault_epoch.load(Acquire);
        let snapshot = self.session_routes(routes)?;
        if self.pending_stop_marker.load(Acquire) != 0
            || self.consumed_stop_generation.load(Acquire) != consumed_stop_generation
            || self.render_fault.load(Acquire)
            || self.device_fault.load(Acquire)
            || self.last_output_fault_epoch.load(Acquire) != output_fault_epoch
        {
            return None;
        }
        let fence = FreshRuntimeFence {
            expected_active_revision: snapshot.audio_revision,
            route_state_generation: snapshot.route_state_generation,
            admitted_command_ticket: self.admitted_ticket.load(Acquire),
            output_fault_epoch,
            consumed_stop_generation,
        };
        Some((snapshot, fence))
    }
}

impl PublicationControl {
    /// Publish one private note monitor for the exact settled pause. The
    /// caller retains its storage hold and the corresponding native sources
    /// until this worker reclaims the monitor. Refusal returns the same owner.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub fn publish_paused_note_monitor(
        &mut self,
        monitor: hex_engine::PausedSourceMonitor,
        source: AppliedAudioSource,
        transport_epoch: u64,
    ) -> Result<(), hex_engine::PausedSourceMonitor> {
        if !self.native_custody
            || self.status.paused_note_source() != Some((source, transport_epoch))
        {
            return Err(monitor);
        }
        self.paused_notes
            .publish_paused_source(monitor, source, transport_epoch)
    }

    /// Observe the worker's last note monitor activation or termination.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub fn paused_note_monitor_status(&self) -> input_monitor::MonitorStatus {
        self.paused_notes.status()
    }

    /// Configure optional tracing on control. Default is off; old records may
    /// still be drained after disabling. The music/fault queues are independent.
    pub fn set_audio_diagnostics(&self, flags: AudioDiagnosticsFlags) {
        self.status.diagnostics_flags.store(flags.bits(), Relaxed);
    }

    /// Correlation for nonowning client/view metadata, never custody authority.
    pub fn output_identity(&self) -> Option<u64> {
        Some(self.candidate_root.root_id())
    }

    /// Immutable VST3 transport quantum in project frames. Same-rate output
    /// requests this many hardware frames; a converting backend verifies its
    /// maximum client slice against this quantum before starting. The callback
    /// still validates its actual extent, including after a route change.
    pub fn plugin_callback_quantum_on_control(&self) -> Option<u16> {
        self.plugin_callback_quantum
    }

    /// Bind only while both exact constructor endpoints remain unexposed.
    /// The backend or headless fixture owns the corresponding delivery bound.
    pub(crate) fn configure_plugin_callback_quantum(
        &mut self,
        callback: &mut Callback,
        frames: u16,
    ) -> Result<(), Invalid> {
        if frames == 0
            || usize::from(frames) > hex_plugin_host::transport::MAX_FRAMES
            || self.plugin_callback_quantum.is_some()
            || callback.plugins.plugin_callback_quantum().is_some()
            || self.revision != 0
            || self.native_custody
            || self.status.client_exposed.load(Acquire)
            || self.status.closing.load(Acquire)
            || !callback.plugins.transport_setup_open()
            || !callback.belongs_to_candidate_root(&self.candidate_root)
            || !callback.matches_native_status(&self.status)
        {
            return Err(Invalid(
                "plugin callback quantum requires its vacant constructor",
            ));
        }
        self.plugin_callback_quantum = Some(frames);
        callback.plugins.set_plugin_callback_quantum(Some(frames));
        Ok(())
    }

    /// Capture the current route header under its sequence lock, then acquire
    /// the admitted-command high-water mark. Returns `None` on a contended or
    /// invalid route snapshot so callers can retry before preparing a graph.
    pub fn capture_fresh_runtime_fence(&self) -> Option<FreshRuntimeFence> {
        capture_runtime_fence(&self.status)
    }

    /// Pair a running Session observation with the matching command/source
    /// fence for conditional control-side preparation. A command batch can
    /// make the observation lag until a later callback publication. The pair
    /// can become stale immediately and does not authorize installation; the
    /// callback must recheck the fence, exact graph and predicted clock. A
    /// zero generation requires the original graph's canonical source context,
    /// since the same scalar also represents legacy unknown context.
    pub fn capture_running_transport_fence(
        &self,
    ) -> Option<(TransportObservation, FreshRuntimeFence)> {
        let fence = capture_runtime_fence(&self.status)?;
        let observation = self.status.transport_observation()?;
        let known_generation = observation.control_generation != 0
            || self.status.recording_source().is_some_and(|source| {
                source.audio_revision == observation.audio_revision
                    && source.context.project_generation == observation.control_generation
            });
        (observation.playing
            && observation.loop_state.is_some()
            && known_generation
            && observation.audio_revision != 0
            && observation.audio_revision == fence.expected_active_revision
            && observation.consumed_command_ticket == fence.admitted_command_ticket
            && self.status.admitted_ticket.load(Acquire) == fence.admitted_command_ticket
            && self.status.consumed_command.load(Acquire) == fence.admitted_command_ticket
            && self.status.last_output_fault_epoch.load(Acquire) == fence.output_fault_epoch
            && self.status.consumed_stop_generation.load(Acquire) == fence.consumed_stop_generation
            && !self.status.render_fault.load(Acquire)
            && !self.status.device_fault.load(Acquire)
            && self.status.pending_stop_marker.load(Acquire) == 0
            && !self.status.closing.load(Acquire))
        .then_some((observation, fence))
    }

    /// Prepare a conditional future anchor from this output's observed running
    /// Session transport. `None` means the observation is unavailable or does
    /// not match the requested source revision and control generation. The
    /// caller retains the revisions independently. The callback rechecks the
    /// exact runtime graphs, clocks, host fence and cancellable admission.
    pub fn prepare_fenced_tempo_anchor(
        &self,
        expected_audio_revision: u64,
        expected_control_generation: u64,
        previous: Arc<hex_engine::PreparedRevision>,
        candidate: Arc<hex_engine::PreparedRevision>,
        cut_performance_frame: u64,
    ) -> Result<Option<FencedTempoCut>, hex_engine::session_playback::SessionPlaybackError> {
        let Some((observation, fence)) = self.capture_running_transport_fence() else {
            return Ok(None);
        };
        if observation.audio_revision != expected_audio_revision
            || observation.control_generation != expected_control_generation
        {
            return Ok(None);
        }
        let Some(loop_state) = observation.loop_state else {
            return Ok(None);
        };
        let anchor =
            hex_engine::session_playback::PreparedTempoAnchor::prepare_from_running_observation(
                previous,
                candidate,
                observation.arrangement_frame,
                observation.performance_frame,
                loop_state,
                cut_performance_frame,
            )?;
        if !self
            .capture_running_transport_fence()
            .is_some_and(|(latest, current)| {
                current == fence
                    && latest.control_generation == expected_control_generation
                    && latest.performance_frame <= cut_performance_frame
            })
        {
            return Ok(None);
        }
        Ok(Some(FencedTempoCut {
            anchor,
            fence,
            output_identity: self.candidate_root.root_id(),
            control_generation: expected_control_generation,
            performance_frame: cut_performance_frame,
        }))
    }
}
