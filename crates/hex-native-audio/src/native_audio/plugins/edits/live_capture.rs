//! Live predecessor VST3 state capture for chain-topology edits.
//! Flushes idle editor edits when stopped, captures live component/controller
//! state from the accepted predecessor, and preserves armed automation manual
//! bases via the existing saved-base scratch path.
use super::*;
use hex_audio::plugin_worker::NativeWorkerCaptureProgress;

impl Plugins {
    pub(super) fn flush_idle_editor_for_edit_capture(
        &mut self,
        output: &mut WorkerPreparedOutput,
        context: AudioSourceContext,
        source_index: usize,
        binding: Binding,
        cancellation: Option<&RequestCancellation>,
    ) -> Result<(), String> {
        let control = output.publication.control().ok_or("native output closed")?;
        let Some(witness @ (source, _)) = control.status.native_parameter_source(false) else {
            return Ok(());
        };
        if source.context.project_generation != context.project_generation
            || binding.root != source.output_identity
            || self.recording_binding().is_some()
        {
            return Ok(());
        }
        let mut waiting_previous = self
            .sources
            .get(source_index)
            .is_some_and(|entry| entry.binding == binding && entry.edit_recovery.is_some());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            check_cancel(cancellation)?;
            if self
                .sources
                .get(source_index)
                .is_none_or(|entry| entry.binding != binding)
            {
                return Ok(());
            }
            if control.status.native_parameter_source(false) != Some(witness) {
                // Playback started or output switched; live callback or
                // ordinary capture will handle state from here.
                return Ok(());
            }
            if self.is_binding_degraded_on_control(control, binding) {
                return Err("vst3 plugin degraded while preparing edit · retry".into());
            }
            let drained = self
                .poll_idle_editor_input_for_capture(
                    control,
                    witness,
                    source_index,
                    "vst3 editor group is still open · finish editing, then retry",
                    "vst3 timing changed while preparing edit · retry after audio recovers",
                )
                .map_err(str::to_owned)?;
            if waiting_previous {
                if self.sources[source_index].edit_recovery.is_none() {
                    waiting_previous = false;
                }
            } else if drained {
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                return Err("vst3 editor input did not settle · retry".into());
            }
            poll_control(control);
        }
    }

    pub(super) fn capture_predecessor_live_state(
        &mut self,
        output: &mut WorkerPreparedOutput,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        binding: Binding,
        canonical: &NativeDeviceState,
        provider: ProviderIdentity,
        cancellation: Option<&RequestCancellation>,
    ) -> Result<NativeDeviceState, String> {
        let deadline = std::time::Instant::now() + PREPARATION_TIMEOUT;
        let mut request = None;
        let mut captured = None;
        let mut refused = 0u8;
        let mut failure: Option<String> = None;
        loop {
            if failure.is_none() {
                if let Err(reason) = check_cancel(cancellation) {
                    failure = Some(reason);
                } else if std::time::Instant::now() >= deadline {
                    failure = Some("timed out capturing live vst3 state".into());
                }
            }
            let control = output.publication.control().ok_or("native output closed")?;
            if request.is_none() {
                if let Some(reason) = failure {
                    return Err(reason);
                }
                match control.begin_native_source_state_capture_on_control(binding) {
                    Ok(token) => request = Some(token),
                    Err(
                        hex_audio::prepared::NativeControlError::PreparationBusy
                        | hex_audio::prepared::NativeControlError::CaptureMailboxBusy,
                    ) => {
                        poll_control(control);
                        self.poll(output, desired);
                        continue;
                    }
                    Err(reason) => return Err(reason.to_string()),
                }
            }
            let Some(token) = request.as_ref() else {
                continue;
            };
            match control.poll_native_source_state_capture_on_control(binding, token) {
                Ok(NativeWorkerCaptureProgress::Pending)
                | Err(hex_audio::prepared::NativeControlError::PreparationBusy) => {
                    poll_control(control);
                    self.poll(output, desired);
                }
                Ok(NativeWorkerCaptureProgress::Captured(state)) => {
                    if failure.is_none() {
                        captured = Some(state);
                    }
                    break;
                }
                Ok(NativeWorkerCaptureProgress::Failed) => {
                    failure.get_or_insert_with(|| "vst3 state capture failed".to_owned());
                    break;
                }
                Ok(NativeWorkerCaptureProgress::Refused(refusal)) => {
                    request = None;
                    if let Err(reason) = save::refused_capture(&mut refused, refusal) {
                        failure.get_or_insert(reason);
                    }
                    if failure.is_some() {
                        break;
                    }
                    poll_control(control);
                    self.poll(output, desired);
                }
                Err(reason) => {
                    failure.get_or_insert_with(|| reason.to_string());
                    break;
                }
            }
        }
        if let Some(reason) = failure {
            return Err(reason);
        }
        let mut live = captured.ok_or("vst3 capture terminal is missing")?;
        let control = output.publication.control().ok_or("native output closed")?;
        let selection = armed_selection(control, binding, cancellation)?;
        if let Some(selection) = selection.as_ref() {
            let host = self
                .host
                .as_ref()
                .ok_or("qualified vst3 helper unavailable")?;
            let bases = if original_state(control, binding, cancellation)?.processing_eq(canonical)
            {
                None
            } else {
                Some(canonical_bases(
                    host,
                    control,
                    CanonicalBasesRequest {
                        binding,
                        state: canonical,
                        selection,
                        cancellation,
                        stopped: None,
                        diagnostics: self.diagnostics.as_ref(),
                    },
                )?)
            };
            let base_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            let mut scratch = loop {
                check_cancel(cancellation)?;
                match host.begin_saved_base_capture_on_control(
                    control,
                    binding,
                    canonical,
                    &live,
                    selection,
                    bases.as_ref(),
                ) {
                    Ok(scratch) => break scratch,
                    Err(
                        hex_audio::prepared::NativeControlError::PreparationBusy
                        | hex_audio::prepared::NativeControlError::SourceBusy,
                    ) if std::time::Instant::now() < base_deadline => poll_control(control),
                    Err(error) => return Err(error.to_string()),
                }
            };
            loop {
                let mut cancelled = || {
                    cancellation.is_some_and(RequestCancellation::is_cancelled)
                        || std::time::Instant::now() >= base_deadline
                };
                if let Some(terminal) = scratch.poll_on_control(control, &mut cancelled) {
                    live = terminal.map_err(|error| error.to_string())?;
                    break;
                }
                poll_control(control);
            }
        }
        if provider_identity(&live)? != provider {
            return Err("captured vst3 live state identity differs".into());
        }
        live.with_host_metadata_from(canonical)
            .map_err(|error| error.to_string())
    }
}
