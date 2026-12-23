//! Insertion/edit source preparation, graph compilation, and shared native
//! preparation state-machine helpers for `Plugins`.
use super::*;
mod compile;
#[cfg(all(test, feature = "allocation-probe"))]
pub(super) use compile::fixture_presentation_plan;
#[cfg(test)]
pub(super) use compile::off_document_preparation;
pub(super) use compile::{
    advance_source, advance_source_at_progress, bounded_error, hosting_profile,
    record_insertion_stage,
};

pub(in crate::native_audio) struct PrepareEditSourcesOptions<'a> {
    pub cancellation: Option<&'a hex_session::service::RequestCancellation>,
    pub fresh_hosted_sources: bool,
    pub power_on: Option<NativeProcessorIdentity>,
}

pub(super) struct UnavailableFallbackCheck {
    pub has_control: bool,
    pub context: AudioSourceContext,
    pub owner: ProcessorChainOwner,
    pub device: u64,
    pub preparing_edit: bool,
    pub next_bypassed: Option<bool>,
    pub previously_powered_off: Option<NativeProcessorIdentity>,
    pub previous_bypassed: Option<bool>,
}

pub(super) struct CachedCanonicalBases {
    selection: AuthoredSelection,
    facts: hex_audio::plugin_effects::CapturedCanonicalBases,
}

impl CachedCanonicalBases {
    pub(super) fn new(
        selection: AuthoredSelection,
        facts: hex_audio::plugin_effects::CapturedCanonicalBases,
    ) -> Self {
        Self { selection, facts }
    }

    pub(super) fn binding(&self) -> Binding {
        self.facts.binding()
    }

    pub(super) fn selection(&self) -> &AuthoredSelection {
        &self.selection
    }

    pub(super) fn facts(&self) -> &hex_audio::plugin_effects::CapturedCanonicalBases {
        &self.facts
    }
}

pub(super) fn expand_selection_with_observed(
    class: [u8; 16],
    required_ids: &[u32],
    dense: Option<u32>,
    observed: &[parameters::ObservedInventory],
    binding: Binding,
    page_hint: Option<u16>,
) -> Option<AuthoredSelection> {
    if required_ids.is_empty() {
        return None;
    }
    let mut ids: Vec<u32> = required_ids.to_vec();
    // Bounded to the existing foreign-automation target budget (`64`).
    const MAX_EXPANDED_TARGETS: usize = 64;
    if ids.len() < MAX_EXPANDED_TARGETS
        && let Some(inventory) = observed.iter().find(|inv| inv.binding == binding)
    {
        for row in &inventory.rows {
            if ids.len() >= MAX_EXPANDED_TARGETS {
                break;
            }
            if page_hint.is_some_and(|page| row.page_first != page) {
                continue;
            }
            if row.editable && row.automation_class == Some(class) && !ids.contains(&row.id) {
                ids.push(row.id);
            }
        }
    }
    AuthoredSelection::from_targets_and_dense(
        ids.into_iter().map(|id| (id, Some(class))),
        dense.map(|id| (id, class)),
    )
    .ok()
    .flatten()
}

struct CanonicalBasesKey<'a> {
    selection: &'a AuthoredSelection,
    binding: Binding,
    state: &'a NativeDeviceState,
    sample_rate: u32,
}

fn cached_canonical_bases_matches(
    cached: &CanonicalBasesKey<'_>,
    requested: &CanonicalBasesKey<'_>,
) -> bool {
    cached.binding == requested.binding
        && cached.sample_rate == requested.sample_rate
        && cached.state.processing_eq(requested.state)
        && cached.selection.covers(Some(requested.selection))
}

pub(super) fn store_cached_canonical_bases(
    cache: &mut Vec<CachedCanonicalBases>,
    selection: AuthoredSelection,
    facts: hex_audio::plugin_effects::CapturedCanonicalBases,
) {
    let binding = facts.binding();
    cache.retain(|entry| entry.binding() != binding);
    cache.push(CachedCanonicalBases::new(selection, facts));
}

impl Plugins {
    pub fn ready(&self) -> bool {
        // Session queries this only for its held insertion. No Root binding yet
        // means a contended admission must retry, not wait for nonexistent facts.
        self.pending
            .as_ref()
            .is_none_or(|p| p.result.is_some() || p.facts_ready_for_session)
    }

