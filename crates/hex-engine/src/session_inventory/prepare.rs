//! Control-side preparation of canonical Session inventory snapshots.

use super::*;

pub(crate) struct SessionSourceBankOptions<'a, 'i> {
    pub(crate) transforms: &'a crate::audio_transform::AudioTransformPreparation,
    pub(crate) sine_table: Arc<SineTable>,
    pub(crate) previous: Option<&'a PreparedSessionInventory>,
    pub(crate) instruments: &'a hex_lattice::NativeInstrumentRegistry<'i>,
    pub(crate) shared_contexts: Arc<crate::shared_analytic::SharedAnalyticContextTable>,
    pub(crate) source_instruments: crate::compile::PreparedSourceInstruments,
    pub(crate) samplers:
        Option<&'a dyn crate::native_device_resources::InstrumentResourcePreparation>,
    pub(crate) native_input: Option<crate::NativeParameterInputTarget>,
    pub(crate) external_inputs: &'a [crate::NativeParameterInputTarget],
}

struct ScopedResolverOptions<'a, 'i> {
    transforms: Option<&'a crate::audio_transform::AudioTransformPreparation>,
    sine_table: Arc<SineTable>,
    previous: Option<&'a PreparedSessionInventory>,
    instrument_registry: &'a hex_lattice::NativeInstrumentRegistry<'i>,
    shared_contexts: Option<Arc<crate::shared_analytic::SharedAnalyticContextTable>>,
    preprepared_source_instruments: Option<crate::compile::PreparedSourceInstruments>,
    project_already_validated: bool,
    samplers: Option<&'a dyn crate::native_device_resources::InstrumentResourcePreparation>,
    native_input: Option<crate::NativeParameterInputTarget>,
    external_inputs: &'a [crate::NativeParameterInputTarget],
}

impl PreparedSessionInventory {
    pub fn prepare(
        project: &Project,
        sine_table: Arc<SineTable>,
        previous: Option<&Self>,
    ) -> Result<Self, crate::Invalid> {
        Self::prepare_with_media(project, &BTreeMap::new(), sine_table, previous)
    }

    pub fn prepare_with_media(
        project: &Project,
        media: &BTreeMap<AssetId, Audio>,
        sine_table: Arc<SineTable>,
        previous: Option<&Self>,
    ) -> Result<Self, crate::Invalid> {
        let instruments = hex_devices::native_instrument_registry()
            .map_err(|_| crate::Invalid("invalid built-in native instrument registry"))?;
        Self::prepare_with_resolver(
            project,
            sine_table,
            previous,
            &instruments,
            None,
            None,
            |asset, project_rate| resolve_resident(asset, project_rate, media),
        )
    }

    /// Prepare Session inventory through a caller-provided analytic instrument
    /// catalog. This shares the same registry boundary as Arrangement compile.
    pub fn prepare_with_media_and_instrument_registry(
        project: &Project,
        media: &BTreeMap<AssetId, Audio>,
        sine_table: Arc<SineTable>,
        previous: Option<&Self>,
        instruments: &hex_lattice::NativeInstrumentRegistry<'_>,
    ) -> Result<Self, crate::Invalid> {
        Self::prepare_with_resolver(
            project,
            sine_table,
            previous,
            instruments,
            None,
            None,
            |asset, project_rate| resolve_resident(asset, project_rate, media),
        )
    }

    pub fn prepare_with_prepared_audio_sources(
        project: &Project,
        sources: &BTreeMap<AssetId, PreparedAudioSource>,
        expected_generation: u64,
        sine_table: Arc<SineTable>,
        previous: Option<&Self>,
    ) -> Result<Self, crate::Invalid> {
        if expected_generation == 0 {
            return Err(crate::Invalid("stream source generation must be positive"));
        }
        let instruments = hex_devices::native_instrument_registry()
            .map_err(|_| crate::Invalid("invalid built-in native instrument registry"))?;
        Self::prepare_with_resolver(
            project,
            sine_table,
            previous,
            &instruments,
            None,
            None,
            |asset, project_rate| {
                resolve_prepared(asset, project_rate, sources, expected_generation)
            },
        )
    }

