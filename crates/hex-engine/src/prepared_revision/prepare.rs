//! Core control-side preparation entrypoints for [`PreparedRevision`]:
//! ordinary compilation, scalar automation, tuning continuation, recording
//! arms, source-bank compilation, and mutable track revision capture.
use super::*;

pub(crate) struct RegistrySamplerPrepareInputs<'a, 'e, 'i> {
    pub(crate) sine_table: Arc<SineTable>,
    pub(crate) previous_session: Option<&'a PreparedSessionInventory>,
    pub(crate) effects: &'a hex_lattice::NativeDeviceRegistry<'e>,
    pub(crate) instruments: &'a hex_lattice::NativeInstrumentRegistry<'i>,
    pub(crate) transforms: &'a crate::audio_transform::AudioTransformPreparation,
    pub(crate) samplers:
        Option<&'a dyn crate::native_device_resources::InstrumentResourcePreparation>,
}

pub(super) struct SourceBankPrepareInputs<'a, 'e, 'i> {
    pub(super) sine_table: Arc<SineTable>,
    pub(super) previous_session: Option<&'a PreparedSessionInventory>,
    pub(super) effects: &'a hex_lattice::NativeDeviceRegistry<'e>,
    pub(super) instruments: &'a hex_lattice::NativeInstrumentRegistry<'i>,
    pub(super) transforms: &'a crate::audio_transform::AudioTransformPreparation,
    pub(super) samplers:
        Option<&'a dyn crate::native_device_resources::InstrumentResourcePreparation>,
    pub(super) native_input: Option<crate::device_automation::NativeParameterInputTarget>,
    pub(super) external_inputs: &'a [crate::device_automation::NativeParameterInputTarget],
}

/// Prepare the authored and resource-backed graphs independently, then let
/// the admitted instrument program take sole ownership of its output trim.
fn assign_prepared_instrument_output_trims(
    arrangement: &mut PlaybackProject,
    session: &PreparedSessionInventory,
) {
    for (index, track) in arrangement.tracks.iter_mut().enumerate() {
        if track.instrument_output_gain != 1.0
            && track
                .instrument_id
                .is_some_and(|device| session.has_instrument_output_modulation_at(index, device))
        {
            track.instrument_output_gain = 1.0;
        }
    }
}