    pub fn prepare(
        &mut self,
        output: &mut WorkerPreparedOutput,
        input: PluginEffectPreparation<'_>,
        desired: Option<&CanonicalAudioSourceSnapshot>,
    ) -> Result<PluginEffectPreparationState, String> {
        if let Some(pending) = self.pending.as_mut() {
            if !Arc::ptr_eq(&pending.operation, &input.insertion.control)
                || pending.context != input.insertion.context
            {
                return Err("another vst3 source operation is pending".into());
            }
            pending.canonical_context = input.canonical_context();
        } else {
            if self.restore.is_some() || self.reopen.is_some() {
                return Err("vst3 restoration is pending".into());
            }
            if !self.configured {
                return Err(self
                    .unavailable
                    .clone()
                    .unwrap_or_else(|| "vst3 hosting unavailable for this output".into()));
            }
            if input.insertion.control.is_cancelled() {
                return Err("vst3 insertion cancelled".into());
            }
            let control = output.publication.control().ok_or("native output closed")?;
            if self.sources.len() >= self.sources.capacity() {
                self.reclaim_retired_sources(control, desired, true);
                if self.sources.len() >= self.sources.capacity() {
                    if self.has_reclaimable_retiring_source() {
                        edits::poll_control_nonblocking(control);
                        return Ok(PluginEffectPreparationState::Preparing);
                    }
                    return Err(
                        "vst3 source/history capacity is full · close the project before loading more"
                            .into(),
                    );
                }
            }
            let selection = &input.insertion.selection;
            let owner = input.insertion.destination.owner();
            let graph = input
                .insertion
                .context
                .editor_revision
                .checked_add(1)
                .ok_or("vst3 graph revision exhausted")?;
            let mut timing = self
                .diagnostics
                .as_ref()
                .map(|_| (std::time::Instant::now(), EffectStartupTimings::default()));
            use hex_session::service::PluginSourceSelection;
            let begin = match selection {
                PluginSourceSelection::Clap {
                    module,
                    plugin_id,
                    executable_sha256,
                    info_sha256,
                } => {
                    let catalog = self.load_catalog_cached()?;
                    let choice = clap::selected(
                        &catalog,
                        module,
                        plugin_id,
                        executable_sha256,
                        info_sha256.as_deref(),
                    )?;
                    clap::begin(control, &choice, owner, input.device_id, graph, None)
                }
                PluginSourceSelection::Vst3(selection) => self
                    .host
                    .as_ref()
                    .ok_or("qualified vst3 helper unavailable")?
                    .begin_insert_on_control(
                        control,
                        hex_audio::plugin_effects::BeginEffectRequest {
                            selection: EffectSelection {
                                module: &selection.module,
                                executable: &selection.executable,
                                cid: selection.cid,
                                executable_sha256: &selection.executable_sha256,
                                info_sha256: &selection.info_sha256,
                            },
                            owner,
                            device_id: input.device_id,
                            graph,
                            sample_rate: output.sample_rate,
                            profile: hosting_profile(input.insertion.destination),
                            restore: None,
                            timings: timing.as_mut().map(|(_, timings)| timings),
                        },
                        input.insertion.control.opens_editor(),
                    ),
            };
            let binding = match begin {
                Ok(binding) => binding,
                // Root's contended Work mutex refuses before reserving a slot
                // or native owner. Retain the existing ordered request and retry
                // through its normal continuation, as project reopen does.
                Err(hex_audio::prepared::NativeControlError::PreparationBusy) => {
                    edits::poll_control_nonblocking(control);
                    return Ok(PluginEffectPreparationState::Preparing);
                }
                Err(error @ hex_audio::prepared::NativeControlError::PreparationCellsFull) => {
                    let reclaimed = self.reclaim_retired_sources(control, desired, true);
                    if reclaimed > 0 || self.has_reclaimable_retiring_source() {
                        edits::poll_control_nonblocking(control);
                        return Ok(PluginEffectPreparationState::Preparing);
                    }
                    return Err(error.to_string());
                }
                Err(reason) => return Err(reason.to_string()),
            };
            if let Some((started, timing)) = timing {
                record_insertion_stage(
                    self.diagnostics.as_ref(),
                    binding,
                    input.insertion.context.project_generation,
                    "native_prepare_returned",
                    format_args!(
                        " elapsed_ns={} selection_inspection_ns={} revalidation_ns={} waitable_probe_ns={:?} instance_to_facts_ns={:?}",
                        started.elapsed().as_nanos(),
                        timing.selection_inspection.as_nanos(),
                        timing.revalidation.as_nanos(),
                        timing.waitable_probe.map(|elapsed| elapsed.as_nanos()),
                        timing.instance_to_facts.map(|elapsed| elapsed.as_nanos()),
                    ),
                );
            }
            #[cfg(all(test, feature = "allocation-probe"))]
            if let Some(gate) = self.facts_gate.as_mut() {
                gate.binding = Some(binding);
            }
            self.sources.push(Source {
                binding,
                owner,
                device: input.device_id,
                project_generation: input.insertion.context.project_generation,
                operation: SourceOperation::Insertion(Arc::clone(&input.insertion.control)),
                authored: None,
                accepted: false,
                retiring: false,
                queued: false,
                observes_latency: false,
                editor_open: false,
                editor_transfer: false,
                editor_open_on_insert: false,
                edit_backlog: false,
                edit_recovery: None,
                open_editor_group: None,
                provider: None,
                editor_retirement: Default::default(),
                pending_touch: None,
                #[cfg(all(test, feature = "allocation-probe"))]
                observed_latency_receipt: false,
                #[cfg(all(test, feature = "allocation-probe"))]
                attempts: 0,
            });
            self.pending = Some(Pending {
                operation: Arc::clone(&input.insertion.control),
                binding,
                context: input.insertion.context,
                canonical_context: input.canonical_context(),
                result: None,
                facts_ready_for_session: false,
                facts_observed: false,
                #[cfg(all(test, feature = "allocation-probe"))]
                facts_attempt_from_session: false,
            });
        }
        self.poll_for_context(output, Some(input.canonical_context()), None, Some(&input));
        match self.pending.as_ref().and_then(|p| p.result.as_ref()) {
            Some(Ok(state)) => Ok(PluginEffectPreparationState::Ready(state.clone())),
            Some(Err(error)) => Err(error.clone()),
            None => Ok(PluginEffectPreparationState::Preparing),
        }
    }

