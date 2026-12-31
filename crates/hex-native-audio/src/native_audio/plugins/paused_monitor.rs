//! Independent stopped monitor sources use the original Root's worker and
//! endpoint custody. Only immutable graph state is restored into each worker.
use super::*;
use hex_audio::prepared::{AppliedAudioSource, NativeControlError, PublicationControl};
use hex_engine::{PausedMonitorForeignBinding, PausedTrackMonitor};
use hex_session::service::{PausedInputMonitorRequest, RequestCancellation};
use std::time::{Duration, Instant};

pub(in crate::native_audio) const PREPARATION_TIMEOUT: Duration = Duration::from_secs(10);

/// Explicit physical input preparation retains its request boundary. Ordinary
/// paused notes advance the same construction and installation one poll at a time.
pub(in crate::native_audio) struct PausedMonitorPreparation<'a> {
    scope: (AppliedAudioSource, u64),
    cancellation: Option<&'a RequestCancellation>,
    deadline: Instant,
}

impl<'a> PausedMonitorPreparation<'a> {
    pub(in crate::native_audio) fn new(
        request: PausedInputMonitorRequest,
        cancellation: Option<&'a RequestCancellation>,
    ) -> Self {
        Self {
            scope: (
                AppliedAudioSource {
                    context: request.source.context,
                    output_identity: request.source.output_identity,
                    audio_revision: request.source.audio_revision,
                },
                request.transport_epoch,
            ),
            cancellation,
            deadline: Instant::now() + PREPARATION_TIMEOUT,
        }
    }

    fn wait<T>(
        &self,
        control: &mut PublicationControl,
        mut attempt: impl FnMut(&mut PublicationControl) -> Result<Option<T>, NativeControlError>,
    ) -> Result<T, String> {
        loop {
            if self
                .cancellation
                .is_some_and(RequestCancellation::is_cancelled)
                || control.status.paused_input_source() != Some(self.scope)
            {
                return Err("paused vst3 monitor source changed".into());
            }
            if Instant::now() >= self.deadline {
                return Err("paused vst3 monitor preparation timed out".into());
            }
            match attempt(control) {
                Ok(Some(value)) => return Ok(value),
                Ok(None) => {}
                Err(error) if paused_monitor_busy(&error) => {}
                Err(error) => return Err(bounded_error(error.to_string())),
            }
            edits::poll_control(control);
        }
    }
}

pub(in crate::native_audio) fn paused_monitor_busy(error: &NativeControlError) -> bool {
    matches!(
        error,
        NativeControlError::PreparationBusy
            | NativeControlError::SourceBusy
            | NativeControlError::EndpointPublicationBusy
            | NativeControlError::SelectionBusy
    )
}

pub(in crate::native_audio) struct PausedEffects {
    replacements: Vec<PausedMonitorForeignBinding>,
    count: usize,
    preparing: Option<Binding>,
    installation: PausedEffectInstallation,
}

#[derive(Default)]
struct PausedEffectInstallation {
    installed: usize,
    submitted: bool,
}

impl PausedEffects {
    pub(in crate::native_audio) fn bindings(&self) -> &[PausedMonitorForeignBinding] {
        &self.replacements
    }

    pub(in crate::native_audio) fn poll(
        &mut self,
        plugins: &mut Plugins,
        control: &mut PublicationControl,
        revision: &PreparedRevision,
        scope: (AppliedAudioSource, u64),
    ) -> Result<bool, NativeControlError> {
        if self.replacements.len() < self.count {
            self.prepare_one(plugins, control, revision)?;
            return Ok(false);
        }
        self.installation
            .poll(control, scope, &plugins.paused_monitor_sources)
    }