    pub(crate) fn prepare_with_prepared_audio_sources_and_shared_contexts<'a>(
        project: &'a Project,
        sources: crate::compile::SourceBank<'a>,
        transforms: Option<&crate::audio_transform::AudioTransformPreparation>,
        sine_table: Arc<SineTable>,
        previous: Option<&Self>,
        instruments: &hex_lattice::NativeInstrumentRegistry<'_>,
        shared_contexts: Arc<crate::shared_analytic::SharedAnalyticContextTable>,
    ) -> Result<Self, crate::Invalid> {
        Self::prepare_with_resolver(
            project,
            sine_table,
            previous,
            instruments,
            Some(shared_contexts),
            transforms,
            |asset, rate| sources.resolve(asset, rate),
        )
    }

    pub(crate) fn prepare_with_source_bank_and_instruments<'a>(
        project: &'a Project,
        sources: crate::compile::SourceBank<'a>,
        options: SessionSourceBankOptions<'_, '_>,
    ) -> Result<Self, crate::Invalid> {
        Self::prepare_with_resolver_scoped(
            project,
            ScopedResolverOptions {
                transforms: Some(options.transforms),
                sine_table: options.sine_table,
                previous: options.previous,
                instrument_registry: options.instruments,
                shared_contexts: Some(options.shared_contexts),
                preprepared_source_instruments: Some(options.source_instruments),
                project_already_validated: true,
                samplers: options.samplers,
                native_input: options.native_input,
                external_inputs: options.external_inputs,
            },
            |asset, rate| sources.resolve(asset, rate),
        )
    }

    fn prepare_with_resolver<'a>(
        project: &'a Project,
        sine_table: Arc<SineTable>,
        previous: Option<&Self>,
        instrument_registry: &hex_lattice::NativeInstrumentRegistry<'_>,
        shared_contexts: Option<Arc<crate::shared_analytic::SharedAnalyticContextTable>>,
        transforms: Option<&crate::audio_transform::AudioTransformPreparation>,
        resolve_source: impl FnMut(
            &'a hex_project::Asset,
            u32,
        ) -> Result<PreparedAudioSourceRef<'a>, crate::Invalid>,
    ) -> Result<Self, crate::Invalid> {
        Self::prepare_with_resolver_scoped(
            project,
            ScopedResolverOptions {
                transforms,
                sine_table,
                previous,
                instrument_registry,
                shared_contexts,
                preprepared_source_instruments: None,
                project_already_validated: false,
                samplers: None,
                native_input: None,
                external_inputs: &[],
            },
            resolve_source,
        )
    }

    fn prepare_with_resolver_scoped<'a>(
        project: &'a Project,
        options: ScopedResolverOptions<'_, '_>,
        resolve_source: impl FnMut(
            &'a hex_project::Asset,
            u32,
        ) -> Result<PreparedAudioSourceRef<'a>, crate::Invalid>,
    ) -> Result<Self, crate::Invalid> {
        let ScopedResolverOptions {
            transforms,
            sine_table,
            previous,
            instrument_registry,
            shared_contexts,
            preprepared_source_instruments,
            project_already_validated,
            samplers,
            native_input,
            external_inputs,
        } = options;
        if !project_already_validated {
            crate::device_automation::validate_project(project)?;
            crate::gain_envelope::validate_project(project)?;
            crate::compile::validate_source_midi_roots(project)?;
        }
        let daw_external_targets =
            crate::daw_modulation::PreparedDawModulation::peer_external_targets(project)?;
        let merged_external_buf: Vec<crate::device_automation::NativeParameterInputTarget>;
        let external_inputs = if !daw_external_targets.is_empty() {
            let mut merged = Vec::with_capacity(external_inputs.len() + daw_external_targets.len());
            merged.extend_from_slice(external_inputs);
            for target in daw_external_targets {
                if !merged.iter().any(|existing| {
                    existing.device() == target.device() && existing.target() == target.target()
                }) {
                    merged.push(target);
                }
            }
            merged_external_buf = merged;
            merged_external_buf.as_slice()
        } else {
            external_inputs
        };
        let routed_plan = RoutedMidiPlan::prepare(project)?;
        if !project_already_validated {
            crate::return_feed_plan::ReturnFeedPlan::validate_admission(project)?;
        }
        let mut local_preprepared = None;
        let shared_contexts = match shared_contexts {
            Some(contexts) => contexts,
            None => {
                let (contexts, prepared) =
                    crate::shared_analytic::SharedAnalyticContextTable::prepare_scoped_with_instruments(
                        project,
                        instrument_registry,
                        previous.map(|old| old.shared_contexts.as_ref()),
                        samplers,
                    )?;
                local_preprepared = Some(prepared);
                contexts
            }
        };
        let timing = PreparedTempoMap::prepare(project.tempo_map().clone(), project.sample_rate())
            .map_err(|_| crate::Invalid("could not prepare Session tempo map"))?;
        let periodic_result = project
            .loop_region()
            .filter(|loop_region| loop_region.enabled())
            .map(|loop_region| PreparedPeriodicSessionTempo::prepare(&timing, loop_region));
        let periodic_tempo_error = periodic_result.and_then(Result::err);
        let periodic_tempo = periodic_result.and_then(Result::ok);
        let source_timing = periodic_tempo
            .map_or(SessionTimingView::Canonical(&timing), |periodic| {
                SessionTimingView::Periodic(periodic.view(&timing))
            });
        let source_admission_max_micro_bpm = source_timing.max_micro_bpm();
        let mut instrument_configs: Vec<PreparedTrackInstrumentConfig> = Vec::new();
        instrument_configs
            .try_reserve_exact(project.tracks().len())
            .map_err(|_| crate::Invalid("could not reserve Session instrument configuration"))?;
        let mut source_instruments = match preprepared_source_instruments {
            Some(prepared) => prepared,
            None => crate::compile::prepare_source_instruments_with_cache(
                project,
                instrument_registry,
                &shared_contexts,
                samplers,
                local_preprepared.as_mut(),
            )?,
        };
        let midi_processor_registry = hex_devices::native_midi_processor_registry()
            .map_err(|_| crate::Invalid("invalid built-in native midi processor registry"))?;
        let mut instrument_track_indices = BTreeMap::new();
        let mut instrument_automation_storage_bytes = 0;
        let mut armed_instrument_index = None;
        for (index, track) in project.tracks().iter().enumerate() {
            let mut prepared_midi_processors = Vec::new();
            if !track.midi_processors().is_empty() {
                prepared_midi_processors
                    .try_reserve_exact(track.midi_processors().len())
                    .map_err(|_| crate::Invalid("could not reserve track midi processors"))?;
                for midi_device in track.midi_processors() {
                    let identity = std::num::NonZeroU64::new(midi_device.id().value())
                        .ok_or(crate::Invalid("midi processor identity must be nonzero"))?;
                    let factory = midi_processor_registry
                        .prepare_midi_processor(midi_device.state(), project.sample_rate())
                        .map_err(|_| {
                            crate::Invalid("track midi processor state is unsupported or malformed")
                        })?;
                    let bypass_automation = if track.processing_bypassed()
                        || !track.automation_mode().reads_automation()
                    {
                        None
                    } else {
                        crate::device_automation::prepare_midi_processor(
                            midi_device,
                            &midi_processor_registry,
                            native_input,
                            external_inputs,
                        )?
                    };
                    let automation_ids = bypass_automation.as_ref().map_or(
                        &[][..],
                        hex_lattice::PreparedParameterAutomation::parameter_ids,
                    );
                    let modulation = if midi_device.modulation().is_empty() {
                        None
                    } else {
                        let definition = midi_processor_registry
                            .definition(midi_device.state().type_id())
                            .ok_or(crate::Invalid("midi processor definition is missing"))?;
                        crate::device_modulation::EffectModulation::plan_midi_processor(
                            midi_device,
                            project,
                            automation_ids,
                        )?
                        .map(|plan| {
                            plan.prepare_midi_processor(
                                midi_device.state(),
                                definition,
                                factory.as_ref(),
                            )
                        })
                        .transpose()?
                    };
                    prepared_midi_processors.push(PreparedTrackMidiProcessor {
                        identity,
                        bypassed: midi_device.bypassed() || track.processing_bypassed(),
                        bypass_automation,
                        modulation,
                        factory,
                    });
                }
            }
            let mut prepared_source_midi_processors = Vec::new();
            if track.receives_source_audio()
                && let Some(source_id) = track.source_id()
                && let Some(source) = project.native_source(source_id)
                && source.receiver() == Some(track.id())
                && !source.pre_instrument_devices().is_empty()
            {
                if !source.has_valid_midi_prefix() {
                    return Err(crate::Invalid(
                        "source effects before the instrument are not supported",
                    ));
                }
                prepared_source_midi_processors
                    .try_reserve_exact(source.pre_instrument_devices().len())
                    .map_err(|_| crate::Invalid("could not reserve source midi processors"))?;
                for prefix_device in source.pre_instrument_devices() {
                    let identity = std::num::NonZeroU64::new(prefix_device.id().value()).ok_or(
                        crate::Invalid("source midi processor identity must be nonzero"),
                    )?;
                    let factory = midi_processor_registry
                        .prepare_midi_processor(prefix_device.state(), project.sample_rate())
                        .map_err(|_| {
                            crate::Invalid(
                                "source prefix midi processor state is unsupported or malformed",
                            )
                        })?;
                    let bypass_automation = if track.processing_bypassed()
                        || !track.automation_mode().reads_automation()
                    {
                        None
                    } else {
                        crate::device_automation::prepare_midi_processor(
                            prefix_device,
                            &midi_processor_registry,
                            native_input,
                            external_inputs,
                        )?
                    };
                    let automation_ids = bypass_automation.as_ref().map_or(
                        &[][..],
                        hex_lattice::PreparedParameterAutomation::parameter_ids,
                    );
                    let modulation = if prefix_device.modulation().is_empty() {
                        None
                    } else {
                        let definition = midi_processor_registry
                            .definition(prefix_device.state().type_id())
                            .ok_or(crate::Invalid(
                                "source midi processor definition is missing",
                            ))?;
                        crate::device_modulation::EffectModulation::plan_midi_processor(
                            prefix_device,
                            project,
                            automation_ids,
                        )?
                        .map(|plan| {
                            plan.prepare_midi_processor(
                                prefix_device.state(),
                                definition,
                                factory.as_ref(),
                            )
                        })
                        .transpose()?
                    };
                    prepared_source_midi_processors.push(PreparedTrackMidiProcessor {
                        identity,
                        bypassed: prefix_device.bypassed() || track.processing_bypassed(),
                        bypass_automation,
                        modulation,
                        factory,
                    });
                }
            }
            let slot = track.instrument();
            let source_config = slot.and_then(|device| source_instruments.get_mut(&device.id()));
            let has_receiver = track
                .source_id()
                .and_then(|id| project.native_source(id))
                .and_then(hex_project::NativeSource::receiver)
                .is_some();
            let config = source_config
                .as_ref()
                .filter(|_| has_receiver)
                .map(|prepared| Arc::clone(&prepared.config));
            let foreign_events = slot.is_some_and(|device| {
                (!device.bypassed() || device.has_reading_host_bypass_automation())
                    && crate::compile::is_vst3_instrument(device)
            });
            let mutable_limits = source_config
                .as_ref()
                .and_then(|prepared| prepared.mutable_limits)
                .or_else(|| {
                    foreign_events
                        .then_some(crate::mutable_instrument::authored_gate::FOREIGN_GATE_LIMITS)
                });
            let mut mutable_runtime = source_config.and_then(|prepared| {
                track
                    .receives_source_audio()
                    .then(|| prepared.mutable_runtime.take())
                    .flatten()
            });
            if let (Some(device), Some(factory)) = (slot, mutable_runtime.as_deref_mut()) {
                for target in native_input.iter().chain(external_inputs.iter()) {
                    if target.device() == device.id()
                        && target.device_class() == crate::NativeDeviceClass::Instrument
                        && let Some(parameter) = target.target().provider_parameter()
                    {
                        factory.configure_modulation_target(parameter);
                    }
                }
            }
            let automation = if track.automation_mode().reads_automation() {
                instrument_automation::prepare_for_receiver(
                    project,
                    track,
                    mutable_runtime.as_deref(),
                    instrument_registry,
                    native_input,
                    external_inputs,
                    &mut instrument_automation_storage_bytes,
                )?
            } else {
                None
            };
            if let Some(target) = native_input
                && let Some(program) = automation.as_ref()
                && program.device == target.device()
                && program.values.input_target() == Some(target.target())
                && matches!(
                    target.identity().owner(),
                    hex_lattice::ProcessorChainOwner::Source(owner)
                        if track.source_id().is_some_and(|source| source.value() == owner)
                )
            {
                armed_instrument_index = Some(index);
            }
            let resource_factory_inline_bound = if samplers
                .is_some_and(|sources| sources.device_scope().is_some())
                && slot.is_some_and(|device| !device.state().asset_references().is_empty())
            {
                mutable_runtime
                    .as_deref()
                    .map(|factory| {
                        let bound = slot
                            .and_then(|device| {
                                instrument_registry.definition(device.state().type_id())
                            })
                            .and_then(|definition| definition.resource_factory_inline_bound())
                            .ok_or(crate::Invalid("resource factory storage is unknown"))?;
                        crate::native_device_resources::resource_factory_storage_bytes(
                            factory, bound,
                        )
                        .map_err(|_| {
                            crate::Invalid("resource factory storage declaration differs")
                        })?;
                        Ok::<_, crate::Invalid>(bound)
                    })
                    .transpose()?
            } else {
                None
            };
            let retarget_preparation = match mutable_runtime.as_deref() {
                Some(candidate) => candidate
                    .prepare_history_retarget_target()
                    .map_err(|_| crate::Invalid("could not prepare mutable instrument retarget"))?,
                None => InstrumentHistoryRetargetPreparation::Unchanged,
            };
            let (history_retarget_target, history_retarget_requires_quiescence) =
                match retarget_preparation {
                    InstrumentHistoryRetargetPreparation::Unchanged => (None, false),
                    InstrumentHistoryRetargetPreparation::Prepared(proof) => (Some(proof), false),
                    InstrumentHistoryRetargetPreparation::RequiresQuiescence => (None, true),
                };
            instrument_configs.push(PreparedTrackInstrumentConfig {
                automation,
                track: track.id(),
                config,
                mutable_limits,
                foreign_events,
                device_id: slot.map(|device| device.id()),
                tuning_identity: shared_contexts.tuning_identity(),
                state: slot.map(|device| device.state().clone().without_host_gains()),
                bypassed: slot.is_some_and(|device| {
                    device.bypassed() && !device.has_reading_host_bypass_automation()
                }),
                note_bank: None,
                midi_processors: if mutable_runtime.is_some() {
                    prepared_midi_processors
                } else {
                    Vec::new()
                },
                source_midi_processors: if mutable_runtime.is_some() {
                    prepared_source_midi_processors
                } else {
                    Vec::new()
                },
                mutable_runtime,
                resource_factory_inline_bound,
                history_retarget_target,
                history_retarget_requires_quiescence,
            });
            instrument_track_indices.insert(track.id(), instrument_configs.len() - 1);
        }
        let can_reuse = previous.is_some_and(|old| {
            Arc::ptr_eq(&old.sine_table, &sine_table)
                && old.timing.matches_canonical(project.tempo_map())
                && old.timing.sample_rate() == project.sample_rate()
                && old.source_admission_max_micro_bpm == source_admission_max_micro_bpm
        });
        let can_reuse_note_bank =
            previous.is_some_and(|old| old.timing.sample_rate() == project.sample_rate());

        let mut current_midi_counts = Vec::new();
        current_midi_counts
            .try_reserve_exact(instrument_configs.len())
            .map_err(|_| crate::Invalid("could not reserve Session MIDI track counts"))?;
        current_midi_counts.resize(instrument_configs.len(), 0_usize);
        let mut unchanged_sources = Vec::new();
        unchanged_sources
            .try_reserve_exact(instrument_configs.len())
            .map_err(|_| crate::Invalid("could not reserve Session source reuse flags"))?;
        unchanged_sources.resize(instrument_configs.len(), can_reuse);
        for cell in project.session_cells() {
            let SessionCellContent::Midi(clip) = cell.content() else {
                continue;
            };
            let track_index = instrument_track_indices
                .get(&cell.track())
                .copied()
                .ok_or(crate::Invalid("Session MIDI track is missing"))?;
            let count = current_midi_counts
                .get_mut(track_index)
                .ok_or(crate::Invalid("Session MIDI track index is invalid"))?;
            *count = count
                .checked_add(1)
                .ok_or(crate::Invalid("Session MIDI clip count overflow"))?;
            let config = instrument_configs
                .get(track_index)
                .ok_or(crate::Invalid("Session MIDI instrument is missing"))?;
            let enabled = config.clip_instrument_enabled(clip);
            let shared_context = config.device_id.and_then(|device| {
                shared_contexts
                    .index_for_device(device)
                    .and_then(|index| shared_contexts.owner(index).map(|owner| (index, owner)))
            });
            let source_unchanged = previous
                .and_then(|old| old.midi_clip(clip.id()))
                .is_some_and(|old| {
                    old.track == cell.track()
                        && old.source_identity == clip.source_identity()
                        && old.active == clip.active()
                        && old.playback_offset == clip.playback_offset()
                        && old.instrument_id == config.device_id
                        && old.instrument_state == config.state
                        && old.tuning_identity == config.tuning_identity
                        && old.instrument_enabled == enabled
                        && old.instrument.note_bank().context_matches(shared_context)
                });
            if !source_unchanged {
                *unchanged_sources
                    .get_mut(track_index)
                    .ok_or(crate::Invalid("Session source reuse index is invalid"))? = false;
            }
        }
        let mut previous_midi_counts = Vec::new();
        previous_midi_counts
            .try_reserve_exact(instrument_configs.len())
            .map_err(|_| crate::Invalid("could not reserve previous Session MIDI counts"))?;
        previous_midi_counts.resize(instrument_configs.len(), 0_usize);
        if let Some(previous) = previous {
            for clip in &previous.midi_clips {
                if let Some(index) = instrument_track_indices.get(&clip.track).copied() {
                    let count = previous_midi_counts
                        .get_mut(index)
                        .ok_or(crate::Invalid("previous Session MIDI index is invalid"))?;
                    *count = count
                        .checked_add(1)
                        .ok_or(crate::Invalid("previous Session MIDI count overflow"))?;
                }
            }
        }
        for index in 0..instrument_configs.len() {
            if current_midi_counts.get(index) != previous_midi_counts.get(index) {
                *unchanged_sources
                    .get_mut(index)
                    .ok_or(crate::Invalid("Session source reuse index is invalid"))? = false;
            }
        }

        // Routed banks include source notes beyond the destination's own cells.
        // Rebuild their key set when routing is present or has just been removed.
        for (index, config) in instrument_configs.iter().enumerate() {
            if routed_plan
                .destinations
                .iter()
                .any(|&(track, _)| track == config.track)
                || previous.is_some_and(|old| {
                    old.midi_source_roots
                        .iter()
                        .any(|&(track, _)| track == config.track)
                })
            {
                *unchanged_sources
                    .get_mut(index)
                    .ok_or(crate::Invalid("Session source reuse index is invalid"))? = false;
            }
        }

        let mut note_keys_by_track = Vec::new();
        note_keys_by_track
            .try_reserve_exact(instrument_configs.len())
            .map_err(|_| crate::Invalid("could not reserve Session note bank index"))?;
        note_keys_by_track.resize_with(instrument_configs.len(), || {
            crate::midi_note_bank::PreparedMidiNoteBank::empty_keys()
        });
        let mut session_note_key_count = 0_usize;
        for cell in project.session_cells() {
            let SessionCellContent::Midi(clip) = cell.content() else {
                continue;
            };
            if !clip.active() {
                continue;
            }
            let track_index = instrument_track_indices
                .get(&cell.track())
                .copied()
                .ok_or(crate::Invalid("Session MIDI track is missing"))?;
            let playback = clip
                .source()
                .playback_notes()
                .map_err(|e| crate::Invalid(e.0))?;
            session_note_key_count = session_note_key_count
                .checked_add(playback.len())
                .ok_or(crate::Invalid("Session MIDI note bank key count overflow"))?;
            if session_note_key_count > hex_project::midi_note_capacity() {
                return Err(crate::Invalid("Session MIDI note bank key limit reached"));
            }
            if unchanged_sources
                .get(track_index)
                .copied()
                .ok_or(crate::Invalid("Session source reuse index is invalid"))?
            {
                continue;
            }
            let keys = note_keys_by_track
                .get_mut(track_index)
                .ok_or(crate::Invalid("Session MIDI track index is invalid"))?;
            for note in playback.iter() {
                if !crate::midi_template::session_source_note_has_occurrence(
                    clip.source(),
                    clip.content_view().map_or_else(
                        || clip.playback_offset(),
                        |window| hex_project::BeatTime::from_raw(window.start),
                    ),
                    note,
                ) {
                    continue;
                }
                crate::midi_note_bank::PreparedMidiNoteBank::add_key(
                    keys,
                    note.pitch(),
                    note.velocity(),
                )?;
            }
        }
        for (destination, _, clip) in routed_plan.sources(project) {
            if !clip.active() {
                continue;
            }
            let kind = project
                .track(destination)
                .ok_or(crate::Invalid("routed Session MIDI track is missing"))?
                .kind();
            let index = instrument_track_indices
                .get(&destination)
                .copied()
                .ok_or(crate::Invalid("routed Session MIDI track is missing"))?;
            let keys = note_keys_by_track
                .get_mut(index)
                .ok_or(crate::Invalid("routed Session MIDI track index is invalid"))?;
            for note in clip
                .source()
                .playback_notes()
                .map_err(|e| crate::Invalid(e.0))?
                .iter()
            {
                let Some(pitch) = kind.routed_pitch(note.pitch()) else {
                    continue;
                };
                session_note_key_count = session_note_key_count
                    .checked_add(1)
                    .filter(|&n| n <= hex_project::midi_note_capacity())
                    .ok_or(crate::Invalid("routed Session MIDI note key limit reached"))?;
                if crate::midi_template::session_source_note_has_occurrence(
                    clip.source(),
                    clip.content_view().map_or_else(
                        || clip.playback_offset(),
                        |window| hex_project::BeatTime::from_raw(window.start),
                    ),
                    note,
                ) {
                    crate::midi_note_bank::PreparedMidiNoteBank::add_key(
                        keys,
                        pitch,
                        note.velocity(),
                    )?;
                }
            }
        }
        for (index, (config, mut keys)) in instrument_configs
            .iter_mut()
            .zip(note_keys_by_track)
            .enumerate()
        {
            let enabled = config.instrument_enabled();
            if unchanged_sources
                .get(index)
                .copied()
                .ok_or(crate::Invalid("Session source reuse index is invalid"))?
            {
                let previous_bank = can_reuse_note_bank
                    .then_some(previous)
                    .flatten()
                    .and_then(|old| {
                        old.midi_clips
                            .iter()
                            .chain(&old.routed_midi_clips)
                            .find(|clip| {
                                clip.track == config.track
                                    && clip.instrument_id == config.device_id
                                    && clip.instrument_state == config.state
                                    && clip.tuning_identity == config.tuning_identity
                                    && clip.instrument_enabled == enabled
                            })
                    })
                    .map(|clip| Arc::clone(clip.instrument.note_bank()));
                config.note_bank = Some(
                    previous_bank
                        .unwrap_or_else(crate::midi_note_bank::PreparedMidiNoteBank::empty),
                );
                continue;
            }
            if keys.is_empty() || config.mutable_limits.is_some() {
                config.note_bank = Some(crate::midi_note_bank::PreparedMidiNoteBank::empty());
                continue;
            }
            let previous_bank = can_reuse_note_bank
                .then(|| {
                    previous.and_then(|old| {
                        old.midi_clips
                            .iter()
                            .chain(&old.routed_midi_clips)
                            .find(|clip| {
                                clip.track == config.track
                                    && clip.instrument_id == config.device_id
                                    && clip.instrument_state == config.state
                                    && clip.tuning_identity == config.tuning_identity
                                    && clip.instrument_enabled == enabled
                            })
                            .map(|clip| Arc::clone(clip.instrument.note_bank()))
                    })
                })
                .flatten();
            let bank = if enabled {
                let shared_context = config.device_id.and_then(|device| {
                    shared_contexts
                        .index_for_device(device)
                        .and_then(|index| shared_contexts.owner(index).map(|owner| (index, owner)))
                });
                crate::midi_note_bank::PreparedMidiNoteBank::prepare(
                    &mut keys,
                    config.config.as_deref().ok_or(crate::Invalid(
                        "Session instrument configuration is missing",
                    ))?,
                    previous_bank.as_ref(),
                    shared_context,
                )?
            } else {
                crate::midi_note_bank::prepare_silent(&mut keys, previous_bank.as_ref())?
            };
            config.note_bank = Some(bank);
        }
        let mut midi_bank_bytes = 0_usize;
        for config in &instrument_configs {
            if let Some(bank) = &config.note_bank {
                midi_bank_bytes = midi_bank_bytes
                    .checked_add(bank.storage_bytes()?)
                    .ok_or(crate::Invalid("Session MIDI note bank byte count overflow"))?;
            }
        }
        crate::midi_note_bank::PreparedMidiNoteBank::validate_project_budget(
            midi_bank_bytes,
            0,
            crate::midi_note_bank::session_note_bank_references(),
        )?;
        let midi_bank_references = 0_usize;

        Self::finalize_prepared(
            finalize::FinalizeSessionInputs {
                transforms,
                project,
                previous,
                can_reuse,
                sine_table,
                timing,
                periodic_tempo,
                periodic_tempo_error,
                source_admission_max_micro_bpm,
                routed_plan,
                shared_contexts,
                instrument_configs,
                instrument_track_indices,
                instrument_automation_storage_bytes,
                armed_instrument_index,
                midi_bank_bytes,
                midi_bank_references,
            },
            resolve_source,
        )
    }
}

mod finalize;
pub(super) use finalize::{arrangement_midi_envelope, clone_string, template_error, work_for};