    /// The ready hosted operation alone may bind the successor's receipt.
    pub(in crate::native_audio) fn device_insert_control(
        &self,
        context: AudioSourceContext,
    ) -> Option<Arc<PluginEffectControl>> {
        self.ready_insert(context)
            .map(|pending| Arc::clone(&pending.operation))
    }

    fn ready_insert(&self, context: AudioSourceContext) -> Option<&Pending> {
        self.pending.as_ref().filter(|pending| {
            pending.canonical_context.project_generation == context.project_generation
                && pending.canonical_context.editor_revision.checked_add(1)
                    == Some(context.editor_revision)
                && matches!(pending.result, Some(Ok(_)))
        })
    }

    pub(in crate::native_audio) fn verified_insert_binding(
        &self,
        context: AudioSourceContext,
        proposal: &Arc<PluginEffectControl>,
    ) -> Option<Binding> {
        self.ready_insert(context)
            .filter(|pending| Arc::ptr_eq(proposal, &pending.operation) && !proposal.is_cancelled())
            .map(|pending| pending.binding)
    }

    /// Select installed sources and workers prepared for this exact proposal
    /// or private verified graph edit. Root still validates the actual state.
    pub(in crate::native_audio) fn verified_effect_bindings(
        &self,
        input: ResidentEffectPreparation<'_>,
        proposal: Option<&Arc<PluginEffectControl>>,
        staged_sources: bool,
    ) -> Result<Vec<Binding>, String> {
        let context = input.context();
        let pending =
            proposal.and_then(|operation| self.verified_insert_binding(context, operation));
        // Projection and publication must select the same private workers,
        // including on the confirmed retry before the proposal is accepted.
        let staged = (staged_sources || pending.is_some()) && self.edit == Some(context);
        let mut bindings = Vec::new();
        input.visit_plugin_devices(|destination, device, _| {
            let authored = edits::requested_selection(&input, device)?;
            let source = self
                .sources
                .iter()
                .rev()
                .find(|source| {
                    source.project_generation == input.context().project_generation
                        && source.owner == destination.owner()
                        && source.device == device
                        && !source.retiring
                        && (source.accepted
                            || pending == Some(source.binding)
                            || (staged && source.operation.edit_context() == Some(context)))
                        && edits::source_covers_selection(
                            source.authored.as_ref(),
                            authored.as_ref(),
                        )
                })
                .ok_or("verified graph has no exact prepared vst3 source")?;
            bindings
                .try_reserve(1)
                .map_err(|_| "verified vst3 bindings allocation refused")?;
            bindings.push(source.binding);
            Ok(())
        })?;
        Ok(bindings)
    }

