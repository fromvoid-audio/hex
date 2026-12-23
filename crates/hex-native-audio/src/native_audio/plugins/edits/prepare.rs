//! Edit source matching, fresh worker preparation, editor frontier cut, and slot wait.
use super::*;

#[derive(Clone, Copy)]
pub(in crate::native_audio::plugins) struct EditDeviceTarget<'a> {
    pub input: &'a ResidentEffectPreparation<'a>,
    pub destination: PluginEffectDestination,
    pub device: u64,
    pub state: &'a NativeDeviceState,
}

#[derive(Clone, Copy, Default)]
pub(in crate::native_audio::plugins) struct PrepareEditSourceOptions {
    pub fresh_source: bool,
    pub powering_on: bool,
}

pub(in crate::native_audio::plugins) struct PendingCopy<'a> {
    pub target: EditDeviceTarget<'a>,
    authored: Option<AuthoredSelection>,
    metadata: hex_audio::plugin_effects::EffectSourceMetadata,
}

impl PendingCopy<'_> {
    fn request(&self, sample_rate: u32) -> hex_audio::plugin_effects::BeginEffectRequest<'_> {
        hex_audio::plugin_effects::BeginEffectRequest {
            selection: self.metadata.selection(),
            owner: self.target.destination.owner(),
            device_id: self.target.device,
            graph: self.target.input.context().editor_revision.max(1),
            sample_rate,
            profile: hosting_profile(self.target.destination),
            restore: Some(self.target.state.clone()),
            timings: None,
        }
    }
}

