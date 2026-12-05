//! Failed VST3 custody inspection, verified recovery copying, and release helpers on [`Lane`].
use super::*;

pub(super) fn same_plugin_observation(
    left: &super::super::PluginParameterObservation,
    right: &super::super::PluginParameterObservation,
) -> bool {
    use super::super::PluginParameterObservation::{Delivered, Restored};
    if left != right {
        return false;
    }
    match (left, right) {
        (Delivered(a), Delivered(b)) | (Restored(a), Restored(b)) => {
            match (a.application.value, b.application.value) {
                (
                    super::super::automation_draft::Vst3ApplicationValue::Value(a),
                    super::super::automation_draft::Vst3ApplicationValue::Value(b),
                ) => a.to_bits() == b.to_bits(),
                _ => true,
            }
        }
        _ => true,
    }
}

impl Lane {
    pub(in super::super) fn failed_plugin_identity(
        &self,
    ) -> Option<(DeviceAutomationTakeScope, &Path)> {
        let failed = self.failed.as_ref()?;
        matches!(
            failed.scope.target,
            DeviceCaptureTarget::Vst3(_) | DeviceCaptureTarget::Vst3Group(_)
        )
        .then_some((failed.scope, failed.outcome.path.as_path()))
    }

    pub(in super::super) fn failed_source(
        &self,
        scope: DeviceAutomationTakeScope,
    ) -> Result<DeviceAutomationSource, String> {
        let failed = self
            .failed
            .as_ref()
            .ok_or("no failed device automation custody is available")?;
        if failed.scope != scope || !failed.source.matches(scope) {
            return Err("device automation recovery belongs to another take".into());
        }
        Ok(failed.source)
    }

    pub(in super::super) fn failed_outcome(
        &self,
        scope: DeviceAutomationTakeScope,
    ) -> Result<&Arc<DraftWorkerOutcome>, String> {
        self.failed_source(scope)?;
        self.failed
            .as_ref()
            .map(|failed| &failed.outcome)
            .ok_or_else(|| "no failed device automation custody is available".into())
    }

    pub(in super::super) fn copy_failed_plugin(
        &mut self,
        scope: DeviceAutomationTakeScope,
        destination: &Path,
        max_events: u64,
        observations: Vec<super::super::PluginParameterObservation>,
    ) -> Result<Step, String> {
        let source = self.failed_source(scope)?;
        if !matches!(
            scope.target,
            DeviceCaptureTarget::Vst3(_) | DeviceCaptureTarget::Vst3Group(_)
        ) || max_events > hex_project::MAX_DEVICE_AUTOMATION_POINTS as u64
            || observations.len() > MAX_FAILED_PLUGIN_EDITOR_OBSERVATIONS
        {
            return Err("invalid VST3 recovery target or budget".into());
        }
        let failed = self
            .failed
            .as_ref()
            .ok_or("no failed device automation custody is available")?;
        let destination = super::super::recovery::absolute_document_path(destination)?;
        let copy_path = destination.clone();
        let copied_observations = observations.clone();
        self.failed_copy
            .start_with_receipt(&failed.outcome, move |outcome| {
                copy_failed_plugin_with_receipt_on_control(
                    outcome,
                    &copy_path,
                    DraftReadLimits {
                        max_source_bytes: hex_storage::MAX_PROJECT_DOCUMENT_BYTES as u64,
                    },
                    max_events,
                    scope,
                    source,
                    &copied_observations,
                )
            })?;
        self.copy_destination = Some(PendingCopy::Plugin {
            path: destination,
            observations,
        });
        Ok(Step::Progress(DeviceAutomationTakeProgress::Pending))
    }

    pub(in super::super) fn inspect_failed_plugin_copy(
        &self,
        scope: DeviceAutomationTakeScope,
        observations: &[super::super::PluginParameterObservation],
    ) -> Result<Step, String> {
        self.failed_source(scope)?;
        if self.copy_destination.is_some() {
            return Err("automation recovery copy is still pending".into());
        }
        let copy = self
            .verified_plugin_copy
            .as_ref()
            .ok_or("no verified VST3 recovery copy is available")?;
        if copy.observations.len() != observations.len()
            || !copy
                .observations
                .iter()
                .zip(observations)
                .all(|(a, b)| same_plugin_observation(a, b))
        {
            return Err("retained VST3 observations changed after recovery copy".into());
        }
        Ok(Step::Progress(DeviceAutomationTakeProgress::VerifiedCopy {
            path: copy.path.clone(),
            receipt: copy.receipt,
        }))
    }

    pub(in super::super) fn release_failed_plugin_copy(
        &mut self,
        scope: DeviceAutomationTakeScope,
        path: &Path,
        receipt: RecoveryCopyReceipt,
        observations: &[super::super::PluginParameterObservation],
    ) -> Result<(), String> {
        let Step::Progress(DeviceAutomationTakeProgress::VerifiedCopy {
            path: found,
            receipt: identity,
        }) = self.inspect_failed_plugin_copy(scope, observations)?
        else {
            return Err("verified VST3 recovery copy is unavailable".into());
        };
        if found != path || identity != receipt {
            return Err("verified VST3 recovery copy changed".into());
        }
        self.verified_plugin_copy = None;
        self.failed = None;
        Ok(())
    }
}
