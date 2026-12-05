//! SessionPlayback constructors, runtime allowance policies, and control-side storage preallocation.
use super::*;

impl SessionPlayback {
    pub fn new(revision: Arc<PreparedRevision>) -> Result<Self, SessionPlaybackError> {
        Self::new_with_policy(revision, false, None)
    }

    /// Prepare the shared renderer for finite, linear Arrangement export.
    /// Session route actions are refused, Session-only tempo/loop inventory
    /// does not affect this owner, and the authored Arrangement tempo map is
    /// used without transport-loop wrapping. Authored Arrangement MIDI source
    /// loops use the bounded Arrangement scheduler. Seek destinations that
    /// require mutable note chase must be reached through causal preroll.
    /// Graphs without compiled Arrangement instruments omit unused analytic
    /// release/suppression banks; their immutable routing cannot create voices.
    pub fn new_linear_arrangement_export(
        revision: Arc<PreparedRevision>,
    ) -> Result<Self, SessionPlaybackError> {
        Self::new_with_policy(revision, true, None)
    }

    /// Construct finite linear Arrangement export with the exact set used by the ordinary
    /// registered compiler. Each mutable runtime owns its scoped lease; no live monitor inputs
    /// are attached. The caller separately admits/pins source/configuration/factory custody.
    /// Runtime construction and actual retained runtime bytes share the existing export ceiling.
    /// This is a thin entry: the owning constructor performs both checks around its single
    /// construction, avoiding additional large debug Result temporaries for synchronous callers.
    pub fn new_linear_arrangement_export_with_device_resources(
        revision: Arc<PreparedRevision>,
        resources: &crate::native_device_resources::PreparedDeviceResources,
    ) -> Result<Self, SessionPlaybackError> {
        Self::new_with_policy(revision, true, Some(resources))
    }