impl PreparedRevision {
    /// Wrap an already compiled Arrangement [`PlaybackProject`] in a minimal
    /// [`PreparedRevision`] with an empty Session inventory so [`crate::Playback`]
    /// always executes through [`crate::SessionPlayback`].
    pub(crate) fn from_arrangement(arrangement: Arc<PlaybackProject>) -> Result<Self, Invalid> {
        if arrangement.requires_scalar_automation {
            return Err(Invalid("scalar automation requires a prepared revision"));
        }
        if arrangement
            .tracks()
            .iter()
            .any(crate::Track::has_mutable_instrument)
        {
            return Err(Invalid("mutable instruments require a prepared revision"));
        }
        if arrangement
            .tracks()
            .iter()
            .enumerate()
            .any(|(index, track)| {
                track
                    .source_receiver_index
                    .is_some_and(|receiver| receiver != index)
            })
        {
            return Err(Invalid("shared native sources require a prepared revision"));
        }
        if arrangement.tracks().len() > MAX_TRACKS {
            return Err(Invalid("arrangement track count exceeds project limit"));
        }

        let mut arrangement = (*arrangement).clone();
        let mut used_ids = std::collections::BTreeSet::new();
        for track in &arrangement.tracks {
            if let Some(id) = track.canonical_track_id()
                && !used_ids.insert(id.value())
            {
                return Err(Invalid("duplicate track id in arrangement"));
            }
        }
        let mut next_synthetic = used_ids
            .iter()
            .copied()
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(Invalid("arrangement track id overflow"))?;
        let mut snapshot = Project::new(arrangement.sample_rate())
            .map_err(|error| Invalid(error.0))?
            .snapshot();
        snapshot.loop_region = arrangement.loop_region();
        if let Some(tempo_map) = &arrangement.tempo_map {
            snapshot.tempo_points = tempo_map.points().to_vec();
        }
        snapshot
            .tracks
            .try_reserve_exact(arrangement.tracks.len())
            .map_err(|_| Invalid("could not reserve arrangement track snapshots"))?;
        let mut max_id = 0_u64;
        for track in &arrangement.tracks {
            let id = match track.canonical_track_id() {
                Some(existing) => existing.value(),
                None => {
                    let assigned = next_synthetic;
                    next_synthetic = next_synthetic
                        .checked_add(1)
                        .ok_or(Invalid("arrangement track id overflow"))?;
                    assigned
                }
            };
            max_id = max_id.max(id);
            snapshot.tracks.push(hex_project::TrackSnapshot {
                group_output_mutes: Vec::new(),
                tags: Vec::new(),
                kind: hex_project::TrackKind::Ordinary,
                parent_group: None,
                color: hex_project::ElementColor::default(),
                gain_envelope: Vec::new(),
                gain_touch_spans: Vec::new(),
                gain_touch_epoch: 0,
                id,
                name: String::from("track"),
                gain: 1.0,
                balance: 0.0,
                muted: false,
                soloed: false,
                devices: Vec::new(),
                instrument: None,
                instrument_position: None,
                content: hex_project::TrackContentSnapshot::Audio(Vec::new()),
                sends: Vec::new(),
            });
        }
        snapshot.next_id = max_id
            .checked_add(1)
            .ok_or(Invalid("arrangement track id overflow"))?;
        let canonical = Project::from_snapshot(snapshot).map_err(|error| Invalid(error.0))?;
        let mut assigned_any = false;
        for (compiled, canonical_track) in arrangement.tracks.iter_mut().zip(canonical.tracks()) {
            if compiled.track_id.is_none() {
                compiled.track_id = Some(canonical_track.id());
                assigned_any = true;
            }
        }
        if assigned_any {
            arrangement.project_track_ids =
                crate::project_output::ProjectTrackIds::prepare(&arrangement.tracks);
        }
        let instruments = hex_devices::native_instrument_registry()
            .map_err(|_| Invalid("invalid built-in native instrument registry"))?;
        let shared_contexts = Arc::clone(arrangement.shared_contexts());
        let session =
            PreparedSessionInventory::prepare_with_prepared_audio_sources_and_shared_contexts(
                &canonical,
                &BTreeMap::new(),
                1,
                Arc::new(SineTable::new()),
                None,
                &instruments,
                shared_contexts,
            )?;
        crate::mutable_instrument::validate_prepared_graph_budget(&arrangement, &session)
            .map_err(|_| Invalid("active effect and mutable instrument runtime budget exceeded"))?;
        let source_routing =
            crate::PreparedSourceRouting::prepare_for_arrangement(&arrangement, &session)?;
        let wave_precompute = wave_precompute::WaveParallelPrecompute::compute(&arrangement, None);
        Ok(Self {
            source_routing,
            resource_scope: None,
            device_resource_scope: None,
            tuning_family: TuningContinuationFamily::fresh()?,
            authored_clock_epoch: NonZeroU64::MIN,
            arrangement: crate::owned_shared::OwnedShared::new_owned(arrangement),
            session: crate::owned_shared::OwnedShared::new_owned(session),
            midi_preview: crate::owned_shared::OwnedShared::new_owned(
                MidiArrangementPreview::default(),
            ),
            mutable_track_revisions: Vec::new(),
            authored_midi_sources: Vec::new(),
            gain_recording_track: None,
            native_parameter_input: None,
            scalar_automation: None,
            foreign_automation: Default::default(),
            wave_precompute,
        })
    }

    pub fn prepare(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
    ) -> Result<Self, Invalid> {
        let instruments = hex_devices::native_instrument_registry()
            .map_err(|_| Invalid("invalid built-in native instrument registry"))?;
        Self::prepare_with_instrument_registry(
            project,
            media,
            sine_table,
            previous_session,
            &instruments,
        )
    }

