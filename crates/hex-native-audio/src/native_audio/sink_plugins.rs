//! Plugin editor, retiring-editor replay, parameter-gesture, hosted-effect
//! compilation, stopped-foreign-history, and plugin-restore routines for
//! `NativeAudioSink`.

use super::*;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(super) struct StoppedForeignHistory {
    pub(super) context: AudioSourceContext,
    pub(super) source: hex_audio::prepared::AppliedAudioSource,
    pub(super) fence: hex_audio::prepared::StoppedEditFence,
}

impl NativeAudioSink {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_prepare_retiring_editor_replay_restore(
        &mut self,
        context: AudioSourceContext,
    ) -> Result<bool, String> {
        let Some(output) = self.output.as_mut() else {
            return Ok(false);
        };
        if !output
            .publication
            .control()
            .is_some_and(|control| self.plugins.begin_retiring_replay_renewal(control, context))
        {
            return Ok(false);
        }
        self.plugins
            .prepare_restore(output, context)
            .map(|stage| stage.is_some())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_retiring_editor_close_blocker(
        &self,
    ) -> Option<hex_session::service::RetiringEditorCloseBlocker> {
        use hex_session::service::RetiringEditorCloseBlocker;
        if hex_audio::audio_lifecycle_failure()
            == Some(hex_audio::AudioLifecycleFailure::RetiringEditor)
        {
            return Some(RetiringEditorCloseBlocker::Unresolved);
        }
        self.plugins.retiring_editor_close_blocker()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_prepare_plugin_editor_close(
        &mut self,
        context: AudioSourceContext,
        attempt: &std::sync::Weak<hex_session::service::PluginEditorCloseAttempt>,
    ) -> hex_session::service::PluginEditorCloseAdmission {
        let control = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control());
        self.plugins
            .prepare_editor_close(control, context.project_generation, attempt)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_capture_retiring_editor_replay(
        &mut self,
        batch: &hex_session::service::RetiringEditorBatch,
        mode: hex_session::service::RetiringEditorReplayMode<'_>,
    ) -> Result<hex_session::service::PluginParameterCapture, String> {
        let control = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .ok_or("vst3 replay output is unavailable")?;
        let submitted = self
            .resident
            .current_submission
            .filter(|submission| submission.source_context == Some(batch.successor_context))
            .ok_or("vst3 replay graph submission changed")?;
        if control.status.recording_source().is_none_or(|actual| {
            Some(actual.context) != submitted.source_context
                || actual.output_identity != submitted.output_identity
                || actual.audio_revision != submitted.audio_revision
        }) {
            return Err("vst3 replay graph is not current".into());
        }
        self.plugins.capture_retiring_editor_replay(
            control,
            batch,
            mode,
            self.desired.as_deref(),
            self.request_cancellation.as_ref(),
        )
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_finish_retiring_editor_replay(
        &mut self,
        batch: &hex_session::service::RetiringEditorBatch,
        disposition: hex_session::service::RetiringEditorReplayDisposition,
    ) -> Result<hex_session::service::RetiringEditorReplayCompletion, String> {
        self.plugins.finish_retiring_editor_replay(
            self.output
                .as_mut()
                .and_then(|output| output.publication.control()),
            batch,
            disposition,
        )
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_plugin_parameter_requires_stopped_restore(
        &mut self,
        context: AudioSourceContext,
        origin: hex_session::device_gesture::PluginParameterOrigin,
    ) -> Result<bool, String> {
        let control = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .ok_or("vst3 output is unavailable")?;
        self.plugins
            .parameter_requires_restore(control, context, origin.device.value())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_prepare_plugin_editor_recording(
        &mut self,
        input: hex_session::service::PluginEditorRecordingInput,
    ) -> Result<hex_session::service::PluginParameterObservation, String> {
        let clock = self
            .current_runtime_loop(input.context)?
            .filter(|actual| self.resident.current_submission == Some(*actual))
            .ok_or("vst3 editor recording requires ordinary resident playback")?;
        let output = self.output.as_mut().ok_or("vst3 output is unavailable")?;
        let control = output
            .publication
            .control()
            .ok_or("vst3 output is unavailable")?;
        self.plugins.prepare_editor_recording(
            control,
            input,
            output.sample_rate,
            clock,
            self.request_cancellation.as_ref(),
        )
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_start_plugin_editor_recording(
        &mut self,
        key: hex_session::device_gesture::GestureKey,
    ) -> Result<(), String> {
        let control = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .ok_or("vst3 output is unavailable")?;
        self.plugins.start_editor_recording(control, key)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_prepare_plugin_parameter_gesture(
        &mut self,
        input: hex_session::service::PluginParameterGestureInput<'_>,
    ) -> Result<
        hex_session::service::PluginParameterGestureResult,
        hex_session::service::PluginParameterGestureError,
    > {
        let clock = if input.requires_delivery_confirmation() {
            let actual = self
                .current_runtime_loop(input.context())
                .map_err(hex_session::service::PluginParameterGestureError::Refused)?
                .filter(|actual| self.resident.current_submission == Some(*actual));
            self.output
                .as_ref()
                .and_then(|output| actual.map(|actual| (output.sample_rate, actual)))
        } else {
            None
        };
        let control = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .ok_or_else(|| {
                hex_session::service::PluginParameterGestureError::SourceLost(
                    "vst3 output is unavailable".into(),
                )
            })?;
        self.plugins
            .parameter_gesture(control, input, self.request_cancellation.as_ref(), clock)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_confirm_plugin_parameter_publication(
        &mut self,
        context: AudioSourceContext,
        acceptance: hex_session::service::ResidentPublicationAcceptance,
    ) -> Result<(), hex_session::service::PluginParameterGestureError> {
        use hex_session::service::{
            PluginParameterGestureError as Error, ResidentPublicationAcceptance,
        };
        let ResidentPublicationAcceptance::Submitted {
            output_identity,
            audio_revision,
        } = acceptance
        else {
            return Err(Error::SourceLost("vst3 edit lost its audio output".into()));
        };
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let Some(control) = self
                .output
                .as_mut()
                .and_then(|output| output.publication.control())
                .filter(|control| control.output_identity() == Some(output_identity))
            else {
                return Err(Error::SourceLost("vst3 edit lost its audio output".into()));
            };
            let status = &control.status;
            let installed = status.recording_source().filter(|source| {
                source.output_identity == output_identity
                    && source.audio_revision == audio_revision
                    && source.context == context
            });
            if installed.is_some() {
                // The callback has already validated a live override's source
                // before installing this exact revision. A later transport
                // change must not turn that installed edit into a refusal.
                return Ok(());
            }
            if let Some((revision, reason)) = status.rejected_revision()
                && revision == audio_revision
            {
                if reason == hex_engine::playback::PlaybackHandoffRejection::RuntimeFenceChanged
                    && self.resident.current_submission.is_some_and(|candidate| {
                        candidate.output_identity == output_identity
                            && candidate.audio_revision == audio_revision
                            && candidate.source_context == Some(context)
                    })
                    && let Some(previous) = self.resident.applied_loop
                    && self
                        .plugins
                        .observe_retiring_replay_stop_rejection(control, context, previous)
                {
                    // Readmission uses the exact source still installed by the callback.
                    self.resident.current_submission = Some(previous);
                }
                return Err(Error::Refused(format!(
                    "vst3 edit playback refused · {}",
                    reason.message()
                )));
            }
            if status.device_fault.load(Acquire)
                || status.render_fault.load(Acquire)
                || Instant::now() >= deadline
            {
                // The queued graph can still own endpoints. Retire the output
                // before reporting failure so it cannot later become canonical.
                self.relinquish_output();
                return Err(Error::SourceLost(
                    "vst3 edit lost audio confirmation · restart audio".into(),
                ));
            }
            let seen = control.control_wake_snapshot();
            control.wait_control_progress_since(seen, Duration::from_millis(1));
        }
    }

    pub(super) fn sink_finish_resident_effect_edit(
        &mut self,
        context: AudioSourceContext,
        accepted: bool,
    ) {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if self
            .stopped_foreign_history
            .as_ref()
            .is_some_and(|lease| lease.context == context)
            && let Some(lease) = self.stopped_foreign_history.take()
            && let Some(control) = self
                .output
                .as_mut()
                .and_then(|output| output.publication.control())
            && control.output_identity() == Some(lease.source.output_identity)
        {
            control.release_stopped_edit_fence(lease.fence);
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            let off = self.applied_powered_off(context);
            let applied = self
                .output
                .as_mut()
                .and_then(|output| output.publication.control())
                .and_then(|control| control.status.recording_source());
            if let Some(running_off) = self
                .plugins
                .finish_power_off(context, accepted, applied, off)
            {
                self.resident.running_powered_off = Some(running_off);
            }
            self.plugins.finish_hosted_move(context);
        }
        self.plugins.finish_edit(context, accepted);
    }

    pub(super) fn sink_finish_plugin_state_restore(
        &mut self,
        context: AudioSourceContext,
        result: Result<(), &str>,
    ) {
        if !self.plugins.finish_reopen(context, result.is_ok())
            || self
                .lifecycle
                .document_rebind
                .as_ref()
                .is_some_and(|rebind| rebind.context == context && rebind.restores_plugins)
        {
            return;
        }
        match result {
            Ok(()) => {
                // The exact replacement graph was admitted with this unpublished
                // owner still inventoried. Retire it on control only after success.
                self.resident
                    .discard_obsolete_pending_after_restore(context);
            }
            Err(reason) => {
                // The Session error alone has no output identity. Report this
                // refusal on the fresh output so the editor can finish recovery.
                self.observe(
                    context,
                    "vst3 restore refused",
                    EditorPublicationState::Refused(reason.into()),
                );
            }
        }
    }

    pub(super) fn sink_prepare_plugin_effect(
        &mut self,
        input: hex_session::service::PluginEffectPreparation<'_>,
    ) -> Result<hex_session::service::PluginEffectPreparationState, String> {
        let output = self.output.as_mut().ok_or("native output unavailable")?;
        if let Some(mismatch) = self.lifecycle.bridge_rate_mismatch {
            return Err(format!(
                "vst3 requires matching sample rates · output {} hz, project {} hz · set the output to {} hz and restart audio",
                mismatch.device_hz, mismatch.project_hz, mismatch.project_hz
            ));
        }
        self.plugins.prepare(output, input, self.desired.as_deref())
    }

    pub(super) fn sink_prepare_resident_effects(
        &mut self,
        input: hex_session::service::ResidentEffectPreparation<'_>,
        prepare: &mut dyn FnMut(
            &hex_engine::AudioCandidateEffects<'_, '_>,
        )
            -> Result<hex_engine::PreparedRevision, hex_engine::Invalid>,
    ) -> Result<Option<hex_engine::PreparedRevision>, String> {
        let powered_off = self
            .desired
            .as_ref()
            .map(|source| source.context())
            .and_then(|context| self.applied_powered_off(context));
        if let Some(intent) = input.power_on() {
            use hex_engine::ProcessorChainOwner;
            use hex_session::service::ResidentPowerOnInterval;
            let changed = match intent.interval() {
                ResidentPowerOnInterval::Stopped {
                    owner: ProcessorChainOwner::Main,
                    context,
                    fence,
                } => {
                    powered_off.is_some_and(|identity| {
                        identity.owner() == ProcessorChainOwner::Main
                            && identity.device_id() == intent.device()
                    }) && self.sink_stopped_resident_power_fence(context, intent.device())?
                        != Some(fence)
                }
                ResidentPowerOnInterval::Stopped {
                    owner,
                    context,
                    fence,
                } => {
                    self.sink_stopped_resident_return_power_on_fence(
                        context,
                        owner,
                        intent.device(),
                    )? != Some(fence)
                }
                ResidentPowerOnInterval::Running {
                    owner: ProcessorChainOwner::Main,
                    source,
                } => {
                    self.sink_running_resident_main_power_on(source.context, intent.device())
                        != Some(source)
                }
                ResidentPowerOnInterval::Running { owner, source } => {
                    self.sink_running_resident_return_power_on(
                        source.context,
                        owner,
                        intent.device(),
                    ) != Some(source)
                }
            };
            if changed {
                return Err(match intent.owner() {
                    ProcessorChainOwner::Main => "main power-on source changed before preparation",
                    _ => "return power-on source changed before preparation",
                }
                .into());
            }
        }
        self.plugins.compile(
            self.output.as_mut(),
            input,
            self.desired.as_deref(),
            self.request_cancellation.as_ref(),
            powered_off,
            prepare,
        )
    }

    pub(super) fn sink_can_reuse_resident_effects_for_incremental(
        &mut self,
        input: hex_session::service::ResidentEffectPreparation<'_>,
        current: &hex_engine::PreparedRevision,
    ) -> Result<bool, String> {
        let powered_off = self
            .desired
            .as_ref()
            .map(|source| source.context())
            .and_then(|context| self.applied_powered_off(context));
        self.plugins.can_reuse_for_incremental(
            self.output.as_mut(),
            input,
            self.desired.as_deref(),
            powered_off,
            current,
        )
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_prepare_verified_effects(
        &mut self,
        input: hex_session::service::ResidentEffectPreparation<'_>,
        attempt: Option<&hex_session::service::VerifiedGraphEditAttempt>,
        prepare: &mut dyn FnMut(
            &hex_engine::AudioCandidateEffects<'_, '_>,
        )
            -> Result<hex_engine::PreparedRevision, hex_engine::Invalid>,
    ) -> Result<hex_engine::PreparedRevision, String> {
        let staged = self.verified.edit.as_ref().filter(|edit| {
            edit.attempt.prepares_hosted_sources()
                && edit.attempt.source().context() == input.context()
                && edit.attempt.preparing()
        });
        let staged_cancellation = if let Some(edit) = staged {
            let cancellation = edit
                .cancellation
                .clone()
                .ok_or("verified vst3 preparation request is unavailable")?
                .with_preparation_deadline(edit.attempt.preparation_deadline());
            self.plugins.prepare_edit_sources(
                self.output.as_mut(),
                &input,
                self.desired.as_deref(),
                super::plugins::PrepareEditSourcesOptions {
                    cancellation: Some(&cancellation),
                    fresh_hosted_sources: true,
                    power_on: None,
                },
            )?;
            Some(cancellation)
        } else {
            None
        };
        let proposal_attempt = attempt.filter(|attempt| attempt.proposal_control().is_some());
        let proposal = proposal_attempt.and_then(|attempt| attempt.proposal_control());
        let projection_cancellation = if let Some(attempt) = proposal_attempt {
            Some(
                self.request_cancellation
                    .clone()
                    .ok_or("verified vst3 preparation request is unavailable")?
                    .with_preparation_deadline(attempt.preparation_deadline()),
            )
        } else {
            staged_cancellation
        };
        if let (Some(attempt), Some(operation)) = (proposal_attempt, proposal)
            && self
                .plugins
                .verified_insert_binding(input.context(), operation)
                .is_some()
        {
            // Use the proposal snapshot, as in resident insertion. An ordinary
            // edit is forbidden while this plug-in operation is pending.
            self.plugins.prepare_insert_companions(
                self.output.as_mut(),
                &attempt.source().effect_preparation(),
                self.desired.as_deref(),
                projection_cancellation.as_ref(),
            )?;
        }
        let bindings = self
            .plugins
            .verified_effect_bindings(input, proposal, staged.is_some())?;
        let control = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .ok_or("verified audio output is unavailable")?;
        loop {
            if let Some(cancellation) = &projection_cancellation {
                if cancellation.preparation_expired() {
                    return Err("verified vst3 preparation timed out".into());
                }
                if cancellation.is_cancelled()
                    || proposal.is_some_and(|control| control.is_cancelled())
                {
                    return Err("verified vst3 preparation cancelled".into());
                }
            }
            let projected = control.with_native_effect_definition_typed(&bindings, |definition| {
                hex_engine::AudioCandidateEffects::with_host_definitions(
                    &[definition],
                    &mut *prepare,
                )
                .map_err(|error| error.to_string())
            });
            #[cfg(all(test, feature = "allocation-probe"))]
            if let Some(observer) = &self.hooks.native_graph_busy_observer
                && matches!(
                    projected,
                    Err(hex_audio::prepared::NativeControlError::PreparationBusy
                        | hex_audio::prepared::NativeControlError::SelectionBusy)
                )
            {
                let _ = observer.try_send(());
            }
            match projected {
                Err(
                    hex_audio::prepared::NativeControlError::PreparationBusy
                    | hex_audio::prepared::NativeControlError::SelectionBusy,
                ) if projection_cancellation.is_some() => {
                    // A playing worker can temporarily hold Root Work while
                    // the control-side projection is borrowing definitions.
                    control.wait_control_progress(std::time::Duration::from_millis(5));
                }
                Ok(value) => return Ok(value),
                Err(error) => return Err(error.to_string()),
            }
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_begin_stopped_foreign_history(
        &mut self,
        predecessor: hex_session::service::ResidentGraphSubmission,
        context: AudioSourceContext,
    ) -> Result<bool, String> {
        use hex_audio::prepared::StoppedEditFenceState;
        if self.stopped_foreign_history.is_some() {
            return Err("stopped vst3 history fence is already held".into());
        }
        if self.plugins.override_publication_source(context).is_some() {
            return Ok(false);
        }
        let Some(control) = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
        else {
            return Ok(false);
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
        let source = loop {
            if self
                .request_cancellation
                .as_ref()
                .is_some_and(|cancel| cancel.is_cancelled())
            {
                return Err("stopped vst3 history cancelled".into());
            }
            if control.output_identity() != Some(predecessor.output_identity)
                || control.status.playing.load(Acquire)
                || control.status.device_fault.load(Acquire)
                || control.status.render_fault.load(Acquire)
            {
                return Ok(false);
            }
            if let Some(source) = control.status.native_effect_source().filter(|source| {
                source.output_identity == predecessor.output_identity
                    && source.audio_revision == predecessor.audio_revision
                    && source.context == predecessor.context
            }) && !control.status.publication_in_flight()
            {
                break source;
            }
            if control
                .status
                .rejected_revision()
                .is_some_and(|(revision, _)| revision == predecessor.audio_revision)
                || control.status.applied_revision.load(Acquire) > predecessor.audio_revision
                || std::time::Instant::now() >= deadline
            {
                return Ok(false);
            }
            control.wait_control_progress(std::time::Duration::from_millis(1));
        };
        let fence = match control.request_native_epoch_fence(source) {
            Ok(fence) => fence,
            Err(_) => return Ok(false),
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
        loop {
            if self
                .request_cancellation
                .as_ref()
                .is_some_and(|cancel| cancel.is_cancelled())
            {
                control.release_stopped_edit_fence(fence);
                return Err("stopped vst3 history cancelled".into());
            }
            match control.stopped_edit_fence_state(fence) {
                StoppedEditFenceState::Ready => {
                    self.stopped_foreign_history = Some(StoppedForeignHistory {
                        context,
                        source,
                        fence,
                    });
                    return Ok(true);
                }
                StoppedEditFenceState::Refused => {
                    control.release_stopped_edit_fence(fence);
                    return Ok(false);
                }
                StoppedEditFenceState::Pending if std::time::Instant::now() < deadline => {
                    control.wait_control_progress(std::time::Duration::from_millis(1));
                }
                StoppedEditFenceState::Pending => {
                    control.release_stopped_edit_fence(fence);
                    return Err("stopped vst3 history fence timed out".into());
                }
            }
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_confirm_stopped_foreign_history(
        &mut self,
        context: AudioSourceContext,
        accepted: hex_session::service::ResidentPublicationAcceptance,
    ) -> Result<(), String> {
        if let Some(lease) = self.stopped_foreign_history.as_ref() {
            if lease.context != context
                || !matches!(accepted, hex_session::service::ResidentPublicationAcceptance::Submitted { output_identity, .. } if output_identity == lease.source.output_identity)
            {
                return Err("stopped vst3 history publication changed".into());
            }
            self.confirm_resident_edit_publication(context, accepted, "stopped vst3 history")?;
        }
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_received_foreign_program_on_control(
        &mut self,
        binding: hex_audio::plugin_effects::EffectBinding,
    ) -> hex_engine::ForeignProgramFrontier {
        let Some(control) = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
        else {
            return hex_engine::ForeignProgramFrontier::Unknown;
        };
        if let Some(lease) = self.stopped_foreign_history.as_ref() {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(150);
            loop {
                if self
                    .request_cancellation
                    .as_ref()
                    .is_some_and(|cancel| cancel.is_cancelled())
                {
                    return hex_engine::ForeignProgramFrontier::Unknown;
                }
                match control.try_fenced_native_program_frontier_typed_on_control(
                    lease.source,
                    lease.fence,
                    binding,
                ) {
                    Ok(frontier) => return frontier,
                    Err(
                        hex_audio::prepared::NativeControlError::PreparationBusy
                        | hex_audio::prepared::NativeControlError::SourceBusy,
                    ) if std::time::Instant::now() < deadline => {
                        control.wait_control_progress(std::time::Duration::from_millis(1));
                    }
                    _ => return hex_engine::ForeignProgramFrontier::Unknown,
                }
            }
        }
        plugins::Plugins::received_foreign_program_on_control(
            control,
            binding,
            self.request_cancellation.as_ref(),
        )
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_prepare_offline_bounce(
        &mut self,
        input: hex_session::service::ResidentEffectPreparation<'_>,
        control: &hex_export::ExportControl,
    ) -> Result<Option<Box<dyn hex_session::service::OfflineBounceSource>>, String> {
        let capacity = self
            .policy
            .as_ref()
            .map_or(0, |policy| policy.plugins.active_capacity);
        self.plugins
            .prepare_offline_bounce(input, control, capacity)
    }
}
