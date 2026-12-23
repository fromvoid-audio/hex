//! Hosted VST3 compilation, source advancement, and insertion-stage diagnostics.
use super::*;

fn check_compiler_wait(
    deadline: std::time::Instant,
    importing: bool,
    cancellation: Option<&hex_session::service::RequestCancellation>,
) -> Result<(), String> {
    let reason = if importing {
        "timed out waiting for vst3 audio import preparation"
    } else {
        "vst3 is busy · retry the edit"
    };
    edits::check_busy_deadline(deadline, cancellation, reason)
}

impl Plugins {
    /// Fast control-side check verifying whether every hosted VST3 node already
    /// compiled in `current` remains valid, healthy, and directly reusable for
    /// an incremental edit whose VST3 devices, topology, states, and timing did
    /// not change. Returns `Ok(false)` whenever any lifecycle transition,
    /// degradation, pending operation, or source mismatch requires full
    /// `Plugins::compile`; returns `Err(_)` only for active reopen refusal.
    pub fn can_reuse_for_incremental(
        &mut self,
        output: Option<&mut WorkerPreparedOutput>,
        input: ResidentEffectPreparation<'_>,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        powered_off: Option<NativeProcessorIdentity>,
        current: &PreparedRevision,
    ) -> Result<bool, String> {
        let context = input.context();
        if self.reopen.as_ref().is_some_and(|restore| {
            restore.context.project_generation == context.project_generation
                && (!restore.ready || restore.context != context || !input.restoring_plugin_state())
        }) {
            return Err("vst3 state restoration is pending".into());
        }
        if self.pending.is_some()
            || self.restore.is_some()
            || self.edit.is_some()
            || self.power_off.is_some()
            || self.hosted_move.is_some()
            || self.parameter_gesture.is_some()
            || self.retiring_replay_capture.is_some()
            || self.device_insert_control(context).is_some()
            || input.running_power_off().is_some()
            || input.power_on().is_some()
            || input.reload_plugin_device().is_some()
            || input.restoring_plugin_state()
        {
            return Ok(false);
        }
        if desired
            .is_none_or(|source| source.context().project_generation != context.project_generation)
        {
            return Ok(false);
        }
        let Some(control) = output.and_then(|output| output.publication.control()) else {
            return Ok(false);
        };
        let saved_off = |owner, device| {
            self.saved_off_document
                .is_some_and(|(generation, identity)| {
                    generation == context.project_generation
                        && identity.owner() == owner
                        && identity.device_id() == device
                })
        };
        let mut reusable = true;
        let mut matched_foreign = 0usize;
        input.visit_plugin_devices(|destination, device, _state| {
            if !reusable {
                return Ok(());
            }
            let frozen = match destination {
                PluginEffectDestination::Instrument(track)
                | PluginEffectDestination::Track(track) => input.is_track_frozen(track),
                _ => false,
            };
            let owner = destination.owner();
            let compiled =
                current.compiled_vst3_device_state(owner, destination.is_instrument(), device);
            if frozen {
                if compiled.is_some() {
                    reusable = false;
                }
                return Ok(());
            }
            match compiled {
                Some(hex_engine::CompiledVst3DeviceState::Foreign(binding)) => {
                    let latest_matches = self
                        .sources
                        .iter()
                        .rev()
                        .find(|source| {
                            source.project_generation == context.project_generation
                                && source.owner == owner
                                && source.device == device
                                && source.accepted
                                && !source.retiring
                        })
                        .is_some_and(|source| source.binding == binding);
                    if !latest_matches
                        || self.is_binding_degraded_on_control(control, binding)
                        || self.is_device_degraded_on_control(
                            control,
                            context.project_generation,
                            device,
                        )
                        || control.native_source_endpoint_status(binding) != Some((true, true))
                        || control.native_source_endpoint_installed(binding) != Some(true)
                    {
                        reusable = false;
                        return Ok(());
                    }
                    matched_foreign += 1;
                }
                Some(hex_engine::CompiledVst3DeviceState::PoweredOff) => {
                    let matches_off = powered_off.is_some_and(|identity| {
                        identity.owner() == owner && identity.device_id() == device
                    }) || saved_off(owner, device);
                    if !matches_off
                        || input.plugin_device_bypassed(device) != Some(true)
                        || self.has_accepted_effect_source(context, owner, device)
                    {
                        reusable = false;
                    }
                }
                Some(hex_engine::CompiledVst3DeviceState::Unavailable) | None => {
                    if !(compiled.is_some() || destination.is_instrument())
                        || (!self.is_device_degraded_on_control(
                            control,
                            context.project_generation,
                            device,
                        ) && self.has_accepted_effect_source(context, owner, device))
                    {
                        reusable = false;
                    }
                }
            }
            Ok(())
        })?;
        Ok(reusable && matched_foreign == current.arrangement_vst3_binding_count())
    }

