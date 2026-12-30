use super::*;

impl PreparedRevision {
    pub fn prepare_with_instrument_registry(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        instruments: &hex_lattice::NativeInstrumentRegistry<'_>,
    ) -> Result<Self, Invalid> {
        let effects = hex_devices::native_registry()
            .map_err(|_| Invalid("invalid built-in native device registry"))?;
        Self::prepare_with_registries(
            project,
            media,
            sine_table,
            previous_session,
            &effects,
            instruments,
        )
    }

    pub(crate) fn prepare_with_registries(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        effects: &hex_lattice::NativeDeviceRegistry<'_>,
        instruments: &hex_lattice::NativeInstrumentRegistry<'_>,
    ) -> Result<Self, Invalid> {
        let transforms = crate::audio_transform::AudioTransformPreparation::default();
        Self::prepare_with_registries_and_transforms(
            project,
            media,
            sine_table,
            previous_session,
            effects,
            instruments,
            &transforms,
        )
    }

    /// Prepare the ordinary resident graph with a host's effect registry and
    /// the existing built-in instrument registry. Foreign factories declare
    /// immutable facts only; the audio host must separately retain and admit
    /// their actual source/worker/endpoint owners. This grants no publication
    /// authority and never reconstructs a native instance from state bytes.
    pub fn prepare_with_effect_registry(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        effects: &hex_lattice::NativeDeviceRegistry<'_>,
    ) -> Result<Self, Invalid> {
        let instruments = hex_devices::native_instrument_registry()
            .map_err(|_| Invalid("invalid built-in native instrument registry"))?;
        Self::prepare_with_registries(
            project,
            media,
            sine_table,
            previous_session,
            effects,
            &instruments,
        )
    }

    pub fn prepare_with_audio_transforms(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
    ) -> Result<Self, Invalid> {
        let effects = hex_devices::native_registry()
            .map_err(|_| Invalid("invalid built-in native device registry"))?;
        let instruments = hex_devices::native_instrument_registry()
            .map_err(|_| Invalid("invalid built-in native instrument registry"))?;
        Self::prepare_with_registries_and_transforms(
            project,
            media,
            sine_table,
            previous_session,
            &effects,
            &instruments,
            transforms,
        )
    }

    pub(crate) fn prepare_with_registries_and_transforms(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        effects: &hex_lattice::NativeDeviceRegistry<'_>,
        instruments: &hex_lattice::NativeInstrumentRegistry<'_>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
    ) -> Result<Self, Invalid> {
        Self::prepare_with_registries_and_sampler_sources(
            project,
            media,
            RegistrySamplerPrepareInputs {
                sine_table,
                previous_session,
                effects,
                instruments,
                transforms,
                samplers: None,
            },
        )
    }

    pub(crate) fn prepare_with_registries_and_sampler_sources(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        inputs: RegistrySamplerPrepareInputs<'_, '_, '_>,
    ) -> Result<Self, Invalid> {
        let RegistrySamplerPrepareInputs {
            sine_table,
            previous_session,
            effects,
            instruments,
            transforms,
            samplers,
        } = inputs;
        Self::prepare_with_source_bank(
            project,
            crate::compile::SourceBank::Resident(media),
            SourceBankPrepareInputs {
                sine_table,
                previous_session,
                effects,
                instruments,
                transforms,
                samplers,
                native_input: None,
                external_inputs: &[],
            },
        )
    }

