//! Foreign bindings, parameter/gain/audition controls, metronome, and state queries on `Playback`.
use super::*;

impl Playback {
    /// Whether the installed main mix folds stereo to mono, independent of gain.
    pub fn main_mono(&self) -> bool {
        self.project.master_mix().mono()
    }

    pub fn prepared_revision(&self) -> Option<&Arc<PreparedRevision>> {
        self.prepared_revision.as_ref()
    }

    /// Map an arrangement content frame through the installed revision's
    /// tempo map. Callers supply the wrapped content position, not a monotonic
    /// performance cursor. Legacy graphs without a prepared clock return None.
    pub fn arrangement_beat_at(&self, frame: u64) -> Option<hex_project::BeatTime> {
        self.prepared_revision()?
            .session()
            .timing()
            .frame_to_beat(frame)
            .ok()
    }

    /// Borrow the actual prepared foreign nodes on control. These immutable
    /// facts grant no native source or endpoint custody: publication must match
    /// them to the host's retained instances and protect their graph lifetime.
    pub fn foreign_nodes_on_control(
        &self,
    ) -> impl Iterator<Item = &hex_lattice::PreparedRuntimeInstance> {
        self.project
            .tracks
            .iter()
            .flat_map(|track| {
                track.device_chain.iter().chain(
                    track
                        .foreign_instrument
                        .iter()
                        .filter(|node| !node.bypassed),
                )
            })
            .chain(
                self.project
                    .return_buses
                    .iter()
                    .flat_map(|bus| bus.device_chain.iter()),
            )
            .chain(self.project.main_device_chain.iter())
            .filter(|node| {
                matches!(
                    node.definition,
                    Some(hex_lattice::PreparedProcessorFactory::Foreign(_))
                )
            })
    }

    /// Compare a prepared node to a source binding on control. This is not
    /// native source custody or publication authority.
    pub fn has_foreign_binding_on_control(
        &self,
        owner: hex_lattice::ProcessorChainOwner,
        device: u64,
        binding: hex_lattice_contract::ForeignProcessorBinding,
    ) -> bool {
        self.foreign_nodes_on_control().any(|node| {
            node.owner == owner && node.device_id == device
                && matches!(&node.definition, Some(hex_lattice::PreparedProcessorFactory::Foreign(prepared)) if prepared.binding() == Some(binding))
        })
    }

    /// Observe an instrument's physical identity at an exact canonical track
    /// in this prepared graph. Neither identity grants native source custody.
    pub fn foreign_instrument_binding_on_control(
        &self,
        track: hex_project::TrackId,
        device: hex_project::DeviceId,
    ) -> Option<(
        hex_lattice::ProcessorChainOwner,
        hex_lattice_contract::ForeignProcessorBinding,
    )> {
        let node = self
            .project
            .tracks()
            .iter()
            .find(|row| row.canonical_track_id() == Some(track))?
            .foreign_instrument
            .as_ref()
            .filter(|node| node.device_id == device.value() && !node.bypassed)?;
        Some((node.owner, node.foreign_processor()?.binding()?))
    }

    /// Observe actual current and committed release-tail foreign bindings.
    /// The audio owner uses this bounded scalar visit before exposing a graph
    /// return; copied immutable revision facts alone omit migrated tails.
    /// No allocation, source transfer or concurrent runtime access is allowed.
    pub fn visit_foreign_runtime_bindings(
        &self,
        visit: &mut impl FnMut(Option<hex_lattice_contract::ForeignProcessorBinding>),
    ) {
        if let Some(runtime) = self.runtime.session() {
            runtime.visit_foreign_runtime_bindings(visit);
        }
    }

    /// Install a validated [`crate::processor_midi_routing::ProcessorMidiRouteTable`]
    /// on control before live rendering so hosted VST3 MIDI output events route
    /// cleanly to target tracks without callback allocations.
    pub fn install_processor_midi_routes_on_control(
        &mut self,
        table: &crate::processor_midi_routing::ProcessorMidiRouteTable,
    ) -> Result<(), Invalid> {
        self.runtime
            .session_mut()
            .ok_or(Invalid("processor midi routing requires session playback"))?
            .install_processor_midi_routes_on_control(table)
            .map_err(|error| Invalid(error.diagnostic_message()))
    }

