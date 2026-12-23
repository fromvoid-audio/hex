//! Resident power fences, device automation source queries, resident file
//! metadata, and resident publication transitions for `NativeAudioSink`.

use super::*;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn settled_resident_effect_fence(
    control: &hex_audio::prepared::PublicationControl,
    context: AudioSourceContext,
    matches_source: impl FnOnce(hex_audio::prepared::AppliedAudioSource) -> bool,
) -> Option<hex_session::service::ResidentFreshRuntimeFence> {
    let interval = control.status.paused_input_interval()?;
    if interval.0.context != context || !matches_source(interval.0) {
        return None;
    }
    let fence = control.capture_fresh_runtime_fence()?;
    if fence.expected_active_revision() != interval.0.audio_revision
        || control.status.paused_input_interval() != Some(interval)
    {
        return None;
    }
    Some(hex_session::service::ResidentFreshRuntimeFence {
        output_identity: interval.0.output_identity,
        active_audio_revision: fence.expected_active_revision(),
        route_generation: fence.route_state_generation(),
        admitted_command_ticket: fence.admitted_command_ticket(),
        output_fault_epoch: fence.output_fault_epoch(),
        consumed_stop_generation: fence.consumed_stop_generation(),
    })
}

impl NativeAudioSink {
    pub(super) fn poll_live_parameter_preview(
        &mut self,
        control: &mut hex_audio::prepared::PublicationControl,
    ) {
        self.resident.poll_live_parameter_preview(control);
    }

    pub(super) fn sink_set_live_parameter_preview(
        &mut self,
        context: AudioSourceContext,
        key: hex_session::device_gesture::GestureKey,
        batch: hex_audio::live_parameter_preview::Value,
    ) -> bool {
        let Some(control) = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
        else {
            return false;
        };
        self.resident
            .set_live_parameter_preview(control, context, key, batch)
    }