    pub(in crate::prepared_revision) fn prepare_with_source_bank<'a>(
        project: &'a Project,
        sources: crate::compile::SourceBank<'a>,
        inputs: SourceBankPrepareInputs<'_, '_, '_>,
    ) -> Result<Self, Invalid> {
        let SourceBankPrepareInputs {
            sine_table,
            previous_session,
            effects,
            instruments,
            transforms,
            samplers,
            native_input,
            external_inputs,
        } = inputs;
        transforms.compile_transaction(|| {
            crate::gain_envelope::validate_project(project)?;
            crate::return_feed_plan::ReturnFeedPlan::validate_admission(project)?;
            let (shared_contexts, mut preprepared_instruments) =
                crate::shared_analytic::SharedAnalyticContextTable::prepare_scoped_with_instruments(
                    project,
                    instruments,
                    previous_session.map(|previous| previous.shared_contexts().as_ref()),
                    samplers,
                )?;
            if shared_contexts.payload_bytes()
                > crate::shared_analytic::MAX_SHARED_CONTEXT_BYTES_PER_REVISION
            {
                return Err(Invalid(
                    "shared instrument context revision budget exceeded",
                ));
            }
            let (mut arrangement, midi_preview, source_instruments) =
                crate::compile::project_with_source_bank_and_instruments(
                    project,
                    sources,
                    crate::compile::CompileOptions {
                        sine_table: Some(Arc::clone(&sine_table)),
                        registry: effects,
                        instrument_registry: instruments,
                        shared_contexts: Some(Arc::clone(&shared_contexts)),
                        preprepared_instruments: Some(&mut preprepared_instruments),
                        gain_envelope_validated: true,
                        transforms: Some(transforms),
                        samplers,
                        native_input,
                        external_inputs,
                    },
                )?;
            let session = PreparedSessionInventory::prepare_with_source_bank_and_instruments(
                project,
                sources,
                crate::session_inventory::SessionSourceBankOptions {
                    transforms,
                    sine_table,
                    previous: previous_session,
                    instruments,
                    shared_contexts,
                    source_instruments,
                    samplers,
                    native_input,
                    external_inputs,
                },
            )?;
            assign_prepared_instrument_output_trims(&mut arrangement, &session);
            session.validate_shared_source_capacity(project, &arrangement)?;
            let source_routing = crate::PreparedSourceRouting::prepare_for_playback(
                project,
                &arrangement,
                &session,
            )?;
            crate::mutable_instrument::validate_prepared_graph_budget(&arrangement, &session)
                .map_err(|_| {
                    Invalid("active effect and mutable instrument runtime budget exceeded")
                })?;
            let mutable_track_revisions = prepare_mutable_track_revisions(
                project,
                &arrangement,
                samplers
                    .and_then(|sources| sources.device_scope())
                    .is_some(),
            )?;
            let midi_bank_bytes = arrangement
                .midi_note_bank_storage_bytes()?
                .checked_add(session.midi_note_bank_storage_bytes())
                .ok_or(Invalid("complete revision midi bank byte count overflow"))?;
            let midi_bank_references = arrangement
                .midi_note_sampler_reference_count()?
                .checked_add(session.midi_note_bank_reference_count())
                .ok_or(Invalid(
                    "complete revision midi bank reference count overflow",
                ))?;
            crate::midi_note_bank::PreparedMidiNoteBank::validate_complete_revision_budget(
                midi_bank_bytes,
                midi_bank_references,
            )?;
            let wave_precompute =
                wave_precompute::WaveParallelPrecompute::compute(&arrangement, None);
            Ok(Self {
                source_routing,
                resource_scope: samplers.and_then(|sources| sources.private_scope()),
                device_resource_scope: samplers.and_then(|sources| sources.device_scope()),
                tuning_family: TuningContinuationFamily::fresh()?,
                authored_clock_epoch: NonZeroU64::MIN,
                arrangement: crate::owned_shared::OwnedShared::new_owned(arrangement),
                session: crate::owned_shared::OwnedShared::new_owned(session),
                midi_preview: crate::owned_shared::OwnedShared::new_owned(midi_preview),
                mutable_track_revisions,
                authored_midi_sources: if samplers
                    .and_then(|sources| sources.device_scope())
                    .is_some()
                    || authored_midi::has_inactive(project)
                {
                    authored_midi::prepare(project)?
                } else {
                    Vec::new()
                },
                gain_recording_track: None,
                native_parameter_input: native_input,
                scalar_automation: None,
                foreign_automation: Default::default(),
                wave_precompute,
                scene_recalls: crate::scene_recall::prepare(project)?,
            })
        })
    }

    /// Hidden fixture seam for integration tests that need the real prepared
    /// revision pipeline with an injected mutable instrument definition.
    /// This method is absent from ordinary engine builds.
    #[cfg(feature = "instrument-test-support")]
    #[doc(hidden)]
    pub fn prepare_with_test_instrument_registry(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        instruments: &hex_lattice::NativeInstrumentRegistry<'_>,
    ) -> Result<Self, Invalid> {
        Self::prepare_with_instrument_registry(
            project,
            media,
            sine_table,
            previous_session,
            instruments,
        )
    }

    /// Test-only registry injection through the complete production preparation path.
    #[cfg(feature = "instrument-test-support")]
    #[doc(hidden)]
    pub fn prepare_with_test_registries(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        table: Arc<SineTable>,
        previous: Option<&PreparedSessionInventory>,
        effects: &hex_lattice::NativeDeviceRegistry<'_>,
        instruments: &hex_lattice::NativeInstrumentRegistry<'_>,
    ) -> Result<Self, Invalid> {
        Self::prepare_with_registries(project, media, table, previous, effects, instruments)
    }

    /// Prepare Arrangement playback and the Session inventory from one mixed
    /// resident/streamed bank. Streamed bindings are validated against the
    /// supplied nonzero project-open generation by the shared compiler resolver.
    pub fn prepare_with_prepared_audio_sources(
        project: &Project,
        sources: &BTreeMap<AssetId, PreparedAudioSource>,
        expected_generation: u64,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
    ) -> Result<Self, Invalid> {
        Self::prepare_with_prepared_pitch_sources(
            project,
            sources,
            &BTreeMap::new(),
            expected_generation,
            sine_table,
            previous_session,
        )
    }

    /// Prepare semantic Arrangement derived sources while Session slots keep raw
    /// bindings. The supplied metadata does not grant worker or page custody.
    pub fn prepare_with_prepared_pitch_sources(
        project: &Project,
        sources: &BTreeMap<AssetId, PreparedAudioSource>,
        pitched: &BTreeMap<crate::StreamSourceKey, Arc<crate::StreamedSourceMetadata>>,
        expected_generation: u64,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
    ) -> Result<Self, Invalid> {
        let effects = hex_devices::native_registry()
            .map_err(|_| Invalid("invalid built-in native device registry"))?;
        Self::prepare_with_prepared_pitch_sources_and_effects(
            project,
            PreparedPitchSources {
                sources,
                pitched,
                expected_generation,
            },
            sine_table,
            previous_session,
            None,
            &effects,
        )
    }

    /// Prepare semantic Arrangement derived sources using a caller-owned
    /// transform cache/window scope.
    pub fn prepare_with_prepared_pitch_sources_and_audio_transforms(
        project: &Project,
        sources: &BTreeMap<AssetId, PreparedAudioSource>,
        pitched: &BTreeMap<crate::StreamSourceKey, Arc<crate::StreamedSourceMetadata>>,
        expected_generation: u64,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
    ) -> Result<Self, Invalid> {
        let effects = hex_devices::native_registry()
            .map_err(|_| Invalid("invalid built-in native device registry"))?;
        Self::prepare_with_prepared_pitch_sources_and_effects(
            project,
            PreparedPitchSources {
                sources,
                pitched,
                expected_generation,
            },
            sine_table,
            previous_session,
            Some(transforms),
            &effects,
        )
    }

    pub(crate) fn prepare_with_prepared_pitch_sources_and_effects(
        project: &Project,
        pitch_sources: PreparedPitchSources<'_>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        transforms: Option<&crate::audio_transform::AudioTransformPreparation>,
        effects: &hex_lattice::NativeDeviceRegistry<'_>,
    ) -> Result<Self, Invalid> {
        let PreparedPitchSources {
            sources,
            pitched,
            expected_generation,
        } = pitch_sources;
        crate::gain_envelope::validate_project(project)?;
        crate::return_feed_plan::ReturnFeedPlan::validate_admission(project)?;
        let instruments = hex_devices::native_instrument_registry()
            .map_err(|_| Invalid("invalid built-in native instrument registry"))?;
        let shared_contexts = crate::shared_analytic::SharedAnalyticContextTable::prepare(
            project,
            &instruments,
            previous_session.map(|previous| previous.shared_contexts().as_ref()),
        )?;
        if shared_contexts.payload_bytes()
            > crate::shared_analytic::MAX_SHARED_CONTEXT_BYTES_PER_REVISION
        {
            return Err(Invalid(
                "shared instrument context revision budget exceeded",
            ));
        }
        if expected_generation == 0 {
            return Err(Invalid("stream source generation must be positive"));
        }
        let bank = if pitched.is_empty() {
            crate::compile::SourceBank::Mixed(sources, expected_generation)
        } else {
            crate::compile::SourceBank::MixedWithPitch(sources, pitched, expected_generation)
        };
        let (mut arrangement, midi_preview) =
            crate::compile::project_with_pitch_sources_and_effects(
                project,
                bank,
                crate::compile::CompileOptions {
                    sine_table: Some(Arc::clone(&sine_table)),
                    shared_contexts: Some(Arc::clone(&shared_contexts)),
                    transforms,
                    ..crate::compile::CompileOptions::new(effects, &instruments)
                },
            )?;
        let session =
            PreparedSessionInventory::prepare_with_prepared_audio_sources_and_shared_contexts(
                project,
                bank,
                transforms,
                sine_table,
                previous_session,
                &instruments,
                shared_contexts,
            )?;
        assign_prepared_instrument_output_trims(&mut arrangement, &session);
        session.validate_shared_source_capacity(project, &arrangement)?;
        let source_routing =
            crate::PreparedSourceRouting::prepare_for_playback(project, &arrangement, &session)?;
        crate::mutable_instrument::validate_prepared_graph_budget(&arrangement, &session)
            .map_err(|_| Invalid("active effect and mutable instrument runtime budget exceeded"))?;
        let mutable_track_revisions =
            prepare_mutable_track_revisions(project, &arrangement, false)?;
        let midi_bank_bytes = arrangement
            .midi_note_bank_storage_bytes()?
            .checked_add(session.midi_note_bank_storage_bytes())
            .ok_or(Invalid("complete revision midi bank byte count overflow"))?;
        let midi_bank_references = arrangement
            .midi_note_sampler_reference_count()?
            .checked_add(session.midi_note_bank_reference_count())
            .ok_or(Invalid(
                "complete revision midi bank reference count overflow",
            ))?;
        crate::midi_note_bank::PreparedMidiNoteBank::validate_complete_revision_budget(
            midi_bank_bytes,
            midi_bank_references,
        )?;
        let wave_precompute = wave_precompute::WaveParallelPrecompute::compute(&arrangement, None);
        Ok(Self {
            source_routing,
            resource_scope: None,
            device_resource_scope: None,
            tuning_family: TuningContinuationFamily::fresh()?,
            authored_clock_epoch: NonZeroU64::MIN,
            arrangement: crate::owned_shared::OwnedShared::new_owned(arrangement),
            session: crate::owned_shared::OwnedShared::new_owned(session),
            midi_preview: crate::owned_shared::OwnedShared::new_owned(midi_preview),
            mutable_track_revisions,
            authored_midi_sources: Vec::new(),
            gain_recording_track: None,
            native_parameter_input: None,
            scalar_automation: None,
            foreign_automation: Default::default(),
            wave_precompute,
            scene_recalls: crate::scene_recall::prepare(project)?,
        })
    }
}