    /// Count currently held processor-routed MIDI notes targeting `destination_track`.
    pub fn processor_midi_held_note_count(&self, destination_track: hex_project::TrackId) -> usize {
        self.runtime.session().map_or(0, |runtime| {
            runtime.processor_midi_held_note_count(destination_track)
        })
    }

    /// Install a validated [`crate::multi_output_routing::MultiOutputRouteTable`]
    /// on control before live rendering so hosted multi-output VST3 instruments
    /// route discrete auxiliary stereo buses to designated destinations with exact
    /// PDC alignment and zero callback allocations.
    pub fn install_multi_output_routes_on_control(
        &mut self,
        table: &crate::multi_output_routing::MultiOutputRouteTable,
    ) -> Result<(), Invalid> {
        self.runtime
            .session_mut()
            .ok_or(Invalid("multi-output routing requires session playback"))?
            .install_multi_output_routes_on_control(table)
            .map_err(|error| Invalid(error.diagnostic_message()))
    }

    /// Project canonical `hex_project::Project::device_output_routes()` against
    /// active instrument bus inventories and install the runtime router on control.
    pub fn install_project_multi_output_routes_on_control(
        &mut self,
        project: &hex_project::Project,
        active_inventory: &[(u64, &[u16])],
    ) -> Result<(), Invalid> {
        self.runtime
            .session_mut()
            .ok_or(Invalid("multi-output routing requires session playback"))?
            .install_project_multi_output_routes_on_control(project, active_inventory)
            .map_err(|error| Invalid(error.diagnostic_message()))
    }

    /// Latest committed peak stereo meter for `(device_id, bus_index)`.
    pub fn multi_output_bus_meter(
        &self,
        device_id: u64,
        bus_index: u16,
    ) -> Option<crate::multi_output_routing::MultiOutputBusMeter> {
        self.runtime
            .session()?
            .multi_output_bus_meter(device_id, bus_index)
    }

    /// Control-computed PDC alignment delay (in frames) applied to routed
    /// auxiliary buses of `device_id`.
    pub fn multi_output_pdc_frames(&self, device_id: u64) -> Option<usize> {
        self.runtime.session()?.multi_output_pdc_frames(device_id)
    }