impl Plugins {
    pub(in crate::native_audio::plugins) fn matching_edit_source(
        &self,
        control: &mut PublicationControl,
        target: EditDeviceTarget<'_>,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        cancellation: Option<&RequestCancellation>,
    ) -> Result<Option<Binding>, String> {
        let EditDeviceTarget {
            input,
            destination,
            device,
            state,
        } = target;
        let owner = destination.owner();
        let mut retain_worker = retains_instrument_worker(
            destination.is_instrument(),
            self.restore.is_some(),
            control
                .status
                .playing
                .load(std::sync::atomic::Ordering::Acquire),
            false,
        );
        let authored = requested_selection(input, device)?;
        let replay = self.retiring_replay_capture.as_ref().filter(|replay| {
            replay.publication == input.context()
                && replay.identity.owner() == owner
                && replay.identity.device_id() == device
        });
        let mut changed_state = false;
        let mut reintroduced = false;
        let mut upstream_topology_changed = false;
        let mut matched_predecessor = false;
        let ready_plugin_insert = self.device_insert_control(input.context()).is_some();
        if let Some(desired) = desired.filter(|source| {
            source.context().project_generation == input.context().project_generation
        }) {
            let previous = desired.effect_preparation();
            if evaluates_upstream_topology_change(input.preparing_edit(), ready_plugin_insert) {
                upstream_topology_changed = input.hosted_track_effect_reorder().is_none()
                    && input.upstream_chain_topology_changed(&previous, destination, device);
            }
            if input.preparing_edit() {
                let quantum_frames = control.plugin_callback_quantum_on_control();
                let retimed_effect = !destination.is_instrument()
                    && control
                        .status
                        .playing
                        .load(std::sync::atomic::Ordering::Acquire)
                    && input.retimes_existing_authored_effect(&previous, device);
                let preserves_timing =
                    input.preserves_authored_plugin_timing(&previous, device, quantum_frames);
                changed_state = !retimed_effect
                    && !input.same_authored_plugin_program(&previous, device, quantum_frames);
                reintroduced =
                    self.catalog.is_some() && previous.plugin_device_bypassed(device).is_none();
                previous.visit_plugin_devices(|old_owner, old_device, old| {
                    if old_device == device {
                        let same_processor = old_owner.owner() == owner && old.processing_eq(state);
                        matched_predecessor |= same_processor;
                        changed_state |= !same_processor;
                        // Play can reach the callback after preparation has begun.
                        // A lane-only edit can keep the existing instrument or
                        // effect worker in either transport state when its
                        // processor configuration and timing budget stay equal.
                        retain_worker |= retains_lane_edit_worker(
                            destination.is_instrument(),
                            old_owner == destination,
                            same_processor,
                            preserves_timing,
                        );
                    }
                    Ok(())
                })?;
            }
        }
        let unchanged_in_predecessor =
            matched_predecessor && !changed_state && !reintroduced && !upstream_topology_changed;
        // The latest accepted preparation for an equal state is the current
        // device's source; older matching instances can still own old tails.
        let reload_this = input.reload_plugin_device() == Some(device);
        for source in self.sources.iter().rev() {
            if source.project_generation != input.context().project_generation
                || source.owner != owner
                || source.device != device
                || !source_covers_selection(source.authored.as_ref(), authored.as_ref())
                || source.retiring
                || (reload_this && source.operation.edit_context() != Some(input.context()))
                || (source.operation.edit_context() != Some(input.context())
                    && self.is_binding_degraded_on_control(control, source.binding))
                || (input.preparing_edit()
                    && !source.accepted
                    && source.operation.edit_context() != Some(input.context()))
            {
                continue;
            }
            if let Some(replay) = replay {
                if replay.binding == source.binding && source.accepted {
                    return if replay.matches_candidate(control, state) {
                        Ok(Some(source.binding))
                    } else {
                        Err("vst3 replay candidate source or state changed".into())
                    };
                }
                continue;
            }
            let playing = control
                .status
                .playing
                .load(std::sync::atomic::Ordering::Acquire);
            if changed_state
                && allows_sequenced_candidate_reuse(
                    destination.is_instrument(),
                    playing,
                    input.plugin_device_bypassed(device),
                    authored.is_some() || source.authored.is_some(),
                )
                && input.preparing_edit()
                && let Some(gesture) = self.parameter_gesture.as_ref()
                && gesture.sequenced_candidate_source(
                    control,
                    parameter_gesture::SequencedCandidateQuery {
                        successor: input.context(),
                        predecessor: desired.map(|old| old.context()),
                        binding: source.binding,
                        device,
                        state,
                        cancellation,
                    },
                )?
            {
                return Ok(Some(source.binding));
            }
            let retain_source = retain_worker
                || retains_instrument_worker(
                    destination.is_instrument(),
                    false,
                    false,
                    self.parameter_gesture.as_ref().is_some_and(|gesture| {
                        gesture.is_live_override_commit(input.context(), device, source.binding)
                    }),
                );
            if skips_predecessor_edit_source(
                reintroduced,
                upstream_topology_changed,
                changed_state,
                retain_source,
                source.operation.edit_context() == Some(input.context()),
            ) {
                // A historical matching payload does not free its physical
                // endpoint from the actual outgoing tail, and an upstream
                // chain topology change shifts this effect's input clock so a
                // confirmed cut requires a fresh worker rather than reusing
                // the predecessor's still-running binding.
                continue;
            }
            // A fenced stopped restore, non-edit compile, or unchanged
            // retained source may reuse the exact worker whose sequenced
            // capture became canonical during a UI/editor gesture. The
            // original prepared state can predate that capture.
            if state.type_id() == hex_audio::plugin_effects::clap_state::TYPE_ID {
                if original_state(control, source.binding, cancellation)?.processing_eq(state) {
                    return Ok(Some(source.binding));
                }
                continue;
            }
            if (allows_approved_captured_state_reuse(
                retain_source,
                input.preparing_edit(),
                self.restored_canonical_source(input.context()).is_some(),
                unchanged_in_predecessor,
                source.accepted,
            ) && captured_state_approved(control, source.binding, state, cancellation)?)
                || original_state(control, source.binding, cancellation)?.processing_eq(state)
            {
                return Ok(Some(source.binding));
            }
        }
        if replay.is_some() {
            return Err("vst3 replay candidate lost its original helper".into());
        }
        Ok(None)
    }

