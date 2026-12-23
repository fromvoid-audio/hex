//! Stopped renewal borrows Root's existing source fence and original return
//! carriers. These scalar stages never stand in for graph/endpoint return or ACK.
use super::*;
use hex_audio::prepared::{
    PublicationControl, PublicationPolicy, StoppedEditFence, StoppedEditFenceState,
};

pub(super) struct Restore {
    context: AudioSourceContext,
    source: hex_audio::prepared::AppliedAudioSource,
    fence: StoppedEditFence,
    stage: Stage,
    prepared_sources: Vec<bool>,
    result: Option<Result<(), String>>,
    submitted: Option<u64>,
}
#[derive(Debug, PartialEq, Eq)]
enum Stage {
    Fence,
    Return {
        hold_release_deadline: std::time::Instant,
    },
    Renew(usize),
    Reactivate(Binding),
    RefreshLatency(Binding),
    Prepare,
    Ready,
}
impl Stage {
    fn is_returning_epoch(&self) -> bool {
        !matches!(self, Self::Fence | Self::Return { .. })
    }
}
fn next_stage_after_reactivate(index: usize, binding: Binding, observes_latency: bool) -> Stage {
    if observes_latency {
        Stage::RefreshLatency(binding)
    } else {
        Stage::Renew(index + 1)
    }
}
impl Restore {
    pub(super) fn is_returning_epoch(&self) -> bool {
        self.stage.is_returning_epoch()
    }
    pub(super) fn submitted_revision(&self) -> Option<u64> {
        self.submitted
    }
    pub(super) fn submitted(&self) -> bool {
        self.submitted.is_some()
    }
    pub(super) fn output_closed(&mut self) {
        self.result = Some(Err("stopped vst3 restore output changed".into()));
    }
    fn is_ready_vacant_on(&self, output_identity: Option<u64>) -> bool {
        restore_is_ready_vacant(
            &self.stage,
            self.result.as_ref(),
            self.submitted(),
            self.source.output_identity,
            output_identity,
        )
    }
    fn can_reuse_for(&self, context: AudioSourceContext, output_identity: Option<u64>) -> bool {
        restore_can_reuse_for(
            &self.stage,
            self.result.as_ref(),
            self.submitted(),
            self.context,
            self.source.output_identity,
            context,
            output_identity,
        )
    }
}

fn restore_is_ready_vacant(
    stage: &Stage,
    result: Option<&Result<(), String>>,
    submitted: bool,
    source_output_identity: u64,
    output_identity: Option<u64>,
) -> bool {
    *stage == Stage::Ready
        && matches!(result, Some(Ok(())))
        && !submitted
        && output_identity == Some(source_output_identity)
}

