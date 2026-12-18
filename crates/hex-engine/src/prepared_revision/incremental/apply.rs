//! Arrangement MIDI and latency-preserving effect chain incremental apply paths.

use super::*;

pub(super) fn prepare_arrangement_midi(
    previous_project: &Project,
    project: &Project,
    previous_revision: &PreparedRevision,
    changed_tracks: &[usize],
) -> Result<Option<PreparedRevision>, Invalid> {
    crate::midi_compile::validate_arrangement_occurrences(project)?;
    let mut arrangement = previous_revision.arrangement().as_ref().clone();
    let shared_contexts = Arc::clone(arrangement.shared_contexts());
    let session = previous_revision.session();

    // Find every track whose MIDI output depends on any changed track (either directly
    // or via a MIDI route where `source_index` is in `changed_tracks`).
    let mut affected = Vec::new();
    for (track_index, track) in project.tracks().iter().enumerate() {
        let source_id = project.midi_source_track(track.id());
        let source_index = project
            .tracks()
            .iter()
            .position(|candidate| candidate.id() == source_id)
            .ok_or(Invalid("midi source root is missing"))?;
        if changed_tracks.contains(&track_index) || changed_tracks.contains(&source_index) {
            // Multi-contributor shared sources need cross-track density validation;
            // fall back cleanly to the full compiler for that rare topology.
            if let Some(source) = track.source_id()
                && project.source_contributors(source).count() >= 2
            {
                return Ok(None);
            }
            affected.push((track_index, source_index));
        }
    }

    let instruments_registry = crate::compile::builtin_native_instrument_registry()?;
    let mut replaced_previews: Vec<crate::MidiClipPreview> = Vec::new();
    let mut replaced_track_clip_ids: Vec<hex_project::ClipId> = Vec::new();

    for &(track_index, source_index) in &affected {
        let track = &project.tracks()[track_index];
        let midi_source = &project.tracks()[source_index];
        let compiled = &mut arrangement.tracks[track_index];

        // Collect existing clip IDs on this track from previous_project so removed or
        // updated clips are replaced cleanly in the preview index.
        if let Some(prev_track) = previous_project.tracks().get(track_index) {
            for prev_clip in prev_track.midi_clips() {
                replaced_track_clip_ids.push(prev_clip.id());
            }
        }

        let foreign_limits = compiled
            .foreign_instrument
            .as_ref()
            .filter(|node| !node.bypassed || node.automation.has_host_bypass())
            .map(|_| crate::mutable_instrument::authored_gate::FOREIGN_GATE_LIMITS);

        let (prepared_instrument, mutable_limits): (
            Option<Arc<dyn hex_lattice::PreparedNativeInstrument>>,
            Option<crate::midi_compile::MutableInstrumentLimits>,
        ) = if let Some(device) = track.instrument().filter(|d| {
            !d.bypassed()
                || matches!(
                    d.state().type_id(),
                    VST3_DEVICE_TYPE_ID | CLAP_DEVICE_TYPE_ID
                )
        }) {
            if matches!(
                device.state().type_id(),
                VST3_DEVICE_TYPE_ID | CLAP_DEVICE_TYPE_ID
            ) {
                (None, foreign_limits)
            } else if !device.state().asset_references().is_empty() {
                // Resource-backed Sampler: reuse the existing mutable runtime factory from
                // `PreparedSessionInventory` with ZERO PCM scans!
                if !compiled.has_mutable_instrument() {
                    return Ok(None);
                }
                let Some(factory) = session.mutable_instrument_factory(track.id()) else {
                    return Ok(None);
                };
                let limits = crate::midi_compile::MutableInstrumentLimits::from_factory(factory)?;
                (None, Some(limits))
            } else {
                // Built-in non-resource instrument (Sine, Operator, FM4): lightweight single-track
                // preparation ensures exact `validate_event_note` semantics (e.g., custom tuning).
                let context = hex_lattice::DevicePreparationContext {
                    sample_rate: project.sample_rate(),
                    tuning: shared_contexts.tuning(),
                    resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
                };
                let config: Arc<dyn hex_lattice::PreparedNativeInstrument> =
                    Arc::from(crate::native_device_resources::prepare_instrument(
                        project,
                        instruments_registry,
                        device.id(),
                        device.state(),
                        &context,
                        None,
                    )?);
                let limits = if compiled.has_mutable_instrument() {
                    let Some(factory) = session.mutable_instrument_factory(track.id()) else {
                        return Ok(None);
                    };
                    Some(crate::midi_compile::MutableInstrumentLimits::from_factory(
                        factory,
                    )?)
                } else {
                    None
                };
                if limits.is_some() {
                    for clip in midi_source.midi_clips().iter().filter(|c| c.active()) {
                        for note in clip.source().notes().iter().filter(|n| n.active()) {
                            config
                                .validate_event_note(note.pitch(), note.velocity())
                                .map_err(|_| Invalid("mutable instrument note is unsupported"))?;
                        }
                    }
                }
                (Some(config), limits)
            }
        } else {
            (None, None)
        };

        if source_index != track_index && !track.midi_clips().is_empty() {
            crate::midi_compile::compile_instrument_track(
                project,
                track,
                None,
                None,
                None,
                Arc::clone(&shared_contexts),
                Some(&mut replaced_previews),
            )?;
        }

        let instrument = if midi_source.midi_clips().is_empty() {
            None
        } else {
            let shared_ctx = track
                .instrument()
                .and_then(|device| shared_contexts.index_for_device(device.id()))
                .and_then(|index| shared_contexts.owner(index).map(|owner| (index, owner)));
            Some(
                crate::midi_compile::compile_instrument_track(
                    project,
                    midi_source,
                    prepared_instrument.as_deref(),
                    mutable_limits,
                    shared_ctx,
                    Arc::clone(&shared_contexts),
                    if source_index == track_index {
                        Some(&mut replaced_previews)
                    } else {
                        None
                    },
                )?
                .ok_or(Invalid("instrument content missing after compile"))?,
            )
        };

        compiled.instrument = instrument;
        compiled.mutable_looping_source = if track.receives_source_audio() {
            track.source_id().is_some_and(|source| {
                project.source_contributors(source).any(|contributor| {
                    project
                        .track(project.midi_source_track(contributor.id()))
                        .is_some_and(|root| {
                            root.midi_clips()
                                .iter()
                                .any(|clip| clip.active() && clip.source().looping())
                        })
                })
            })
        } else {
            false
        };
    }

    // Revalidate project-wide MIDI note bank budgets.
    let arr_bytes = arrangement.midi_note_bank_storage_bytes()?;
    let arr_refs = arrangement.midi_note_sampler_reference_count()?;
    let total_arr_refs: usize = arrangement
        .tracks
        .iter()
        .filter_map(|t| t.instrument.as_ref())
        .try_fold(0usize, |acc, inst| {
            acc.checked_add(inst.spans.len())
                .ok_or(Invalid("midi note bank reference count overflow"))
        })?;
    crate::midi_note_bank::PreparedMidiNoteBank::validate_project_budget(
        arr_bytes,
        total_arr_refs,
        crate::midi_note_bank::MAX_ARRANGEMENT_NOTE_BANK_REFERENCES,
    )?;
    let midi_bank_bytes = arr_bytes
        .checked_add(session.midi_note_bank_storage_bytes())
        .ok_or(Invalid("complete revision midi bank byte count overflow"))?;
    let midi_bank_references = arr_refs
        .checked_add(session.midi_note_bank_reference_count())
        .ok_or(Invalid(
            "complete revision midi bank reference count overflow",
        ))?;
    crate::midi_note_bank::PreparedMidiNoteBank::validate_complete_revision_budget(
        midi_bank_bytes,
        midi_bank_references,
    )?;

    // Recompute audible_end_frame across tracks.
    arrangement.audible_end_frame = arrangement
        .tracks
        .iter()
        .flat_map(|track| {
            track
                .clips
                .iter()
                .map(|clip| clip.end)
                .chain(track.instrument.iter().flat_map(|instrument| {
                    instrument
                        .spans
                        .iter()
                        .map(|span| span.end)
                        .chain(instrument.timeline_end)
                }))
        })
        .max();

    // Update MidiArrangementPreview: keep all unaffected clips, replace affected tracks' clips.
    let mut affected_clip_ids: Vec<hex_project::ClipId> = replaced_track_clip_ids;
    for &(track_index, _) in &affected {
        for clip in project.tracks()[track_index].midi_clips() {
            affected_clip_ids.push(clip.id());
        }
    }
    // Also remove any clip IDs that were removed from an affected track.
    let mut live_clip_ids: Vec<hex_project::ClipId> = project
        .tracks()
        .iter()
        .flat_map(|t| t.midi_clips().iter().map(|c| c.id()))
        .collect();
    live_clip_ids.sort_unstable();
    affected_clip_ids.sort_unstable();
    affected_clip_ids.dedup();

    let mut next_previews = Vec::with_capacity(
        previous_revision
            .midi_preview()
            .clips()
            .len()
            .saturating_add(replaced_previews.len()),
    );
    for clip in previous_revision.midi_preview().clips() {
        if affected_clip_ids.binary_search(&clip.clip_id).is_err()
            && live_clip_ids.binary_search(&clip.clip_id).is_ok()
        {
            next_previews.push(clip.clone());
        }
    }
    next_previews.extend(replaced_previews);
    let midi_preview = MidiArrangementPreview::from_clips(next_previews)?;

    let source_routing = if affected
        .iter()
        .any(|&(idx, _)| project.tracks()[idx].source_id().is_some())
    {
        crate::PreparedSourceRouting::prepare_for_playback(project, &arrangement, session)?
    } else {
        previous_revision.source_routing.clone()
    };

    let mutable_track_revisions = prepare_mutable_track_revisions(
        project,
        &arrangement,
        previous_revision.device_resource_scope.is_some(),
    )?;
    let authored_midi_sources = if previous_revision.device_resource_scope.is_some()
        || authored_midi::has_inactive(project)
    {
        authored_midi::prepare(project)?
    } else {
        Vec::new()
    };

    let wave_precompute = wave_precompute::WaveParallelPrecompute::compute(&arrangement, None);
    Ok(Some(PreparedRevision {
        source_routing,
        resource_scope: previous_revision.resource_scope,
        device_resource_scope: previous_revision.device_resource_scope,
        tuning_family: TuningContinuationFamily::fresh()?,
        authored_clock_epoch: NonZeroU64::MIN,
        arrangement: crate::owned_shared::OwnedShared::new_owned(arrangement),
        session: previous_revision.session.clone_on_control(),
        midi_preview: crate::owned_shared::OwnedShared::new_owned(midi_preview),
        mutable_track_revisions,
        authored_midi_sources,
        gain_recording_track: None,
        native_parameter_input: None,
        scalar_automation: None,
        foreign_automation: Default::default(),
        wave_precompute,
    }))
}