    fn prepare_one(
        &mut self,
        plugins: &mut Plugins,
        control: &mut PublicationControl,
        revision: &PreparedRevision,
    ) -> Result<(), NativeControlError> {
        let host = plugins
            .host
            .as_ref()
            .ok_or_else(|| NativeControlError::failed("qualified vst3 helper unavailable"))?;
        let node = PausedTrackMonitor::foreign_effect_nodes_on_control(revision)
            .nth(self.replacements.len())
            .ok_or_else(|| NativeControlError::failed("paused vst3 monitor graph changed"))?;
        let effect = node.foreign_processor().ok_or_else(|| {
            NativeControlError::failed("paused vst3 monitor effect identity differs")
        })?;
        if effect.is_instrument_profile()
            || node.automation.foreign().is_some()
            || node.modulation.is_some()
        {
            return Err(NativeControlError::failed(
                "paused vst3 monitoring requires an effect without source-bound automation or modulation",
            ));
        }
        let state = node.configuration.as_deref().ok_or_else(|| {
            NativeControlError::failed("paused vst3 monitor effect state unavailable")
        })?;
        let original = effect.binding().ok_or_else(|| {
            NativeControlError::failed("paused vst3 monitor original binding unavailable")
        })?;
        let Some(binding) = self.preparing else {
            let metadata = control.native_source_metadata(original)?;
            let binding = host.begin_paused_on_control(
                control,
                hex_audio::plugin_effects::BeginEffectRequest {
                    selection: metadata.selection(),
                    owner: node.owner,
                    device_id: node.device_id,
                    graph: original.graph,
                    sample_rate: node.sample_rate,
                    profile: PluginProfile::Effect,
                    restore: Some(state.clone()),
                    timings: None,
                },
            )?;
            plugins.paused_monitor_sources.push(binding);
            self.preparing = Some(binding);
            return Ok(());
        };
        match control.native_source_preparation_progress(binding) {
            Some(Progress::Facts(_)) => {
                host.complete_on_control(control, binding, EffectPresentationPlan::AllowUnknown)?
            }
            Some(Progress::Prepared { .. }) => control.start_native_effect(binding)?,
            Some(Progress::Effect { .. }) => {
                let replacement =
                    control.with_native_effect_definition(&[binding], |definition| {
                        definition
                            .prepared_processor_on_control(node)
                            .map_err(|error| error.to_string())?
                            .ok_or_else(|| "paused vst3 monitor restored state differs".into())
                    })?;
                self.replacements.push(PausedMonitorForeignBinding {
                    original,
                    replacement,
                });
                self.preparing = None;
                if self.replacements.len() == self.count {
                    self.replacements
                        .sort_unstable_by_key(|effect| effect.original);
                }
            }
            Some(Progress::Failed | Progress::Retiring | Progress::Complete) => {
                return Err(NativeControlError::failed(
                    control
                        .try_native_source_preparation_error(binding)?
                        .unwrap_or_else(|| "paused vst3 effect preparation refused".into()),
                ));
            }
            Some(Progress::Preparing) | None => {}
        }
        Ok(())
    }
}

impl PausedEffectInstallation {
    fn poll(
        &mut self,
        control: &mut PublicationControl,
        (source, epoch): (AppliedAudioSource, u64),
        bindings: &[Binding],
    ) -> Result<bool, NativeControlError> {
        let Some(&binding) = bindings.get(self.installed) else {
            return Ok(true);
        };
        if !self.submitted {
            control.publish_paused_monitor_native_source_endpoint(binding, source, epoch)?;
            self.submitted = true;
            return Ok(false);
        }
        if let Some((loaned, live)) = control.native_source_endpoint_status(binding)
            && (!loaned || !live)
        {
            return Err(NativeControlError::failed(
                "paused vst3 monitor endpoint returned or stopped",
            ));
        }
        if control.native_source_endpoint_installed(binding) == Some(true) {
            self.installed += 1;
            self.submitted = false;
        }
        Ok(self.installed == bindings.len())
    }
}

impl Plugins {
    pub(in crate::native_audio) fn report_paused_note_refusal(
        &self,
        scope: (AppliedAudioSource, u64),
        error: String,
    ) {
        if let Some(log) = &self.diagnostics {
            let (source, epoch) = scope;
            let _ = log.record_typed(
                hex_diagnostics::Level::Warn,
                hex_diagnostics::Category::Audio,
                &format!(
                    "vst3_pause v=1 stage=monitor_refused revision={} epoch={epoch} reason={}",
                    source.audio_revision,
                    bounded_error(error),
                ),
            );
        }
    }
    /// Only after the monitor owner has been destroyed on control can its
    /// bindings retire. Actual endpoint returns and worker joins stay in Root.
    pub(in crate::native_audio) fn reap_paused_monitor(
        &mut self,
        control: &mut PublicationControl,
    ) {
        self.paused_monitor_sources.retain(|&binding| {
            let _ = control.retire_native_source_preparation(binding);
            control.recover_native_source_preparation(binding).is_none()
        });
    }