    pub(in crate::native_audio::plugins) fn prepare_edit_source(
        &mut self,
        output: &mut WorkerPreparedOutput,
        target: EditDeviceTarget<'_>,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        cancellation: Option<&RequestCancellation>,
        options: PrepareEditSourceOptions,
    ) -> Result<(), String> {
        self.prepare_or_pair_edit_source(output, target, desired, cancellation, options, None)
    }

    pub(in crate::native_audio::plugins) fn prepare_or_pair_edit_source<'a>(
        &mut self,
        output: &mut WorkerPreparedOutput,
        target: EditDeviceTarget<'a>,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        cancellation: Option<&RequestCancellation>,
        options: PrepareEditSourceOptions,
        pending: Option<&mut Option<PendingCopy<'a>>>,
    ) -> Result<(), String> {
        let EditDeviceTarget {
            input,
            destination,
            device,
            state,
        } = target;
        let PrepareEditSourceOptions {
            fresh_source,
            powering_on,
        } = options;
        let context = input.context();
        let owner = destination.owner();
        let control = output.publication.control().ok_or("native output closed")?;
        if !fresh_source
            && !powering_on
            && self.is_device_degraded_on_control(control, context.project_generation, device)
        {
            // Keep a degraded VST3 isolated as an aligned pass-through during
            // unrelated project edits without tearing down healthy plugins.
            return Ok(());
        }
        let is_clap = state.type_id() == hex_audio::plugin_effects::clap_state::TYPE_ID;
        if !is_clap {
            self.extend_edit_targets(control, target, desired, cancellation, options)?;
        }
        if !fresh_source
            && !powering_on
            && self
                .matching_edit_source(control, target, desired, cancellation)?
                .is_some()
        {
            return Ok(());
        }
        let authored = requested_selection(input, device)?;
        if blocks_edit_source_for_pending_insert(
            self.pending.is_some(),
            input.preparing_edit(),
            self.device_insert_control(context).is_some(),
        ) || self.restore.is_some()
            || self.reopen.is_some()
        {
            return Err("another vst3 source operation is pending".into());
        }
        if !self.configured {
            return Err("vst3 source/history capacity is full".into());
        }
        if self.sources.len() >= self.sources.capacity() {
            self.wait_for_reclaimed_slot(control, desired, cancellation)?;
        }
        if self.edit.is_some_and(|current| current != context) {
            return Err("vst3 edit source changed".into());
        }
        self.edit = Some(context);
        // Only new effect identities with an already hosted provider can
        // overlap. Replacements need the predecessor's editor cut and capture.
        if let Some(pending) = pending
            && !is_clap
            && !fresh_source
            && !powering_on
            && !destination.is_instrument()
            && self.sources.capacity() - self.sources.len() >= 2
            && desired.is_some_and(|prior| {
                prior.context().project_generation == context.project_generation
                    && prior
                        .effect_preparation()
                        .plugin_device_bypassed(device)
                        .is_none()
            })
            && !self.sources.iter().any(|source| {
                source.device == device && source.project_generation == context.project_generation
            })
            && let Some(original) = self.live_provider(control, context, provider_identity(state)?)
        {
            let copy = PendingCopy {
                target,
                authored,
                metadata: source_metadata(control, original, cancellation)?,
            };
            let Some(first) = pending.take() else {
                *pending = Some(copy);
                return Ok(());
            };
            return self.prepare_copy_pair(output, [first, copy], desired, cancellation);
        }
        let preparation_deadline = std::time::Instant::now() + PREPARATION_TIMEOUT;
        let (binding, predecessor) = if is_clap {
            let catalog = self.load_catalog_cached()?;
            let selection = clap::saved(&catalog, state)?;
            // Grouping may change the input clock and require a new worker.
            // Retain edits made in the original window only for the same device
            // and unchanged project state. Undo of a state edit uses its own bytes.
            let mut live = None;
            if !powering_on
                && input.reload_plugin_device() != Some(device)
                && let Some(previous) =
                    desired.filter(|s| s.context().project_generation == context.project_generation)
                && let Some(source) = self.sources.iter().rev().find(|s| {
                    s.device == device
                        && s.accepted
                        && !s.retiring
                        && s.project_generation == context.project_generation
                })
                && !self.is_binding_degraded_on_control(control, source.binding)
            {
                let mut unchanged = false;
                previous
                    .effect_preparation()
                    .visit_plugin_devices(|_, old, prior| {
                        unchanged |= old == device && prior.processing_eq(state);
                        Ok(())
                    })?;
                if unchanged
                    && original_state(control, source.binding, cancellation)?.processing_eq(state)
                {
                    live = Some(
                        control
                            .capture_clap_on_control(source.binding)
                            .map_err(|e| e.to_string())?,
                    );
                }
            }
            let binding = loop {
                check_busy_deadline(
                    preparation_deadline,
                    cancellation,
                    "timed out preparing clap effect",
                )?;
                match clap::begin(
                    control,
                    &selection,
                    owner,
                    device,
                    context.editor_revision.max(1),
                    Some(hex_audio::plugin_effects::ClapRestore {
                        canonical: state,
                        live: live.as_ref(),
                    }),
                ) {
                    Ok(binding) => break binding,
                    Err(hex_audio::prepared::NativeControlError::PreparationBusy) => {
                        poll_control(control)
                    }
                    Err(error) => return Err(error.to_string()),
                }
            };
            (binding, None)
        } else {
            let Some(started) = self.begin_vst3_edit(
                output,
                target,
                desired,
                cancellation,
                powering_on,
                preparation_deadline,
            )?
            else {
                return Ok(());
            };
            started
        };
        self.register_edit_source(target, binding, predecessor, authored);
        self.wait_for_edit_source(
            output,
            desired,
            cancellation,
            preparation_deadline,
            binding,
            state,
        )
    }

    fn prepare_copy_pair(
        &mut self,
        output: &mut WorkerPreparedOutput,
        copies: [PendingCopy<'_>; 2],
        desired: Option<&CanonicalAudioSourceSnapshot>,
        cancellation: Option<&RequestCancellation>,
    ) -> Result<(), String> {
        let deadline = std::time::Instant::now() + PREPARATION_TIMEOUT;
        let host = self
            .host
            .as_ref()
            .ok_or("qualified vst3 helper unavailable")?;
        let control = output.publication.control().ok_or("native output closed")?;
        let bindings = loop {
            check_busy_deadline(deadline, cancellation, "timed out starting vst3 copies")?;
            let requests = copies
                .each_ref()
                .map(|copy| copy.request(output.sample_rate));
            match host.begin_copies_on_control(control, requests) {
                Ok(bindings) => break bindings,
                Err(hex_audio::prepared::NativeControlError::PreparationBusy) => {
                    poll_control(control)
                }
                Err(hex_audio::prepared::NativeControlError::PreparationCellsFull) => {
                    // Neither cell was admitted. Reuse normal slot reclamation.
                    for copy in copies {
                        self.prepare_edit_source(
                            output,
                            copy.target,
                            desired,
                            cancellation,
                            PrepareEditSourceOptions::default(),
                        )?;
                    }
                    return Ok(());
                }
                Err(error) => return Err(error.to_string()),
            }
        };
        // Register both before any fallible operation. Refusal or cancellation
        // of either copy retires both through finish_edit(false).
        let states = copies.each_ref().map(|copy| copy.target.state);
        for (copy, binding) in copies.into_iter().zip(bindings) {
            self.register_edit_source(copy.target, binding, None, copy.authored);
        }
        for (binding, state) in bindings.into_iter().zip(states) {
            self.wait_for_edit_source(output, desired, cancellation, deadline, binding, state)?;
        }
        Ok(())
    }

    fn register_edit_source(
        &mut self,
        target: EditDeviceTarget<'_>,
        binding: Binding,
        predecessor: Option<EditorPreparationCut>,
        authored: Option<AuthoredSelection>,
    ) {
        let context = target.input.context();
        self.sources.push(Source {
            binding,
            owner: target.destination.owner(),
            device: target.device,
            project_generation: context.project_generation,
            operation: SourceOperation::Edit {
                context,
                predecessor,
            },
            authored,
            accepted: false,
            retiring: false,
            queued: false,
            observes_latency: false,
            editor_open: false,
            editor_transfer: false,
            editor_open_on_insert: false,
            provider: None,
            edit_backlog: false,
            edit_recovery: None,
            open_editor_group: None,
            editor_retirement: Default::default(),
            pending_touch: None,
            #[cfg(all(test, feature = "allocation-probe"))]
            observed_latency_receipt: false,
            #[cfg(all(test, feature = "allocation-probe"))]
            attempts: 0,
        });
    }

    fn wait_for_edit_source(
        &mut self,
        output: &mut WorkerPreparedOutput,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        cancellation: Option<&RequestCancellation>,
        preparation_deadline: std::time::Instant,
        binding: Binding,
        state: &NativeDeviceState,
    ) -> Result<(), String> {
        loop {
            check_busy_deadline(
                preparation_deadline,
                cancellation,
                "timed out preparing vst3 edit",
            )?;
            let control = output.publication.control().ok_or("native output closed")?;
            poll_control(control);
            let source = self
                .sources
                .iter_mut()
                .find(|source| source.binding == binding)
                .ok_or("original vst3 edit source unavailable")?;
            #[cfg(not(all(test, feature = "allocation-probe")))]
            let presentation = None;
            #[cfg(all(test, feature = "allocation-probe"))]
            let presentation = self.presentation;
            let ready = advance_source(
                self.host
                    .as_ref()
                    .ok_or("qualified vst3 helper unavailable")?,
                presentation,
                control,
                source,
            )?;
            self.poll(output, desired);
            if let Some(ready) = ready {
                return if ready.processing_eq(state) {
                    Ok(())
                } else {
                    Err("vst3 restored state differs from the edit".into())
                };
            }
        }
    }

    fn live_provider(
        &self,
        control: &PublicationControl,
        context: AudioSourceContext,
        provider: ProviderIdentity,
    ) -> Option<Binding> {
        self.sources
            .iter()
            .find(|source| {
                source.project_generation == context.project_generation
                    && source.accepted
                    && !source.retiring
                    && source.provider == Some(provider)
                    && !self.is_binding_degraded_on_control(control, source.binding)
            })
            .map(|source| source.binding)
    }

    fn begin_vst3_edit(
        &mut self,
        output: &mut WorkerPreparedOutput,
        target: EditDeviceTarget<'_>,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        cancellation: Option<&RequestCancellation>,
        powering_on: bool,
        preparation_deadline: std::time::Instant,
    ) -> Result<Option<(Binding, Option<EditorPreparationCut>)>, String> {
        let EditDeviceTarget {
            input,
            destination,
            device,
            state,
        } = target;
        let owner = destination.owner();
        let context = input.context();
        let control = output.publication.control().ok_or("native output closed")?;
        let provider = provider_identity(state)?;
        // Resolve code only: provider identity is class + binary hashes, not a
        // path or another device's instance (hex-plugin-state owns that contract).
        // begin_on_control below always mints the target device's fresh binding
        // and restores its candidate bytes; this never shares the old processor.
        let mut original = self.live_provider(control, context, provider);
        if original.is_none() {
            // Fall back to metadata on a degraded source when no healthy sibling
            // or catalog entry is available (e.g. fixture reload tests).
            for source in self.sources.iter().rev() {
                if source.project_generation == context.project_generation
                    && source.provider == Some(provider)
                    && control.native_source_metadata(source.binding).is_ok()
                {
                    original = Some(source.binding);
                    break;
                }
            }
        }
        let metadata;
        let catalog;
        let selection = if let Some(original) = original {
            metadata = source_metadata(control, original, cancellation)?;
            metadata.selection()
        } else {
            // History can reintroduce the last device from a provider whose
            // worker has already retired, or re-enable a device whose worker
            // retired on power-off or opened saved-off. Use the same exact
            // catalog lookup as Open.
            let previous = desired
                .filter(|source| source.context().project_generation == context.project_generation)
                .map(CanonicalAudioSourceSnapshot::effect_preparation);
            let re_enabling = previous
                .as_ref()
                .is_some_and(|old| old.plugin_device_bypassed(device) == Some(true))
                && input.plugin_device_bypassed(device) == Some(false);
            let reintroduced = powering_on
                || re_enabling
                || previous
                    .as_ref()
                    .is_some_and(|old| old.plugin_device_bypassed(device).is_none());
            let selected = if reintroduced {
                self.saved_catalog_selection(state, destination)
            } else {
                Err("existing vst3 source unavailable".into())
            };
            catalog = match selected {
                Ok(selected) => selected,
                Err(reason) => {
                    if powering_on || re_enabling {
                        return Err(reason);
                    }
                    let mut preserved = false;
                    if let Some(previous) = previous {
                        previous.visit_plugin_devices(|_, _, old| {
                            preserved |= old.processing_eq(state);
                            Ok(())
                        })?;
                    }
                    return if preserved {
                        // Unavailable devices still duplicate their authored state.
                        Ok(None)
                    } else {
                        Err(format!(
                            "original vst3 source unavailable for the changed state · {reason}"
                        ))
                    };
                }
            };
            reopen::catalog_selection(&catalog)
        };

        let predecessor_source = self
            .sources
            .iter()
            .enumerate()
            .rev()
            .find(|(_, source)| {
                source.project_generation == context.project_generation
                    && source.device == device
                    && source.accepted
                    && !source.retiring
            })
            .filter(|(_, source)| source.provider == Some(provider))
            .map(|(index, source)| (index, source.binding));
        let mut same_canonical_state_in_previous = false;
        if let Some(previous) = desired
            .filter(|source| source.context().project_generation == context.project_generation)
            .map(CanonicalAudioSourceSnapshot::effect_preparation)
        {
            previous.visit_plugin_devices(|_, old_device, old_state| {
                if old_device == device && old_state.processing_eq(state) {
                    same_canonical_state_in_previous = true;
                }
                Ok(())
            })?;
        }
        let preserve_live_state = if let Some((_, binding)) = predecessor_source {
            let control = output.publication.control().ok_or("native output closed")?;
            let healthy = !self.is_binding_degraded_on_control(control, binding)
                && !self.replay_state_is_unconfirmed(binding);
            let matches_canonical = if healthy && same_canonical_state_in_previous {
                original_state(control, binding, cancellation)?.processing_eq(state)
                    || captured_state_approved(control, binding, state, cancellation)?
            } else {
                false
            };
            preserves_predecessor_live_state(
                healthy,
                same_canonical_state_in_previous,
                matches_canonical,
                input.reload_plugin_device() == Some(device),
                powering_on,
            )
        } else {
            false
        };
        let (predecessor, restore_state, canonical_state) =
            if preserve_live_state && let Some((predecessor_index, binding)) = predecessor_source {
                self.flush_idle_editor_for_edit_capture(
                    output,
                    context,
                    predecessor_index,
                    binding,
                    cancellation,
                )?;
                // Observe the editor frontier *before* live capture begins so
                // any GUI edit arriving during capture exceeds the cut and is
                // replayed onto the successor.
                let cut =
                    self.observe_editor_preparation_cut(output, desired, binding, cancellation)?;
                let captured = self.capture_predecessor_live_state(
                    output,
                    desired,
                    binding,
                    state,
                    provider,
                    cancellation,
                )?;
                let (restore_state, canonical_state) =
                    select_edit_restore_states(state, Some(captured));
                (cut, restore_state, canonical_state)
            } else {
                let cut = if let Some((_, binding)) = predecessor_source {
                    self.observe_editor_preparation_cut(output, desired, binding, cancellation)?
                } else {
                    None
                };
                (cut, state.clone(), None)
            };
        let control = output.publication.control().ok_or("native output closed")?;

        let binding = loop {
            check_busy_deadline(
                preparation_deadline,
                cancellation,
                "timed out starting vst3 edit",
            )?;
            let result = self
                .host
                .as_ref()
                .ok_or("qualified vst3 helper unavailable")?
                .begin_with_canonical_state_on_control(
                    control,
                    hex_audio::plugin_effects::BeginEffectRequest {
                        selection: EffectSelection { ..selection },
                        owner,
                        device_id: device,
                        graph: context.editor_revision.max(1),
                        sample_rate: output.sample_rate,
                        profile: hosting_profile(destination),
                        restore: Some(restore_state.clone()),
                        timings: None,
                    },
                    canonical_state.clone(),
                );
            match result {
                Ok(binding) => break binding,
                Err(hex_audio::prepared::NativeControlError::PreparationBusy) => {
                    poll_control(control)
                }
                Err(error @ hex_audio::prepared::NativeControlError::PreparationCellsFull) => {
                    let reclaimed = self.reclaim_retired_sources(control, desired, true);
                    if reclaimed > 0 || self.has_reclaimable_retiring_source() {
                        poll_control(control);
                    } else {
                        return Err(error.to_string());
                    }
                }
                Err(error) => return Err(error.to_string()),
            }
        };
        Ok(Some((binding, predecessor)))
    }
    /// Reuse the exact original controller token. A source which cannot be
    /// observed has no ordering proof. Continue servicing existing controller
    /// clients while trying to admit, and drain an admitted token before
    /// honoring cancellation.
    fn observe_editor_preparation_cut(
        &mut self,
        output: &mut WorkerPreparedOutput,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        binding: Binding,
        cancellation: Option<&RequestCancellation>,
    ) -> Result<Option<EditorPreparationCut>, String> {
        use hex_audio::plugin_worker::{ControllerRequest, NativeWorkerControllerProgress};
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(150);
        let request = loop {
            check_cancel(cancellation)?;
            self.poll(output, desired);
            let control = output.publication.control().ok_or("native output closed")?;
            match control.begin_native_source_controller_query_on_control(
                binding,
                ControllerRequest::ReadEditorFrontier,
            ) {
                Ok(request) => break request,
                Err(
                    hex_audio::prepared::NativeControlError::PreparationBusy
                    | hex_audio::prepared::NativeControlError::SourceBusy
                    | hex_audio::prepared::NativeControlError::ControllerMailboxBusy,
                ) if std::time::Instant::now() < deadline => {
                    poll_control(control);
                }
                Err(hex_audio::prepared::NativeControlError::ControllerQueryPending)
                    if std::time::Instant::now() < deadline =>
                {
                    poll_control(control);
                }
                Err(_) => return Ok(None),
            }
        };
        let control = output.publication.control().ok_or("native output closed")?;
        let cut = loop {
            match control.poll_native_source_controller_query_on_control(binding, &request) {
                Ok(NativeWorkerControllerProgress::EditorFrontier(admitted_through)) => {
                    break Some(EditorPreparationCut {
                        binding,
                        admitted_through,
                    });
                }
                Ok(NativeWorkerControllerProgress::Pending)
                | Err(
                    hex_audio::prepared::NativeControlError::PreparationBusy
                    | hex_audio::prepared::NativeControlError::SourceBusy,
                ) => {
                    poll_control(control);
                }
                _ => break None,
            }
        };
        check_cancel(cancellation)?;
        Ok(cut)
    }

    fn wait_for_reclaimed_slot(
        &mut self,
        control: &mut PublicationControl,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        cancellation: Option<&RequestCancellation>,
    ) -> Result<(), String> {
        let deadline = std::time::Instant::now() + PREPARATION_TIMEOUT;
        loop {
            self.reclaim_retired_sources(control, desired, true);
            if self.sources.len() < self.sources.capacity() {
                return Ok(());
            }
            if !self.has_reclaimable_retiring_source() || std::time::Instant::now() >= deadline {
                return Err("vst3 source/history capacity is full".into());
            }
            check_cancel(cancellation)?;
            poll_control(control);
        }
    }
}