pub(super) fn prepare_single_effect_chain(
    previous_project: &Project,
    project: &Project,
    previous_revision: &PreparedRevision,
    target: EffectChainTarget,
    live_inputs: bool,
) -> Result<Option<PreparedRevision>, Invalid> {
    let effects = crate::compile::builtin_native_registry()?;
    crate::device_automation::validate_project_with_registry(project, effects)?;
    let mut arrangement = previous_revision.arrangement().as_ref().clone();
    let device_context = hex_lattice::DevicePreparationContext {
        sample_rate: project.sample_rate(),
        tuning: arrangement.shared_contexts().tuning(),
        resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
    };
    let upstream_routing = arrangement
        .signal_graph
        .as_ref()
        .is_some_and(|graph| graph.needs_upstream_frame_routing());

    let external = if live_inputs {
        use hex_lattice::ProcessorChainOwner;
        let (devices, owner) = match target {
            EffectChainTarget::Track(index) => {
                let track = &project.tracks()[index];
                (
                    track.devices(),
                    ProcessorChainOwner::Track(track.id().value()),
                )
            }
            EffectChainTarget::Return(index) => {
                let bus = &project.return_tracks()[index];
                (bus.devices(), ProcessorChainOwner::Return(bus.id().value()))
            }
            EffectChainTarget::Main => (project.main_devices(), ProcessorChainOwner::Main),
        };
        crate::device_automation::effect_chain_targets(project, devices, owner)?
    } else {
        Vec::new()
    };
    match target {
        EffectChainTarget::Track(index) => {
            let old_track = &previous_project.tracks()[index];
            let track = &project.tracks()[index];
            let plan = crate::compile::compile_device_effects_reusing_previous(
                track,
                project,
                effects,
                &device_context,
                None,
                &external,
                Some(crate::compile::PreviousEffectChain {
                    devices: Some(old_track.devices()),
                    instances: &arrangement.tracks[index].device_chain,
                    chain_bypassed: old_track.processing_bypassed(),
                }),
            )?;
            let compiled = &mut arrangement.tracks[index];
            if !chains_preserve_latency(&compiled.device_chain, &plan.device_chain) {
                return Ok(None);
            }
            let stateful = !plan.device_chain.is_empty();
            let ordered = compiled.instrument_position != 0;
            let segmented =
                stateful || (ordered && (plan.prefix.is_some() || plan.suffix.is_some()));
            let mix_effects = if segmented || compiled.mutable_instrument {
                None
            } else {
                plan.fused
            };
            let mix = PreparedTrackMix::with_effects(
                track.gain(),
                track.balance(),
                compiled.mix.muted(),
                mix_effects,
            )?;
            compiled.ordered_prefix = plan.prefix;
            compiled.ordered_suffix = plan.suffix;
            compiled.device_chain = Arc::from(plan.device_chain);
            compiled.mix = mix;
            if compiled.gain_envelope.is_some() {
                let envelope_mix = PreparedTrackMix::with_effects(
                    1.0,
                    track.balance(),
                    compiled.mix.muted(),
                    compiled.mix.effects,
                )?;
                compiled.gain_envelope = crate::gain_envelope::PreparedGainEnvelope::prepare(
                    track.gain_lane(),
                    project.tempo_map(),
                    envelope_mix,
                    track.gain(),
                )?;
            }
            compiled.source_mix = if track_uses_identity_source_mix(compiled, upstream_routing) {
                PreparedTrackMix::identity()
            } else {
                mix
            };
        }
        EffectChainTarget::Return(index) => {
            let old_return = &previous_project.return_tracks()[index];
            let return_track = &project.return_tracks()[index];
            let plan = crate::compile::compile_effect_devices_reusing_previous(
                EffectPower::new(return_track.devices())?,
                hex_lattice::ProcessorChainOwner::Return(return_track.id().value()),
                project,
                &device_context,
                effects,
                None,
                &external,
                Some(crate::compile::PreviousEffectChain {
                    devices: Some(old_return.devices()),
                    instances: &arrangement.return_buses[index].device_chain,
                    chain_bypassed: false,
                }),
            )?;
            let bus = &mut arrangement.return_buses[index];
            if !chains_preserve_latency(&bus.device_chain, &plan.device_chain) {
                return Ok(None);
            }
            bus.matrix = plan.fused;
            bus.device_chain = Arc::from(plan.device_chain);
        }
        EffectChainTarget::Main => {
            let plan = crate::compile::compile_effect_devices_reusing_previous(
                EffectPower::new(project.main_devices())?
                    .with_chain_bypass(project.main_processing_bypassed()),
                hex_lattice::ProcessorChainOwner::Main,
                project,
                &device_context,
                effects,
                None,
                &external,
                Some(crate::compile::PreviousEffectChain {
                    devices: Some(previous_project.main_devices()),
                    instances: &arrangement.main_device_chain,
                    chain_bypassed: previous_project.main_processing_bypassed(),
                }),
            )?;
            if !chains_preserve_latency(&arrangement.main_device_chain, &plan.device_chain) {
                return Ok(None);
            }
            arrangement.main_device_chain = Arc::from(plan.device_chain);
        }
    }

    // Revalidate stateful processor count/bytes and runtime graph budget across all chains.
    let mut stateful_count = 0usize;
    let mut stateful_bytes = 0usize;
    for device in arrangement
        .tracks
        .iter()
        .flat_map(|t| t.device_chain.iter())
        .chain(
            arrangement
                .return_buses
                .iter()
                .flat_map(|b| b.device_chain.iter()),
        )
        .chain(arrangement.main_device_chain.iter())
    {
        if let Some(definition) = &device.definition {
            if !definition.is_powered_off() {
                stateful_count = stateful_count
                    .checked_add(1)
                    .ok_or(Invalid("stateful device count overflow"))?;
            }
            stateful_bytes = stateful_bytes
                .checked_add(
                    definition
                        .declared_pair_bytes()
                        .ok_or(Invalid("stateful pair byte count overflow"))?,
                )
                .ok_or(Invalid("stateful device runtime budget overflow"))?;
            if stateful_count > hex_lattice::MAX_STATEFUL_PROCESSORS
                || stateful_bytes > hex_lattice::MAX_PROCESSOR_BANK_RUNTIME_BYTES * 2
            {
                return Err(Invalid(
                    "stateful device runtime exceeds its bounded budget",
                ));
            }
        }
    }
    crate::mutable_instrument::validate_prepared_graph_budget(
        &arrangement,
        previous_revision.session(),
    )
    .map_err(|_| Invalid("active effect and mutable instrument runtime budget exceeded"))?;
    if !arrangement.source_effects.is_empty() {
        crate::source_effect_stage::SourceEffectStages::validate_preparation(
            &arrangement,
            &arrangement.source_effects,
        )?;
    }

    let mutable_track_revisions = if matches!(target, EffectChainTarget::Track(_)) {
        prepare_mutable_track_revisions(
            project,
            &arrangement,
            previous_revision.device_resource_scope.is_some(),
        )?
    } else {
        previous_revision.mutable_track_revisions.clone()
    };

    let wave_precompute = wave_precompute::WaveParallelPrecompute::compute(&arrangement, None);
    Ok(Some(PreparedRevision {
        source_routing: previous_revision.source_routing.clone(),
        resource_scope: previous_revision.resource_scope,
        device_resource_scope: previous_revision.device_resource_scope,
        tuning_family: TuningContinuationFamily::fresh()?,
        authored_clock_epoch: NonZeroU64::MIN,
        arrangement: crate::owned_shared::OwnedShared::new_owned(arrangement),
        session: previous_revision.session.clone_on_control(),
        midi_preview: previous_revision.midi_preview.clone_on_control(),
        mutable_track_revisions,
        authored_midi_sources: previous_revision.authored_midi_sources.clone(),
        gain_recording_track: None,
        native_parameter_input: None,
        scalar_automation: None,
        foreign_automation: Default::default(),
        wave_precompute,
    }))
}

fn chains_preserve_latency(
    old: &[hex_lattice::PreparedRuntimeInstance],
    new: &[hex_lattice::PreparedRuntimeInstance],
) -> bool {
    old.len() == new.len()
        && old.iter().zip(new).all(|(a, b)| {
            a.owner == b.owner
                && a.device_id == b.device_id
                && a.algorithmic_latency_frames() == b.algorithmic_latency_frames()
        })
}