    pub fn finish(&mut self, operation: &Arc<PluginEffectControl>, accepted: bool) {
        if self
            .pending
            .as_ref()
            .is_none_or(|p| !Arc::ptr_eq(&p.operation, operation))
        {
            return;
        }
        let pending = self.pending.take();
        #[cfg(all(test, feature = "allocation-probe"))]
        if self.facts_gate.as_ref().and_then(|gate| gate.binding)
            == pending.as_ref().map(|pending| pending.binding)
        {
            self.facts_gate = None;
        }
        let mut accepted_now = false;
        if let Some(accepted_index) = self.sources.iter().position(|s| {
            s.operation
                .insertion()
                .is_some_and(|current| Arc::ptr_eq(current, operation))
        }) {
            let source = &mut self.sources[accepted_index];
            source.accepted = accepted
                && pending
                    .as_ref()
                    .is_some_and(|p| matches!(p.result, Some(Ok(_))));
            source.editor_retirement.ever_accepted |= source.accepted;
            source.retiring |= !source.accepted;
            source.editor_open_on_insert = source.accepted && operation.opens_editor();
            accepted_now = source.accepted;
            let accepted_binding = source.binding;
            let accepted_generation = source.project_generation;
            let accepted_device = source.device;
            record_insertion_stage(
                self.diagnostics.as_ref(),
                accepted_binding,
                accepted_generation,
                "graph_terminal",
                format_args!(" committed={accepted_now}"),
            );
            if accepted_now {
                self.installed_removals_checked = None;
                for prior in &mut self.sources {
                    if prior.binding != accepted_binding
                        && prior.accepted
                        && !prior.retiring
                        && prior.project_generation == accepted_generation
                        && prior.device == accepted_device
                    {
                        prior.accepted = false;
                        prior.retiring = true;
                    }
                }
            }
        }
        let companion_context = pending.as_ref().and_then(|pending| {
            pending
                .canonical_context
                .editor_revision
                .checked_add(1)
                .map(|editor_revision| AudioSourceContext {
                    project_generation: pending.canonical_context.project_generation,
                    editor_revision,
                })
        });
        if let Some(edit_context) = self.edit
            && companion_context.is_some_and(|expected| {
                edit_context.project_generation == expected.project_generation
            })
        {
            let commit_companions = accepted_now && companion_context == Some(edit_context);
            self.finish_edit(edit_context, commit_companions);
        }
    }

    pub(in crate::native_audio) fn prepare_edit_sources(
        &mut self,
        mut output: Option<&mut WorkerPreparedOutput>,
        input: &ResidentEffectPreparation<'_>,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        options: PrepareEditSourcesOptions<'_>,
    ) -> Result<(), String> {
        let PrepareEditSourcesOptions {
            cancellation,
            fresh_hosted_sources,
            power_on,
        } = options;
        let previous = desired
            .filter(|_| fresh_hosted_sources)
            .map(CanonicalAudioSourceSnapshot::effect_preparation);
        let reload_device = input.reload_plugin_device();
        let mut pending = None;
        input.visit_plugin_devices(|destination, device, state| {
            // History may carry the identity and state of a deleted device.
            // The predecessor's membership decides whether DSP can survive.
            let reloading = reload_device == Some(device);
            let powering_on = reloading
                || power_on.is_some_and(|identity| {
                    identity.owner() == destination.owner() && identity.device_id() == device
                });
            let fresh_source = reloading
                || previous
                    .as_ref()
                    .is_some_and(|source| source.plugin_device_bypassed(device).is_none());
            self.prepare_or_pair_edit_source(
                output.as_deref_mut().ok_or("native output closed")?,
                edits::EditDeviceTarget {
                    input,
                    destination,
                    device,
                    state,
                },
                desired,
                cancellation,
                edits::PrepareEditSourceOptions {
                    fresh_source,
                    powering_on,
                },
                Some(&mut pending),
            )
            .map_err(bounded_error)
        })?;
        if let Some(copy) = pending {
            self.prepare_edit_source(
                output.ok_or("native output closed")?,
                copy.target,
                desired,
                cancellation,
                edits::PrepareEditSourceOptions::default(),
            )
            .map_err(bounded_error)?;
        }
        Ok(())
    }