    /// Prepare linear export with independently owned foreign processors.
    /// The caller must supply those processors for every render, including
    /// preroll and latency drain. The output owner bounds the export window;
    /// the shorter source-bounce frame limit does not apply here.
    pub fn new_linear_arrangement_export_with_foreign(
        revision: Arc<PreparedRevision>,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
    ) -> Result<Self, SessionPlaybackError> {
        if revision.requires_control_sampler_sources() {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "sampler requires private offline export resources",
            ));
        }
        Self::new_with_render_policy(
            revision,
            RenderConstruction::LinearForeignExport,
            resources,
            None,
        )
    }

    /// Private-control export capability: the graph contains only scalar sampler
    /// coefficients. Every block must borrow this exact sealed source sidecar.
    /// This closed owner accepts only Play, Stop and frame-zero Seek, never
    /// interactive publication or Console routing. It therefore omits analytic
    /// release and occurrence-suppression banks; ordinary playback retains them.
    pub fn new_control_sampler_export(
        revision: Arc<PreparedRevision>,
        sources: &crate::native_device_resources::ControlSamplerSources,
    ) -> Result<Self, SessionPlaybackError> {
        if revision.resource_scope != Some(sources.id()) {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "sampler export source scope differs",
            ));
        }
        let allowance = Self::control_sampler_export_runtime_allowance(&revision, sources)?;
        let playback = Self::new_with_policy_scoped(revision, true, None)?;
        if playback
            .accounted_runtime_storage_bytes()
            .is_none_or(|n| n > allowance)
        {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "sampler export runtime exceeds its checked allowance",
            ));
        }
        Ok(playback)
    }
    pub fn control_sampler_export_runtime_allowance(
        revision: &PreparedRevision,
        sources: &crate::native_device_resources::ControlSamplerSources,
    ) -> Result<usize, SessionPlaybackError> {
        if revision.resource_scope != Some(sources.id()) {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "sampler export source scope differs",
            ));
        }
        Self::linear_export_runtime_allowance(revision)
    }
    /// Base runtime/scratch allowance for interactive playback and ordinary
    /// preroll. Includes full release/handoff banks even when linear export of
    /// this revision can omit them. Input owners and CURRENT's keyboard pool
    /// add their separately checked storage to this base.
    pub fn interactive_runtime_allowance(
        revision: &PreparedRevision,
    ) -> Result<usize, SessionPlaybackError> {
        Self::runtime_allowance_for(revision, RenderConstruction::Interactive)
    }
    /// Runtime/scratch allowance only for a fresh linear or finite-bounce owner.
    /// It cannot fund interactive construction, Console routing or inheritance.
    pub fn linear_export_runtime_allowance(
        revision: &PreparedRevision,
    ) -> Result<usize, SessionPlaybackError> {
        Self::runtime_allowance_for(revision, RenderConstruction::LinearExport)
    }
    pub(super) fn runtime_allowance_for(
        revision: &PreparedRevision,
        policy: RenderConstruction,
    ) -> Result<usize, SessionPlaybackError> {
        let bytes = match policy {
            RenderConstruction::Interactive => {
                preroll::arrangement_runtime_storage_preflight_bytes(revision)
            }
            RenderConstruction::BorrowedPauseSources => {
                preroll::paused_source_runtime_storage_preflight_bytes(revision)
            }
            RenderConstruction::LinearExport
            | RenderConstruction::LinearForeignExport
            | RenderConstruction::FiniteBounce
            | RenderConstruction::FiniteForeignBounce => {
                preroll::linear_export_runtime_storage_preflight_bytes(revision)
            }
        };
        bytes
            .filter(|n| *n <= MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES)
            .ok_or(SessionPlaybackError::MutableInstrumentDiagnostic(
                match policy {
                    RenderConstruction::Interactive => {
                        "interactive runtime exceeds its independent runtime limit"
                    }
                    RenderConstruction::BorrowedPauseSources => {
                        "paused source monitor exceeds its independent runtime limit"
                    }
                    _ => "sampler export runtime exceeds its independent runtime limit",
                },
            ))
    }
    /// Linear owners cannot admit Console commands or predecessor history.
    /// Private CURRENT contains only mutable samplers; an Arrangement without
    /// any compiled generator also cannot create analytic release obligations.
    /// Nonreceivers cannot generate source audio. An unbound authoring bank
    /// is harmless only when its compiled spans are empty.
    /// Keep quote and allocation on the same rule. Interactive and other MIDI
    /// render classes retain their full release and suppression banks.
    pub(super) fn release_capacity_for(revision: &PreparedRevision, linear_export: bool) -> usize {
        if linear_export
            && (revision.requires_control_sampler_sources()
                || revision.arrangement().tracks().iter().all(|track| {
                    !track.receives_source_audio()
                        || (!track.has_mutable_instrument()
                            && track.instrument.as_ref().is_none_or(|bank| {
                                !track.instrument_slot_enabled() && bank.spans.is_empty()
                            }))
                }))
        {
            0
        } else {
            SESSION_RELEASE_CAPACITY
        }
    }
    pub(super) fn new_with_policy(
        revision: Arc<PreparedRevision>,
        linear_arrangement_export: bool,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
    ) -> Result<Self, SessionPlaybackError> {
        if revision.requires_control_sampler_sources() {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "sampler requires private offline export resources",
            ));
        }
        Self::new_with_policy_scoped(revision, linear_arrangement_export, resources)
    }
    /// Construct ordinary mixed playback with the exact resource set used by its compiler.
    /// Leases are allocated on control and then owned by each actual mutable runtime.
    pub fn new_with_device_resources(
        revision: Arc<PreparedRevision>,
        resources: &crate::native_device_resources::PreparedDeviceResources,
    ) -> Result<Self, SessionPlaybackError> {
        if revision.resource_scope.is_some() {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "private sampler scope is not an ordinary resource set",
            ));
        }
        Self::new_with_policy_scoped(revision, false, Some(resources))
    }

    /// Construct an unused interactive candidate with an existing launched loop.
    /// Control owns construction/admission; callback inheritance supplies its actual clock.
    pub(crate) fn new_section_candidate(
        revision: Arc<PreparedRevision>,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        region: hex_project::LoopRegion,
    ) -> Result<Self, SessionPlaybackError> {
        Self::section_runtime_allowance(&revision, region)?;
        Self::new_with_policy_and_loop(revision, false, Some(resources), Some(region))
    }

    pub(super) fn new_with_policy_scoped(
        revision: Arc<PreparedRevision>,
        linear_arrangement_export: bool,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
    ) -> Result<Self, SessionPlaybackError> {
        Self::new_with_policy_scoped_and_loop(revision, linear_arrangement_export, resources, None)
    }

    pub(super) fn new_with_policy_and_loop(
        revision: Arc<PreparedRevision>,
        linear_arrangement_export: bool,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
        transient_loop: Option<hex_project::LoopRegion>,
    ) -> Result<Self, SessionPlaybackError> {
        if revision.requires_control_sampler_sources() {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "sampler requires private offline export resources",
            ));
        }
        Self::new_with_policy_scoped_and_loop(
            revision,
            linear_arrangement_export,
            resources,
            transient_loop,
        )
    }

    /// Construct an offline finite source bounce. Source-loop occurrences use
    /// the same bounded query/render path as Arrangement playback. Transport
    /// wrapping and Session commands remain disabled, as in linear export.
    /// The exporter owns the declared output window and finite publication;
    /// this constructor admits its size before any runtime allocation.
    pub fn new_finite_arrangement_bounce(
        revision: Arc<PreparedRevision>,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
        frames: u64,
    ) -> Result<Self, SessionPlaybackError> {
        Self::new_finite_bounce(
            revision,
            resources,
            frames,
            RenderConstruction::FiniteBounce,
        )
    }

    /// Finite bounce whose caller supplies independently prepared foreign
    /// processors for every render, including preroll and latency drain.
    /// The processors receive authored automation on the Arrangement clock.
    pub fn new_finite_arrangement_bounce_with_foreign(
        revision: Arc<PreparedRevision>,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
        frames: u64,
    ) -> Result<Self, SessionPlaybackError> {
        Self::new_finite_bounce(
            revision,
            resources,
            frames,
            RenderConstruction::FiniteForeignBounce,
        )
    }

    pub(super) fn new_finite_bounce(
        revision: Arc<PreparedRevision>,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
        frames: u64,
        policy: RenderConstruction,
    ) -> Result<Self, SessionPlaybackError> {
        if frames == 0 || frames > MAX_FINITE_BOUNCE_FRAMES {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "source bounce exceeds its finite frame limit",
            ));
        }
        if revision.requires_control_sampler_sources() {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "sampler requires private offline export resources",
            ));
        }
        Self::new_with_render_policy(revision, policy, resources, None)
    }

    pub(super) fn new_with_policy_scoped_and_loop(
        revision: Arc<PreparedRevision>,
        linear_arrangement_export: bool,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
        transient_loop: Option<hex_project::LoopRegion>,
    ) -> Result<Self, SessionPlaybackError> {
        Self::new_with_render_policy(
            revision,
            if linear_arrangement_export {
                RenderConstruction::LinearExport
            } else {
                RenderConstruction::Interactive
            },
            resources,
            transient_loop,
        )
    }

    pub(super) fn new_with_render_policy(
        revision: Arc<PreparedRevision>,
        policy: RenderConstruction,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
        transient_loop: Option<hex_project::LoopRegion>,
    ) -> Result<Self, SessionPlaybackError> {
        Self::new_with_render_policy_and_source_effects(
            revision,
            policy,
            resources,
            transient_loop,
            None,
            &[],
        )
    }

    #[cfg(test)]
    pub(crate) fn test_with_source_effects(
        revision: Arc<PreparedRevision>,
        recipes: &[crate::source_effect_stage::PreparedSourceEffects],
    ) -> Result<Self, SessionPlaybackError> {
        Self::new_with_render_policy_and_source_effects(
            revision,
            RenderConstruction::Interactive,
            None,
            None,
            Some(recipes),
            &[],
        )
    }

    pub(super) fn new_with_render_policy_and_source_effects(
        revision: Arc<PreparedRevision>,
        policy: RenderConstruction,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
        transient_loop: Option<hex_project::LoopRegion>,
        recipe_override: Option<&[crate::source_effect_stage::PreparedSourceEffects]>,
        monitor_effects: &[PausedMonitorForeignBinding],
    ) -> Result<Self, SessionPlaybackError> {
        let arrangement = revision.arrangement();
        let recipes = recipe_override.unwrap_or(&arrangement.source_effects);
        let linear_arrangement_export = !matches!(
            policy,
            RenderConstruction::Interactive | RenderConstruction::BorrowedPauseSources
        );
        let lacks_foreign_renderer = linear_arrangement_export
            && !matches!(
                policy,
                RenderConstruction::FiniteForeignBounce | RenderConstruction::LinearForeignExport
            );
        let chain_has_foreign_automation = arrangement
            .tracks
            .iter()
            .flat_map(|track| track.device_chain.iter().chain(&track.foreign_instrument))
            .chain(
                arrangement
                    .return_buses
                    .iter()
                    .flat_map(|bus| bus.device_chain.iter()),
            )
            .chain(arrangement.main_device_chain.iter())
            .any(|device| device.automation.foreign().is_some());
        if lacks_foreign_renderer
            && (chain_has_foreign_automation || !revision.foreign_automation.is_empty())
        {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "offline vst3 automation requires a private bounce renderer",
            ));
        }
        if chain_has_foreign_automation
            && transient_loop.is_some_and(|region| Some(region) != arrangement.loop_region())
        {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "vst3 automation requires the prepared arrangement loop",
            ));
        }
        if transient_loop.is_some() && !revision.foreign_automation.admits_loop(transient_loop) {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "audition loop exceeds the prepared vst3 automation capacity",
            ));
        }
        let foreign_arrangement = if policy == RenderConstruction::BorrowedPauseSources {
            foreign_arrangement::ForeignArrangement::default()
        } else {
            foreign_arrangement::ForeignArrangement::prepare(&revision)?
        };
        if lacks_foreign_renderer && !foreign_arrangement.is_empty() {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "vst3 instruments require interactive arrangement playback",
            ));
        }
        if revision.device_resource_scope != resources.map(|resources| resources.id()) {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "device resource set differs from prepared revision",
            ));
        }
        // Linear export with scoped resources or source effects, and every finite bounce,
        // reserve before allocation and check actual runtime storage below.
        let linear_resource_allowance = if (linear_arrangement_export
            && (resources.is_some() || !recipes.is_empty()))
            || matches!(
                policy,
                RenderConstruction::FiniteBounce | RenderConstruction::FiniteForeignBounce
            ) {
            Some(Self::linear_export_runtime_allowance(&revision)?)
        } else {
            None
        };
        let source_effects =
            crate::source_effect_stage::SourceEffectStages::prepare(arrangement, recipes)
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        let arrangement_tracks = revision.arrangement().tracks();
        let session_tracks = revision.session().tracks();
        if arrangement_tracks.len() != session_tracks.len()
            || arrangement_tracks
                .iter()
                .zip(session_tracks)
                .any(|(arrangement, session)| arrangement.canonical_track_id() != Some(session.id))
        {
            return Err(SessionPlaybackError::RevisionTrackMismatch);
        }
        if !linear_arrangement_export
            && transient_loop.is_none()
            && let Some(error) = revision.session().periodic_tempo_error()
        {
            return Err(SessionPlaybackError::SessionTempoUnavailable(error));
        }
        let periodic_tempo = if let Some(region) = transient_loop {
            if linear_arrangement_export {
                return Err(SessionPlaybackError::InvalidCommand);
            }
            Some(
                revision
                    .session()
                    .section_tempo(region)
                    .map_err(SessionPlaybackError::SessionTempoUnavailable)?,
            )
        } else if linear_arrangement_export {
            None
        } else {
            revision.session().periodic_tempo()
        };
        let midi_admission = if let Some(region) = transient_loop {
            let _ = Self::section_runtime_allowance(&revision, region)?;
            let base = preroll::arrangement_runtime_storage_preflight_bytes(&revision)
                .ok_or(SessionPlaybackError::Allocation)?;
            revision
                .session()
                .prepare_section_admission(
                    crate::MidiTiming::max_micro_bpm(&base_timing_for(
                        revision.session(),
                        periodic_tempo,
                    )),
                    MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES
                        .checked_sub(base)
                        .ok_or(SessionPlaybackError::Allocation)?,
                )
                .map_err(|error| SessionPlaybackError::MutableInstrumentDiagnostic(error.0))?
        } else {
            None
        };

        let mut source_voice_envelopes = [0_u16; MAX_TRACKS];
        let source_routing = revision.source_routing();
        for (index, track) in arrangement_tracks.iter().enumerate() {
            if source_routing.source(index).is_none() {
                continue;
            }
            let id = track
                .canonical_track_id()
                .ok_or(SessionPlaybackError::RevisionTrackMismatch)?;
            let console_voices = midi_admission
                .as_ref()
                .map_or(0, |admission| admission.track_voice_envelope(id));
            let voices = source_routing
                .contributor_voice_envelope(index)
                .max(console_voices);
            source_voice_envelopes[index] = u16::try_from(voices)
                .map_err(|_| SessionPlaybackError::MutableInstrumentRuntime)?;
        }
        if !linear_arrangement_export
            && let Some(region) = transient_loop
                .or_else(|| revision.arrangement().loop_region())
                .filter(|region| region.enabled())
        {
            for (receiver_index, track) in arrangement_tracks.iter().enumerate() {
                let id = track
                    .canonical_track_id()
                    .ok_or(SessionPlaybackError::RevisionTrackMismatch)?;
                let Some(factory) = revision.session().mutable_instrument_factory(id) else {
                    continue;
                };
                if source_routing.is_shared(receiver_index) {
                    if source_routing.receiver_index(receiver_index) != Some(receiver_index) {
                        continue;
                    }
                    let contributor_indices = source_routing.contributors(receiver_index);
                    let mut contributors = Vec::new();
                    contributors
                        .try_reserve_exact(contributor_indices.len())
                        .map_err(|_| SessionPlaybackError::Allocation)?;
                    let mut contributor_voices = Vec::new();
                    contributor_voices
                        .try_reserve_exact(contributor_indices.len())
                        .map_err(|_| SessionPlaybackError::Allocation)?;
                    for &contributor in contributor_indices {
                        let index = usize::from(contributor);
                        let contributor_track = arrangement_tracks
                            .get(index)
                            .ok_or(SessionPlaybackError::RevisionTrackMismatch)?;
                        let voices = if contributor_track.source_input_enabled() {
                            contributors.push(contributor_track);
                            transport_loop_admission::admit_track(
                                contributor_track,
                                region,
                                factory.max_release_tail_frames(),
                                factory.max_events_per_block(),
                                factory.max_active_occurrences(),
                                false,
                            )?
                        } else {
                            0
                        };
                        contributor_voices.push((index, voices));
                    }
                    transport_loop_admission::admit_tracks(
                        &contributors,
                        region,
                        factory.max_release_tail_frames(),
                        factory.max_events_per_block(),
                        factory.max_active_occurrences(),
                    )?;
                    let mut reserved_voices = 0usize;
                    for (index, loop_voices) in contributor_voices {
                        let voices = usize::from(source_voice_envelopes[index]).max(loop_voices);
                        source_voice_envelopes[index] = u16::try_from(voices)
                            .map_err(|_| SessionPlaybackError::MutableInstrumentRuntime)?;
                        reserved_voices = reserved_voices
                            .checked_add(voices)
                            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                    }
                    if reserved_voices > factory.max_active_occurrences() {
                        return Err(SessionPlaybackError::MutableInstrumentLoopDensity);
                    }
                } else if track.has_mutable_instrument() {
                    let loop_voices = transport_loop_admission::admit_track(
                        track,
                        region,
                        factory.max_release_tail_frames(),
                        factory.max_events_per_block(),
                        factory.max_active_occurrences(),
                        factory.steals_releasing_voices(),
                    )?;
                    source_voice_envelopes[receiver_index] = u16::try_from(
                        usize::from(source_voice_envelopes[receiver_index]).max(loop_voices),
                    )
                    .map_err(|_| SessionPlaybackError::MutableInstrumentRuntime)?;
                }
            }
        }

        let release_capacity = Self::release_capacity_for(&revision, linear_arrangement_export);
        let mut routes = Vec::new();
        routes
            .try_reserve_exact(arrangement_tracks.len())
            .map_err(|_| SessionPlaybackError::Allocation)?;
        for track in arrangement_tracks {
            routes.push(TrackRoute {
                id: track
                    .canonical_track_id()
                    .ok_or(SessionPlaybackError::RevisionTrackMismatch)?,
                owner: RouteOwner::Arrangement,
                pending: None,
                current_incarnation: 0,
                current_first_frame: false,
                retired_browser_start: None,
                audio_release: None,
            });
        }
        crate::mutable_instrument::validate_prepared_graph_budget(
            revision.arrangement(),
            revision.session(),
        )
        .map_err(SessionPlaybackError::from)?;
        if revision.session().has_mutable_instruments() {
            crate::mutable_instrument::host_storage_upper_bound(MAX_TRACKS)
                .ok_or(SessionPlaybackError::MutableInstrumentRuntime)?;
        }
        let mut mutable_instruments = Vec::new();
        mutable_instruments
            .try_reserve_exact(arrangement_tracks.len())
            .map_err(|_| SessionPlaybackError::Allocation)?;
        if mutable_instruments.capacity() > MAX_TRACKS {
            return Err(SessionPlaybackError::MutableInstrumentRuntime);
        }
        for track in arrangement_tracks {
            let id = track
                .canonical_track_id()
                .ok_or(SessionPlaybackError::RevisionTrackMismatch)?;
            let runtime = revision
                .session()
                .mutable_instrument_factory(id)
                .filter(|_| policy != RenderConstruction::BorrowedPauseSources)
                .map(|factory| {
                    MutableInstrumentTrackRuntime::new(
                        factory,
                        revision.arrangement().sample_rate(),
                    )
                })
                .transpose()
                .map_err(SessionPlaybackError::from)?;
            let mut runtime = runtime;
            if let Some(runtime) = runtime.as_mut() {
                if let Some((identity, bypassed, bypass_automation, prepared)) =
                    revision.session().mutable_midi_processor(id)
                {
                    let stage = runtime.prepare_midi_processor_with_bypass_and_automation(
                        identity,
                        prepared,
                        bypassed,
                        bypass_automation.cloned(),
                    )?;
                    runtime.install_prepared_midi_processor(stage);
                }
                if let Some(modulation) = revision.session().instrument_modulation(id) {
                    runtime.install_modulation(modulation)?;
                }
                if track.source_id().is_some() && !revision.requires_control_sampler_sources() {
                    runtime.enable_source_live();
                }
                runtime.resources = resources
                    .map(|resources| resources.lease_on_control(id))
                    .transpose()
                    .map_err(|_| SessionPlaybackError::MutableInstrumentRuntime)?
                    .flatten();
                runtime.expression_identity = track.instrument_id;
            }
            mutable_instruments.push(runtime);
        }
        let mut mutable_events = Vec::new();
        mutable_events
            .try_reserve_exact(crate::mutable_instrument::MAX_MUTABLE_EVENTS_PER_QUERY)
            .map_err(|_| SessionPlaybackError::Allocation)?;
        if mutable_events.capacity() > crate::mutable_instrument::MAX_MUTABLE_EVENTS_PER_QUERY {
            return Err(SessionPlaybackError::MutableInstrumentRuntime);
        }
        let mut route_scratch = Vec::new();
        route_scratch
            .try_reserve_exact(routes.len())
            .map_err(|_| SessionPlaybackError::Allocation)?;
        route_scratch.extend_from_slice(&routes);

        let mut device_chains = Vec::new();
        device_chains
            .try_reserve_exact(arrangement_tracks.len())
            .map_err(|_| SessionPlaybackError::Allocation)?;
        for track in arrangement_tracks {
            let chain = if monitor_effects.is_empty() {
                track
                    .new_device_runtime()
                    .map_err(|_| SessionPlaybackError::DeviceRuntime)?
            } else {
                paused_track_monitor::build_monitor_chain(&track.device_chain, monitor_effects)?
            };
            device_chains.push(chain);
        }
        let return_buses = revision.arrangement().return_buses();
        let mut return_chains = Vec::new();
        return_chains
            .try_reserve_exact(return_buses.len())
            .map_err(|_| SessionPlaybackError::Allocation)?;
        let mut return_scratch = Vec::new();
        let mut meter_cells = Vec::new();
        let meter_count = arrangement_tracks
            .len()
            .checked_add(return_buses.len())
            .ok_or(SessionPlaybackError::Allocation)?;
        meter_cells
            .try_reserve_exact(meter_count)
            .map_err(|_| SessionPlaybackError::Allocation)?;
        for track in arrangement_tracks {
            let id = track
                .canonical_track_id()
                .ok_or(SessionPlaybackError::UnknownTrack)?;
            meter_cells.push(meter_capture::Cell::new(OutputCaptureId::Track(id)));
        }
        for bus in return_buses {
            meter_cells.push(meter_capture::Cell::new(OutputCaptureId::Return(bus.id)));
        }
        meter_capture::sort(&mut meter_cells);
        return_scratch
            .try_reserve_exact(return_buses.len())
            .map_err(|_| SessionPlaybackError::Allocation)?;
        for bus in return_buses {
            return_chains.push(paused_track_monitor::build_monitor_chain(
                &bus.device_chain,
                monitor_effects,
            )?);
            return_scratch.push([[0.0; 2]; 256]);
        }
        let main_chain = if monitor_effects.is_empty() {
            revision
                .arrangement()
                .new_main_device_runtime()
                .map_err(|_| SessionPlaybackError::DeviceRuntime)?
        } else {
            paused_track_monitor::build_monitor_chain(
                &revision.arrangement().main_device_chain,
                monitor_effects,
            )?
        };
        let return_effect_tails = ReturnEffectTailBank::new()?;
        let mut tail_groups = Vec::new();
        tail_groups
            .try_reserve_exact(SESSION_TAIL_GROUP_CAPACITY)
            .map_err(|_| SessionPlaybackError::Allocation)?;
        tail_groups.resize_with(SESSION_TAIL_GROUP_CAPACITY, || None);
        let mut tail_mutable_instruments = Vec::new();
        tail_mutable_instruments
            .try_reserve_exact(SESSION_TAIL_GROUP_CAPACITY)
            .map_err(|_| SessionPlaybackError::Allocation)?;
        tail_mutable_instruments.resize_with(SESSION_TAIL_GROUP_CAPACITY, || None);
        let mut tail_suffix_starts = Vec::new();
        tail_suffix_starts
            .try_reserve_exact(SESSION_TAIL_GROUP_CAPACITY)
            .map_err(|_| SessionPlaybackError::Allocation)?;
        tail_suffix_starts.resize(SESSION_TAIL_GROUP_CAPACITY, 0);
        let mut tail_suffix_matrices = Vec::new();
        tail_suffix_matrices
            .try_reserve_exact(SESSION_TAIL_GROUP_CAPACITY)
            .map_err(|_| SessionPlaybackError::Allocation)?;
        tail_suffix_matrices.resize(SESSION_TAIL_GROUP_CAPACITY, None);
        let mut tail_mixes = Vec::new();
        tail_mixes
            .try_reserve_exact(SESSION_TAIL_GROUP_CAPACITY)
            .map_err(|_| SessionPlaybackError::Allocation)?;
        tail_mixes.resize(
            SESSION_TAIL_GROUP_CAPACITY,
            crate::PreparedTrackMix::identity(),
        );

        let mut releases = Vec::new();
        releases
            .try_reserve_exact(release_capacity)
            .map_err(|_| SessionPlaybackError::Allocation)?;
        let mut release_scratch = Vec::new();
        release_scratch
            .try_reserve_exact(release_capacity)
            .map_err(|_| SessionPlaybackError::Allocation)?;
        let mut retained_contexts = Vec::new();
        retained_contexts
            .try_reserve_exact(crate::shared_analytic::MAX_RETAINED_SHARED_CONTEXTS)
            .map_err(|_| SessionPlaybackError::Allocation)?;
        retained_contexts.resize_with(crate::shared_analytic::MAX_RETAINED_SHARED_CONTEXTS, || {
            None
        });
        let mut context_lease_plan = Vec::new();
        context_lease_plan
            .try_reserve_exact(crate::shared_analytic::MAX_RETAINED_SHARED_CONTEXTS)
            .map_err(|_| SessionPlaybackError::Allocation)?;

        let analytic_continuations = reserve_analytic_continuations()?;
        let analytic_continuation_scratch = reserve_analytic_continuations()?;

        let mut suppressions = Vec::new();
        suppressions
            .try_reserve_exact(release_capacity)
            .map_err(|_| SessionPlaybackError::Allocation)?;
        let mut suppression_scratch = Vec::new();
        suppression_scratch
            .try_reserve_exact(release_capacity)
            .map_err(|_| SessionPlaybackError::Allocation)?;

        let compensation = revision
            .arrangement()
            .signal_graph
            .as_ref()
            .filter(|graph| graph.needs_runtime())
            .map(|graph| crate::signal_graph::SignalRuntime::new(Arc::clone(graph)))
            .transpose()
            .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
        if compensation.is_none() && !foreign_arrangement.is_empty() {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        // Resident Arrangement and eligible Session audio share this window.
        // Generic streamed providers retain their original per-frame lookups.
        let grouped_windows = compensation
            .as_ref()
            .map_or(0, |runtime| runtime.graph.grouped_tail_windows());
        let mut grouped_tail_scratch = Vec::new();
        grouped_tail_scratch
            .try_reserve_exact(grouped_windows)
            .map_err(|_| SessionPlaybackError::Allocation)?;
        grouped_tail_scratch.resize(grouped_windows, [[0.0; 2]; 256]);
        let mut resident_source_scratch = Vec::new();
        if compensation
            .as_ref()
            .is_some_and(|runtime| runtime.graph.needs_upstream_frame_routing())
        {
            resident_source_scratch
                .try_reserve_exact(arrangement_tracks.len())
                .map_err(|_| SessionPlaybackError::Allocation)?;
            resident_source_scratch.resize(arrangement_tracks.len(), [[0.0; 2]; 256]);
        }
        let scalar_automation = revision
            .scalar_automation
            .as_deref()
            .map(crate::scalar_automation::StateSet::new)
            .transpose()
            .map_err(|_| SessionPlaybackError::Allocation)?
            .map(Box::new);
        let analytic_import = analytic_import::ImportPlan::new()?;
        let current_sampler_keyboards = Vec::new();
        let current_route_cut_scratch = Vec::new();
        let native_parameter_state = (revision.native_parameter_input_target().is_some()
            || scalar_automation.is_some())
        .then(|| {
            Box::new(native_parameter_input::State {
                scalar: scalar_automation,
                ..Default::default()
            })
        });
        if let Some(allowance) = linear_resource_allowance {
            let actual = preroll::RuntimeStorage {
                live_expression: false,
                computer_keyboard: None,
                native_parameter_state: native_parameter_state.is_some(),
                scalar_automation: native_parameter_state
                    .as_deref()
                    .is_some_and(|state| state.scalar.is_some()),
                compensation: compensation.as_ref(),
                main_chain: &main_chain,
                current_sampler_keyboards: &current_sampler_keyboards,
                revision: &revision,
                midi_admission: midi_admission.as_ref(),
                analytic_import: &analytic_import,
                source_effects: &source_effects,
                device_chains: &device_chains,
                return_chains: &return_chains,
                return_effect_tails: &return_effect_tails,
                mutable_instruments: &mutable_instruments,
                foreign_arrangement: &foreign_arrangement,
                tail_groups: &tail_groups,
                tail_mutable_instruments: &tail_mutable_instruments,
                routes: routes.capacity(),
                route_scratch: route_scratch.capacity(),
                current_route_cut_scratch: current_route_cut_scratch.capacity(),
                return_scratch: return_scratch.capacity(),
                resident_source_scratch: resident_source_scratch.capacity(),
                grouped_tail_scratch: grouped_tail_scratch.capacity(),
                meter_cells: meter_cells.capacity(),
                mutable_events: mutable_events.capacity(),
                tail_mixes: tail_mixes.capacity(),
                tail_suffix_starts: tail_suffix_starts.capacity(),
                tail_suffix_matrices: tail_suffix_matrices.capacity(),
                releases: releases.capacity(),
                release_scratch: release_scratch.capacity(),
                retained_contexts: retained_contexts.capacity(),
                context_lease_plan: context_lease_plan.capacity(),
                analytic_continuations: analytic_continuations.capacity(),
                analytic_continuation_scratch: analytic_continuation_scratch.capacity(),
                suppressions: suppressions.capacity(),
                suppression_scratch: suppression_scratch.capacity(),
            }
            .bytes();
            if actual.is_none_or(|bytes| bytes > allowance) {
                return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                    "device resource export runtime exceeds its checked allowance",
                ));
            }
        }
        let stream_miss_fades = crate::StreamMissFades::new(revision.arrangement().sample_rate());
        let mut track_faders = [track_fader::TrackFader::new([1.0; 2]); MAX_TRACKS];
        for (fader, track) in track_faders.iter_mut().zip(arrangement_tracks) {
            *fader = track_fader::TrackFader::new(track.mix_at(0).channel_gain());
        }
        let authored_clock_epoch = revision.authored_clock_epoch;
        Ok(Self {
            live_input: LiveInputState {
                live_expression: None,
                computer_keyboard: None,
                paused_source_monitor: None,
                defer_paused_source_monitor: false,
                current_sampler_keyboards,
                current_sampler_keyboard_epoch: 0,
                current_sampler_keyboard_revoked: 0,
            },
            capture_gain: CaptureGainState {
                capture_runtime: capture::next_runtime()?,
                capture_epoch: 0,
                gain_recording_override: None,
                live_gain: gain_recording::LiveGain::default(),
                mixer_recording: gain_recording::LiveMixerState::default(),
            },
            native_input: NativeInputState {
                native_parameter_state,
                live_native_input: native_parameter_input::InlineTransient::default(),
            },
            compensation,
            telemetry: TelemetryState {
                device_metering: false,
                render_work: Default::default(),
                meter_cells,
            },
            revision,
            aux_routers: AuxRoutingState {
                processor_midi_router: None,
                multi_output_router: None,
                browser_audition: Default::default(),
                stream_miss_fades,
            },
            midi_admission,
            clocks: TransportClocks {
                authored_epoch: authored_clock_epoch,
                periodic_tempo,
                anchor: None,
                interactive_start_frame: None,
                interactive_onset_floor: None,
                historical_floor: None,
                route_historical_floors: [None; MAX_TRACKS],
                performance_frame: 0,
                arrangement_frame: 0,
                arrangement_loop_pass: 0,
                playing: false,
            },
            route_state: RouteState {
                routes,
                transitions: Box::default(),
                track_faders,
                pending_shared_chase: None,
                pending_scene_follow: None,
                pending_shared_live: None,
                source_voice_envelopes,
                releases,
                release_capacity,
                release_order: 0,
                suppressions,
                generation: 0,
            },
            scratch: TransactionScratch {
                live_gain: gain_recording::LiveGain::default(),
                mixer_recording: gain_recording::LiveMixerState::default(),
                routes: route_scratch,
                track_faders,
                returns: return_scratch,
                resident_sources: resident_source_scratch,
                current_route_cut: current_route_cut_scratch,
                releases: release_scratch,
                analytic_continuations: analytic_continuation_scratch,
                release_order: 0,
                suppressions: suppression_scratch,
                return_fade: None,
            },
            source_effects,
            device_chains,
            return_chains,
            main_chain,
            render_scratch: Some(Box::new(RenderScratch::zeroed(grouped_tail_scratch))),
            return_effect_tails,
            mutable_instruments,
            foreign_arrangement,
            analytic_state: AnalyticContinuationState {
                mutable_onsets: MutableOnsetBuffer::default(),
                mutable_events,
                retained_contexts,
                context_lease_plan,
                analytic_continuations,
                analytic_import,
            },
            tails: DetachedTailBank {
                groups: tail_groups,
                track_ids: [None; SESSION_TAIL_GROUP_CAPACITY],
                route_sends: [false; SESSION_TAIL_GROUP_CAPACITY],
                has_route_sends: false,
                proven_grouped: [false; SESSION_TAIL_GROUP_CAPACITY],
                mutable_instruments: tail_mutable_instruments,
                receiver_power_off_slots: [None; MAX_TRACKS],
                mixes: tail_mixes,
                suffix_starts: tail_suffix_starts,
                suffix_matrices: tail_suffix_matrices,
                output_active: [false; SESSION_TAIL_GROUP_CAPACITY],
                output_scratch: [false; SESSION_TAIL_GROUP_CAPACITY],
                group_limit: 0,
            },
            spans: Box::new(MidiSpanBuffer::default()),
            handoff_policy: HandoffPolicyState {
                handoff_scratch: Some(handoff::HandoffScratch::new_boxed()),
                transient_loop,
                monitor_source_releases: false,
                stopped_input: None,
                linear_arrangement_export,
                current_sampler_console: false,
                candidate_admission_open: true,
                require_continuous_insert: false,
                hosted_move: None,
                foreign_continuation: None,
                live_restart: false,
            },
            device_transitions: DeviceTransitionState {
                native_removal: None,
                main_pass_delay: None,
                return_fade: None,
            },
        })
    }
}

/// These tables never grow, shrink, swap ownership or allocate in handoff or
/// rendering. Refusal/destruction of their storage belongs to control.
fn reserve_analytic_continuations()
-> Result<Vec<Option<hex_lattice::analytic::AnalyticContinuation>>, SessionPlaybackError> {
    let mut slots = Vec::new();
    slots
        .try_reserve_exact(MAX_TRACKS)
        .map_err(|_| SessionPlaybackError::Allocation)?;
    if slots.capacity() != MAX_TRACKS {
        return Err(SessionPlaybackError::Allocation);
    }
    slots.resize(MAX_TRACKS, None);
    Ok(slots)
}
