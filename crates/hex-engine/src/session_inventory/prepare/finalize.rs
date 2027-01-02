//! Session cell compilation, routed clip assembly, and inventory finalization.
use super::*;
use crate::audio_transform::AudioTransformPreparation;

pub(super) struct FinalizeSessionInputs<'a, 'p> {
    pub(super) transforms: Option<&'p AudioTransformPreparation>,
    pub(super) project: &'a Project,
    pub(super) previous: Option<&'p PreparedSessionInventory>,
    pub(super) can_reuse: bool,
    pub(super) sine_table: Arc<SineTable>,
    pub(super) timing: PreparedTempoMap,
    pub(super) periodic_tempo: Option<PreparedPeriodicSessionTempo>,
    pub(super) periodic_tempo_error: Option<crate::PreparedTempoError>,
    pub(super) source_admission_max_micro_bpm: u64,
    pub(super) routed_plan: RoutedMidiPlan,
    pub(super) shared_contexts: Arc<crate::shared_analytic::SharedAnalyticContextTable>,
    pub(super) instrument_configs: Vec<PreparedTrackInstrumentConfig>,
    pub(super) instrument_track_indices: BTreeMap<TrackId, usize>,
    pub(super) instrument_automation_storage_bytes: usize,
    pub(super) armed_instrument_index: Option<usize>,
    pub(super) midi_bank_bytes: usize,
    pub(super) midi_bank_references: usize,
}

impl PreparedSessionInventory {
    pub(super) fn finalize_prepared<'a>(
        inputs: FinalizeSessionInputs<'a, '_>,
        mut resolve_source: impl FnMut(
            &'a hex_project::Asset,
            u32,
        ) -> Result<PreparedAudioSourceRef<'a>, crate::Invalid>,
    ) -> Result<Self, crate::Invalid> {
        let FinalizeSessionInputs {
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
            mut instrument_configs,
            instrument_track_indices,
            instrument_automation_storage_bytes,
            armed_instrument_index,
            mut midi_bank_bytes,
            mut midi_bank_references,
        } = inputs;
        let source_timing = periodic_tempo
            .map_or(SessionTimingView::Canonical(&timing), |periodic| {
                SessionTimingView::Periodic(periodic.view(&timing))
            });
        let mut scenes = Vec::new();
        scenes
            .try_reserve_exact(project.scenes().len())
            .map_err(|_| crate::Invalid("could not reserve Session scene inventory"))?;
        for scene in project.scenes() {
            scenes.push(PreparedSessionScene {
                id: scene.id(),
                name: clone_string(scene.name())?,
                follow_action: scene.follow_action(),
                lead_in: scene_lead_in::prepare(project, scene.id()),
            });
        }

        let mut tracks = Vec::new();
        tracks
            .try_reserve_exact(project.tracks().len())
            .map_err(|_| crate::Invalid("could not reserve Session track inventory"))?;
        let solo = crate::TrackSoloSelection::prepare(project);
        let hierarchy = project.track_hierarchy()?;
        for (index, track) in project.tracks().iter().enumerate() {
            tracks.push(PreparedSessionTrack {
                id: track.id(),
                name: clone_string(track.name())?,
                gain: track.gain(),
                balance: track.balance(),
                muted: track.muted(),
                soloed: solo.effectively_soloed(index)?,
                subtree_end: hierarchy.rows()[index].subtree_range().end,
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
        let mut neutral_peak_budget = hex_project::MAX_AUDIO_DOMAIN_FRAMES;
        let mut musical_peak_limit = None;
        let mut local_transforms = None;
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

        let clip_follows = clip_follow::prepare(project);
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
                    if let Some(range) = clip.loop_range()
                        && let Some(period) = range.period()
                    {
                        crate::session_playback::recording_clock::AudioCycle::at(
                            &source_timing,
                            hex_project::BeatTime::ZERO,
                            period,
                            range.start()..range.end(),
                            0,
                        )?;
                    }
                    let retained_source =
                        cached.map_or_else(|| source.clone(), |old| old.source.clone());
                    let placement = if let Some(body) = clip.placement() {
                        let transforms = transforms.unwrap_or_else(|| {
                            local_transforms.get_or_insert_with(
                                AudioTransformPreparation::new_uncached_on_control,
                            )
                        });
                        let mut program = crate::compile::compile_console_placement(
                            project,
                            body,
                            transforms,
                            &mut resolve_source,
                            &mut musical_peak_limit,
                            &mut neutral_peak_budget,
                        )?;
                        program.cycle = clip.placement_cycle(project.tempo_map())?;
                        let prior = cached
                            .and_then(|clip| clip.placement.as_ref())
                            .filter(|old| old.same_reads(&program));
                        Some(prior.cloned().unwrap_or_else(|| Arc::new(program)))
                    } else {
                        None
                    };
                    contains_streamed_sources |=
                        placement.as_ref().map_or(is_streamed, |p| p.streamed);
                    let prepared = PreparedSessionAudioClip {
                        placement,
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
                    audio_clips.push(prepared);
                    PreparedSessionCellContent::Audio(clip.id())
                }
            };
            cells.push(PreparedSessionCell {
                track: cell.track(),
                scene: cell.scene(),
                content,
                follow: cell
                    .content()
                    .clip_id()
                    .and_then(|clip| clip_follows.get(&clip).cloned()),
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
            let projected = project
                .track(destination)
                .ok_or(crate::Invalid("routed Session MIDI track is missing"))?
                .kind()
                .routed_session_clip(clip)
                .map_err(|e| crate::Invalid(e.0))?;
            let prepared = prepare_clip(
                destination,
                cell,
                &projected,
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
                    authored_limits: config
                        .mutable_limits
                        .ok_or(crate::Invalid("mutable instrument limits are missing"))?,
                    automation: config.automation.take(),
                    track: config.track,
                    factory,
                    midi_processors: std::mem::take(&mut config.midi_processors),
                    source_midi_processors: std::mem::take(&mut config.source_midi_processors),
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
            has_clip_follows: !clip_follows.is_empty(),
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
pub(in crate::session_inventory) fn arrangement_midi_envelope(
    track: &crate::Track,
) -> Result<(usize, usize, usize), crate::Invalid> {
    let Some(instrument) = &track.instrument else {
        return Ok((0, 0, 0));
    };
    let envelope = crate::midi_compile::envelope(instrument.spans.iter())?;
    Ok((envelope.voices, envelope.onsets, envelope.events))
}

pub(in crate::session_inventory) fn work_for(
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

pub(in crate::session_inventory) fn clone_string(value: &str) -> Result<String, crate::Invalid> {
    let mut result = String::new();
    result
        .try_reserve_exact(value.len())
        .map_err(|_| crate::Invalid("could not reserve Session inventory name"))?;
    result.push_str(value);
    Ok(result)
}

pub(in crate::session_inventory) fn template_error(error: MidiTemplateError) -> crate::Invalid {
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