    pub(super) fn refuse_unavailable_fallback(&self, check: UnavailableFallbackCheck) -> bool {
        let UnavailableFallbackCheck {
            has_control,
            context,
            owner,
            device,
            preparing_edit,
            next_bypassed,
            previously_powered_off,
            previous_bypassed,
        } = check;
        (has_control && self.has_accepted_effect_source(context, owner, device))
            || Self::re_enabling_without_worker(
                preparing_edit,
                owner,
                device,
                next_bypassed,
                previously_powered_off,
                previous_bypassed,
            )
    }

    pub(super) fn re_enabling_without_worker(
        preparing_edit: bool,
        owner: ProcessorChainOwner,
        device: u64,
        next_bypassed: Option<bool>,
        previously_powered_off: Option<NativeProcessorIdentity>,
        previous_bypassed: Option<bool>,
    ) -> bool {
        preparing_edit
            && next_bypassed == Some(false)
            && (previously_powered_off.is_some_and(|identity| {
                identity.owner() == owner && identity.device_id() == device
            }) || previous_bypassed == Some(true))
    }

    pub(super) fn effective_powering_on(
        &self,
        context: AudioSourceContext,
        preparing_edit: bool,
        previously_powered_off: Option<NativeProcessorIdentity>,
        explicit_power_on: Option<(ProcessorChainOwner, u64)>,
        device_bypassed: impl FnOnce(u64) -> Option<bool>,
    ) -> Option<NativeProcessorIdentity> {
        previously_powered_off.filter(|identity| {
            explicit_power_on.is_some_and(|(owner, device)| {
                identity.owner() == owner && identity.device_id() == device
            }) || (preparing_edit
                && device_bypassed(identity.device_id()) == Some(false)
                && !self.has_accepted_effect_source(
                    context,
                    identity.owner(),
                    identity.device_id(),
                ))
        })
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    fn test_state(class: [u8; 16], component: &[u8]) -> NativeDeviceState {
        hex_plugin_state::encode(hex_plugin_state::State {
            identity: hex_plugin_state::Identity {
                class: hex_plugin_state::ClassId::new(class).unwrap(),
                binary: hex_plugin_state::BinaryIdentity {
                    executable_sha256: [2; 32],
                    info_sha256: [3; 32],
                },
            },
            component: Some(component),
            controller: Some(&[]),
        })
        .unwrap()
    }

    #[test]
    fn cached_canonical_bases_matches_exact_binding_state_rate_and_selection_only() {
        let class = [7; 16];
        let other_class = [8; 16];
        let binding = Binding {
            root: 1,
            instance: 20,
            graph: 2,
            epoch: 1,
        };
        let other_binding = Binding {
            epoch: 2,
            ..binding
        };
        let state_a = test_state(class, &[1, 2, 3]);
        let state_b = test_state(class, &[1, 2, 4]);
        let empty_sel = AuthoredSelection::for_no_parameters(class).unwrap();
        let other_empty = AuthoredSelection::for_no_parameters(other_class).unwrap();
        let armed_one = AuthoredSelection::from_targets([(0, Some(class))])
            .unwrap()
            .unwrap();
        let armed_two = AuthoredSelection::from_targets([(0, Some(class)), (6, Some(class))])
            .unwrap()
            .unwrap();
        let dense_sel =
            AuthoredSelection::from_targets_and_dense([(0, Some(class))], Some((0, class)))
                .unwrap()
                .unwrap();

        let key = |selection, binding, state, sample_rate| CanonicalBasesKey {
            selection,
            binding,
            state,
            sample_rate,
        };
        // Exact match hits for both empty and armed selections.
        assert!(cached_canonical_bases_matches(
            &key(&empty_sel, binding, &state_a, 44_100),
            &key(&empty_sel, binding, &state_a, 44_100),
        ));
        assert!(cached_canonical_bases_matches(
            &key(&armed_one, binding, &state_a, 44_100),
            &key(&armed_one, binding, &state_a, 44_100),
        ));
        // Binding, sample rate, or state mismatch misses.
        assert!(!cached_canonical_bases_matches(
            &key(&armed_one, binding, &state_a, 44_100),
            &key(&armed_one, other_binding, &state_a, 44_100),
        ));
        assert!(!cached_canonical_bases_matches(
            &key(&armed_one, binding, &state_a, 44_100),
            &key(&armed_one, binding, &state_a, 48_000),
        ));
        assert!(!cached_canonical_bases_matches(
            &key(&armed_one, binding, &state_a, 44_100),
            &key(&armed_one, binding, &state_b, 44_100),
        ));
        // Selection extension or class change misses; superset selection hits via projection.
        assert!(!cached_canonical_bases_matches(
            &key(&armed_one, binding, &state_a, 44_100),
            &key(&armed_two, binding, &state_a, 44_100),
        ));
        assert!(cached_canonical_bases_matches(
            &key(&armed_two, binding, &state_a, 44_100),
            &key(&armed_one, binding, &state_a, 44_100),
        ));
        assert!(cached_canonical_bases_matches(
            &key(&armed_one, binding, &state_a, 44_100),
            &key(&empty_sel, binding, &state_a, 44_100),
        ));
        assert!(!cached_canonical_bases_matches(
            &key(&empty_sel, binding, &state_a, 44_100),
            &key(&other_empty, binding, &state_a, 44_100),
        ));
        assert!(cached_canonical_bases_matches(
            &key(&armed_one, binding, &state_a, 44_100),
            &key(&dense_sel, binding, &state_a, 44_100),
        ));
    }

    #[test]
    fn expand_selection_with_observed_includes_only_matching_editable_page_targets() {
        let class = [7; 16];
        let other_class = [8; 16];
        let binding = Binding {
            root: 1,
            instance: 20,
            graph: 2,
            epoch: 1,
        };
        let mut project =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 4).unwrap();
        let hex_project::Created::Device(device) = project
            .execute(hex_project::Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: hex_engine::default_native_device_state(
                        hex_engine::DeviceTypeId::from_static("hex.utility"),
                    )
                    .unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("device expected");
        };
        let row =
            |id, page_first, editable, automation_class| hex_session::service::PluginParameterRow {
                id,
                name: format!("p{id}"),
                value: "0.0".into(),
                normalized: 0.0,
                default_normalized: 0.0,
                steps: 0,
                editable,
                automation_class,
                page_first,
                metadata_revision: 1,
                editor_sequence: 0,
            };
        let observed = [parameters::ObservedInventory {
            query: hex_session::service::PluginParameterQuery {
                context: AudioSourceContext {
                    project_generation: 1,
                    editor_revision: 1,
                },
                device,
                output_identity: 1,
                request_id: 1,
                page_first: Some(0),
            },
            binding,
            rows: vec![
                row(0, 0, true, Some(class)),
                row(1, 0, true, Some(class)),
                row(2, 0, false, Some(class)),
                row(3, 0, true, None),
                row(4, 0, true, Some(other_class)),
                row(64, 64, true, Some(class)),
            ],
        }];
        let expanded_page =
            expand_selection_with_observed(class, &[1], None, &observed, binding, Some(0)).unwrap();
        assert!(expanded_page.contains(class, 0));
        assert!(expanded_page.contains(class, 1));
        assert!(!expanded_page.contains(class, 2));
        assert!(!expanded_page.contains(class, 3));
        assert!(!expanded_page.contains(class, 4));
        assert!(!expanded_page.contains(class, 64));

        let expanded_all =
            expand_selection_with_observed(class, &[1], None, &observed, binding, None).unwrap();
        assert!(expanded_all.contains(class, 0));
        assert!(expanded_all.contains(class, 1));
        assert!(expanded_all.contains(class, 64));
        assert!(!expanded_all.contains(class, 2));
    }
}