fn restore_can_reuse_for(
    stage: &Stage,
    result: Option<&Result<(), String>>,
    submitted: bool,
    restore_context: AudioSourceContext,
    source_output_identity: u64,
    context: AudioSourceContext,
    output_identity: Option<u64>,
) -> bool {
    restore_is_ready_vacant(
        stage,
        result,
        submitted,
        source_output_identity,
        output_identity,
    ) && restore_context.project_generation == context.project_generation
        && restore_context.editor_revision <= context.editor_revision
}
fn degrade_restore_source(
    source: &mut Source,
    degraded: &mut degraded::DegradedReport<Binding>,
    degraded_changed: &mut Option<DegradedChange>,
    output_id: u64,
    project_generation: u64,
    reason: &str,
) {
    let binding = source.binding;
    let device = source.device;
    source.accepted = false;
    source.retiring = true;
    source.edit_backlog = false;
    if let Some(entries) = degraded.mark_degraded(output_id, binding, device, Some(reason)) {
        *degraded_changed = Some((project_generation, output_id, entries));
    }
}
impl Plugins {
    fn has_pending_controller_query(&self) -> bool {
        self.parameters
            .as_ref()
            .is_some_and(parameters::Inventory::has_pending_token)
            || self
                .parameter_conversion
                .as_ref()
                .is_some_and(parameter_conversion::Conversion::has_pending_token)
            || self.editor_ops.iter().any(|op| op.request.is_some())
            || self.editor_visibility.iter().any(|op| op.request.is_some())
    }
    pub(super) fn restored_canonical_source(
        &self,
        context: AudioSourceContext,
    ) -> Option<(hex_audio::prepared::AppliedAudioSource, StoppedEditFence)> {
        self.restore
            .as_ref()
            .filter(|restore| {
                restore.context == context
                    && matches!(restore.result, Some(Ok(())))
                    && !restore.submitted()
            })
            .map(|restore| (restore.source, restore.fence))
    }
    pub fn prepare_restore(
        &mut self,
        output: &mut WorkerPreparedOutput,
        context: AudioSourceContext,
    ) -> Result<Option<bool>, String> {
        let output_identity = output
            .publication
            .control()
            .as_deref()
            .and_then(PublicationControl::output_identity);
        if let Some(restore) = self.restore.as_mut() {
            if restore.context == context {
                return restore.result.as_ref().map_or(Ok(Some(false)), |result| {
                    result.as_ref().map(|()| Some(true)).map_err(Clone::clone)
                });
            }
            if restore.can_reuse_for(context, output_identity) {
                restore.context = context;
                return Ok(Some(true));
            }
            return Err("stopped vst3 restore source changed".into());
        }
        let control = output.publication.control().ok_or("native output closed")?;
        if let Some(output_id) = control.output_identity() {
            let mut newly_degraded = Vec::new();
            for source in &mut self.sources {
                if source.accepted && !source.retiring {
                    let status = control.native_source_endpoint_status(source.binding);
                    let faulted = status == Some((true, false))
                        && !control.native_source_revoked_for_stop(source.binding);
                    if faulted || self.degraded.is_binding_degraded(output_id, source.binding) {
                        let diagnostic =
                            control.take_native_source_failure_diagnostic(source.binding);
                        source.accepted = false;
                        source.retiring = true;
                        source.edit_backlog = false;
                        newly_degraded.push((source.binding, source.device, diagnostic));
                    }
                }
            }
            for (binding, device, diagnostic) in newly_degraded {
                self.note_degraded_source(
                    context.project_generation,
                    output_id,
                    binding,
                    device,
                    diagnostic.as_deref(),
                );
            }
        }
        if !self
            .sources
            .iter()
            .any(|source| source.accepted && !source.retiring)
        {
            return Ok(None);
        }
        // Constructor/sampler restoration has its own existing owner. This
        // adapter renews only the ordinary graphs it compiled from its sources.
        if control.status.applied_audio_source().is_some() {
            return Ok(None);
        }
        let source = control
            .status
            .ordinary_native_restore_source()
            .ok_or("ordinary vst3 restore source unavailable")?;
        // A live edit can commit on the session worker while its callback
        // handoff is refused (leaving the applied graph on an earlier revision
        // of the same project generation). Stop must still restore the current
        // canonical revision once no publication is in flight.
        let recoverable_revision = source.context.project_generation == context.project_generation
            && source.context.editor_revision <= context.editor_revision
            && !control.status.publication_in_flight();
        if self.pending.is_some() || !recoverable_revision {
            return Err("stopped vst3 source is not current".into());
        }
        let fence = control
            .request_ordinary_native_epoch_fence(source)
            .map_err(str::to_owned)?;
        self.invalidate_editor_close();
        self.release_replay_editor_hold(Some(control));
        if let Some(inventory) = self.parameters.as_mut() {
            inventory.request_yield();
        }
        self.restore = Some(Restore {
            context,
            source,
            fence,
            stage: Stage::Fence,
            prepared_sources: Vec::new(),
            result: None,
            submitted: None,
        });
        Ok(Some(false))
    }
    pub fn restore_ready(&self) -> bool {
        self.restore
            .as_ref()
            .is_some_and(|restore| restore.result.is_some())
    }
    pub fn cancel_restore(&mut self, control: Option<&mut PublicationControl>) {
        let output_identity = control
            .as_deref()
            .and_then(PublicationControl::output_identity);
        if self.restore.as_ref().is_some_and(|restore| {
            restore.submitted.is_some() || restore.is_ready_vacant_on(output_identity)
        }) {
            // Once Stage::Return vacated the callback and all VST3 endpoints
            // renewed to Stage::Ready, releasing the fence before a graph
            // installs leaves `recording_source() == None` and permanently
            // bricks subsequent restores. Keep the ready fence for retry.
            return;
        }
        if let Some(restore) = self.restore.take()
            && let Some(control) = control
            && control.output_identity() == Some(restore.source.output_identity)
        {
            control.release_stopped_edit_fence(restore.fence);
        }
    }
    pub fn cancel_restore_for_document_replacement(
        &mut self,
        control: Option<&mut PublicationControl>,
    ) {
        if self
            .restore
            .as_ref()
            .is_some_and(|restore| restore.submitted.is_some())
        {
            return;
        }
        if let Some(restore) = self.restore.take()
            && let Some(control) = control
            && control.output_identity() == Some(restore.source.output_identity)
        {
            control.release_stopped_edit_fence(restore.fence);
        }
    }
    pub fn restore_policy(
        &self,
        context: AudioSourceContext,
    ) -> Result<Option<PublicationPolicy>, String> {
        let Some(restore) = self.restore.as_ref() else {
            return Ok(None);
        };
        if restore.context != context
            || !matches!(restore.result, Some(Ok(())))
            || restore.submitted.is_some()
        {
            return Err("stopped vst3 restoration is not ready for publication".into());
        }
        Ok(Some(PublicationPolicy::InstallUnderNativeEpoch(
            restore.fence,
        )))
    }
    pub fn restore_submitted(&mut self, revision: u64) {
        if let Some(restore) = self.restore.as_mut() {
            restore.submitted = Some(revision);
        }
    }
    pub fn poll_restore(
        &mut self,
        control: &mut PublicationControl,
        context: Option<AudioSourceContext>,
    ) {
        let pending_controller_query = self.has_pending_controller_query();
        let Some(restore) = self.restore.as_mut() else {
            return;
        };
        if let Some(revision) = restore.submitted {
            if control.output_identity() == Some(restore.source.output_identity)
                && (control.status.applied_revision.load(Acquire) == revision
                    || control
                        .status
                        .rejected_revision()
                        .is_some_and(|(rejected, _)| rejected == revision))
            {
                control.release_stopped_edit_fence(restore.fence);
                self.restore = None;
            }
            return;
        }
        if restore.result.is_some() {
            return;
        }
        let result = (|| -> Result<bool, String> {
            loop {
                if context != Some(restore.context)
                    || control.output_identity() != Some(restore.source.output_identity)
                {
                    return Err("stopped vst3 restore source changed".into());
                }
                match restore.stage {
                    Stage::Fence => match control.stopped_edit_fence_state(restore.fence) {
                        StoppedEditFenceState::Pending => return Ok(false),
                        StoppedEditFenceState::Refused => {
                            // The editor holds Play until this restore settles;
                            // another transport source started playback first.
                            return Err("playback started before vst3 effects were restored".into());
                        }
                        StoppedEditFenceState::Ready => {
                            let hold_release_deadline = std::time::Instant::now()
                                .checked_add(PREPARATION_TIMEOUT)
                                .ok_or("stopped vst3 editor hold deadline unavailable")?;
                            restore.stage = Stage::Return {
                                hold_release_deadline,
                            };
                        }
                    },
                    // The original controller must settle its exact release and any
                    // in-flight controller query before returning the endpoint and
                    // quiescing/reusing the SDK child.
                    Stage::Return {
                        hold_release_deadline,
                    } if self.editor_close.is_some()
                        || self.replay_editor_hold.is_some()
                        || pending_controller_query =>
                    {
                        if std::time::Instant::now() >= hold_release_deadline {
                            return Err(
                                "could not confirm release of the original vst3 editor hold".into(),
                            );
                        }
                        return Ok(false);
                    }
                    Stage::Return { .. } => match control
                        .return_stopped_ordinary_native_epoch_runtime(restore.source, restore.fence)
                    {
                        Ok(()) => restore.stage = Stage::Renew(0),
                        Err(hex_audio::prepared::NativeControlError::EpochPublicationBusy) => {
                            return Ok(false);
                        }
                        Err(reason) => return Err(reason.to_string()),
                    },
                    Stage::Renew(index) => {
                        if let Some(source) = self.sources.get_mut(index) {
                            if source.accepted && !source.retiring {
                                let output_id = restore.source.output_identity;
                                if self.degraded.is_binding_degraded(output_id, source.binding) {
                                    source.accepted = false;
                                    source.retiring = true;
                                    restore.stage = Stage::Renew(index + 1);
                                    continue;
                                }
                                let Some(state) =
                                    control.native_source_prepared_state(source.binding)
                                else {
                                    return Ok(false);
                                };
                                let clap = state.type_id()
                                    == hex_audio::plugin_effects::clap_state::TYPE_ID;
                                let renewal = if clap {
                                    control.quiesce_native_source_preparation(
                                        source.binding,
                                        source.binding.graph,
                                    )
                                } else {
                                    let lease = source.editor_retirement.lease.as_mut().ok_or(
                                        "stopped vst3 restore lost its editor receipt reservation",
                                    )?;
                                    control.quiesce_native_source_with_editor_reservation(
                                        source.binding,
                                        source.binding.graph,
                                        lease,
                                    )
                                };
                                match renewal {
                                    Ok(binding) => {
                                        let previous = source.binding;
                                        source.binding = binding;
                                        source.queued = false;
                                        if clap {
                                            restore.stage = Stage::Renew(index + 1);
                                            continue;
                                        }
                                        for pending in &mut self.sources {
                                            pending.editor_retirement.renew_successor(
                                                previous,
                                                binding,
                                                restore.context,
                                            );
                                        }
                                        // Deactivate/reactivate the stopped component on
                                        // the main lane immediately so VST3 effects flush
                                        // reverb/delay DSP buffers without waiting an extra
                                        // worker poll tick per plugin.
                                        restore.stage = Stage::Reactivate(binding);
                                        continue;
                                    }
                                    Err(ref error) if error.is_epoch_retryable() => {
                                        return Ok(false);
                                    }
                                    Err(
                                        hex_audio::prepared::NativeControlError::EpochOutputClosing,
                                    ) => {
                                        return Err("native epoch output is closing".into());
                                    }
                                    Err(reason) => {
                                        // Isolate this single failed/revoked plugin so healthy
                                        // plugins continue their stopped epoch renewal cleanly.
                                        let diagnostic = control
                                            .take_native_source_failure_diagnostic(source.binding)
                                            .unwrap_or_else(|| reason.to_string());
                                        degrade_restore_source(
                                            source,
                                            &mut self.degraded,
                                            &mut self.degraded_changed,
                                            output_id,
                                            restore.context.project_generation,
                                            diagnostic.as_str(),
                                        );
                                    }
                                }
                            }
                            restore.stage = Stage::Renew(index + 1);
                        } else {
                            restore.prepared_sources.clear();
                            restore.prepared_sources.resize(self.sources.len(), false);
                            restore.stage = Stage::Prepare;
                        }
                    }
                    Stage::Reactivate(binding) => {
                        let index = self
                            .sources
                            .iter()
                            .position(|source| source.binding == binding && !source.retiring)
                            .ok_or("vst3 reactivation source changed")?;
                        match control.reactivate_native_source_on_control(binding) {
                            Ok(Some(_)) => {
                                restore.stage = next_stage_after_reactivate(
                                    index,
                                    binding,
                                    self.sources[index].observes_latency,
                                );
                            }
                            Err(hex_audio::prepared::NativeControlError::PreparationBusy) => {
                                return Ok(false);
                            }
                            Err(
                                hex_audio::prepared::NativeControlError::ReactivationOutputClosing,
                            ) => {
                                return Err("native reactivation output is closing".into());
                            }
                            Ok(None) | Err(_) => {
                                let reason = control
                                    .native_source_preparation_error(binding)
                                    .unwrap_or_else(|| "vst3 reactivation refused".into());
                                degrade_restore_source(
                                    &mut self.sources[index],
                                    &mut self.degraded,
                                    &mut self.degraded_changed,
                                    restore.source.output_identity,
                                    restore.context.project_generation,
                                    reason.as_str(),
                                );
                                restore.stage = Stage::Renew(index + 1);
                            }
                        }
                    }
                    Stage::RefreshLatency(binding) => {
                        let index = self
                            .sources
                            .iter()
                            .position(|source| source.binding == binding && !source.retiring)
                            .ok_or("vst3 latency source changed")?;
                        match control.settle_native_latency_on_control(binding) {
                            Ok(Some(_)) => restore.stage = Stage::Renew(index + 1),
                            Err(hex_audio::prepared::NativeControlError::PreparationBusy) => {
                                return Ok(false);
                            }
                            Err(
                                hex_audio::prepared::NativeControlError::ReactivationOutputClosing,
                            ) => {
                                return Err("native reactivation output is closing".into());
                            }
                            Ok(None) | Err(_) => {
                                let reason = control
                                    .native_source_preparation_error(binding)
                                    .unwrap_or_else(|| "vst3 latency reactivation refused".into());
                                degrade_restore_source(
                                    &mut self.sources[index],
                                    &mut self.degraded,
                                    &mut self.degraded_changed,
                                    restore.source.output_identity,
                                    restore.context.project_generation,
                                    reason.as_str(),
                                );
                                restore.stage = Stage::Renew(index + 1);
                            }
                        }
                    }
                    Stage::Prepare => {
                        #[cfg(not(all(test, feature = "allocation-probe")))]
                        let presentation = None;
                        #[cfg(all(test, feature = "allocation-probe"))]
                        let presentation = self.presentation;
                        let host = self
                            .host
                            .as_ref()
                            .ok_or("qualified vst3 helper unavailable")?;
                        if restore.prepared_sources.len() < self.sources.len() {
                            restore.prepared_sources.resize(self.sources.len(), false);
                        }
                        let mut all_ready = true;
                        for (index, source) in self.sources.iter_mut().enumerate() {
                            if restore.prepared_sources[index] {
                                continue;
                            }
                            if !source.accepted || source.retiring {
                                restore.prepared_sources[index] = true;
                                continue;
                            }
                            // Advance each renewed source through Facts -> Prepared -> Effect ->
                            // endpoint loan in one pass so all endpoints install on the next
                            // single audio callback instead of serially across many callbacks.
                            for _ in 0..4 {
                                let before = control
                                    .native_source_preparation_progress(source.binding)
                                    .as_ref()
                                    .map(std::mem::discriminant);
                                let was_queued = source.queued;
                                match advance_source(host, presentation, control, source) {
                                    Ok(Some(_)) => {
                                        restore.prepared_sources[index] = true;
                                        break;
                                    }
                                    Ok(None) => {
                                        let after = control
                                            .native_source_preparation_progress(source.binding)
                                            .as_ref()
                                            .map(std::mem::discriminant);
                                        if after == before && source.queued == was_queued {
                                            break;
                                        }
                                    }
                                    Err(reason) => {
                                        if control.output_identity()
                                            != Some(restore.source.output_identity)
                                        {
                                            return Err(reason);
                                        }
                                        // Isolate this single plugin's renewal failure so healthy
                                        // plugins finish restoring cleanly.
                                        degrade_restore_source(
                                            source,
                                            &mut self.degraded,
                                            &mut self.degraded_changed,
                                            restore.source.output_identity,
                                            restore.context.project_generation,
                                            reason.as_str(),
                                        );
                                        restore.prepared_sources[index] = true;
                                        break;
                                    }
                                }
                            }
                            if !restore.prepared_sources[index] {
                                all_ready = false;
                            }
                        }
                        if all_ready {
                            restore.stage = Stage::Ready;
                            return Ok(true);
                        }
                        return Ok(false);
                    }
                    Stage::Ready => return Ok(true),
                }
            }
        })();
        match result {
            Ok(true) => restore.result = Some(Ok(())),
            Ok(false) => {}
            Err(error) => restore.result = Some(Err(bounded_error(error))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returning_epoch_begins_only_after_epoch_return_is_requested() {
        let binding = Binding {
            root: 1,
            instance: 449,
            graph: 1,
            epoch: 1,
        };
        assert!(!Stage::Fence.is_returning_epoch());
        assert!(
            !Stage::Return {
                hold_release_deadline: std::time::Instant::now(),
            }
            .is_returning_epoch()
        );
        assert!(Stage::Renew(0).is_returning_epoch());
        assert!(Stage::Reactivate(binding).is_returning_epoch());
        assert!(Stage::RefreshLatency(binding).is_returning_epoch());
        assert!(Stage::Prepare.is_returning_epoch());
        assert!(Stage::Ready.is_returning_epoch());
    }

    #[test]
    fn reactivate_stage_routes_latency_observers_to_refresh_and_others_to_next_source() {
        let binding = Binding {
            root: 1,
            instance: 449,
            graph: 2,
            epoch: 3,
        };
        assert_eq!(
            next_stage_after_reactivate(0, binding, false),
            Stage::Renew(1)
        );
        assert_eq!(
            next_stage_after_reactivate(0, binding, true),
            Stage::RefreshLatency(binding)
        );
    }

    #[test]
    fn degrade_restore_source_isolates_only_the_failed_plugin() {
        let mut plugins = Plugins::default();
        let make_source = |instance: u64, device: u64| Source {
            binding: Binding {
                root: 1,
                instance,
                graph: 1,
                epoch: 2,
            },
            owner: ProcessorChainOwner::Main,
            device,
            project_generation: 7,
            operation: SourceOperation::Reopen,
            authored: None,
            accepted: true,
            retiring: false,
            queued: false,
            observes_latency: false,
            editor_open: true,
            editor_transfer: false,
            editor_open_on_insert: false,
            edit_backlog: true,
            edit_recovery: None,
            open_editor_group: None,
            provider: None,
            editor_retirement: Default::default(),
            pending_touch: None,
            #[cfg(feature = "allocation-probe")]
            observed_latency_receipt: false,
            #[cfg(feature = "allocation-probe")]
            attempts: 0,
        };
        plugins.sources.push(make_source(10, 100));
        plugins.sources.push(make_source(11, 101));

        degrade_restore_source(
            &mut plugins.sources[0],
            &mut plugins.degraded,
            &mut plugins.degraded_changed,
            99,
            7,
            "vst3 reactivation refused",
        );

        assert!(!plugins.sources[0].accepted);
        assert!(plugins.sources[0].retiring);
        assert!(!plugins.sources[0].edit_backlog);
        assert!(plugins.sources[1].accepted);
        assert!(!plugins.sources[1].retiring);
        assert!(plugins.sources[1].edit_backlog);
        assert_eq!(
            plugins.degraded_changed,
            Some((7, 99, vec![(100, "vst3 reactivation refused".into())]))
        );
    }

    #[test]
    fn idle_plugins_report_no_pending_controller_query() {
        let plugins = Plugins::default();
        assert!(!plugins.has_pending_controller_query());
    }

    #[test]
    fn ready_vacant_restore_is_reusable_for_same_generation_and_same_output_only() {
        let context = AudioSourceContext {
            project_generation: 1,
            editor_revision: 33,
        };
        let ready = Some(Ok(()));
        assert!(restore_is_ready_vacant(
            &Stage::Ready,
            ready.as_ref(),
            false,
            1,
            Some(1),
        ));
        assert!(!restore_is_ready_vacant(
            &Stage::Ready,
            ready.as_ref(),
            false,
            1,
            Some(2),
        ));
        assert!(!restore_is_ready_vacant(
            &Stage::Ready,
            ready.as_ref(),
            false,
            1,
            None,
        ));
        assert!(!restore_is_ready_vacant(
            &Stage::Ready,
            ready.as_ref(),
            true,
            1,
            Some(1),
        ));
        assert!(restore_can_reuse_for(
            &Stage::Ready,
            ready.as_ref(),
            false,
            context,
            1,
            context,
            Some(1),
        ));
        assert!(restore_can_reuse_for(
            &Stage::Ready,
            ready.as_ref(),
            false,
            context,
            1,
            AudioSourceContext {
                project_generation: 1,
                editor_revision: 34,
            },
            Some(1),
        ));
        assert!(!restore_can_reuse_for(
            &Stage::Ready,
            ready.as_ref(),
            false,
            context,
            1,
            AudioSourceContext {
                project_generation: 2,
                editor_revision: 34,
            },
            Some(1),
        ));
        assert!(!restore_can_reuse_for(
            &Stage::Ready,
            ready.as_ref(),
            false,
            context,
            1,
            AudioSourceContext {
                project_generation: 1,
                editor_revision: 32,
            },
            Some(1),
        ));

        // Failed or pre-ready restores are never retained as reusable vacant fences.
        let failed: Option<Result<(), String>> = Some(Err("restore failed".into()));
        assert!(!restore_is_ready_vacant(
            &Stage::Ready,
            failed.as_ref(),
            false,
            1,
            Some(1),
        ));
        assert!(!restore_is_ready_vacant(
            &Stage::Fence,
            ready.as_ref(),
            false,
            1,
            Some(1),
        ));
    }
}
