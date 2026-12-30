//! `WorkerAudioSink` trait adapter delegating to `NativeAudioSink` submodules.

use super::*;

impl WorkerAudioSink for NativeAudioSink {
    fn confirms_device_inserts(&self) -> bool {
        true
    }

    fn confirms_verified_device_inserts(&self) -> bool {
        self.output.is_some() && self.lifecycle.output_generation.is_some()
    }

    fn verified_hosted_predecessor_ready(
        &mut self,
        context: AudioSourceContext,
    ) -> Result<bool, &'static str> {
        self.verified_edit_predecessor_ready(context)
    }

    fn verified_tempo_playing(&mut self) -> bool {
        self.output
            .as_mut()
            .and_then(|output| output.publication.control())
            .is_some_and(|control| control.status.playing.load(Acquire))
    }

    fn begin_verified_graph_edit(
        &mut self,
        attempt: hex_session::service::VerifiedGraphEditAttempt,
    ) -> Result<(), String> {
        self.begin_verified_edit(attempt)
    }

    fn finish_verified_graph_edit(
        &mut self,
        attempt: &hex_session::service::VerifiedGraphEditAttempt,
        installed: bool,
    ) {
        self.finish_verified_edit(attempt, installed);
    }

    fn device_insert_receipt(
        &mut self,
        submission: hex_session::service::ResidentGraphSubmission,
    ) -> Option<Box<dyn hex_session::service::DeviceInsertAudioReceipt>> {
        self.retain_device_insert_receipt(submission)
    }

    fn offer_device_insert_consent(
        &mut self,
        submission: hex_session::service::ResidentGraphSubmission,
    ) -> Option<std::time::Instant> {
        self.offer_resident_device_insert_consent(submission)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn retiring_editor_replay_ready(&self) -> bool {
        self.plugins.retiring_editor_replay_ready()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn prepare_retiring_editor_replay_restore(
        &mut self,
        context: AudioSourceContext,
    ) -> Result<bool, String> {
        self.sink_prepare_retiring_editor_replay_restore(context)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn retiring_editor_close_blocker(
        &self,
    ) -> Option<hex_session::service::RetiringEditorCloseBlocker> {
        self.sink_retiring_editor_close_blocker()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn prepare_plugin_editor_close(
        &mut self,
        context: AudioSourceContext,
        attempt: &std::sync::Weak<hex_session::service::PluginEditorCloseAttempt>,
    ) -> hex_session::service::PluginEditorCloseAdmission {
        self.sink_prepare_plugin_editor_close(context, attempt)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn next_retiring_editor_replay(&mut self) -> Option<hex_session::service::RetiringEditorBatch> {
        self.plugins.next_retiring_editor_replay()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn capture_retiring_editor_replay(
        &mut self,
        batch: &hex_session::service::RetiringEditorBatch,
        mode: hex_session::service::RetiringEditorReplayMode<'_>,
    ) -> Result<hex_session::service::PluginParameterCapture, String> {
        self.sink_capture_retiring_editor_replay(batch, mode)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn finish_retiring_editor_replay(
        &mut self,
        batch: &hex_session::service::RetiringEditorBatch,
        disposition: hex_session::service::RetiringEditorReplayDisposition,
    ) -> Result<hex_session::service::RetiringEditorReplayCompletion, String> {
        self.sink_finish_retiring_editor_replay(batch, disposition)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn accept_retiring_editor_batch(
        &mut self,
        batch: &hex_session::service::RetiringEditorBatch,
    ) -> Result<(), String> {
        self.plugins
            .accept_retiring_editor_batch(batch)
            .map_err(str::to_owned)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn plugin_parameter_requires_stopped_restore(
        &mut self,
        context: AudioSourceContext,
        origin: hex_session::device_gesture::PluginParameterOrigin,
    ) -> Result<bool, String> {
        self.sink_plugin_parameter_requires_stopped_restore(context, origin)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn prepare_plugin_editor_recording(
        &mut self,
        input: hex_session::service::PluginEditorRecordingInput,
    ) -> Result<hex_session::service::PluginParameterObservation, String> {
        self.sink_prepare_plugin_editor_recording(input)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn start_plugin_editor_recording(
        &mut self,
        key: hex_session::device_gesture::GestureKey,
    ) -> Result<(), String> {
        self.sink_start_plugin_editor_recording(key)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn cancel_plugin_editor_recording(
        &mut self,
        key: hex_session::device_gesture::GestureKey,
    ) -> bool {
        self.plugins.cancel_editor_recording(key)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn take_plugin_parameter_observation(
        &mut self,
    ) -> Option<hex_session::service::PluginParameterObservation> {
        self.plugins.take_parameter_observation()
    }

    fn set_curve_preview(
        &mut self,
        context: AudioSourceContext,
        key: hex_session::device_gesture::GestureKey,
        patch: hex_engine::CurvePreview,
    ) -> bool {
        self.sink_set_live_parameter_preview(
            context,
            key,
            hex_audio::live_parameter_preview::Value::Curve(patch),
        )
    }

    fn resident_transport_epoch(&mut self) -> Option<u64> {
        let control = self.output.as_mut()?.publication.control()?;
        Some(
            control
                .status
                .transport_epoch
                .load(std::sync::atomic::Ordering::Acquire),
        )
    }

    fn bound_recording_active(&mut self) -> bool {
        self.output
            .as_mut()
            .and_then(|output| output.publication.control())
            .is_some_and(|control| control.status.bound_recording_active())
    }

    fn set_track_gain_preview(
        &mut self,
        context: AudioSourceContext,
        key: hex_session::device_gesture::GestureKey,
        gain: hex_engine::TrackGainPreview,
    ) -> bool {
        self.sink_set_live_parameter_preview(
            context,
            key,
            hex_audio::live_parameter_preview::Value::TrackGain(gain),
        )
    }

    fn set_live_parameter_preview(
        &mut self,
        context: AudioSourceContext,
        key: hex_session::device_gesture::GestureKey,
        batch: hex_engine::NativeTransientBatch,
    ) -> bool {
        self.sink_set_live_parameter_preview(context, key, batch.into())
    }

    fn clear_live_parameter_preview(
        &mut self,
        context: AudioSourceContext,
        key: hex_session::device_gesture::GestureKey,
    ) -> bool {
        self.sink_clear_live_parameter_preview(context, key)
    }

    fn has_live_parameter_preview(&self, key: hex_session::device_gesture::GestureKey) -> bool {
        self.sink_has_live_parameter_preview(key)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn prepare_plugin_parameter_gesture(
        &mut self,
        input: hex_session::service::PluginParameterGestureInput<'_>,
    ) -> Result<
        hex_session::service::PluginParameterGestureResult,
        hex_session::service::PluginParameterGestureError,
    > {
        self.sink_prepare_plugin_parameter_gesture(input)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn confirm_plugin_parameter_publication(
        &mut self,
        context: AudioSourceContext,
        acceptance: hex_session::service::ResidentPublicationAcceptance,
    ) -> Result<(), hex_session::service::PluginParameterGestureError> {
        self.sink_confirm_plugin_parameter_publication(context, acceptance)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn finish_plugin_parameter_commit(
        &mut self,
        context: AudioSourceContext,
        key: hex_session::device_gesture::GestureKey,
        sequence: u64,
        accepted: bool,
    ) {
        self.plugins
            .finish_parameter_gesture(context, key, sequence, accepted);
    }

    fn confirm_source_effect_publication(
        &mut self,
        context: AudioSourceContext,
        acceptance: hex_session::service::ResidentPublicationAcceptance,
    ) -> Result<(), String> {
        self.confirm_resident_edit_publication(context, acceptance, "source edit")
    }

    fn source_page_retry_predecessor(
        &mut self,
        failed: hex_session::service::ResidentGraphSubmission,
    ) -> Option<hex_session::service::ResidentRuntimeLoop> {
        self.reclaim_missed_source_publication(failed)
    }

    fn confirm_resident_tempo_edit(
        &mut self,
        context: AudioSourceContext,
        acceptance: hex_session::service::ResidentPublicationAcceptance,
    ) -> Result<hex_session::service::ResidentTempoEditOutcome, String> {
        self.confirm_tempo_cut(context, acceptance)
    }

    fn resident_publication_readiness(
        &mut self,
    ) -> hex_session::service::ResidentPublicationReadiness {
        NativeAudioSink::resident_publication_readiness(self)
    }

    fn resident_observation_available(&mut self) -> bool {
        self.fresh_observation_available()
    }

    fn capture_plugin_states(
        &mut self,
        input: hex_session::service::PluginStateCaptureInput<'_>,
    ) -> Result<Vec<hex_session::service::PluginStateCapture>, String> {
        self.capture_current_plugin_states(input)
    }

    fn finish_plugin_state_save(&mut self, context: AudioSourceContext, saved: bool) {
        self.finish_current_plugin_state_save(context, saved);
    }

    fn begin_request(&mut self, cancellation: hex_session::service::RequestCancellation) {
        self.request_cancellation = Some(cancellation);
    }

    fn finish_resident_effect_edit(&mut self, context: AudioSourceContext, accepted: bool) {
        self.sink_finish_resident_effect_edit(context, accepted);
    }

    fn plugin_state_restore_pending(&self, context: AudioSourceContext) -> bool {
        self.plugins.hold_reopen(context)
    }

    fn plugin_state_restore_ready(&self) -> Option<AudioSourceContext> {
        self.plugins.reopen_ready().filter(|_| {
            self.desired
                .as_ref()
                .is_some_and(|source| source.audio_mode() == DocumentAudioMode::Resident)
        })
    }

    fn finish_plugin_state_restore(
        &mut self,
        context: AudioSourceContext,
        result: Result<(), &str>,
    ) {
        self.sink_finish_plugin_state_restore(context, result);
    }

    fn prepare_stopped_playback_restore(
        &mut self,
        context: AudioSourceContext,
    ) -> Result<Option<bool>, String> {
        let Some(output) = self.output.as_mut() else {
            return Ok(None);
        };
        self.plugins.prepare_restore(output, context)
    }

    fn stopped_playback_restore_ready(&self) -> bool {
        self.plugins.restore_ready()
    }

    fn cancel_stopped_playback_restore(&mut self) {
        self.plugins.cancel_restore(
            self.output
                .as_mut()
                .and_then(|output| output.publication.control()),
        );
    }

    fn prepare_plugin_effect(
        &mut self,
        input: hex_session::service::PluginEffectPreparation<'_>,
    ) -> Result<hex_session::service::PluginEffectPreparationState, String> {
        self.sink_prepare_plugin_effect(input)
    }

    fn plugin_effect_ready(&self) -> bool {
        self.plugins.ready()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn toggle_plugin_editor(&mut self, generation: u64, device: u64) -> Result<(), String> {
        if self.output.is_none() {
            return Err("native output unavailable".into());
        }
        self.plugins.toggle_editor(generation, device)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn plugin_editor_ready(&self) -> bool {
        self.plugins.editor_ready()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn take_plugin_editor_result(&mut self, generation: u64) -> Option<Result<bool, String>> {
        self.plugins.take_editor_result(generation)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn query_plugin_parameters(
        &mut self,
        query: hex_session::service::PluginParameterQuery,
    ) -> Result<(), String> {
        let control = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .ok_or("native output unavailable")?;
        self.plugins.query_parameters(control, query)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn plugin_parameters_ready(&self) -> bool {
        self.plugins.parameters_ready()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn take_plugin_parameters(&mut self) -> Option<hex_session::service::PluginParameterResult> {
        self.plugins.take_parameters()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn query_plugin_parameter_conversion(
        &mut self,
        query: hex_session::service::PluginParameterConversionQuery,
    ) -> Result<(), String> {
        let control = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .ok_or("native output unavailable")?;
        self.plugins.query_parameter_conversion(control, query)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn plugin_parameter_conversion_ready(&self) -> bool {
        self.plugins.parameter_conversion_ready()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn take_plugin_parameter_conversion(
        &mut self,
    ) -> Option<hex_session::service::PluginParameterConversionResult> {
        let output = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .and_then(|control| control.output_identity());
        self.plugins.take_parameter_conversion(output)
    }

    fn finish_plugin_effect(
        &mut self,
        control: &Arc<hex_session::service::PluginEffectControl>,
        accepted: bool,
    ) {
        self.plugins.finish(control, accepted);
    }

    fn prepare_resident_effects(
        &mut self,
        input: hex_session::service::ResidentEffectPreparation<'_>,
        prepare: &mut dyn FnMut(
            &hex_engine::AudioCandidateEffects<'_, '_>,
        )
            -> Result<hex_engine::PreparedRevision, hex_engine::Invalid>,
    ) -> Result<Option<hex_engine::PreparedRevision>, String> {
        self.sink_prepare_resident_effects(input, prepare)
    }

    fn can_reuse_resident_effects_for_incremental(
        &mut self,
        input: hex_session::service::ResidentEffectPreparation<'_>,
        current: &hex_engine::PreparedRevision,
    ) -> Result<bool, String> {
        self.sink_can_reuse_resident_effects_for_incremental(input, current)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn prepare_saved_verified_effects(
        &mut self,
        input: hex_session::service::ResidentEffectPreparation<'_>,
        prepare: &mut dyn FnMut(
            &hex_engine::AudioCandidateEffects<'_, '_>,
        )
            -> Result<hex_engine::PreparedRevision, hex_engine::Invalid>,
    ) -> Result<hex_engine::PreparedRevision, String> {
        self.plugins.prepare_saved_verified_effects(input, prepare)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn prepare_verified_effects(
        &mut self,
        input: hex_session::service::ResidentEffectPreparation<'_>,
        attempt: Option<&hex_session::service::VerifiedGraphEditAttempt>,
        prepare: &mut dyn FnMut(
            &hex_engine::AudioCandidateEffects<'_, '_>,
        )
            -> Result<hex_engine::PreparedRevision, hex_engine::Invalid>,
    ) -> Result<hex_engine::PreparedRevision, String> {
        self.sink_prepare_verified_effects(input, attempt, prepare)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn begin_stopped_foreign_history(
        &mut self,
        predecessor: hex_session::service::ResidentGraphSubmission,
        context: AudioSourceContext,
    ) -> Result<bool, String> {
        self.sink_begin_stopped_foreign_history(predecessor, context)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn confirm_stopped_foreign_history(
        &mut self,
        context: AudioSourceContext,
        accepted: hex_session::service::ResidentPublicationAcceptance,
    ) -> Result<(), String> {
        self.sink_confirm_stopped_foreign_history(context, accepted)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn received_foreign_program_on_control(
        &mut self,
        binding: hex_audio::plugin_effects::EffectBinding,
    ) -> hex_engine::ForeignProgramFrontier {
        self.sink_received_foreign_program_on_control(binding)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn prepare_offline_bounce(
        &mut self,
        input: hex_session::service::ResidentEffectPreparation<'_>,
        control: &hex_export::ExportControl,
    ) -> Result<Option<Box<dyn hex_session::service::OfflineBounceSource>>, String> {
        self.sink_prepare_offline_bounce(input, control)
    }

    fn ordinary_source_reservation(&self) -> Option<hex_session::SourcePlanReservation> {
        if !self.worker_owned_resident_graphs {
            return None;
        }
        self.policy
            .as_ref()
            .ok()
            .map(|_| AudioPolicy::source_reservation())
    }

    fn prepare_resident_file_metadata(
        &mut self,
        input: hex_session::service::ResidentFileInput<'_>,
    ) -> Result<Option<hex_session::service::ResidentFileMetadata>, String> {
        self.sink_prepare_resident_file_metadata(input)
    }

    fn streamed_exporter(&self) -> Option<hex_session::service::StreamedExporter> {
        Some(crate::streamed_export::render)
    }

    fn streamed_bouncer(&self) -> Option<hex_session::StreamedBouncer> {
        Some(crate::streamed_export::bounce)
    }

    fn prepare_scene_pages(
        &self,
        prepared: &hex_engine::PreparedRevision,
        files: &hex_session::service::ResidentFileSet,
        scene: hex_session::service::MetronomeScene,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Box<dyn hex_session::service::ScenePages>, String> {
        crate::streamed_export::scene_pages(prepared, files, scene, cancel)
    }

    fn resident_file_seek_preparer(
        &self,
    ) -> Option<hex_session::service::ResidentFileSeekPreparer> {
        Some(crate::streamed_export::prepare_resident_seek)
    }

    fn resident_file_seek_storage_bytes(
        &self,
        prepared: &hex_engine::PreparedRevision,
        sources: &hex_session::service::ResidentFileSet,
    ) -> Result<usize, String> {
        crate::streamed_export::resident_seek_storage_bytes(prepared, sources)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn running_resident_power_off(
        &mut self,
        context: AudioSourceContext,
        owner: hex_engine::ProcessorChainOwner,
        device: u64,
    ) -> Result<Option<hex_session::service::ResidentRunningPowerOff>, String> {
        self.sink_running_resident_power_off(context, owner, device)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn running_resident_main_power_on(
        &mut self,
        context: AudioSourceContext,
        device: u64,
    ) -> Option<hex_session::service::ResidentGraphSubmission> {
        self.sink_running_resident_main_power_on(context, device)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn running_resident_return_power_on(
        &mut self,
        context: AudioSourceContext,
        owner: hex_engine::ProcessorChainOwner,
        device: u64,
    ) -> Option<hex_session::service::ResidentGraphSubmission> {
        self.sink_running_resident_return_power_on(context, owner, device)
    }

    fn resident_playing(&mut self) -> bool {
        self.sink_resident_playing()
    }

    fn stopped_resident_power_fence(
        &mut self,
        context: AudioSourceContext,
        device: u64,
    ) -> Result<Option<hex_session::service::ResidentFreshRuntimeFence>, String> {
        self.sink_stopped_resident_power_fence(context, device)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn stopped_resident_return_power_on_fence(
        &mut self,
        context: AudioSourceContext,
        owner: hex_engine::ProcessorChainOwner,
        device: u64,
    ) -> Result<Option<hex_session::service::ResidentFreshRuntimeFence>, String> {
        self.sink_stopped_resident_return_power_on_fence(context, owner, device)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn stopped_resident_effect_history_fence(
        &mut self,
        context: AudioSourceContext,
        owner: hex_engine::ProcessorChainOwner,
        device: u64,
    ) -> Option<hex_session::service::ResidentFreshRuntimeFence> {
        self.sink_stopped_resident_effect_history_fence(context, owner, device)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn running_resident_effect_history_source(
        &mut self,
        context: AudioSourceContext,
        owner: hex_engine::ProcessorChainOwner,
        device: u64,
    ) -> Option<hex_session::service::ResidentGraphSubmission> {
        self.sink_running_resident_effect_history_source(context, owner, device)
    }

    fn resident_runtime_loop(
        &mut self,
        context: AudioSourceContext,
    ) -> Result<Option<hex_session::service::ResidentRuntimeLoop>, String> {
        self.current_runtime_loop(context)
    }

    fn device_automation_source(
        &mut self,
        context: AudioSourceContext,
        target: hex_session::service::DeviceCaptureTarget,
        unarmed_native_submission: Option<hex_session::service::ResidentGraphSubmission>,
    ) -> Result<Option<hex_session::service::DeviceAutomationSource>, String> {
        self.sink_device_automation_source(context, target, unarmed_native_submission)
    }

    fn verified_track_gain_source(
        &mut self,
        source: Arc<hex_session::service::VerifiedTrackGainSource>,
    ) {
        self.receive_verified_gain(source);
    }

    fn verified_device_parameter_source(
        &mut self,
        source: Arc<hex_session::service::VerifiedDeviceParameterSource>,
    ) {
        self.receive_verified_device(source);
    }

    fn verified_clip_move_update(
        &mut self,
        update: hex_session::service::VerifiedClipMoveUpdate,
    ) -> bool {
        self.verified
            .clip_control
            .receive(self.desired.as_ref(), update)
    }

    fn verified_arrangement_gain_update(
        &mut self,
        update: hex_session::service::VerifiedArrangementGainUpdate,
    ) -> bool {
        self.receive_verified_arrangement_gain(update)
    }

    fn verified_arrangement_play_start_update(
        &mut self,
        update: hex_session::service::VerifiedArrangementPlayStartUpdate,
    ) -> bool {
        self.receive_verified_arrangement_play_start(update)
    }

    fn resident_publication_enabled(&self) -> bool {
        self.worker_owned_resident_graphs
    }

    fn resident_admission(
        &self,
    ) -> [hex_engine::native_device_resources::DeviceResourceAdmission<'_>; 3] {
        self.resident_inventory()
    }

    fn prepare_paused_input_monitor(
        &mut self,
        request: hex_session::service::PausedInputMonitorRequest,
        revision: &Arc<hex_engine::PreparedRevision>,
        resources: &hex_engine::native_device_resources::PreparedDeviceResources,
        admit: &mut dyn FnMut(
            &[hex_engine::native_device_resources::DeviceResourceAdmission<'_>],
        ) -> Result<(), String>,
    ) -> Result<hex_engine::PausedTrackMonitor, String> {
        self.prepare_resident_paused_monitor(request, revision, resources, admit)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn poll_paused_note_monitor(
        &mut self,
        graph: Option<hex_session::service::PausedNoteGraph<'_>>,
        admit: &mut dyn FnMut(
            &[hex_engine::native_device_resources::DeviceResourceAdmission<'_>],
        ) -> Result<(), String>,
    ) -> bool {
        self.poll_resident_paused_notes(graph, admit)
    }

    fn publish_resident(
        &mut self,
        request: hex_session::service::ResidentPublicationRequest<'_>,
        admit: &mut dyn FnMut(
            &[hex_engine::native_device_resources::DeviceResourceAdmission<'_>],
        ) -> Result<(), String>,
    ) -> Result<
        hex_session::service::ResidentPublicationAcceptance,
        Box<hex_session::service::ResidentPublicationRefusal>,
    > {
        self.publish_resident_transition(request, admit)
    }

    fn publish_resident_transition(
        &mut self,
        request: hex_session::service::ResidentPublicationRequest<'_>,
        admit: &mut dyn FnMut(
            &[hex_engine::native_device_resources::DeviceResourceAdmission<'_>],
        ) -> Result<(), String>,
    ) -> Result<
        hex_session::service::ResidentPublicationAcceptance,
        Box<hex_session::service::ResidentPublicationRefusal>,
    > {
        self.sink_publish_resident_transition(request, admit)
    }

    fn finish_resident_document_replacement(&mut self) -> Result<(), String> {
        self.wait_for_replacement_installation()
    }

    fn poll_resident_pending(
        &mut self,
        admit: &mut dyn FnMut(
            &[hex_engine::native_device_resources::DeviceResourceAdmission<'_>],
        ) -> Result<(), String>,
    ) {
        self.retry_resident_pending(admit);
    }

    fn default_project_sample_rate(&self) -> Option<u32> {
        self.sink_default_project_sample_rate()
    }

    fn initialize(&mut self, shutdown: &AtomicBool) -> Result<u32, String> {
        self.sink_initialize(shutdown)
    }

    fn canonical_changed(&mut self, source: Arc<CanonicalAudioSourceSnapshot>) {
        self.sink_canonical_changed(source);
    }

    fn restart_audio(&mut self, generation: u64, request_id: u64) -> Result<(), String> {
        self.sink_restart_audio(generation, request_id)
    }

    fn native_sampler_input(&mut self, input: hex_session::service::NativeSamplerInput<'_>) {
        self.advance_sampler(input);
    }

    fn begin_section_edit(
        &mut self,
        context: AudioSourceContext,
        allow_playing: bool,
    ) -> Result<(), String> {
        NativeAudioSink::begin_section_edit(self, context, allow_playing, false)
    }

    fn begin_recoverable_section_edit(
        &mut self,
        context: AudioSourceContext,
    ) -> Result<(), String> {
        NativeAudioSink::begin_section_edit(self, context, true, true)
    }

    fn confirm_section_edit_recovery(
        &mut self,
        context: AudioSourceContext,
        acceptance: hex_session::service::ResidentPublicationAcceptance,
    ) -> Result<(), String> {
        NativeAudioSink::confirm_section_edit_recovery(self, context, acceptance)
    }

    fn confirm_bounce_publication(
        &mut self,
        context: AudioSourceContext,
        acceptance: hex_session::service::ResidentPublicationAcceptance,
    ) -> Result<(), String> {
        let result = self.confirm_resident_edit_publication(context, acceptance, "bounce");
        self.poll_section_edit();
        result
    }

    fn section_edit_ready(
        &mut self,
    ) -> Option<Result<hex_session::service::ArrangementEditPosition, String>> {
        NativeAudioSink::section_edit_ready(self)
    }

    fn cancel_section_edit(&mut self) {
        NativeAudioSink::cancel_section_edit(self);
    }

    fn begin_sampler_edit(&mut self, context: AudioSourceContext) -> Result<(), String> {
        self.begin_edit(context)
    }

    fn sampler_edit_ready(&mut self) -> Option<Result<(), String>> {
        self.edit_ready()
    }

    fn prepare_sampler_edit(
        &mut self,
        input: hex_session::service::NativeSamplerInput<'_>,
    ) -> Result<(), String> {
        self.prepare_edit(input)
    }

    fn commit_sampler_edit(&mut self, context: AudioSourceContext) -> Result<(), String> {
        self.commit_edit(context)
    }

    fn cancel_sampler_edit(&mut self) {
        self.cancel_edit();
    }

    fn prepare_sampler_keyboard(
        &mut self,
        context: hex_engine::AudioSourceContext,
        output: u64,
        epoch: u64,
        track: u64,
        device: u64,
    ) -> Result<(), String> {
        self.sink_prepare_sampler_keyboard(context, output, epoch, track, device)
    }

    fn native_sampler_hold(&self) -> hex_session::service::NativeSamplerReservationHold {
        self.sink_native_sampler_hold()
    }

    fn poll(&mut self) {
        self.sink_poll();
    }

    fn worker_idle(&mut self) -> bool {
        self.sink_worker_idle()
    }

    fn close(&mut self) {
        self.sink_close();
    }
}