    pub fn native_parameter_input_target(&self) -> Option<crate::NativeParameterInputTarget> {
        self.runtime.session()?.native_parameter_input_target()
    }
    pub fn supports_native_parameter_input(
        &self,
        target: crate::NativeParameterInputTarget,
    ) -> bool {
        self.runtime
            .session()
            .is_some_and(|runtime| runtime.supports_native_parameter_input(target))
    }
    pub fn set_native_parameter_input(
        &mut self,
        operation: hex_lattice::NativeTransientOperation,
    ) -> Result<(), Invalid> {
        self.runtime
            .session_mut()
            .ok_or(Invalid("native parameter input requires session playback"))?
            .set_native_parameter_input(operation)
    }
    pub fn set_native_parameter_input_for_target(
        &mut self,
        target: crate::NativeParameterInputTarget,
        operation: hex_lattice::NativeTransientOperation,
    ) -> Result<(), Invalid> {
        self.runtime
            .session_mut()
            .ok_or(Invalid("native parameter input requires session playback"))?
            .set_native_parameter_input_for_target(target, operation)
    }
    pub fn set_native_parameter_override(
        &mut self,
        target: crate::NativeParameterInputTarget,
        operation: hex_lattice::NativeTransientOperation,
        release: crate::LiveOverrideRelease,
    ) -> Result<(), Invalid> {
        self.runtime
            .session_mut()
            .ok_or(Invalid("native parameter input requires session playback"))?
            .set_native_parameter_override(target, operation, release)
    }
    pub fn release_native_parameter_override(&mut self, target: crate::NativeParameterInputTarget) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.release_native_parameter_override(target);
        }
    }
    pub fn flush_native_parameter_override(&mut self, target: crate::NativeParameterInputTarget) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.flush_native_parameter_override(target);
        }
    }
    pub fn flush_native_parameter_overrides_for_owner(
        &mut self,
        owner: hex_lattice::ProcessorChainOwner,
    ) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.flush_native_parameter_overrides_for_owner(owner);
        }
    }
    pub fn flush_all_native_parameter_overrides(&mut self) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.flush_all_native_parameter_overrides();
        }
    }
    pub fn active_native_override_count(&self) -> usize {
        self.runtime
            .session()
            .map_or(0, crate::SessionPlayback::active_native_override_count)
    }
    pub fn invalidate_native_parameter_input(&mut self) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.invalidate_native_parameter_input();
        }
    }
    pub fn finish_native_parameter_input(&mut self) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.finish_native_parameter_input();
        }
    }
    pub fn take_native_parameter_application(
        &mut self,
    ) -> Option<crate::NativeParameterApplication> {
        self.runtime
            .session_mut()?
            .take_native_parameter_application()
    }
    pub fn supports_live_parameter_preview(
        &self,
        batch: hex_lattice::NativeTransientBatch,
    ) -> bool {
        self.runtime
            .session()
            .is_some_and(|runtime| runtime.supports_live_parameter_preview(batch))
    }

    pub fn set_curve_preview(&mut self, patch: crate::CurvePreview) -> Result<(), crate::Invalid> {
        self.runtime
            .session_mut()
            .ok_or(crate::Invalid(
                "curve preview requires current session playback",
            ))?
            .set_curve_preview(patch)
    }

    pub fn set_track_gain_preview(
        &mut self,
        preview: crate::TrackGainPreview,
    ) -> Result<(), crate::Invalid> {
        self.runtime
            .session_mut()
            .ok_or(crate::Invalid(
                "track gain preview requires current session playback",
            ))?
            .set_track_gain_preview(preview)
    }

    pub fn set_live_parameter_preview(
        &mut self,
        batch: hex_lattice::NativeTransientBatch,
    ) -> Result<(), Invalid> {
        self.runtime
            .session_mut()
            .ok_or(Invalid("live parameter preview requires session playback"))?
            .set_live_parameter_preview(batch)
    }
    pub fn release_live_parameter_preview(&mut self) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.release_live_parameter_preview();
        }
    }
    pub fn clear_live_parameter_preview(&mut self) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.clear_live_parameter_preview();
        }
    }
    pub fn live_parameter_preview(&self) -> Option<hex_lattice::NativeTransientBatch> {
        self.runtime.session()?.live_parameter_preview()
    }

    /// True only for an explicitly armed, admitted Session-capable runtime.
    pub fn gain_recording_ready(&self, track: u64) -> bool {
        self.runtime
            .session()
            .is_some_and(|runtime| runtime.gain_recording_ready(track))
    }
    /// Apply an absolute fader override. Construction and validation never allocate here.
    pub fn set_gain_recording_override(&mut self, track: u64, gain: f32) -> Result<(), Invalid> {
        self.runtime
            .session_mut()
            .ok_or(Invalid("gain recording requires session playback"))?
            .set_gain_recording_override(track, gain)
    }
    pub fn clear_gain_recording_override(&mut self) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.clear_gain_recording_override();
        }
    }
    pub fn release_gain_recording_override(&mut self) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.release_gain_recording_override();
        }
    }
    /// Arrangement content frame, known Main delivery delay and actual content loop pass.
    /// Delivery delay excludes physical latency.
    pub fn gain_recording_clock(&self, track: u64) -> Option<(u64, u64, u64)> {
        self.runtime
            .session()
            .and_then(|runtime| runtime.gain_recording_clock(track))
    }
    /// True when any canonical track's Gain, Balance, or Return Send can record
    /// callback-timed automation without requiring `ArmGainRecording`.
    pub fn mixer_recording_ready(&self, track: u64, control: crate::MixerRecordingControl) -> bool {
        self.runtime
            .session()
            .is_some_and(|runtime| runtime.mixer_recording_ready(track, control))
    }
    pub fn mixer_recording_clock(
        &self,
        track: u64,
        control: crate::MixerRecordingControl,
    ) -> Option<(u64, u64, u64)> {
        self.runtime
            .session()
            .and_then(|runtime| runtime.mixer_recording_clock(track, control))
    }
    pub fn set_mixer_recording_override(
        &mut self,
        track: u64,
        control: crate::MixerRecordingControl,
        value: f32,
    ) -> Result<(), Invalid> {
        self.runtime
            .session_mut()
            .ok_or(Invalid("mixer recording requires session playback"))?
            .set_mixer_recording_override(track, control, value)
    }
    pub fn set_mixer_recording_override_with_release(
        &mut self,
        track: u64,
        control: crate::MixerRecordingControl,
        value: f32,
        release: crate::LiveOverrideRelease,
    ) -> Result<(), Invalid> {
        self.runtime
            .session_mut()
            .ok_or(Invalid("mixer recording requires session playback"))?
            .set_mixer_recording_override_with_release(track, control, value, release)
    }
    pub fn clear_mixer_recording_override(&mut self) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.clear_mixer_recording_override();
        }
    }
    pub fn release_mixer_recording_override(&mut self) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.release_mixer_recording_override();
        }
    }
    pub fn release_mixer_recording_override_target(
        &mut self,
        track: u64,
        control: crate::MixerRecordingControl,
    ) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.release_mixer_recording_override_target(track, control);
        }
    }
    pub fn flush_mixer_recording_override_target(
        &mut self,
        track: u64,
        control: crate::MixerRecordingControl,
    ) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.flush_mixer_recording_override_target(track, control);
        }
    }
    pub fn flush_mixer_recording_overrides_for_track(&mut self, track: u64) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.flush_mixer_recording_overrides_for_track(track);
        }
    }
    pub fn flush_all_mixer_recording_overrides(&mut self) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.flush_all_mixer_recording_overrides();
        }
    }
    pub fn active_mixer_override_count(&self) -> usize {
        self.runtime
            .session()
            .map_or(0, crate::SessionPlayback::active_mixer_override_count)
    }

    /// Set or smoothly release one transient post-node processor audition on
    /// the active graph. Retained effect tails are never command targets.
    pub fn select_processor_audition(
        &mut self,
        identity: crate::PostNodeIdentity,
        selection: Option<hex_lattice::ProcessorAuditionSelection>,
    ) -> bool {
        self.runtime
            .session_mut()
            .is_some_and(|runtime| runtime.select_processor_audition(identity, selection))
    }

    /// Transfer only a held transient selector from an instrument-release
    /// suffix after this graph has inherited its runtime successfully.
    pub fn transfer_processor_audition_from_release_tail(
        &mut self,
        identity: crate::PostNodeIdentity,
        selection: hex_lattice::ProcessorAuditionSelection,
    ) -> bool {
        self.runtime.session_mut().is_some_and(|runtime| {
            runtime.transfer_processor_audition_from_release_tail(identity, selection)
        })
    }

    pub fn processor_audition_is_active(
        &mut self,
        identity: crate::PostNodeIdentity,
        selection: hex_lattice::ProcessorAuditionSelection,
    ) -> bool {
        self.runtime
            .session_mut()
            .is_some_and(|runtime| runtime.processor_audition_is_active(identity, selection))
    }

    pub fn cancel_processor_audition(&mut self, identity: crate::PostNodeIdentity) -> bool {
        self.runtime
            .session_mut()
            .is_some_and(|runtime| runtime.cancel_processor_audition(identity))
    }

    /// Hard-clear transient audition state at an ownership/lifecycle boundary.
    /// Session residual tails are included because they can continue processing
    /// after their original route is replaced.
    pub fn cancel_all_processor_auditions(&mut self) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.cancel_all_processor_auditions();
        }
    }

    /// Clear auditions from residual effect chains transferred into this
    /// candidate after a successful graph handoff. The active route chains are
    /// left intact so compatible live audition requests survive parameter previews.
    pub fn cancel_retired_processor_auditions(&mut self) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.cancel_retired_processor_auditions();
        }
    }

    pub fn session_capability(&self) -> SessionCapability {
        match &self.runtime {
            PlaybackRuntime::Session(_) => SessionCapability::Available,
            PlaybackRuntime::Unavailable(error) => SessionCapability::Unavailable(*error),
        }
    }

    pub const fn session_capability_status(&self) -> SessionCapabilityStatus {
        match &self.runtime {
            PlaybackRuntime::Session(_) => SessionCapabilityStatus::Available,
            PlaybackRuntime::Unavailable(
                crate::SessionPlaybackError::SessionTempoUnavailable(_)
                | crate::SessionPlaybackError::TempoConversion,
            ) => SessionCapabilityStatus::TimingUnavailable,
            PlaybackRuntime::Unavailable(crate::SessionPlaybackError::Allocation) => {
                SessionCapabilityStatus::AllocationFailed
            }
            PlaybackRuntime::Unavailable(
                crate::SessionPlaybackError::RevisionTrackMismatch
                | crate::SessionPlaybackError::RevisionSampleRateMismatch,
            ) => SessionCapabilityStatus::RevisionMismatch,
            PlaybackRuntime::Unavailable(_) => SessionCapabilityStatus::RuntimeUnavailable,
        }
    }

    pub(super) fn metronome_supported(&self) -> bool {
        self.prepared_revision.is_some()
            && self.metronome.is_some()
            && self
                .runtime
                .session()
                .is_some_and(|runtime| !runtime.is_linear_arrangement_export())
    }

    /// Update the monitor mix independently of the transport toggle and project.
    pub fn set_metronome_settings(&mut self, settings: MetronomeSettings) {
        if let Some(metronome) = self.metronome.as_mut() {
            metronome.set_settings(settings);
        }
    }

    /// Route the built-in click separately for a native render span of up to
    /// [`METRONOME_BLOCK_FRAMES`]. If true, finish before a graph swap.
    pub fn begin_monitor_click(&mut self, frames: usize) -> bool {
        self.metronome
            .as_mut()
            .is_some_and(|click| click.begin_monitor(frames))
    }

    /// Consume that span's post-latency mono click and restore normal mixing.
    pub fn finish_monitor_click(&mut self, output: &mut [f32]) {
        if let Some(click) = self.metronome.as_mut() {
            click.finish_monitor(output);
        }
    }

    /// Last admitted transient click state, independent of project history.
    pub fn metronome_enabled(&self) -> bool {
        self.metronome
            .as_ref()
            .is_some_and(|metronome| metronome.enabled())
    }

    /// Preserve only the transient click toggle across an accepted fresh seek
    /// of this exact prepared source, resetting its sample tail. The caller
    /// must separately prove the same project context and publication fence.
    /// Transport, route ownership and reconstructed DSP history are untouched.
    /// Unsupported or different-source recipients retain their own state.
    pub fn inherit_metronome_for_fresh_seek(&mut self, previous: &Self) {
        let same_source = match (&self.prepared_revision, &previous.prepared_revision) {
            (Some(next), Some(old)) => Arc::ptr_eq(next, old),
            _ => false,
        };
        if !same_source || !previous.metronome_supported() {
            return;
        }
        self.inherit_metronome_toggle(previous.metronome_enabled());
    }

    /// Preserve only the transient click toggle across an accepted same-project
    /// stopped or fresh runtime replacement (for example a stopped arrangement
    /// edit, stopped VST3 restore, or verified-to-ordinary handoff), resetting
    /// its sample tail. Callers must separately prove the same project context.
    pub fn inherit_metronome_toggle(&mut self, enabled: bool) {
        if !self.metronome_supported() {
            return;
        }
        if let Some(metronome) = self.metronome.as_mut() {
            metronome.set_enabled(enabled);
            metronome.reset();
        }
    }

    /// At an accepted, same-project fresh seek, release old authored gates on
    /// any exact retained foreign instrument. The destination owns transport
    /// and all internal DSP history. Call only after the final publication
    /// decision, while the predecessor still owns its accepted note ledger.
    pub fn cut_retained_foreign_gates_for_fresh_seek(&mut self, previous: &mut Self) {
        if let (Some(next), Some(old)) =
            (self.runtime.session_mut(), previous.runtime.session_mut())
        {
            next.cut_retained_foreign_gates_from(old);
        }
    }

    /// At an accepted quantized Arrangement jump between compatible playing
    /// graphs, adopt `previous`'s warm DSP chains, PDC delay rings, live
    /// instrument release tails, metronome latency ring, and monotonic
    /// performance clock, seeding a click-free pre-FX seam crossfade.
    ///
    /// Returns `true` when warm state was adopted (so the caller should keep
    /// its audible-position delay history continuous instead of clearing it).
    pub fn adopt_warm_state_for_quantized_jump(&mut self, previous: &mut Self) -> bool {
        let adopted = match (self.runtime.session_mut(), previous.runtime.session_mut()) {
            (Some(next), Some(old)) => next.adopt_warm_state_for_quantized_jump(old),
            _ => false,
        };
        if adopted
            && self.metronome_supported()
            && previous.metronome_supported()
            && let (Some(dst), Some(src)) = (self.metronome.as_mut(), previous.metronome.as_ref())
        {
            dst.inherit_for_quantized_jump(src);
        }
        adopted
    }

    pub(super) fn reset_metronome(&mut self) {
        if let Some(metronome) = self.metronome.as_mut() {
            metronome.reset();
        }
    }

    pub(super) fn mix_metronome(&mut self, start: u64, playing: bool, output: &mut [Frame]) {
        if !playing {
            self.reset_metronome();
            return;
        }
        if let (Some(metronome), Some(revision)) = (&mut self.metronome, &self.prepared_revision) {
            metronome.mix(
                revision.session().timing(),
                revision.session().meter_map(),
                start,
                self.runtime.session().map_or_else(
                    || self.project.loop_region(),
                    |runtime| runtime.active_loop_region(),
                ),
                output,
            );
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.project.sample_rate()
    }

    /// Control-side immutable prepared PCM source facts; these are not page or
    /// native publication authority. Legacy graphs without a complete prepared
    /// revision return an explicit refusal rather than incomplete dependencies.
    pub fn streamed_sources_on_control(
        &self,
    ) -> Result<impl Iterator<Item = &crate::StreamedSourceMetadata>, Invalid> {
        Ok(self
            .prepared_revision
            .as_ref()
            .ok_or(Invalid("prepared source inventory unavailable"))?
            .streamed_sources())
    }
    /// Complete typed dependency inventory for ordinary native publication.
    /// Actual catalog leases are checked by the output's existing domain owner.
    pub fn stream_resources_on_control(
        &self,
    ) -> Result<impl Iterator<Item = crate::StreamResourceMetadata> + '_, Invalid> {
        let revision = self
            .prepared_revision
            .as_ref()
            .ok_or(Invalid("prepared source inventory unavailable"))?;
        Ok(revision
            .streamed_sources()
            .cloned()
            .map(crate::StreamResourceMetadata::Audio)
            .chain(
                revision
                    .scalar_automation_bindings()
                    .map(|binding| crate::StreamResourceMetadata::Scalar(binding.source.clone())),
            ))
    }

    /// Whether any Arrangement or Session source needs the streamed page
    /// provider. Cached by the prepared revision, not rescanned per block.
    pub fn contains_streamed_sources(&self) -> bool {
        self.prepared_revision.as_ref().map_or_else(
            || self.project.contains_streamed_sources(),
            |revision| revision.contains_streamed_sources(),
        )
    }

    /// Arrangement cursor used by the existing native timeline and seek API.
    pub fn position(&self) -> u64 {
        self.runtime
            .session()
            .map_or(self.position, |runtime| runtime.arrangement_frame())
    }

    /// Session-owned Arrangement loop state, unavailable for legacy playback.
    pub fn arrangement_loop_state(&self) -> Option<crate::session_playback::ArrangementLoopState> {
        self.runtime
            .session()
            .map(|runtime| runtime.arrangement_loop_state())
    }

    /// Frames by which Main output trails the scheduled content frame: the
    /// graph's pre-Main compensation plus declared Main processor latency.
    pub fn main_output_latency_frames(&self) -> u32 {
        self.runtime.session().map_or_else(
            || self.project.main_latency_frames(),
            |runtime| runtime.main_output_latency_frames(),
        )
    }

    /// Monotonic render clock, independent of Arrangement loop wrapping.
    pub fn performance_frame(&self) -> u64 {
        self.runtime
            .session()
            .map_or(self.performance_frame, |runtime| {
                runtime.performance_frame()
            })
    }

    /// Callback-owned boundary for a prepared quantized seek. The caller keeps
    /// the current graph rendering until this frame, then installs the fresh
    /// preroll candidate using ordinary seek discontinuity semantics.
    pub fn quantized_seek_frame(
        &self,
        quantization: crate::LaunchQuantization,
    ) -> Result<u64, Invalid> {
        self.launch_boundary(quantization).map(|(frame, _)| frame)
    }

    /// The frame and exact musical position of the next global launch.
    pub fn launch_boundary(
        &self,
        quantization: crate::LaunchQuantization,
    ) -> Result<(u64, hex_project::BeatTime), Invalid> {
        self.runtime
            .session()
            .ok_or(Invalid("quantized seek requires prepared session timing"))?
            .scheduled_at(quantization)
            .map_err(|error| Invalid(error.diagnostic_message()))
    }

    /// Project a pending recording against this graph's performance clock.
    pub fn recording_start(
        &self,
        start: impl Into<crate::session_playback::recording_clock::Start>,
        epoch: u64,
    ) -> Option<crate::session_playback::recording_clock::Boundary> {
        let start = start.into();
        self.runtime
            .session()?
            .recording_start(
                start.grid,
                epoch,
                start.earliest.max(self.performance_frame()),
            )
            .ok()
    }

    /// Reserve the armed tracks together. A stop, seek or graph cut in
    /// progress has priority over the new recording.
    pub fn transfer_recording_routes(
        &mut self,
        tracks: &[u64],
        start: impl Into<crate::session_playback::recording_clock::Start>,
    ) -> Result<(), PlaybackActionError> {
        if self.pending_transport_fade().is_some() || self.device_insert_cut_pending() {
            return Err(PlaybackActionError::Session(
                crate::SessionPlaybackError::InvalidCommand,
            ));
        }
        self.runtime
            .session_mut()
            .ok_or(PlaybackActionError::SessionNotPrepared)?
            .transfer_recording_routes(tracks, start)
            .map_err(PlaybackActionError::Session)
    }

    /// Mark a DeviceInsert publication for a direct effect insert, power change
    /// or removal on the installed project.
    /// The output must still verify the predecessor, taps and actual delay.
    pub fn mark_recording_effect_insert_on_control(&mut self, previous: &PreparedRevision) {
        let Some(runtime) = self.runtime.session_mut() else {
            return;
        };
        runtime.handoff_policy.recording_effect_insert = self.project.loop_region()
            == previous.arrangement().loop_region()
            && self.project.sample_rate() == previous.arrangement().sample_rate()
            && runtime
                .prepared_revision()
                .session()
                .timing()
                .same_map(previous.session().timing());
    }

    /// Reserve pass-local timing on the control thread before publication.
    pub fn retain_recording_input_on_control(
        &mut self,
        track: hex_project::TrackId,
        frames: u32,
    ) -> Result<(), Invalid> {
        self.runtime
            .session_mut()
            .ok_or(Invalid("track delay requires session playback"))?
            .retain_recording_input_on_control(track, frames)
    }

    /// The worker staged a direct effect edit without changing the recording timeline.
    pub fn recording_effect_insert(&self) -> bool {
        self.runtime
            .session()
            .is_some_and(|runtime| runtime.handoff_policy.recording_effect_insert)
    }

    /// Called only for a worker-confirmed toggle of the existing saved loop.
    /// A later install must still check this source against the live output.
    pub fn mark_recording_loop_toggle_on_control(
        &mut self,
        previous: &PreparedRevision,
        source: RecordingLoopSource,
        next: crate::AudioSourceContext,
    ) {
        let Some(runtime) = self.runtime.session_mut() else {
            return;
        };
        let old_loop = previous.arrangement().loop_region();
        let new_loop = self.project.loop_region();
        runtime.handoff_policy.recording_edit = old_loop
            .zip(new_loop)
            .filter(|(old, new)| {
                old.start() == new.start()
                    && old.end() == new.end()
                    && old.enabled() != new.enabled()
                    && runtime.handoff_policy.transient_loop.is_none()
                    && source.context.project_generation == next.project_generation
                    && source.context.editor_revision.checked_add(1) == Some(next.editor_revision)
                    && source.audio_revision != 0
                    && source.output_identity != 0
            })
            .map(|_| RecordingEdit::Loop(source));
    }

    /// Proposed predecessor for a saved loop toggle, not an output acknowledgment.
    pub fn recording_loop_source(&self) -> Option<RecordingLoopSource> {
        match self.runtime.session()?.handoff_policy.recording_edit? {
            RecordingEdit::Loop(source) => Some(source),
            RecordingEdit::Mix(_) => None,
        }
    }

    /// Only a worker-confirmed track mix change may use this handoff. The
    /// callback still checks the exact source, recording taps and latency.
    pub fn mark_recording_mix_on_control(
        &mut self,
        previous: &PreparedRevision,
        source: RecordingEditSource,
        next: crate::AudioSourceContext,
    ) {
        let Some(runtime) = self.runtime.session_mut() else {
            return;
        };
        runtime.handoff_policy.recording_edit = (source.context.project_generation
            == next.project_generation
            && source.context.editor_revision.checked_add(1) == Some(next.editor_revision)
            && source.audio_revision != 0
            && source.output_identity != 0
            && self.project.sample_rate() == previous.arrangement().sample_rate()
            && self.project.loop_region() == previous.arrangement().loop_region()
            && runtime
                .prepared_revision()
                .session()
                .timing()
                .same_map(previous.session().timing()))
        .then_some(RecordingEdit::Mix(source));
    }

    pub fn recording_mix_source(&self) -> Option<RecordingEditSource> {
        match self.runtime.session()?.handoff_policy.recording_edit? {
            RecordingEdit::Mix(source) => Some(source),
            RecordingEdit::Loop(_) => None,
        }
    }

    /// Actual graph-local audition loop; independent of the saved loop marker.
    pub fn section_loop(&self) -> Option<hex_project::LoopRegion> {
        self.runtime
            .session()
            .and_then(|runtime| runtime.handoff_policy.transient_loop)
    }

    /// Configured content-clock law for a control-side automation capture.
    /// Includes a transient section loop and excludes loops during linear export.
    /// A first-pass origin at/after its end still advances linearly, following
    /// the renderer's absolute-seek rule. This read-only fact grants no capture
    /// admission: the caller must fence the exact output, source and transport
    /// epoch through the existing delivered-input endpoint.
    pub fn automation_capture_loop(&self) -> Option<hex_project::LoopRegion> {
        self.runtime.session().map_or_else(
            || self.project.loop_region().filter(|region| region.enabled()),
            |runtime| runtime.loop_region(),
        )
    }

    /// True after the legacy monotonic clock reached its representable limit.
    /// Finite Arrangement playback continues, while Session promotion refuses.
    pub fn performance_clock_exhausted(&self) -> bool {
        self.performance_clock_exhausted
    }

    pub fn playing(&self) -> bool {
        self.runtime
            .session()
            .map_or(self.playing, |runtime| runtime.playing())
    }

    /// Opaque Session route-state stamp. It changes only when displayed route
    /// state or its musical reanchor changes, and wraps; compare for equality.
    pub fn session_route_state_generation(&self) -> u64 {
        self.runtime
            .session()
            .map_or(0, |runtime| runtime.route_state_generation())
    }

    /// Number of Session route entries in project order, or zero when Session
    /// playback is unavailable or this wrapper uses legacy Arrangement playback.
    pub fn session_route_count(&self) -> usize {
        self.runtime
            .session()
            .map_or(0, |runtime| runtime.route_count())
    }

    /// Effective Session clock translation for revision-bound route observers.
    pub fn session_clock_anchor(&self) -> Option<crate::SessionClockAnchor> {
        self.runtime
            .session()
            .and_then(|runtime| runtime.clock_anchor())
    }

    /// The console scene that is morphing and how far it is, from `0.0` to `1.0`.
    pub fn scene_morph(&self) -> Option<(hex_project::SceneId, f32)> {
        self.runtime.session()?.scene_morph()
    }

    /// Read one Session route without allocation.
    pub fn session_route_status(&self, index: usize) -> Option<crate::SessionRouteStatus> {
        self.runtime
            .session()
            .and_then(|runtime| runtime.route_status(index))
    }

    /// Drain committed applied Session route transitions in FIFO order without
    /// allocation. Returns `true` if the runtime's bounded transition log
    /// overflowed since the previous drain.
    pub fn drain_applied_session_route_transitions(
        &mut self,
        visit: impl FnMut(crate::AppliedSessionRouteTransition),
    ) -> bool {
        self.runtime
            .session_mut()
            .is_some_and(|runtime| runtime.drain_applied_route_transitions(visit))
    }
}