    pub(super) fn sink_clear_live_parameter_preview(
        &mut self,
        context: AudioSourceContext,
        key: hex_session::device_gesture::GestureKey,
    ) -> bool {
        let control = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control());
        self.resident
            .clear_live_parameter_preview(control, context, key)
    }

    pub(super) fn sink_has_live_parameter_preview(
        &self,
        key: hex_session::device_gesture::GestureKey,
    ) -> bool {
        self.resident.has_live_parameter_preview(key)
    }

    pub(super) fn sink_prepare_resident_file_metadata(
        &mut self,
        input: hex_session::service::ResidentFileInput<'_>,
    ) -> Result<Option<hex_session::service::ResidentFileMetadata>, String> {
        if input.files.is_empty() {
            return Ok(None);
        }
        if let Some(control) = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            && let Some(domain) = self.verified.domains.iter().flatten().find(|domain| {
                domain.ready
                    && !domain.retiring
                    && domain.sources.covers_files(&input, domain.token, control)
            })
        {
            return domain.sources.file_metadata(&input).map(Some);
        }
        let catalog = self
            .verified
            .allocate_catalog()
            .ok_or("source generation exhausted")?;
        DomainSources::capture_files(&input, catalog)?
            .file_metadata(&input)
            .map(Some)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_running_resident_power_off(
        &mut self,
        context: AudioSourceContext,
        owner: hex_engine::ProcessorChainOwner,
        device: u64,
    ) -> Result<Option<hex_session::service::ResidentRunningPowerOff>, String> {
        let binding = match self.plugins.power_off_binding(context, owner, device) {
            Some(binding) => binding,
            None => return Ok(None),
        };
        let control = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .ok_or("running power output unavailable")?;
        let Some(actual) = control
            .status
            .recording_source()
            .filter(|actual| actual.context == context)
        else {
            return Ok(None);
        };
        if !control
            .status
            .playing
            .load(std::sync::atomic::Ordering::Acquire)
            || control.status.native_effect_source() != Some(actual)
        {
            return Ok(None);
        }
        Ok(Some(hex_session::service::ResidentRunningPowerOff {
            owner,
            device,
            binding,
            source: hex_session::service::ResidentGraphSubmission {
                context: actual.context,
                audio_revision: actual.audio_revision,
                output_identity: actual.output_identity,
            },
        }))
    }

    pub(super) fn sink_running_resident_main_power_on(
        &mut self,
        context: AudioSourceContext,
        device: u64,
    ) -> Option<hex_session::service::ResidentGraphSubmission> {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            let (off_source, stop_generation) = self.resident.running_powered_off?;
            let control = self.output.as_mut()?.publication.control()?;
            let actual = control.status.recording_source()?;
            let fence = control.capture_fresh_runtime_fence()?;
            if actual != off_source
                || actual.context != context
                || fence.expected_active_revision() != actual.audio_revision
                || fence.consumed_stop_generation() != stop_generation
                || self.resident.powered_off_main(actual) != Some(device)
                || !control
                    .status
                    .playing
                    .load(std::sync::atomic::Ordering::Acquire)
                || control.status.native_effect_source().is_some()
            {
                return None;
            }
            Some(hex_session::service::ResidentGraphSubmission {
                context,
                audio_revision: actual.audio_revision,
                output_identity: actual.output_identity,
            })
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            let _ = (context, device);
            None
        }
    }

    pub(super) fn sink_running_resident_return_power_on(
        &mut self,
        context: AudioSourceContext,
        owner: hex_engine::ProcessorChainOwner,
        device: u64,
    ) -> Option<hex_session::service::ResidentGraphSubmission> {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            if !matches!(owner, hex_engine::ProcessorChainOwner::Return(_))
                || self.resident.running_powered_off.is_some()
                || self
                    .plugins
                    .has_accepted_effect_source(context, owner, device)
            {
                return None;
            }
            let expected = hex_audio::prepared::NativeProcessorIdentity::new(owner, device).ok()?;
            if self.applied_powered_off(context) != Some(expected) {
                return None;
            }
            let control = self.output.as_mut()?.publication.control()?;
            let actual = control.status.recording_source()?;
            if actual.context != context
                || !control
                    .status
                    .playing
                    .load(std::sync::atomic::Ordering::Acquire)
                || control.status.native_effect_source().is_some()
            {
                return None;
            }
            Some(hex_session::service::ResidentGraphSubmission {
                context,
                audio_revision: actual.audio_revision,
                output_identity: actual.output_identity,
            })
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            let _ = (context, owner, device);
            None
        }
    }

    pub(super) fn sink_resident_playing(&mut self) -> bool {
        self.output
            .as_mut()
            .and_then(|output| output.publication.control())
            .is_some_and(|control| {
                control
                    .status
                    .playing
                    .load(std::sync::atomic::Ordering::Acquire)
            })
    }

    pub(super) fn sink_stopped_resident_power_fence(
        &mut self,
        context: AudioSourceContext,
        device: u64,
    ) -> Result<Option<hex_session::service::ResidentFreshRuntimeFence>, String> {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            let off = self.applied_powered_off_main(context) == Some(device);
            if !off && !self.plugins.has_accepted_main_source(context, device) {
                return Ok(None);
            }
            let resident = &self.resident;
            let fence = self
                .output
                .as_mut()
                .and_then(|output| output.publication.control())
                .and_then(|control| {
                    settled_resident_effect_fence(control, context, |source| {
                        !off || resident.powered_off_main(source) == Some(device)
                    })
                });
            if off && fence.is_none() {
                return Err("power on requires the original settled stop interval".into());
            }
            Ok(fence)
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            let _ = (context, device);
            Ok(None)
        }
    }

    pub(super) fn sink_stopped_resident_return_power_on_fence(
        &mut self,
        context: AudioSourceContext,
        owner: hex_engine::ProcessorChainOwner,
        device: u64,
    ) -> Result<Option<hex_session::service::ResidentFreshRuntimeFence>, String> {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            if !matches!(owner, hex_engine::ProcessorChainOwner::Return(_))
                || self
                    .plugins
                    .has_accepted_effect_source(context, owner, device)
            {
                return Ok(None);
            }
            if self.output.is_none() {
                return Ok(None);
            }
            let expected = hex_audio::prepared::NativeProcessorIdentity::new(owner, device)
                .map_err(|error| error.to_string())?;
            if self.applied_powered_off(context) != Some(expected) {
                return Err("return power on requires the original applied off source".into());
            }
            let control = self
                .output
                .as_mut()
                .and_then(|output| output.publication.control())
                .ok_or("native output closed")?;
            let resident = &self.resident;
            let fence = settled_resident_effect_fence(control, context, |source| {
                resident.powered_off(source) == Some(expected)
            })
            .ok_or("return power on requires the original settled off source")?;
            Ok(Some(fence))
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            let _ = (context, owner, device);
            Ok(None)
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_stopped_resident_effect_history_fence(
        &mut self,
        context: AudioSourceContext,
        owner: hex_engine::ProcessorChainOwner,
        device: u64,
    ) -> Option<hex_session::service::ResidentFreshRuntimeFence> {
        use hex_engine::ProcessorChainOwner;
        if !matches!(
            owner,
            ProcessorChainOwner::Track(_) | ProcessorChainOwner::Return(_)
        ) || !self
            .plugins
            .has_accepted_effect_source(context, owner, device)
        {
            return None;
        }
        let control = self.output.as_mut()?.publication.control()?;
        settled_resident_effect_fence(control, context, |_| true)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn sink_running_resident_effect_history_source(
        &mut self,
        context: AudioSourceContext,
        owner: hex_engine::ProcessorChainOwner,
        device: u64,
    ) -> Option<hex_session::service::ResidentGraphSubmission> {
        if !self
            .plugins
            .has_accepted_effect_source(context, owner, device)
        {
            return None;
        }
        let control = self.output.as_mut()?.publication.control()?;
        let actual = control.status.recording_source()?;
        if actual.context != context
            || control.status.native_effect_source() != Some(actual)
            || !control.status.playing.load(Acquire)
        {
            return None;
        }
        Some(hex_session::service::ResidentGraphSubmission {
            context,
            audio_revision: actual.audio_revision,
            output_identity: actual.output_identity,
        })
    }

    pub(super) fn sink_device_automation_source(
        &mut self,
        context: AudioSourceContext,
        target: hex_session::service::DeviceCaptureTarget,
        unarmed_native_submission: Option<hex_session::service::ResidentGraphSubmission>,
    ) -> Result<Option<hex_session::service::DeviceAutomationSource>, String> {
        let Some(applied) = self.current_runtime_loop(context)?.filter(|applied| {
            applied.source_context == Some(context)
                && self.resident.current_submission == Some(*applied)
        }) else {
            return Ok(None);
        };
        let applied_submission = hex_session::service::ResidentGraphSubmission {
            context,
            audio_revision: applied.audio_revision,
            output_identity: applied.output_identity,
        };
        match target {
            hex_session::service::DeviceCaptureTarget::Native(native)
                if self.resident.capture_target != Some(native)
                    && unarmed_native_submission != Some(applied_submission) =>
            {
                return Ok(None);
            }
            hex_session::service::DeviceCaptureTarget::Vst3Group(group)
                if !self.plugins.matches_capture_binding(
                    context,
                    group.draft.device().value(),
                    group.binding,
                ) =>
            {
                return Ok(None);
            }
            hex_session::service::DeviceCaptureTarget::Vst3(foreign)
                if !self.plugins.matches_capture_source(context, foreign) =>
            {
                return Ok(None);
            }
            _ => {}
        }
        let Some(output) = self.output.as_mut() else {
            return Ok(None);
        };
        let sample_rate = output.sample_rate;
        let Some(control) = output.publication.control() else {
            return Ok(None);
        };
        let status = &control.status;
        let transport_epoch = status.transport_epoch.load(Acquire);
        let exact = hex_audio::prepared::AppliedAudioSource {
            context,
            audio_revision: applied.audio_revision,
            output_identity: applied.output_identity,
        };
        if transport_epoch == 0
            || !status.playing.load(Acquire)
            || status.device_fault.load(Acquire)
            || status.render_fault.load(Acquire)
            || status.recording_source() != Some(exact)
            || status.transport_epoch.load(Acquire) != transport_epoch
        {
            return Ok(None);
        }
        Ok(Some(hex_session::service::DeviceAutomationSource {
            target,
            sample_rate,
            output_identity: applied.output_identity,
            audio_revision: applied.audio_revision,
            transport_epoch,
            section_loop: applied.section_loop,
        }))
    }
}

impl NativeAudioSink {
    pub(super) fn sink_publish_resident_transition(
        &mut self,
        request: hex_session::service::ResidentPublicationRequest<'_>,
        admit: &mut dyn FnMut(
            &[hex_engine::native_device_resources::DeviceResourceAdmission<'_>],
        ) -> Result<(), String>,
    ) -> Result<
        hex_session::service::ResidentPublicationAcceptance,
        Box<hex_session::service::ResidentPublicationRefusal>,
    > {
        let hex_session::service::ResidentPublicationRequest {
            playback,
            resources,
            observation,
            metadata,
            policy,
            metadata_limit,
            inputs,
        } = request;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let mut playback = playback;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Err(error) =
            self.plugins
                .mark_hosted_move_publication(metadata.context, policy, &mut playback)
        {
            return Err(Box::new(hex_session::service::ResidentPublicationRefusal {
                kind: hex_session::service::ResidentPublicationFailure::Other,
                playback,
                error,
            }));
        }
        if let Err(error) = self.plugins.check_reopen_publication(
            metadata.context,
            matches!(
                policy,
                hex_session::service::ResidentPublicationPolicy::RestorePluginState
            ),
        ) {
            return Err(Box::new(hex_session::service::ResidentPublicationRefusal {
                kind: hex_session::service::ResidentPublicationFailure::Other,
                playback,
                error,
            }));
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Some((source, epoch, playing)) =
            self.plugins.override_publication_source(metadata.context)
            && self
                .output
                .as_mut()
                .and_then(|output| output.publication.control())
                .and_then(|control| control.status.native_parameter_source(playing))
                != Some((source, epoch))
        {
            return Err(Box::new(hex_session::service::ResidentPublicationRefusal {
                kind: hex_session::service::ResidentPublicationFailure::Other,
                playback,
                error: "vst3 override transport changed".into(),
            }));
        }
        let preparing_output =
            if let hex_session::service::ResidentPublicationPolicy::ReplaceDocument {
                requires_plugin_profile,
            } = policy
                && self.replacement_needs_output_preflight(playback.sample_rate())
            {
                if let Err(error) = self.open_replacement_output(
                    metadata.context,
                    playback.sample_rate(),
                    requires_plugin_profile,
                ) {
                    return Err(Box::new(hex_session::service::ResidentPublicationRefusal {
                        kind: hex_session::service::ResidentPublicationFailure::Other,
                        playback,
                        error,
                    }));
                }
                true
            } else {
                false
            };
        let result = match self.prepare_resident_publication_files(
            &playback,
            metadata,
            policy,
            inputs.files.as_ref(),
        ) {
            Ok(()) => self.publish_resident_graph(
                super::resident::ResidentGraphPublication {
                    playback,
                    resources,
                    observation,
                    metadata,
                    policy,
                    metadata_limit,
                    file_sources: inputs.files.as_ref().map(|files| files.sources),
                    tempo_edit: inputs.tempo_edit,
                    device_insert_control: inputs.device_insert_control,
                },
                admit,
            ),
            Err(error) => Err(Box::new(hex_session::service::ResidentPublicationRefusal {
                kind: hex_session::service::ResidentPublicationFailure::Other,
                playback,
                error,
            })),
        };
        if preparing_output && let Err(ref refusal) = result {
            self.refuse_replacement_output(&refusal.error);
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Ok(accepted) = result.as_ref() {
            self.plugins
                .hosted_move_submitted(metadata.context, accepted);
        }
        result
    }
}
