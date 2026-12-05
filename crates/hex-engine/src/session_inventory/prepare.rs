//! Control-side preparation of canonical Session inventory snapshots.

use super::*;

pub(crate) struct SessionSourceBankOptions<'a, 'i> {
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
            |asset, project_rate| {
                resolve_prepared(asset, project_rate, sources, expected_generation)
            },
        )
    }

    pub(crate) fn prepare_with_prepared_audio_sources_and_shared_contexts(
        project: &Project,
        sources: &BTreeMap<AssetId, PreparedAudioSource>,
        expected_generation: u64,
        sine_table: Arc<SineTable>,
        previous: Option<&Self>,
        instruments: &hex_lattice::NativeInstrumentRegistry<'_>,
        shared_contexts: Arc<crate::shared_analytic::SharedAnalyticContextTable>,
    ) -> Result<Self, crate::Invalid> {
        if expected_generation == 0 {
            return Err(crate::Invalid("stream source generation must be positive"));
        }
        Self::prepare_with_resolver(
            project,
            sine_table,
            previous,
            instruments,
            Some(shared_contexts),
            |asset, project_rate| {
                resolve_prepared(asset, project_rate, sources, expected_generation)
            },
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
        resolve_source: impl FnMut(
            &'a hex_project::Asset,
            u32,
        ) -> Result<PreparedAudioSourceRef<'a>, crate::Invalid>,
    ) -> Result<Self, crate::Invalid> {
        Self::prepare_with_resolver_scoped(
            project,
            ScopedResolverOptions {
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
        mut resolve_source: impl FnMut(
            &'a hex_project::Asset,
            u32,
        ) -> Result<PreparedAudioSourceRef<'a>, crate::Invalid>,
    ) -> Result<Self, crate::Invalid> {
        let ScopedResolverOptions {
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
            let prepared_midi_processor = if let Some(midi_device) = track.midi_processor() {
                let identity = std::num::NonZeroU64::new(midi_device.id().value())
                    .ok_or(crate::Invalid("midi processor identity must be nonzero"))?;
                let factory = midi_processor_registry
                    .prepare_midi_processor(midi_device.state(), project.sample_rate())
                    .map_err(|_| {
                        crate::Invalid("track midi processor state is unsupported or malformed")
                    })?;
                let bypass_automation =
                    crate::device_automation::prepare_host_bypass_only(midi_device)?;
                Some(PreparedTrackMidiProcessor {
                    identity,
                    bypassed: midi_device.bypassed(),
                    bypass_automation,
                    factory,
                })
            } else {
                None
            };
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
            let mutable_runtime = source_config.and_then(|prepared| {
                track
                    .receives_source_audio()
                    .then(|| prepared.mutable_runtime.take())
                    .flatten()
            });
            let automation = instrument_automation::prepare_for_receiver(
                project,
                track,
                mutable_runtime.as_deref(),
                instrument_registry,
                native_input,
                external_inputs,
                &mut instrument_automation_storage_bytes,
            )?;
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
                        crate::native_device_resources::inline_resource_factory_bytes(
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
                midi_processor: if mutable_runtime.is_some() {
                    prepared_midi_processor
                } else {
                    None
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
            session_note_key_count = session_note_key_count
                .checked_add(clip.source().notes().len())
                .ok_or(crate::Invalid("Session MIDI note bank key count overflow"))?;
            if session_note_key_count > hex_project::MAX_NOTES {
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
            for note in clip.source().notes() {
                if !crate::midi_template::session_source_note_has_occurrence(
                    clip.source(),
                    clip.playback_offset(),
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
            let index = instrument_track_indices
                .get(&destination)
                .copied()
                .ok_or(crate::Invalid("routed Session MIDI track is missing"))?;
            session_note_key_count = session_note_key_count
                .checked_add(clip.source().notes().len())
                .ok_or(crate::Invalid(
                    "routed Session MIDI note key count overflow",
                ))?;
            if session_note_key_count > hex_project::MAX_NOTES {
                return Err(crate::Invalid("routed Session MIDI note key limit reached"));
            }
            let keys = note_keys_by_track
                .get_mut(index)
                .ok_or(crate::Invalid("routed Session MIDI track index is invalid"))?;
            for note in clip.source().notes() {
                if crate::midi_template::session_source_note_has_occurrence(
                    clip.source(),
                    clip.playback_offset(),
                    note,
                ) {
                    crate::midi_note_bank::PreparedMidiNoteBank::add_key(
                        keys,
                        note.pitch(),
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
            crate::midi_note_bank::MAX_SESSION_NOTE_BANK_REFERENCES,
        )?;
        let mut midi_bank_references = 0_usize;

        let mut scenes = Vec::new();
        scenes
            .try_reserve_exact(project.scenes().len())
            .map_err(|_| crate::Invalid("could not reserve Session scene inventory"))?;
        for scene in project.scenes() {
            scenes.push(PreparedSessionScene {
                id: scene.id(),
                name: clone_string(scene.name())?,
                follow_action: scene.follow_action(),
            });
        }

        let mut tracks = Vec::new();
        tracks
            .try_reserve_exact(project.tracks().len())
            .map_err(|_| crate::Invalid("could not reserve Session track inventory"))?;
        for track in project.tracks() {
            tracks.push(PreparedSessionTrack {
                id: track.id(),
                name: clone_string(track.name())?,
                gain: track.gain(),
                balance: track.balance(),
                muted: track.muted(),
                soloed: track.soloed(),
                work: SessionWorkEnvelope::default(),
            });
        }

        let midi_count = project
            .session_cells()
            .iter()
            .filter(|cell| matches!(cell.content(), SessionCellContent::Midi(_)))
            .count();
        let audio_count = project
            .session_cells()
            .iter()
            .filter(|cell| matches!(cell.content(), SessionCellContent::Audio(_)))
            .count();
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(project.session_cells().len())
            .map_err(|_| crate::Invalid("could not reserve Session cell inventory"))?;
        let mut midi_clips = Vec::new();
        midi_clips
            .try_reserve_exact(midi_count)
            .map_err(|_| crate::Invalid("could not reserve Session MIDI inventory"))?;
        let mut audio_clips = Vec::new();
        audio_clips
            .try_reserve_exact(audio_count)
            .map_err(|_| crate::Invalid("could not reserve Session audio inventory"))?;

        let mut contains_streamed_sources = false;
        for cell in project.session_cells() {
            let content = match cell.content() {
                SessionCellContent::Stop => PreparedSessionCellContent::Stop,
                SessionCellContent::Midi(clip) => {
                    let index = instrument_track_indices
                        .get(&cell.track())
                        .copied()
                        .ok_or(crate::Invalid("Session cell track is missing"))?;
                    let config = instrument_configs
                        .get(index)
                        .ok_or(crate::Invalid("Session cell track index is invalid"))?;
                    let cached = can_reuse
                        .then(|| previous.and_then(|old| old.midi_clip(clip.id())))
                        .flatten();
                    let prepared = prepare_clip(
                        cell.track(),
                        cell,
                        clip,
                        config,
                        &source_timing,
                        &shared_contexts,
                        cached,
                    )?;
                    account_template(&prepared, &mut midi_bank_bytes, &mut midi_bank_references)?;
                    let track = tracks
                        .get_mut(index)
                        .ok_or(crate::Invalid("Session cell track index is invalid"))?;
                    track.work = track.work.component_max(prepared.work);
                    midi_clips.push(prepared);
                    PreparedSessionCellContent::Midi(clip.id())
                }
                SessionCellContent::Audio(clip) => {
                    let metadata = project
                        .asset(clip.asset())
                        .ok_or(crate::Invalid("Session audio asset is missing"))?;
                    let resolved = resolve_source(metadata, project.sample_rate())?;
                    let (source, playback_frames, is_streamed) = match resolved {
                        PreparedAudioSourceRef::Resident(audio) => {
                            let playback_frames =
                                u64::try_from(audio.frames().len()).map_err(|_| {
                                    crate::Invalid(
                                        "Session audio frame count exceeds project range",
                                    )
                                })?;
                            (
                                PreparedAudioSource::Resident(audio.clone()),
                                playback_frames,
                                false,
                            )
                        }
                        PreparedAudioSourceRef::Streamed(source)
                        | PreparedAudioSourceRef::StreamedWithPitch(source, _) => (
                            PreparedAudioSource::Streamed(Arc::clone(source)),
                            source.playback_frames(),
                            true,
                        ),
                    };
                    if clip.source_start() >= clip.source_end()
                        || clip.source_end() > playback_frames
                    {
                        return Err(crate::Invalid(
                            "Session audio source interval exceeds prepared media",
                        ));
                    }
                    let cached = can_reuse
                        .then(|| previous.and_then(|old| old.audio_clip(clip.id())))
                        .flatten()
                        .filter(|old| {
                            old.source_matches_facts(
                                clip.active(),
                                cell.track(),
                                clip.asset(),
                                clip.source_start()..clip.source_end(),
                                clip.loop_range(),
                                &source,
                            )
                        });
                    let retained_source =
                        cached.map_or_else(|| source.clone(), |old| old.source.clone());
                    let prepared = PreparedSessionAudioClip {
                        active: clip.active(),
                        id: clip.id(),
                        track: cell.track(),
                        scene: cell.scene(),
                        name: clone_string(clip.name())?,
                        asset: clip.asset(),
                        source_start: clip.source_start(),
                        source_end: clip.source_end(),
                        loop_range: clip.loop_range(),
                        gain: clip.gain().linear(),
                        source: retained_source,
                    };
                    contains_streamed_sources |= is_streamed;
                    audio_clips.push(prepared);
                    PreparedSessionCellContent::Audio(clip.id())
                }
            };
            cells.push(PreparedSessionCell {
                track: cell.track(),
                scene: cell.scene(),
                content,
            });
        }
        let mut routed_midi_clips = Vec::new();
        routed_midi_clips
            .try_reserve_exact(routed_plan.template_count)
            .map_err(|_| crate::Invalid("could not reserve routed Session MIDI templates"))?;
        // Selected external MIDI replaces local MIDI, so local hidden clips do
        // not inflate the destination's active work envelope.
        for &(destination, _) in &routed_plan.destinations {
            let index = instrument_track_indices
                .get(&destination)
                .copied()
                .ok_or(crate::Invalid("routed Session MIDI track is missing"))?;
            tracks
                .get_mut(index)
                .ok_or(crate::Invalid("routed Session MIDI track index is invalid"))?
                .work = SessionWorkEnvelope::default();
        }
        for (destination, cell, clip) in routed_plan.sources(project) {
            let index = instrument_track_indices
                .get(&destination)
                .copied()
                .ok_or(crate::Invalid("routed Session MIDI track is missing"))?;
            let config = instrument_configs
                .get(index)
                .ok_or(crate::Invalid("routed Session MIDI instrument is missing"))?;
            let cached = can_reuse
                .then(|| previous.and_then(|old| old.midi_clip_for_track(clip.id(), destination)))
                .flatten();
            let prepared = prepare_clip(
                destination,
                cell,
                clip,
                config,
                &source_timing,
                &shared_contexts,
                cached,
            )?;
            account_template(&prepared, &mut midi_bank_bytes, &mut midi_bank_references)?;
            let track = tracks
                .get_mut(index)
                .ok_or(crate::Invalid("routed Session MIDI track index is invalid"))?;
            track.work = track.work.component_max(prepared.work);
            routed_midi_clips.push(prepared);
        }
        routed_midi_clips.sort_unstable_by_key(|clip| (clip.id, clip.track));
        let mut scene_cell_indices = Vec::new();
        scene_cell_indices
            .try_reserve_exact(cells.len())
            .map_err(|_| crate::Invalid("could not reserve Session scene cell index"))?;
        scene_cell_indices.extend(0..cells.len());
        scene_cell_indices
            .sort_unstable_by_key(|&index| cells.get(index).map(|cell| (cell.scene, index)));

        let mut scene_cell_ranges = Vec::new();
        scene_cell_ranges
            .try_reserve_exact(scenes.len())
            .map_err(|_| crate::Invalid("could not reserve Session scene cell ranges"))?;
        scene_cell_ranges.extend(scenes.iter().map(|scene| PreparedSessionSceneCellRange {
            id: scene.id,
            start: 0,
            end: 0,
        }));
        scene_cell_ranges.sort_unstable_by_key(|range| range.id);
        let mut range_start = 0;
        for range in &mut scene_cell_ranges {
            range.start = range_start;
            while scene_cell_indices
                .get(range_start)
                .and_then(|index| cells.get(*index))
                .is_some_and(|cell| cell.scene == range.id)
            {
                range_start += 1;
            }
            range.end = range_start;
        }
        midi_clips.sort_unstable_by_key(|clip| clip.id);
        audio_clips.sort_unstable_by_key(|clip| clip.id);
        let mut work = SessionWorkEnvelope::default();
        for track in &tracks {
            work = work.checked_sum(track.work)?;
        }
        // Any one Console cell may run on each contributor. Sum their maxima
        // per source before admitting one shared mutable/analytic voice owner.
        for source in project
            .native_sources()
            .iter()
            .filter(|source| source.receiver().is_some())
        {
            if !requires_shared_source_admission(
                source.receiver(),
                project
                    .source_contributors(source.id())
                    .map(|track| track.id()),
            ) {
                continue;
            }
            let mut source_work = SessionWorkEnvelope::default();
            let mut source_events = 0usize;
            let mut limits = None;
            for contributor in project.source_contributors(source.id()) {
                let index = *instrument_track_indices
                    .get(&contributor.id())
                    .ok_or(crate::Invalid("shared session contributor is missing"))?;
                source_work = source_work.checked_sum(tracks[index].work)?;
                let selected = if routed_plan
                    .destinations
                    .iter()
                    .any(|&(track, _)| track == contributor.id())
                {
                    &routed_midi_clips
                } else {
                    &midi_clips
                };
                let events = selected
                    .iter()
                    .filter(|clip| clip.track == contributor.id() && clip.instrument_enabled)
                    .map(|clip| clip.source.max_query_edges())
                    .max()
                    .unwrap_or(0);
                source_events = source_events.checked_add(events).ok_or(crate::Invalid(
                    "shared session source event capacity overflow",
                ))?;
                limits = limits.or(instrument_configs[index].mutable_limits);
            }
            let max_voices = limits.map_or(
                crate::midi_compile::MAX_SIMULTANEOUS_VOICES_PER_TRACK,
                |limits| limits.max_active_occurrences,
            );
            if source_work.active_voices > max_voices
                || source_work.query_onsets > crate::midi_compile::MAX_ONSETS_PER_WINDOW
                || limits.is_some_and(|limits| source_events > limits.max_events_per_query)
            {
                return Err(crate::Invalid(
                    "shared session source exceeds its aggregate work capacity",
                ));
            }
        }
        let mutable_count = instrument_configs
            .iter()
            .filter(|config| config.mutable_runtime.is_some())
            .count();
        let mut mutable_instruments = Vec::new();
        mutable_instruments
            .try_reserve_exact(mutable_count)
            .map_err(|_| crate::Invalid("could not reserve mutable instrument factories"))?;
        let mut mutable_history_retarget_storage_bytes = 0usize;
        let mut instrument_automation_indices = [None; hex_project::MAX_TRACKS];
        for (index, config) in instrument_configs.iter_mut().enumerate() {
            if let Some(factory) = config.mutable_runtime.take() {
                let proof = config.history_retarget_target.take();
                if let Some(proof) = proof.as_deref() {
                    let declared = proof.declared_fixed_storage_bytes();
                    mutable_history_retarget_storage_bytes = mutable_history_retarget_storage_bytes
                        .checked_add(declared)
                        .filter(|bytes| {
                            declared > 0
                                && declared <= crate::mutable_instrument::MAX_INSTRUMENT_RETARGET_PROOF_BYTES
                                && *bytes
                                    <= hex_project::MAX_TRACKS
                                        * crate::mutable_instrument::MAX_INSTRUMENT_RETARGET_PROOF_BYTES
                        })
                        .ok_or(crate::Invalid(
                            "mutable instrument retarget proof exceeds its bounded storage",
                        ))?;
                }
                if config.automation.is_some() {
                    let slot =
                        instrument_automation_indices
                            .get_mut(index)
                            .ok_or(crate::Invalid(
                                "instrument program track index exceeds capacity",
                            ))?;
                    *slot = Some(u16::try_from(mutable_instruments.len()).map_err(|_| {
                        crate::Invalid("instrument program index exceeds capacity")
                    })?);
                }
                mutable_instruments.push(PreparedMutableTrackInstrument {
                    automation: config.automation.take(),
                    track: config.track,
                    factory,
                    midi_processor: config.midi_processor.take(),
                    resource_factory_inline_bound: config.resource_factory_inline_bound,
                    history_retarget_target: proof,
                    history_retarget_requires_quiescence: config
                        .history_retarget_requires_quiescence,
                });
            }
        }
        Ok(Self {
            meter_map: project.meter_map().clone(),
            timing,
            periodic_tempo,
            periodic_tempo_error,
            source_admission_max_micro_bpm,
            sine_table,
            scenes,
            cells,
            scene_cell_indices,
            scene_cell_ranges,
            tracks,
            midi_clips,
            routed_midi_clips,
            midi_source_roots: routed_plan.destinations,
            mutable_instruments,
            mutable_history_retarget_storage_bytes,
            instrument_automation_storage_bytes,
            instrument_automation_indices,
            armed_instrument_index,
            audio_clips,
            work,
            contains_streamed_sources,
            midi_note_bank_storage_bytes: midi_bank_bytes,
            midi_note_bank_reference_count: midi_bank_references,
            shared_contexts: crate::owned_shared::OwnedShared::untracked(shared_contexts),
        })
    }
}

/// Largest simultaneous sounding interval and half-open 256-frame edge windows
/// for one compiled contributor. Arrangement span ends already include release.
pub(super) fn arrangement_midi_envelope(
    track: &crate::Track,
) -> Result<(usize, usize, usize), crate::Invalid> {
    let Some(instrument) = &track.instrument else {
        return Ok((0, 0, 0));
    };
    let edge_count = instrument
        .spans
        .len()
        .checked_mul(2)
        .ok_or(crate::Invalid("shared arrangement edge count overflow"))?;
    let mut voices = Vec::new();
    let mut onsets = Vec::new();
    let mut events = Vec::new();
    voices
        .try_reserve_exact(edge_count)
        .map_err(|_| crate::Invalid("could not reserve shared arrangement voice envelope"))?;
    onsets
        .try_reserve_exact(instrument.spans.len())
        .map_err(|_| crate::Invalid("could not reserve shared arrangement onset envelope"))?;
    events
        .try_reserve_exact(edge_count)
        .map_err(|_| crate::Invalid("could not reserve shared arrangement event envelope"))?;
    for span in &instrument.spans {
        voices.push((span.start, true));
        voices.push((span.end, false));
        onsets.push(span.start);
        events.push(span.start);
        events.push(span.gate_end);
    }
    voices.sort_unstable();
    let mut active = 0usize;
    let mut max_active = 0usize;
    for (_, starts) in voices {
        if starts {
            active += 1;
            max_active = max_active.max(active);
        } else {
            active = active.checked_sub(1).ok_or(crate::Invalid(
                "shared arrangement voice interval is invalid",
            ))?;
        }
    }
    fn window_max(frames: &mut [u64]) -> Result<usize, crate::Invalid> {
        frames.sort_unstable();
        let mut max = 0;
        for (index, frame) in frames.iter().enumerate() {
            let end = frame
                .checked_add(crate::midi_compile::RENDER_QUERY_FRAMES)
                .ok_or(crate::Invalid("shared arrangement event window overflow"))?;
            max = max.max(frames.partition_point(|frame| *frame < end) - index);
        }
        Ok(max)
    }
    Ok((
        max_active,
        window_max(&mut onsets)?,
        window_max(&mut events)?,
    ))
}

pub(super) fn work_for(
    source: &PreparedMidiSourceTemplate,
    instrument: &PreparedMidiInstrumentTemplate,
) -> Result<SessionWorkEnvelope, crate::Invalid> {
    let active_voices = instrument.max_active_voices();
    let query_onsets = source.max_query_onsets();
    let span_hits = instrument.max_span_hits();
    if span_hits > MIDI_SPAN_BUFFER_CAPACITY {
        return Err(crate::Invalid(
            "Session MIDI source exceeds span buffer admission",
        ));
    }
    Ok(SessionWorkEnvelope {
        active_voices,
        query_onsets,
        span_hits,
        query_visit_ceiling: instrument.query_visit_ceiling(),
        period_window_ceiling: instrument.period_window_ceiling(),
    })
}

pub(super) fn clone_string(value: &str) -> Result<String, crate::Invalid> {
    let mut result = String::new();
    result
        .try_reserve_exact(value.len())
        .map_err(|_| crate::Invalid("could not reserve Session inventory name"))?;
    result.push_str(value);
    Ok(result)
}

pub(super) fn template_error(error: MidiTemplateError) -> crate::Invalid {
    match error {
        MidiTemplateError::InvalidSource(message) => crate::Invalid(message),
        MidiTemplateError::TooManyVoices => {
            crate::Invalid("Session MIDI source exceeds 64 simultaneous voices")
        }
        MidiTemplateError::TooManySpans => {
            crate::Invalid("Session MIDI source exceeds the admitted span count")
        }
        MidiTemplateError::Allocation => {
            crate::Invalid("could not reserve Session MIDI template storage")
        }
        MidiTemplateError::GateTooShortForAdmission => crate::Invalid(
            "session midi note gate is too short to guarantee one frame at the admitted tempo; lengthen the note or reduce tempo",
        ),
        MidiTemplateError::LoopPeriodTooShortForAdmission => crate::Invalid(
            "session midi loop is too short to guarantee one frame at the admitted tempo; lengthen the loop or reduce tempo",
        ),
        _ => crate::Invalid(error.diagnostic_message()),
    }
}