pub(in crate::prepared_revision) fn prepare_mutable_track_revisions(
    project: &Project,
    arrangement: &PlaybackProject,
    complete_source_evidence: bool,
) -> Result<Vec<PreparedMutableTrackRevision>, Invalid> {
    if project.tracks().len() > MAX_TRACKS || arrangement.tracks().len() > MAX_TRACKS {
        return Err(Invalid(
            "mutable revision track count exceeds project limit",
        ));
    }
    if arrangement.tracks().len() != project.tracks().len() {
        return Err(Invalid(
            "mutable revision descriptors do not match compiled tracks",
        ));
    }
    // Keep bounded source/topology evidence for every contributor to a mutable
    // source as well as for providers that authorize a future analytic import.
    // Only the receiver owns the mutable runtime; contributor identity still
    // matters when a live handoff proves that its notes did not change.
    let owns_descriptor = |track: &crate::Track| {
        complete_source_evidence
            || track.has_mutable_instrument()
            || track
                .instrument_id
                .and_then(|device| arrangement.shared_contexts().owner_for_device(device))
                .is_some_and(|owner| owner.context().import_identity().is_some())
    };
    let needs_descriptor = |track: &crate::Track| {
        owns_descriptor(track)
            || track
                .source_receiver_index()
                .and_then(|index| arrangement.tracks().get(index))
                .is_some_and(|receiver| {
                    receiver.source_id() == track.source_id() && receiver.has_mutable_instrument()
                })
    };
    let mutable_track_count = arrangement
        .tracks()
        .iter()
        .filter(|track| needs_descriptor(track))
        .count();
    let mut revisions = Vec::new();
    revisions
        .try_reserve_exact(mutable_track_count)
        .map_err(|_| Invalid("could not reserve mutable revision descriptors"))?;
    let mut arrangement_clip_count = 0usize;
    for (track, compiled) in project.tracks().iter().zip(arrangement.tracks()) {
        arrangement_clip_count = arrangement_clip_count
            .checked_add(track.midi_clips().len())
            .filter(|count| *count <= MAX_CLIPS)
            .ok_or(Invalid(
                "mutable revision MIDI clip count exceeds project limit",
            ))?;
        if compiled.canonical_track_id() != Some(track.id()) {
            return Err(Invalid(
                "mutable revision descriptor track ordering is inconsistent",
            ));
        }
        if !needs_descriptor(compiled) {
            continue;
        }
        if track.devices().len() > MAX_DEVICES_PER_TRACK {
            return Err(Invalid("mutable revision effect count exceeds track limit"));
        }
        let mut effects = Vec::new();
        effects
            .try_reserve_exact(track.devices().len())
            .map_err(|_| Invalid("could not reserve mutable effect descriptors"))?;
        effects.extend(track.devices().iter().map(PreparedDeviceIdentity::from));

        let source_id = project.midi_source_track(track.id());
        let source = project
            .track(source_id)
            .ok_or(Invalid("mutable midi source root is missing"))?;
        let mut arrangement_midi_sources = Vec::new();
        arrangement_midi_sources
            .try_reserve_exact(source.midi_clips().len())
            .map_err(|_| Invalid("could not reserve mutable midi source descriptors"))?;
        for clip in source.midi_clips() {
            let end = clip
                .start()
                .raw()
                .checked_add(clip.length().raw())
                .ok_or(Invalid("midi descriptor end overflow"))?;
            arrangement_midi_sources.push(PreparedArrangementMidiSource {
                content_view: clip.content_view(),
                active: clip.active(),
                playback_offset: clip.playback_offset(),
                id: clip.id(),
                start: clip.start(),
                length: clip.length(),
                end_frame: project
                    .tempo_map()
                    .beat_to_frame(hex_project::BeatTime::from_raw(end))
                    .map_err(|error| Invalid(error.0))?,
                loop_scope: clip.looping().then(|| (clip.loop_start(), clip.loop_end())),
                source: clip.source_identity(),
            });
        }
        arrangement_midi_sources.sort_unstable_by_key(|clip| clip.id);

        revisions.push(PreparedMutableTrackRevision {
            id: track.id(),
            continuity_only: !owns_descriptor(compiled),
            midi_source_track: source_id,
            instrument: track.instrument().map(PreparedDeviceIdentity::from),
            instrument_position: track.instrument_position(),
            effects,
            arrangement_midi_sources,
        });
    }
    revisions.sort_unstable_by_key(|revision| revision.id);
    Ok(revisions)
}