    /// Rebuild surviving effects whose input chain changed. The insertion
    /// owns these private workers until its exact receipt commits or refuses.
    pub(in crate::native_audio) fn prepare_insert_companions(
        &mut self,
        mut output: Option<&mut WorkerPreparedOutput>,
        input: &ResidentEffectPreparation<'_>,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        cancellation: Option<&hex_session::service::RequestCancellation>,
    ) -> Result<(), String> {
        if let Some(previous_snapshot) = desired.filter(|source| {
            source.context().project_generation == input.context().project_generation
        }) {
            let previous = previous_snapshot.effect_preparation();
            input.visit_plugin_devices(|destination, device, state| {
                if input.upstream_chain_topology_changed(&previous, destination, device) {
                    self.prepare_edit_source(
                        output.as_deref_mut().ok_or("native output closed")?,
                        edits::EditDeviceTarget {
                            input,
                            destination,
                            device,
                            state,
                        },
                        desired,
                        cancellation,
                        edits::PrepareEditSourceOptions::default(),
                    )
                    .map_err(bounded_error)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    pub fn compile(
        &mut self,
        output: Option<&mut WorkerPreparedOutput>,
        input: ResidentEffectPreparation<'_>,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        cancellation: Option<&hex_session::service::RequestCancellation>,
        powered_off: Option<NativeProcessorIdentity>,
        prepare: &mut dyn FnMut(
            &hex_engine::AudioCandidateEffects<'_, '_>,
        ) -> Result<PreparedRevision, hex_engine::Invalid>,
    ) -> Result<Option<PreparedRevision>, String> {
        // A sample placement's token includes its own cancel signal as well as
        // document replacement and shutdown. Use it for every source lookup.
        let import_cancellation = input.import_cancellation();
        let cancellation = import_cancellation.or(cancellation);
        if self.reopen.as_ref().is_some_and(|restore| {
            restore.context.project_generation == input.context().project_generation
                && (!restore.ready
                    || restore.context != input.context()
                    || !input.restoring_plugin_state())
        }) {
            return Err("vst3 state restoration is pending".into());
        }
        if input.running_power_off().is_some() {
            return self
                .prepare_running_power_off(output, &input, cancellation, prepare)
                .map(Some);
        }
        // Document preparation precedes source_changed/request_reopen. Its
        // next-generation declaration can select resource-free Off directly;
        // this grants no SDK source or fresh-On permission.
        let incoming_document = off_document_preparation(
            input.preparing_edit(),
            input.context(),
            desired.map(|source| source.context()),
        );
        let saved_off = |owner, device| {
            self.saved_off_document
                .is_some_and(|(generation, identity)| {
                    generation == input.context().project_generation
                        && identity.owner() == owner
                        && identity.device_id() == device
                })
        };
        let main_off = powered_off
            .filter(|identity| identity.owner() == ProcessorChainOwner::Main)
            .map(NativeProcessorIdentity::device_id);
        if let Some((device, state)) = input.powered_off_main()
            && (incoming_document
                || saved_off(ProcessorChainOwner::Main, device)
                || main_off == Some(device))
            && !self.has_accepted_main_source(input.context(), device)
        {
            return Hosting::prepare_powered_off_on_control(
                hex_audio::plugin_effects::PoweredOffEffect {
                    owner: ProcessorChainOwner::Main,
                    device_id: device,
                    sample_rate: input.sample_rate(),
                    state,
                },
                prepare,
            )
            .map(Some);
        }
        if let Some((owner, device, state)) = input.powered_off_return()
            && (powered_off.is_some_and(|off| off.owner() == owner && off.device_id() == device)
                || ((incoming_document || saved_off(owner, device))
                    && !self.has_accepted_effect_source(input.context(), owner, device)))
        {
            return Hosting::prepare_powered_off_on_control(
                hex_audio::plugin_effects::PoweredOffEffect {
                    owner,
                    device_id: device,
                    sample_rate: input.sample_rate(),
                    state,
                },
                prepare,
            )
            .map(Some);
        }
        let previously_powered_off = powered_off.or_else(|| {
            self.saved_off_document
                .filter(|(generation, _)| *generation == input.context().project_generation)
                .map(|(_, identity)| identity)
        });
        let powering_on = self.effective_powering_on(
            input.context(),
            input.preparing_edit(),
            previously_powered_off,
            input
                .power_on()
                .map(|intent| (intent.owner(), intent.device())),
            |device| input.plugin_device_bypassed(device),
        );
        let mut output = output;
        let mut reorder = None;
        if input.preparing_edit() {
            if let Some(output) = output.as_deref_mut() {
                reorder =
                    self.prepare_hosted_effect_reorder(output, &input, desired, cancellation)?;
            }
            if reorder.is_none() {
                self.prepare_edit_sources(
                    output.as_deref_mut(),
                    &input,
                    desired,
                    PrepareEditSourcesOptions {
                        cancellation,
                        fresh_hosted_sources: false,
                        power_on: powering_on,
                    },
                )?;
            }
        } else if self.device_insert_control(input.context()).is_some() {
            self.prepare_insert_companions(output.as_deref_mut(), &input, desired, cancellation)?;
        }
        let mut bindings = Vec::new();
        bindings
            .try_reserve_exact(self.sources.len())
            .map_err(|_| "vst3 compiler selection unavailable")?;
        let context = input.context();
        let mut unavailable = Vec::new();
        input.visit_plugin_devices(|destination, device, state| {
            let owner = destination.owner();
            if let Some((_, binding)) = reorder
                && input.hosted_track_effect_reorder().is_some_and(|route| {
                    destination == PluginEffectDestination::Track(route.track)
                        && device == route.device.value()
                })
            {
                bindings.push(binding);
                return Ok(());
            }
            let (has_control, degraded_device, source) = match output
                .as_deref_mut()
                .and_then(|output| output.publication.control())
            {
                Some(control) => {
                    let degraded = input.reload_plugin_device() != Some(device)
                        && self.is_device_degraded_on_control(
                            control,
                            context.project_generation,
                            device,
                        );
                    let matched = self.matching_edit_source(
                        control,
                        edits::EditDeviceTarget {
                            input: &input,
                            destination,
                            device,
                            state,
                        },
                        desired,
                        cancellation,
                    )?;
                    (true, degraded, matched)
                }
                None => (false, false, None),
            };
            if let Some(binding) = source {
                bindings.push(binding);
                return Ok(());
            }
            let previous_bypassed = desired
                .filter(|source| source.context().project_generation == context.project_generation)
                .and_then(|source| source.effect_preparation().plugin_device_bypassed(device));
            if !degraded_device
                && self.refuse_unavailable_fallback(UnavailableFallbackCheck {
                    has_control,
                    context,
                    owner,
                    device,
                    preparing_edit: input.preparing_edit(),
                    next_bypassed: input.plugin_device_bypassed(device),
                    previously_powered_off,
                    previous_bypassed,
                })
            {
                return Err("original vst3 source unavailable for this device".into());
            }
            // A staged document can preserve unresolved state, as can later
            // edits retaining that same canonical device. A degraded device also
            // falls back to an isolated pass-through placeholder on unrelated
            // edits until explicitly reloaded. This is never an admission path
            // for a new unsupported same-document effect edit.
            let mut preserved = degraded_device
                || desired.is_some_and(|source| {
                    source.context().project_generation.checked_add(1)
                        == Some(context.project_generation)
                });
            if let Some(source) = desired
                .filter(|source| source.context().project_generation == context.project_generation)
            {
                source.effect_preparation().visit_plugin_devices(
                    |old_destination, old_device, old_state| {
                        preserved |= old_destination == destination
                            && old_device == device
                            && old_state.processing_eq(state);
                        preserved |= input.preparing_edit() && old_state.processing_eq(state);
                        Ok(())
                    },
                )?;
            }
            if !preserved {
                return Err("original vst3 source unavailable for this device".into());
            }
            unavailable
                .try_reserve(1)
                .map_err(|_| "unavailable vst3 metadata allocation refused")?;
            unavailable.push(hex_audio::plugin_effects::UnavailableEffect {
                owner,
                device_id: device,
                state,
            });
            Ok(())
        })?;
        if bindings.is_empty() && unavailable.is_empty() {
            return Ok(None);
        }
        if bindings.is_empty() {
            return Hosting::prepare_unavailable_on_control(&unavailable, prepare).map(Some);
        }
        let control = output
            .and_then(|output| output.publication.control())
            .ok_or("native output closed")?;
        let movement = if let Some((route, _)) = reorder {
            Some(route)
        } else {
            match self.fresh_instrument_move(control, &input, desired, &bindings)? {
                Some(route) => Some(route),
                None => {
                    self.fresh_track_effect_move(control, &input, desired, &bindings, cancellation)?
                }
            }
        };
        self.cached_canonical_bases.retain(|entry| {
            self.sources
                .iter()
                .any(|source| source.binding == entry.binding() && !source.retiring)
        });
        self.cached_constructor_bases.retain(|entry| {
            self.sources
                .iter()
                .any(|source| source.binding == entry.binding() && !source.retiring)
        });
        let mut canonical = Vec::new();
        canonical
            .try_reserve_exact(bindings.len())
            .map_err(|_| "vst3 canonical facts capacity unavailable")?;
        let prepared = (|| -> Result<PreparedRevision, String> {
            input.visit_plugin_devices(|destination, device, state| {
                let Some(source_binding) = self.sources.iter().rev().find_map(|source| {
                    (bindings.contains(&source.binding)
                        && source.owner == destination.owner()
                        && source.device == device)
                        .then_some(source.binding)
                }) else {
                    return Ok(());
                };
                if !edits::original_state(control, source_binding, cancellation)?
                    .processing_eq(state)
                {
                    let metadata = edits::source_metadata(control, source_binding, cancellation)?;
                    let class = metadata.selection().cid;
                    let armed_ids: Vec<u32> =
                        metadata.authored_base_values().map(|(id, _)| id).collect();
                    let dense = metadata.dense_parameter();
                    let selection = match AuthoredSelection::from_targets_and_dense(
                        armed_ids.iter().copied().map(|id| (id, Some(class))),
                        dense.map(|id| (id, class)),
                    )
                    .map_err(str::to_owned)?
                    {
                        Some(selection) => selection,
                        None => AuthoredSelection::for_no_parameters(
                            Hosting::saved_identity_on_control(state)?.class.bytes(),
                        )?,
                    };
                    let requested_key = CanonicalBasesKey {
                        selection: &selection,
                        binding: source_binding,
                        state,
                        sample_rate: input.sample_rate(),
                    };
                    let cached = self.cached_canonical_bases.iter().find_map(|entry| {
                        let cached_key = CanonicalBasesKey {
                            selection: &entry.selection,
                            binding: entry.facts.binding(),
                            state: entry.facts.canonical_state(),
                            sample_rate: entry.facts.sample_rate(),
                        };
                        (cached_canonical_bases_matches(&cached_key, &requested_key)
                            && control.native_source_approves_processing_state_on_control(
                                source_binding,
                                entry.facts.canonical_state(),
                            ) == Some(true))
                        .then(|| entry.facts.project_selection(&selection).ok())
                        .flatten()
                    });
                    let facts = if let Some(facts) = cached {
                        facts
                    } else {
                        let host = self
                            .host
                            .as_ref()
                            .ok_or("qualified vst3 helper unavailable")?;
                        let restored = self.restored_canonical_source(input.context());
                        let expanded = expand_selection_with_observed(
                            class,
                            &armed_ids,
                            dense,
                            &self.observed_parameters,
                            source_binding,
                            None,
                        )
                        .unwrap_or_else(|| selection.clone());
                        let (captured_selection, captured_facts) = if expanded != selection {
                            match edits::canonical_bases(
                                host,
                                control,
                                edits::CanonicalBasesRequest {
                                    binding: source_binding,
                                    state,
                                    selection: &expanded,
                                    cancellation,
                                    stopped: restored,
                                    diagnostics: self.diagnostics.as_ref(),
                                },
                            ) {
                                Ok(facts) => (expanded, facts),
                                Err(_)
                                    if !cancellation.is_some_and(
                                        hex_session::service::RequestCancellation::is_cancelled,
                                    ) =>
                                {
                                    let facts = edits::canonical_bases(
                                        host,
                                        control,
                                        edits::CanonicalBasesRequest {
                                            binding: source_binding,
                                            state,
                                            selection: &selection,
                                            cancellation,
                                            stopped: restored,
                                            diagnostics: self.diagnostics.as_ref(),
                                        },
                                    )?;
                                    (selection.clone(), facts)
                                }
                                Err(error) => return Err(error),
                            }
                        } else {
                            let facts = edits::canonical_bases(
                                host,
                                control,
                                edits::CanonicalBasesRequest {
                                    binding: source_binding,
                                    state,
                                    selection: &selection,
                                    cancellation,
                                    stopped: restored,
                                    diagnostics: self.diagnostics.as_ref(),
                                },
                            )?;
                            (selection.clone(), facts)
                        };
                        let projected = captured_facts
                            .project_selection(&selection)
                            .map_err(str::to_owned)?;
                        store_cached_canonical_bases(
                            &mut self.cached_canonical_bases,
                            captured_selection,
                            captured_facts,
                        );
                        projected
                    };
                    canonical.push(facts);
                }
                Ok(())
            })?;
            // Share one contention budget across all bindings and the definition.
            // Undo and Redo have no import token, but block the same session FIFO.
            let deadline = std::time::Instant::now() + edits::NATIVE_CONTROL_BUSY_TIMEOUT;
            let check_wait =
                || check_compiler_wait(deadline, import_cancellation.is_some(), cancellation);
            for &binding in &bindings {
                let revision = loop {
                    check_wait()?;
                    match control.reserve_native_source_program_revision_on_control(binding) {
                        Err(
                            hex_audio::prepared::NativeControlError::PreparationBusy
                            | hex_audio::prepared::NativeControlError::SourceBusy,
                        ) => edits::poll_control(control),
                        Ok(revision) => break revision,
                        Err(error) => return Err(error.to_string()),
                    }
                };
                if let Some(gesture) = self
                    .parameter_gesture
                    .as_mut()
                    .filter(|gesture| gesture.binding == binding && gesture.commit.is_some())
                {
                    gesture.next_program = Some(revision);
                }
            }
            #[cfg(all(test, feature = "allocation-probe"))]
            let busy_observer = self.definition_gate.take().map(|(entered, resume)| {
                entered.send(()).unwrap();
                resume
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .unwrap();
                entered
            });
            // Busy means the compiler has not run yet. Let previews and other
            // non-edit requests retry briefly without holding the session queue
            // for the full import/edit timeout.
            let interactive_deadline =
                std::time::Instant::now() + std::time::Duration::from_millis(10);
            loop {
                check_wait()?;
                if movement
                    .is_some_and(|route| control.status.recording_source() != Some(route.applied))
                {
                    return Err("original vst3 move source is no longer installed".into());
                }
                match Hosting::prepare_with_canonical_bases_on_control(
                    control,
                    &bindings,
                    &unavailable,
                    &canonical,
                    None,
                    prepare,
                ) {
                    Err(
                        error @ (hex_audio::prepared::NativeControlError::PreparationBusy
                        | hex_audio::prepared::NativeControlError::SelectionBusy),
                    ) => {
                        #[cfg(all(test, feature = "allocation-probe"))]
                        if let Some(observer) = &busy_observer {
                            let _ = observer.try_send(());
                        }
                        if import_cancellation.is_none()
                            && !input.preparing_edit()
                            && self.edit != Some(context)
                        {
                            if std::time::Instant::now() >= interactive_deadline {
                                return Err(error.to_string());
                            }
                            edits::poll_control_fast(control);
                        } else {
                            edits::poll_control(control);
                        }
                    }
                    Ok(prepared) => {
                        if let Some(route) = movement {
                            self.hosted_move = Some(route);
                        }
                        return Ok(prepared);
                    }
                    Err(error) => return Err(error.to_string()),
                }
            }
        })();
        prepared.map(Some)
    }
}

pub(in crate::native_audio::plugins) fn hosting_profile(
    destination: PluginEffectDestination,
) -> PluginProfile {
    if destination.is_instrument() {
        PluginProfile::Instrument
    } else {
        PluginProfile::Effect
    }
}

/// Bounded worker-side correlation for one native insertion. The binding
/// identifies the output, planned device, successor revision and lease.
pub(in crate::native_audio::plugins) fn record_insertion_stage(
    log: Option<&hex_diagnostics::DiagnosticsHandle>,
    binding: Binding,
    generation: u64,
    stage: &'static str,
    detail: std::fmt::Arguments<'_>,
) {
    if let Some(log) = log {
        let _ = log.record_typed(
            hex_diagnostics::Level::Debug,
            hex_diagnostics::Category::Audio,
            &format!(
                "vst3_insert v=1 stage={stage} generation={generation} binding={binding:?}{detail}"
            ),
        );
    }
}

pub(in crate::native_audio::plugins) fn bounded_error(error: String) -> String {
    if error.capacity() <= 8192 {
        return error;
    }
    // Root retains the original complete diagnostic; UI correlation keeps only
    // a bounded explanation while its actual owner reaches disposal/recovery.
    error.chars().take(1024).collect()
}

/// The same original preparation and endpoint ACK protocol serves insertion and
/// stopped renewal. Returning captured state never admits a canonical graph.
pub(in crate::native_audio::plugins) fn advance_source(
    host: &Hosting,
    presentation: Option<EffectPresentation>,
    control: &mut hex_audio::prepared::PublicationControl,
    source: &mut Source,
) -> Result<Option<NativeDeviceState>, String> {
    let progress = control.native_source_preparation_progress(source.binding);
    advance_source_at_progress(
        host,
        fixture_presentation_plan(presentation),
        control,
        source,
        progress,
    )
}

pub(in crate::native_audio::plugins) fn fixture_presentation_plan(
    presentation: Option<EffectPresentation>,
) -> EffectPresentationPlan {
    presentation.map_or(
        EffectPresentationPlan::AllowUnknown,
        EffectPresentation::plan,
    )
}

pub(in crate::native_audio::plugins) fn advance_source_at_progress(
    host: &Hosting,
    presentation: EffectPresentationPlan,
    control: &mut hex_audio::prepared::PublicationControl,
    source: &mut Source,
    progress: Option<Progress>,
) -> Result<Option<NativeDeviceState>, String> {
    match progress {
        Some(Progress::Facts(_)) => {
            match host.complete_on_control(control, source.binding, presentation) {
                Ok(()) => {}
                // Root has not taken or changed this source when Work is busy.
                // Retain its exact operation and re-poll through the existing
                // worker loop; contention is neither native ACK nor refusal.
                Err(hex_audio::prepared::NativeControlError::PreparationBusy) => return Ok(None),
                Err(reason) => return Err(reason.to_string()),
            }
        }
        Some(Progress::Prepared { .. }) => match control
            .start_native_effect_with_authored_selection(source.binding, source.authored.as_ref())
        {
            Ok(()) => {}
            Err(hex_audio::prepared::NativeControlError::PreparationBusy) => return Ok(None),
            Err(reason) => return Err(reason.to_string()),
        },
        Some(Progress::Effect { .. }) => {
            let Some(state) = control.native_source_prepared_state(source.binding) else {
                return Ok(None);
            };
            let is_clap = state.type_id() == hex_audio::plugin_effects::clap_state::TYPE_ID;
            if !is_clap && source.editor_retirement.lease.is_none() {
                match control.reserve_native_retiring_edits_on_control(source.binding) {
                    Ok(lease) => source.editor_retirement.lease = Some(lease),
                    Err(hex_audio::prepared::NativeControlError::PreparationBusy) => {
                        return Ok(None);
                    }
                    Err(reason) => return Err(reason.to_string()),
                }
            }
            if let Some((loaned, live)) = control.native_source_endpoint_status(source.binding)
                && (!live || (source.queued && !loaned))
            {
                return Err("vst3 endpoint returned or stopped before publication".into());
            }
            if !source.queued {
                match control.publish_native_source_endpoint(source.binding) {
                    Ok(()) => source.queued = true,
                    Err(
                        hex_audio::prepared::NativeControlError::EndpointPublicationBusy
                        | hex_audio::prepared::NativeControlError::PreparationBusy,
                    ) => {
                        return Ok(None);
                    }
                    Err(reason) => return Err(reason.to_string()),
                }
            }
            if control.native_source_endpoint_installed(source.binding) == Some(true) {
                if !is_clap {
                    source.provider = Some(provider_identity(&state)?);
                }
                return Ok(Some(state));
            }
        }
        Some(Progress::Failed | Progress::Complete | Progress::Retiring) => {
            return match control.try_native_source_preparation_error(source.binding) {
                Ok(Some(reason)) => Err(reason),
                Ok(None) => Err("vst3 preparation refused".into()),
                Err(hex_audio::prepared::NativeControlError::PreparationBusy) => Ok(None),
                Err(reason) => Err(reason.to_string()),
            };
        }
        Some(Progress::Preparing) | None => {}
    }
    Ok(None)
}

/// Pure document-generation eligibility, never source or SDK authority.
pub(in crate::native_audio::plugins) fn off_document_preparation(
    preparing_edit: bool,
    candidate: AudioSourceContext,
    previous: Option<AudioSourceContext>,
) -> bool {
    !preparing_edit
        && match previous {
            Some(previous) => {
                previous.project_generation.checked_add(1) == Some(candidate.project_generation)
            }
            None => candidate.project_generation == 0 && candidate.editor_revision == 0,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_compiler_releases_history_even_without_import_cancellation() {
        let now = std::time::Instant::now();
        assert!(check_compiler_wait(now + edits::NATIVE_CONTROL_BUSY_TIMEOUT, false, None).is_ok());
        assert!(check_compiler_wait(now, false, None).is_err());
    }
}