    /// Prepare one recorded normalized source through the same native factory
    /// union as live input. Delayed stages use the graph's transport history.
    /// Metadata alone grants no page lease or native publication authority.
    pub fn prepare_with_scalar_automation(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        binding: crate::scalar_automation::ScalarAutomationBinding,
    ) -> Result<Self, Invalid> {
        let live = Some((binding.device, binding.target));
        Self::prepare_with_scalar_automation_sources(
            project,
            crate::compile::SourceBank::Resident(media),
            sine_table,
            previous_session,
            vec![binding],
            live,
        )
    }

    /// Same recorded target and factory admission with prepared PCM sources.
    pub fn prepare_with_scalar_automation_and_prepared_sources(
        project: &Project,
        sources: &BTreeMap<AssetId, crate::compile::PreparedAudioSource>,
        source_generation: u64,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        binding: crate::scalar_automation::ScalarAutomationBinding,
    ) -> Result<Self, Invalid> {
        let live = Some((binding.device, binding.target));
        Self::prepare_with_scalar_automation_bindings(
            project,
            sources,
            source_generation,
            sine_table,
            previous_session,
            vec![binding],
            live,
        )
    }

    /// Prepare a bounded group of recorded targets against the actual stage
    /// origins and one optional, independent live-input arm. Source metadata
    /// grants no page lease or native publication authority.
    pub fn prepare_with_scalar_automation_bindings(
        project: &Project,
        sources: &BTreeMap<AssetId, crate::compile::PreparedAudioSource>,
        source_generation: u64,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        bindings: Vec<crate::scalar_automation::ScalarAutomationBinding>,
        live: Option<(
            hex_project::DeviceId,
            hex_lattice_contract::DeviceAutomationTarget,
        )>,
    ) -> Result<Self, Invalid> {
        Self::prepare_with_scalar_automation_sources(
            project,
            crate::compile::SourceBank::Mixed(sources, source_generation),
            sine_table,
            previous_session,
            bindings,
            live,
        )
    }