    pub(in crate::native_audio) fn begin_paused_effects(
        &self,
        control: &PublicationControl,
        revision: &PreparedRevision,
    ) -> Result<PausedEffects, NativeControlError> {
        if !self.paused_monitor_sources.is_empty() {
            return Err(NativeControlError::SourceBusy);
        }
        let count = PausedTrackMonitor::foreign_effect_nodes_on_control(revision).count();
        let mut replacements = Vec::new();
        if count != 0 {
            self.host
                .as_ref()
                .ok_or_else(|| NativeControlError::failed("qualified vst3 helper unavailable"))?;
            if !self.configured || count > self.paused_monitor_sources.capacity() {
                return Err(NativeControlError::failed(
                    "vst3 monitor sources exceed the reserved capacity",
                ));
            }
            let needed = count.checked_add(self.scratch_capacity).ok_or_else(|| {
                NativeControlError::failed("vst3 monitor source capacity overflow")
            })?;
            if !control.has_vacant_native_source_slots_on_control(needed) {
                return Err(NativeControlError::failed(
                    "vst3 monitor source capacity is unavailable",
                ));
            }
            replacements.try_reserve_exact(count).map_err(|_| {
                NativeControlError::failed("vst3 monitor effect storage unavailable")
            })?;
            if replacements.capacity() != count {
                return Err(NativeControlError::failed(
                    "vst3 monitor effect storage differs from its reservation",
                ));
            }
        }
        Ok(PausedEffects {
            replacements,
            count,
            preparing: None,
            installation: Default::default(),
        })
    }

    pub(in crate::native_audio) fn prepare_paused_monitor_effects(
        &mut self,
        control: &mut PublicationControl,
        preparation: &PausedMonitorPreparation<'_>,
        revision: &PreparedRevision,
    ) -> Result<Vec<PausedMonitorForeignBinding>, String> {
        if !self.paused_monitor_sources.is_empty() {
            preparation.wait(control, |control| {
                self.reap_paused_monitor(control);
                Ok(self.paused_monitor_sources.is_empty().then_some(()))
            })?;
        }
        let mut effects = self
            .begin_paused_effects(control, revision)
            .map_err(|error| bounded_error(error.to_string()))?;
        preparation.wait(control, |control| {
            if effects.replacements.len() == effects.count {
                return Ok(Some(()));
            }
            effects.prepare_one(self, control, revision)?;
            Ok(None)
        })?;
        Ok(effects.replacements)
    }

    pub(in crate::native_audio) fn install_paused_monitor_effects(
        &self,
        control: &mut PublicationControl,
        preparation: &PausedMonitorPreparation<'_>,
    ) -> Result<(), String> {
        let mut installation = PausedEffectInstallation::default();
        preparation.wait(control, |control| {
            installation
                .poll(control, preparation.scope, &self.paused_monitor_sources)
                .map(|ready| ready.then_some(()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_monitor_busy_retries_only_expected_typed_busy_variants() {
        for retryable in [
            NativeControlError::PreparationBusy,
            NativeControlError::SourceBusy,
            NativeControlError::EndpointPublicationBusy,
            NativeControlError::SelectionBusy,
        ] {
            assert!(
                paused_monitor_busy(&retryable),
                "expected retryable busy for {retryable:?}"
            );
        }
        for immediate_fail in [
            NativeControlError::ControllerMailboxBusy,
            NativeControlError::ParameterMailboxBusy,
            NativeControlError::CaptureMailboxBusy,
            NativeControlError::failed("native source differs"),
            NativeControlError::failed("terminal failure mentioning busy"),
        ] {
            assert!(
                !paused_monitor_busy(&immediate_fail),
                "expected immediate terminal failure for {immediate_fail:?}"
            );
        }
    }
}
