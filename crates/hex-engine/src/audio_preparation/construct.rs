use super::*;

impl AudioPreparationCustody {
    pub(super) fn construct_reserved_on_control(
        &mut self,
        project: &hex_project::Project,
        inputs: Option<OwnedAudioInputs>,
        stages: Stages,
        reserved: ReservedStages,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> AudioPreparationToken {
        let ReservedStages {
            slots,
            capacity,
            next,
            signal_graph,
        } = reserved;
        let Stages {
            include_session,
            assemble_session,
            assemble_arrangement,
            assemble_tracks,
            assemble_returns,
            assemble_preview,
            assemble_project,
            assemble_revision,
        } = stages;
        // Vacant destination validated above. Fixed moves only; no owner dropped.
        self.slots = slots;
        self.bank = inputs;
        self.incarnation = next;
        self.capacity = capacity;
        self.phase = AudioPreparationPhase::Constructing;

        let result = catch_unwind(AssertUnwindSafe(|| {
            self.construct(project, cancel)?;
            if assemble_arrangement {
                self.arrangement_clips.construct(
                    &mut self.slots,
                    self.bank
                        .as_ref()
                        .ok_or(AudioStorageError::SourceMismatch)?,
                    assemble_tracks,
                    assemble_returns,
                    assemble_preview,
                )?;
            }
            if include_session {
                self.session.construct(
                    self.bank
                        .as_ref()
                        .ok_or(AudioStorageError::SourceMismatch)?,
                )?;

                self.structure.validate(&self.session, true)?;
                self.tempo.construct()?;
                self.shared.construct()?;
                if assemble_session {
                    self.assembly.construct(
                        &mut self.session,
                        &mut self.structure,
                        &mut self.tempo,
                        &mut self.shared,
                        self.bank
                            .as_ref()
                            .ok_or(AudioStorageError::SourceMismatch)?,
                    )?;
                }
            }
            if assemble_project {
                self.arrangement_clips.construct_root(&mut self.shared)?;
                if signal_graph {
                    self.arrangement_clips.prepare_signal_graph(project)?;
                }
            }
            if assemble_project {
                self.arrangement_clips.validate_root_sources(
                    &self.slots,
                    self.bank
                        .as_ref()
                        .ok_or(AudioStorageError::SourceMismatch)?,
                )?;
            }
            if assemble_revision {
                self.revision.construct(
                    &mut self.arrangement_clips,
                    &mut self.assembly,
                    crate::PreparedSourceRouting::prepare(project)
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                )?;
            }

            let view = self.revision.storage_view()?;
            if assemble_revision {
                let bank = self
                    .bank
                    .as_ref()
                    .ok_or(AudioStorageError::SourceMismatch)?;
                self.arrangement_clips.validate_root_sources_at(
                    &self.slots,
                    bank,
                    view.arrangement,
                )?;
                self.assembly.validate_pairs_at(bank, view.session)?;
            }
            transformed::check_cancel(cancel)?;
            self.capacity.revision_roots = self.revision.capacity()?;

            self.capacity.arrangement_clips =
                self.arrangement_clips
                    .capacity_at(true, view.arrangement, view.preview)?;

            self.capacity.assembly = self.assembly.capacity_at(true, view.session)?;

            self.capacity.shared = self.shared.observe_at(
                self.arrangement_clips.root_context_at(view.arrangement),
                self.assembly.shared_storage_at(view.session)?,
            )?;
            if include_session && self.capacity.shared.installed_handle_obligations != 3 {
                return Err(AudioStorageError::UnknownStorage);
            }
            if self.current_sampler.metadata().is_some() {
                self.current_sampler.wrap_bank(&mut self.bank)?;
            }
            Ok(())
        }));
        match result {
            Ok(Ok(())) => {
                if include_session {
                    // Infallible ownership-location shift; totals were measured
                    // before bank movement, and the same two buffers moved.
                    self.capacity.tempo.prepared_point_capacity =
                        self.capacity.tempo.copy_point_capacity;
                    self.capacity.tempo.prepared_prefix_capacity =
                        self.capacity.tempo.copy_prefix_capacity;
                    self.capacity.tempo.prepared_backing_bytes =
                        self.capacity.tempo.copy_backing_bytes;
                    self.capacity.tempo.copy_point_capacity = 0;
                    self.capacity.tempo.copy_prefix_capacity = 0;
                    self.capacity.tempo.copy_backing_bytes = 0;
                    self.capacity.shared.installed_handle_obligations = 3;
                }
                self.phase = if include_session {
                    AudioPreparationPhase::ArrangementAndSessionSources
                } else {
                    AudioPreparationPhase::ArrangementSources
                }
            }
            Ok(Err(reason)) => {
                self.reason = Some(reason);
                self.phase = AudioPreparationPhase::Cleaning;
            }
            Err(payload) => {
                self.first_panic = Some(payload); // only possible first invocation
                self.phase = AudioPreparationPhase::FailedIncomplete;
            }
        }
        AudioPreparationToken {
            root: self.root,
            incarnation: next,
        }
    }
    pub(super) fn preflight(
        &self,
        project: &hex_project::Project,
        generation: u64,
        inputs: &OwnedAudioInputs,
        slots: &mut Vec<SourceSlot>,
        capacity: &mut AudioArrangementCapacity,
        resources: ConstructorResources<'_>,
    ) -> Result<u64, AudioStorageError> {
        let effects = resources.effects;
        if let Some(input) = resources.native_input
            && crate::device_automation::native_parameter_input_target(
                project,
                input.device(),
                input.target(),
            )
            .map_err(|_| AudioStorageError::UnsupportedGraph)?
                != input
        {
            return Err(AudioStorageError::SourceMismatch);
        }

        let allow_sampler = resources.sampler.is_some();
        if self.phase != AudioPreparationPhase::Vacant
            || self.bank.is_some()
            || !self.slots.is_empty()
        {
            return Err(AudioStorageError::Capacity);
        }
        let next = self
            .incarnation
            .checked_add(1)
            .ok_or(AudioStorageError::HandleExhausted)?;
        if generation == 0 {
            return Err(AudioStorageError::SourceMismatch);
        }
        validate_constructor_project_with_effects(project, effects)?;
        if allow_sampler
            && inputs
                .sources
                .iter()
                .any(|(_, source)| !matches!(source.kind, SourceKind::Resident(_)))
        {
            return Err(AudioStorageError::UnsupportedGraph);
        }
        if !allow_sampler
            && crate::native_device_resources::current_sampler::validate_project_with_effects(
                project,
                effects.is_some(),
            )?
        {
            return Err(AudioStorageError::UnsupportedGraph);
        }
        let count = project
            .tracks()
            .iter()
            .try_fold(0_usize, |n, t| {
                n.checked_add(
                    crate::audio_transform::arrangement_parts(t, project.tempo_map()).count(),
                )
            })
            .ok_or(AudioStorageError::Overflow)?;
        if inputs
            .owning_handle_count()
            .checked_add(count)
            .and_then(|n| n.checked_add(transformed::transformed_count(project)))
            .ok_or(AudioStorageError::Overflow)?
            > inputs.reservation.handle_obligations
        {
            return Err(AudioStorageError::Capacity);
        }
        slots
            .try_reserve_exact(count)
            .map_err(|_| AudioStorageError::Allocation)?;
        capacity.source_slot_capacity = slots.capacity();
        capacity.source_slot_bytes = slots
            .capacity()
            .checked_mul(mem::size_of::<SourceSlot>())
            .ok_or(AudioStorageError::Overflow)?;
        capacity.previous_slot_backing_bytes = self
            .slots
            .capacity()
            .checked_mul(mem::size_of::<SourceSlot>())
            .ok_or(AudioStorageError::Overflow)?;
        capacity.custodian_inline_bytes = mem::size_of::<Self>();
        capacity.input_container_bytes = inputs
            .capacity
            .source_container_bytes
            .checked_add(inputs.capacity.alias_container_bytes)
            .ok_or(AudioStorageError::Overflow)?;
        // Empty retained Session Vec backings still belong to this root even
        // when a later opt-in request compiles Arrangement sources only.
        capacity.session = self.session.retained_capacity()?;
        capacity.structure = self.structure.observe()?;
        capacity.tempo = self.tempo.observe(false)?;
        capacity.shared = self.shared.observe_at(
            self.arrangement_clips.root_context(),
            self.assembly.shared_storage()?,
        )?;
        capacity.assembly = self.assembly.capacity(false)?;
        capacity.arrangement_clips = self.arrangement_clips.capacity(false)?;
        capacity.revision_roots = self.revision.capacity()?;
        for (index, (_, source)) in inputs.sources.iter().enumerate() {
            let (payload, overhead) = crate::audio_input_storage::parts(source)?;
            if !inputs.sources[..index]
                .iter()
                .any(|(_, old)| crate::audio_input_storage::same(old, source))
            {
                capacity.declared_source_bytes = capacity
                    .declared_source_bytes
                    .checked_add(payload)
                    .and_then(|n| n.checked_add(overhead))
                    .ok_or(AudioStorageError::Overflow)?;
            }
        }
        let (derived_retained, derived_workspace) = transformed::transformed_audio_quote_for(
            project,
            &|clip| {
                let streamed_reverse = clip.audio_edit().is_some_and(|edit| edit.content_view.is_some())
                    && inputs.sources.iter().find(|(asset, _)| *asset == clip.asset())
                        .is_some_and(|(_, owner)| {
                            matches!(&owner.kind, SourceKind::Streamed(raw)
                                if transformed::streamed_reverse_region(project, clip, raw).is_some())
                        });
                streamed_reverse
                    || transformed::pitched_source_index(project, inputs, clip).is_some()
                    || transformed::repitch_source_index(project, inputs, clip).is_some()
                    || transformed::granular_source_index(project, inputs, clip).is_some()
            },
        )?;
        capacity.declared_source_bytes = capacity
            .declared_source_bytes
            .checked_add(derived_retained)
            .ok_or(AudioStorageError::Overflow)?;
        capacity.native_compiler_workspace_bytes = derived_workspace;
        capacity.retained_stage_bytes = capacity
            .source_slot_bytes
            .checked_add(capacity.custodian_inline_bytes)
            .and_then(|n| n.checked_add(capacity.input_container_bytes))
            .and_then(|n| n.checked_add(capacity.declared_source_bytes))
            .and_then(|n| capacity.session.bytes().ok().and_then(|m| n.checked_add(m)))
            .and_then(|n| {
                capacity
                    .structure
                    .bytes()
                    .ok()
                    .and_then(|m| n.checked_add(m))
            })
            .and_then(|n| capacity.tempo.bytes().ok().and_then(|m| n.checked_add(m)))
            .and_then(|n| capacity.shared.bytes().ok().and_then(|m| n.checked_add(m)))
            .and_then(|n| {
                capacity
                    .assembly
                    .bytes()
                    .ok()
                    .and_then(|m| n.checked_add(m))
            })
            .and_then(|n| {
                n.checked_add(capacity.arrangement_clips.bytes().ok()?)
                    .and_then(|n| n.checked_add(capacity.revision_roots.bytes()))
            })
            .and_then(|n| n.checked_add(inputs.reservation.caller_retained_bytes))
            .ok_or(AudioStorageError::Overflow)?;
        capacity.construction_peak_bytes = capacity
            .retained_stage_bytes
            .checked_add(inputs.reservation.caller_construction_bytes)
            .and_then(|n| n.checked_add(capacity.previous_slot_backing_bytes))
            .and_then(|n| n.checked_add(derived_workspace))
            .ok_or(AudioStorageError::Overflow)?;
        if capacity.retained_stage_bytes > inputs.reservation.max_prepared_data_bytes
            || capacity.construction_peak_bytes > inputs.reservation.max_construction_data_bytes
        {
            return Err(AudioStorageError::ReservationExceeded);
        }
        if effects.is_some() || resources.native_input.is_some() {
            let mut retained = 0usize;
            let mut overlap = 0usize;
            for devices in project
                .tracks()
                .iter()
                .map(|t| t.devices())
                .chain(project.return_tracks().iter().map(|r| r.devices()))
                .chain(std::iter::once(project.main_devices()))
            {
                let (data, scratch) = arrangement_clips::chains::ChainCustody::default()
                    .quote_with_input(devices, project.sample_rate(), resources.native_input)?;
                retained = retained
                    .checked_add(data)
                    .ok_or(AudioStorageError::Overflow)?;
                overlap = overlap
                    .checked_add(scratch)
                    .ok_or(AudioStorageError::Overflow)?;
            }
            if capacity
                .retained_stage_bytes
                .checked_add(retained)
                .is_none_or(|n| n > inputs.reservation.max_prepared_data_bytes)
                || capacity
                    .construction_peak_bytes
                    .checked_add(retained)
                    .and_then(|n| n.checked_add(overlap))
                    .is_none_or(|n| n > inputs.reservation.max_construction_data_bytes)
            {
                return Err(AudioStorageError::ReservationExceeded);
            }
        }
        for track in project.tracks() {
            for (parent, clip, tempo, start) in
                crate::audio_transform::arrangement_parts(track, project.tempo_map())
            {
                let source = inputs
                    .sources
                    .iter()
                    .position(|(id, _)| *id == clip.asset())
                    .ok_or(AudioStorageError::SourceMismatch)?;
                let asset = project
                    .asset(clip.asset())
                    .ok_or(AudioStorageError::SourceMismatch)?;
                let owner = &inputs.sources[source].1;
                if owner.sample_rate() != project.sample_rate()
                    || owner.frames() != asset.playback_frames()
                {
                    return Err(AudioStorageError::SourceMismatch);
                }
                if let SourceKind::Streamed(meta) = &owner.kind
                    && (meta.key().generation() != generation
                        || meta.key().asset() != asset.id()
                        || meta.source_rate() != asset.source_sample_rate()
                        || meta.source_frames() != asset.source_frames()
                        || meta.conversion_version() != asset.conversion_version())
                {
                    return Err(AudioStorageError::SourceMismatch);
                }
                let pitch_source = transformed::pitched_source_index(project, inputs, clip);
                let repitch_source = transformed::repitch_source_index(project, inputs, clip);
                let granular_source = transformed::granular_source_index(project, inputs, clip);
                let derived_source = pitch_source.or(repitch_source).or(granular_source);
                let reverse_view = match &owner.kind {
                    SourceKind::Streamed(raw) => {
                        transformed::streamed_reverse_region(project, clip, raw)
                    }
                    SourceKind::Resident(_) => None,
                };
                let transformed = transformed::requires_transformed_origin(clip)
                    && derived_source.is_none()
                    && reverse_view.is_none();
                if derived_source.is_none() && reverse_view.is_none() {
                    transformed::validate_sources(project, inputs, clip)?;
                }
                let source = derived_source.unwrap_or(source);
                let stream_view = if repitch_source.is_some() || granular_source.is_some() {
                    let edit = clip.audio_edit().ok_or(AudioStorageError::SourceMismatch)?;
                    let (_, _, start, end) = edit
                        .projected_domain(tempo)
                        .map_err(|_| AudioStorageError::SourceMismatch)?;
                    let derived_frames = inputs.sources[source].1.frames();
                    if start >= end || end > derived_frames {
                        return Err(AudioStorageError::SourceMismatch);
                    }
                    Some((start, end - start))
                } else {
                    reverse_view
                };
                let end = start
                    .checked_add(clip.duration())
                    .ok_or(AudioStorageError::Overflow)?;
                let source_end = clip
                    .source_offset()
                    .checked_add(clip.source_length())
                    .ok_or(AudioStorageError::Overflow)?;
                if clip.duration() == 0
                    || clip.source_length() == 0
                    || (!transformed && source_end > owner.frames())
                    || (!clip.looping() && clip.source_phase() != 0)
                    || (clip.looping() && clip.source_phase() >= clip.source_length())
                {
                    return Err(AudioStorageError::SourceMismatch);
                }
                clip.fade()
                    .validate_segment(clip.duration())
                    .map_err(|_| AudioStorageError::SourceMismatch)?;
                let direct_fade = if transformed {
                    None
                } else {
                    crate::audio_transform::checked_frame_outer_fade(clip, tempo)
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?
                };
                let shared_loop = if transformed {
                    crate::audio_transform::shared_loop_plan(clip, tempo)
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?
                } else {
                    None
                };
                slots.push(SourceSlot {
                    active: parent.active() && clip.active(),
                    track: track.id(),
                    clip: parent.id(),
                    source,
                    handle: handle()?,
                    start,
                    end,
                    source_offset: usize::try_from(if transformed {
                        0
                    } else if let Some((start, _)) = stream_view {
                        start
                    } else {
                        clip.source_offset()
                    })
                    .map_err(|_| AudioStorageError::Overflow)?,
                    source_length: usize::try_from(if transformed {
                        shared_loop
                            .as_ref()
                            .map_or(clip.duration(), |plan| plan.root_frames)
                    } else if let Some((_, length)) = stream_view {
                        length
                    } else {
                        clip.source_length()
                    })
                    .map_err(|_| AudioStorageError::Overflow)?,
                    phase: if transformed || stream_view.is_some() {
                        0
                    } else {
                        clip.source_phase()
                    },
                    gain: clip.gain().linear()
                        * clip
                            .audio_edit()
                            .and_then(|edit| edit.direct_frame_event_gain(clip))
                            .map_or(1.0, |gain| gain.linear()),
                    looping: !transformed && stream_view.is_none() && clip.looping(),
                    reversed: reverse_view.is_some(),
                    fade: if let Some(fade) = direct_fade {
                        fade
                    } else if pitch_source.is_some() {
                        clip.audio_edit()
                            .ok_or(AudioStorageError::SourceMismatch)?
                            .domain
                            .fade
                    } else if transformed || stream_view.is_some() {
                        hex_project::ClipFade::neutral(clip.duration())
                            .map_err(|_| AudioStorageError::SourceMismatch)?
                    } else {
                        clip.fade()
                    },
                    reserve_fade: transformed && !clip.retained_fade().is_neutral(),
                    reserved_phase: shared_loop.as_ref().and_then(|plan| plan.reserved_phase),
                    section_cycle: crate::clip::SectionCycle::at_end(parent, end),
                    event_fades: crate::clip::EventFades::new(clip),
                    frame_view: clip.audio_edit().and_then(crate::clip::FrameView::new),
                    musical_repeat: shared_loop.and_then(|plan| plan.into_schedule()).map(
                        |mut repeat| {
                            repeat.relocate(clip.start(), start);
                            repeat
                        },
                    ),
                    owner: None,
                    prepared_origin: None,
                    sparse_frames: crate::audio_transform::sparse_group_plan(clip)
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?
                        .map(|(_, frames, _)| frames),
                    sparse: None,
                    transformed,
                    disposal: Disposal::Unstarted,
                    #[cfg(test)]
                    probe: None,
                });
            }
        }
        Ok(next)
    }
    fn construct(
        &mut self,
        project: &hex_project::Project,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AudioStorageError> {
        for index in 0..self.slots.len() {
            transformed::check_cancel(cancel)?;
            // Handle obligation and exact destination existed before the clone.
            let slot = &mut self.slots[index];
            let bank = self
                .bank
                .as_ref()
                .ok_or(AudioStorageError::SourceMismatch)?;
            if slot.transformed {
                transformed::construct_origin(project, bank, slot)?;
                transformed::check_cancel(cancel)?;
            }
            let source = slot.source_owner(bank)?;
            let kind = match &source.kind {
                SourceKind::Resident(audio) => SourceKind::Resident(audio.clone()),
                SourceKind::Streamed(meta) => SourceKind::Streamed(meta.clone_on_control()),
            };
            slot.owner = Some(OwnedAudioSource {
                kind,
                handle: slot.handle,
            });
            #[cfg(test)]
            {
                assert_ne!(
                    self.panic_after,
                    Some(index),
                    "construction panic after installed alias"
                );
                if self.fail_after == Some(index) {
                    return Err(AudioStorageError::Allocation);
                }
            }
        }
        Ok(())
    }
}