    fn prepare_with_scalar_automation_sources<'a>(
        project: &'a Project,
        sources: crate::compile::SourceBank<'a>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        mut bindings: Vec<crate::scalar_automation::ScalarAutomationBinding>,
        live: Option<(
            hex_project::DeviceId,
            hex_lattice_contract::DeviceAutomationTarget,
        )>,
    ) -> Result<Self, Invalid> {
        use crate::scalar_automation::{MAX_SCALAR_AUTOMATION_BINDINGS, PreparedBinding};

        if !(1..=MAX_SCALAR_AUTOMATION_BINDINGS).contains(&bindings.len()) {
            return Err(Invalid("scalar automation binding count exceeds its limit"));
        }
        bindings.sort_unstable_by_key(|binding| (binding.device, binding.target));
        if bindings
            .windows(2)
            .any(|pair| (pair[0].device, pair[0].target) == (pair[1].device, pair[1].target))
        {
            return Err(Invalid("duplicate scalar automation target"));
        }
        let mut targets = Vec::new();
        targets
            .try_reserve_exact(bindings.len())
            .map_err(|_| Invalid("scalar binding allocation failed"))?;
        for (index, binding) in bindings.iter().enumerate() {
            if bindings[..index]
                .iter()
                .any(|old| old.source.key() == binding.source.key())
            {
                return Err(Invalid("duplicate scalar automation source key"));
            }
            crate::scalar_automation::validate_source(project, binding)?;
            targets.push(crate::device_automation::native_parameter_input_target(
                project,
                binding.device,
                binding.target,
            )?);
        }
        let live = live
            .map(|(device, target)| {
                crate::device_automation::native_parameter_input_target(project, device, target)
            })
            .transpose()?;
        let effects = hex_devices::native_registry()
            .map_err(|_| Invalid("invalid built-in native device registry"))?;
        let instruments = hex_devices::native_instrument_registry()
            .map_err(|_| Invalid("invalid built-in native instrument registry"))?;
        let mut prepared = Self::prepare_with_source_bank(
            project,
            sources,
            SourceBankPrepareInputs {
                sine_table,
                previous_session,
                effects: &effects,
                instruments: &instruments,
                transforms: &crate::audio_transform::AudioTransformPreparation::default(),
                samplers: None,
                native_input: live,
                external_inputs: &targets,
            },
        )?;
        let graph = prepared
            .arrangement
            .signal_graph
            .as_ref()
            .ok_or(Invalid("scalar signal graph is unavailable"))?;
        let mut result = Vec::new();
        result
            .try_reserve_exact(bindings.len())
            .map_err(|_| Invalid("scalar binding allocation failed"))?;
        for (request, input) in bindings.into_iter().zip(targets) {
            result.push(PreparedBinding {
                request,
                input,
                arrival_frames: graph.parameter_arrival(input)?,
            });
        }
        for binding in &result {
            prepared
                .arrangement
                .prepare_scalar_automation(binding.input)?;
        }
        prepared.scalar_automation = Some(result.into_boxed_slice());
        prepared.refresh_wave_precompute();
        Ok(prepared)
    }

    pub fn scalar_automation_binding(
        &self,
    ) -> Option<&crate::scalar_automation::ScalarAutomationBinding> {
        self.scalar_automation_bindings().next()
    }

    pub fn scalar_automation_bindings(
        &self,
    ) -> impl Iterator<Item = &crate::scalar_automation::ScalarAutomationBinding> {
        self.scalar_automation
            .as_deref()
            .into_iter()
            .flatten()
            .map(|binding| &binding.request)
    }

    /// Prepare a tuning-only publication in the authoritative Session's existing
    /// project generation. The caller must pair `previous_project` with its actual
    /// accepted `previous_revision`; this API does not authenticate arbitrary caller
    /// metadata. It independently checks the exact supplied canonical delta and the
    /// prior compiled keyboard-relevant instrument/source/chain/timing/tuning facts.
    /// Opens and ordinary edits must use ordinary preparation, which starts a fresh
    /// family. Skipped tuning candidates can then continue the actual installed
    /// family member without retaining source graphs or replaying intermediate edits.
    pub fn prepare_tuning_from(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_project: &Project,
        previous_revision: &Self,
    ) -> Result<Self, Invalid> {
        Self::prepare(
            project,
            media,
            sine_table,
            Some(previous_revision.session()),
        )?
        .with_tuning_continuation_from(project, previous_project, previous_revision)
    }
    /// Consume an unpublished prepared candidate and verify the same tuning-only
    /// proof without repeating PCM/waveform preparation. No raw family setter exists.
    pub fn with_tuning_continuation_from(
        mut self,
        project: &Project,
        previous_project: &Project,
        previous_revision: &Self,
    ) -> Result<Self, Invalid> {
        if self.scalar_automation.is_some()
            || previous_revision.scalar_automation.is_some()
            || !previous_project.same_except_tuning(project)
            || self.arrangement.shared_contexts().tuning()
                != &project.tuning().table().map_err(|e| Invalid(e.0))?
            || previous_revision.arrangement.sample_rate() != previous_project.sample_rate()
            || previous_revision.arrangement.shared_contexts().tuning()
                != &previous_project
                    .tuning()
                    .table()
                    .map_err(|e| Invalid(e.0))?
            || !previous_revision
                .session
                .timing()
                .matches_canonical(previous_project.tempo_map())
            || previous_revision.session.meter_map() != previous_project.meter_map()
            || prepare_mutable_track_revisions(
                previous_project,
                &previous_revision.arrangement,
                previous_revision.device_resource_scope.is_some(),
            )? != previous_revision.mutable_track_revisions
            || (previous_revision.device_resource_scope.is_some()
                && authored_midi::prepare(previous_project)?
                    != previous_revision.authored_midi_sources)
            || previous_project
                .tracks()
                .iter()
                .zip(previous_revision.arrangement.tracks())
                .any(|(authored, compiled)| {
                    // Every contributor retains complete canonical descriptors
                    // above; only the receiver owns compiled generator fields.
                    let instrument = authored
                        .instrument()
                        .filter(|_| authored.receives_source_audio());
                    compiled.canonical_track_id() != Some(authored.id())
                        || compiled.instrument_id != instrument.map(Device::id)
                        || compiled.instrument_state
                            != instrument.map(|device| device.state().clone().without_host_gains())
                        || compiled.instrument_bypassed != instrument.is_some_and(Device::bypassed)
                        || compiled.instrument_position
                            != authored.instrument_position().unwrap_or(0)
                })
        {
            return Err(Invalid(
                "keyboard tuning publication must preserve the exact project source",
            ));
        }
        if !keyboard_source_facts_match(previous_revision, &self) {
            return Err(Invalid(
                "keyboard tuning publication changed a prepared source or chain",
            ));
        }
        self.tuning_family = previous_revision.tuning_family;
        Ok(self)
    }
    pub(crate) fn tuning_family(&self) -> TuningContinuationFamily {
        self.tuning_family
    }

    /// Arm one transient raw-fader target without editing canonical metadata or history.
    /// Active processors must declare a known, bounded algorithmic latency.
    /// Playback reports the actual fader content origin and remaining delay to Main.
    pub fn prepare_for_gain_recording(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        track: TrackId,
    ) -> Result<Self, Invalid> {
        Self::prepare(project, media, sine_table, previous_session)?
            .arm_gain_recording(project, track)
    }
    /// Prepare transient recording with the control worker's existing transform lifecycle.
    pub fn prepare_for_gain_recording_with_audio_transforms(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        track: TrackId,
        transforms: &crate::audio_transform::AudioTransformPreparation,
    ) -> Result<Self, Invalid> {
        Self::prepare_with_audio_transforms(
            project,
            media,
            sine_table,
            previous_session,
            transforms,
        )?
        .arm_gain_recording(project, track)
    }

    /// Test registry seam for callback probes; production arming uses canonical preparation.
    #[cfg(feature = "instrument-test-support")]
    pub fn with_test_gain_recording(
        self,
        project: &Project,
        track: TrackId,
    ) -> Result<Self, Invalid> {
        self.arm_gain_recording(project, track)
    }

    /// Consume an unshared actual compiled graph to arm one transient raw fader. The control
    /// caller supplies its matching canonical project; no source/factory ownership is adopted
    /// or recompiled, and an already shared arrangement refuses before mutation.
    pub fn arm_gain_recording(
        mut self,
        project: &Project,
        track: TrackId,
    ) -> Result<Self, Invalid> {
        let canonical = project
            .track(track)
            .ok_or(Invalid("gain recording track no longer exists"))?;
        let prepared = &mut self;
        prepared
            .arrangement
            .arm_gain_recording(track, canonical.gain(), canonical.balance())?;
        prepared.gain_recording_track = Some(track);
        Ok(self)
    }

    /// Prepare one transient native input through the ordinary compiler, without
    /// creating canonical points or acquiring a second runtime/publication owner.
    pub fn prepare_for_native_parameter_input(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        device: hex_project::DeviceId,
        target: hex_lattice_contract::DeviceAutomationTarget,
    ) -> Result<Self, Invalid> {
        Self::prepare_for_native_parameter_input_with_audio_transforms(
            project,
            media,
            sine_table,
            previous_session,
            device,
            target,
            &crate::audio_transform::AudioTransformPreparation::default(),
        )
    }
    /// Same transient input with the control worker's existing transform lifecycle.
    pub fn prepare_for_native_parameter_input_with_audio_transforms(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        device: hex_project::DeviceId,
        target: hex_lattice_contract::DeviceAutomationTarget,
        transforms: &crate::audio_transform::AudioTransformPreparation,
    ) -> Result<Self, Invalid> {
        let input =
            crate::device_automation::native_parameter_input_target(project, device, target)?;
        let effects = hex_devices::native_registry()
            .map_err(|_| Invalid("invalid built-in native device registry"))?;
        let instruments = hex_devices::native_instrument_registry()
            .map_err(|_| Invalid("invalid built-in native instrument registry"))?;
        Self::prepare_with_source_bank(
            project,
            crate::compile::SourceBank::Resident(media),
            SourceBankPrepareInputs {
                sine_table,
                previous_session,
                effects: &effects,
                instruments: &instruments,
                transforms,
                samplers: None,
                native_input: Some(input),
                external_inputs: &[],
            },
        )
    }
    /// Exact source locator armed during preparation, never a live application ACK.
    pub fn native_parameter_input_target(
        &self,
    ) -> Option<crate::device_automation::NativeParameterInputTarget> {
        self.native_parameter_input
    }

    /// True when this prepared revision has prepared automation/host slots for
    /// `target` and can accept callback-timed live automation without re-arming.
    pub fn supports_native_parameter_input(
        &self,
        target: crate::device_automation::NativeParameterInputTarget,
    ) -> bool {
        if self.native_parameter_input == Some(target) {
            return true;
        }
        if target.device_class() == crate::NativeDeviceClass::Instrument {
            return self
                .session()
                .instrument_automation_for_device(target.device())
                .is_some_and(|program| program.supports_transient_input(target.target()));
        }
        let chain: Option<&[hex_lattice::PreparedRuntimeInstance]> = match target.identity().owner()
        {
            hex_lattice::ProcessorChainOwner::Main => {
                Some(self.arrangement().main_device_chain.as_ref())
            }
            hex_lattice::ProcessorChainOwner::Track(id) => self
                .arrangement()
                .tracks()
                .iter()
                .find(|track| track.canonical_track_id().is_some_and(|t| t.value() == id))
                .map(|track| track.device_chain.as_ref()),
            hex_lattice::ProcessorChainOwner::Return(id) => self
                .arrangement()
                .return_buses()
                .iter()
                .find(|bus| bus.id.value() == id)
                .map(|bus| bus.device_chain.as_ref()),
            hex_lattice::ProcessorChainOwner::Source(source) => self
                .arrangement()
                .source_effects
                .iter()
                .find(|stage| stage.source.value() == source)
                .map(|stage| stage.instances.as_ref()),
        };
        let Some(chain) = chain else {
            return false;
        };
        chain.iter().any(|entry| {
            entry.device_id == target.identity().device_id()
                && entry.automation.supports_transient_input(target.target())
                && match target.target() {
                    hex_lattice_contract::DeviceAutomationTarget::Parameter(id) => {
                        entry.matrix.is_identity()
                            && entry
                                .definition
                                .as_ref()
                                .is_some_and(|factory| factory.supports_parameter_automation(id))
                    }
                    hex_lattice_contract::DeviceAutomationTarget::HostInputGain
                    | hex_lattice_contract::DeviceAutomationTarget::HostOutputGain => {
                        !entry.bypassed
                            && !matches!(
                                entry.definition,
                                Some(hex_lattice::PreparedProcessorFactory::Foreign(_))
                            )
                    }
                    hex_lattice_contract::DeviceAutomationTarget::HostBypass => true,
                    hex_lattice_contract::DeviceAutomationTarget::Vst3 { .. } => false,
                }
        })
    }

    /// Prepare a resident revision whose armed tracks admit all automatable
    /// native device parameters for live callback-timed automation capture
    /// without per-parameter `ArmNativeParameterRecording`.
    pub fn prepare_with_armed_automation_tracks(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        armed_tracks: &[TrackId],
    ) -> Result<Self, Invalid> {
        let effects = hex_devices::native_registry()
            .map_err(|_| Invalid("invalid built-in native device registry"))?;
        let instruments = hex_devices::native_instrument_registry()
            .map_err(|_| Invalid("invalid built-in native instrument registry"))?;
        let external =
            crate::device_automation::armed_track_native_parameter_targets(project, armed_tracks)?;
        Self::prepare_with_source_bank(
            project,
            crate::compile::SourceBank::Resident(media),
            SourceBankPrepareInputs {
                sine_table,
                previous_session,
                effects: &effects,
                instruments: &instruments,
                transforms,
                samplers: None,
                native_input: None,
                external_inputs: &external,
            },
        )
    }

    pub fn gain_recording_track(&self) -> Option<TrackId> {
        self.gain_recording_track
    }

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

    pub(super) fn prepare_with_source_bank<'a>(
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
        let (mut arrangement, midi_preview) =
            crate::compile::project_with_pitch_sources_and_effects(
                project,
                if pitched.is_empty() {
                    crate::compile::SourceBank::Mixed(sources, expected_generation)
                } else {
                    crate::compile::SourceBank::MixedWithPitch(
                        sources,
                        pitched,
                        expected_generation,
                    )
                },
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
                sources,
                expected_generation,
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
        })
    }
}

pub(super) fn prepare_mutable_track_revisions(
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
