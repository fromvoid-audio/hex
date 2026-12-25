//! Incremental revision fast-path, derived file-source requirement collection, and hosted compilation.
use super::*;

impl Inputs<'_> {
    /// Incremental fast-path for pure mixer, Arrangement MIDI note, and
    /// latency-preserving built-in effect parameter edits: reuses existing
    /// device resources, file set, signal graph, session inventory, and
    /// waveform cache without rescanning Sampler PCM or recompiling unrelated tracks.
    pub(super) fn try_prepare_incremental(
        &self,
        project: &Project,
        sink: &mut dyn WorkerAudioSink,
        gain_recording: Option<hex_project::TrackId>,
        tuning_source: Option<(&Project, bool)>,
        offline: Option<&dyn OfflineBounceSource>,
        context: hex_engine::AudioSourceContext,
    ) -> Result<Option<Snapshot>, SessionError> {
        if !(offline.is_none()
            && self.native_parameter_input.is_none()
            && self.plugin_effect.is_none()
            && self.device_insert_control.is_none()
            && !self.restoring_plugin_state
            && self.power_on.is_none()
            && self.running_power_off.is_none()
            && self.hosted_move.is_none()
            && self.reload_plugin_device.is_none()
            && matches!(self.native, NativeSamplerSources::Committed(_)))
        {
            return Ok(None);
        }
        let Some(current) = self.current else {
            return Ok(None);
        };
        let Some((source, explicit_tuning)) = tuning_source else {
            return Ok(None);
        };
        if explicit_tuning || automation_writing_owners_changed(source, project) {
            return Ok(None);
        }
        let has_vst3 = project_has_vst3_devices(source) || project_has_vst3_devices(project);
        let predecessor = self
            .admission
            .preview
            .filter(|preview| preview.follows(current))
            .map_or(current, |preview| &preview.snapshot);
        if predecessor.continues.is_some()
            && !Arc::ptr_eq(
                predecessor.playing_graph(sink.resident_publication_readiness()),
                &predecessor.prepared,
            )
        {
            // The refused graph cannot be extended in place.
            return Ok(None);
        }
        crate::device_comparison::validate_project_target_delta(source, project)?;
        let Some(prepared) =
            PreparedRevision::try_prepare_resident_incremental(source, project, &current.prepared)?
        else {
            return Ok(None);
        };
        let make_effect_input = || ResidentEffectPreparation {
            import_cancellation: None,
            project,
            context,
            restoring_plugin_state: self.restoring_plugin_state,
            preparing_edit: self.preparing_edit,
            reload_plugin_device: self.reload_plugin_device,
            power_on: self.power_on,
            running_power_off: self.running_power_off,
            hosted_move: self.hosted_move,
        };
        let prepared = if has_vst3 {
            if !sink
                .can_reuse_resident_effects_for_incremental(make_effect_input(), &current.prepared)
                .map_err(SessionError::NativeAudio)?
            {
                return Ok(None);
            }
            if !std::ptr::eq(predecessor, current)
                && !sink
                    .can_reuse_resident_effects_for_incremental(
                        make_effect_input(),
                        &predecessor.prepared,
                    )
                    .map_err(SessionError::NativeAudio)?
            {
                return Ok(None);
            }
            prepared
        } else {
            let mut pending = Some(prepared);
            let mut invoked = false;
            let mut compile = |_effects: &hex_engine::AudioCandidateEffects<'_, '_>| {
                if invoked {
                    return Err(hex_engine::Invalid(
                        "host effect compiler was invoked more than once",
                    ));
                }
                invoked = true;
                pending
                    .take()
                    .ok_or(hex_engine::Invalid("incremental revision already consumed"))
            };
            let hosted = sink
                .prepare_resident_effects(make_effect_input(), &mut compile)
                .map_err(SessionError::NativeAudio)?;
            match (hosted, invoked) {
                (Some(prepared), true) => prepared,
                (None, false) => pending
                    .take()
                    .ok_or(SessionError::Invalid("incremental revision missing"))?,
                _ => {
                    return Err(SessionError::Invalid(
                        "host effect compiler result differs from its invocation",
                    ));
                }
            }
        };
        let held = sink.native_sampler_hold();
        let Some(prepared) = prepared
            .try_with_foreign_program_history_from(&predecessor.prepared, |binding| {
                sink.received_foreign_program_on_control(binding)
            })?
        else {
            // Recompile against the actual predecessor without mutating a
            // chain still owned by the playing graph.
            return Ok(None);
        };
        let continues = (prepared.has_arrangement_foreign_programs()
            || predecessor.prepared.has_arrangement_foreign_programs())
        .then(|| Arc::clone(&predecessor.prepared));
        let prepared = match gain_recording {
            Some(track) => prepared.arm_gain_recording(project, track)?,
            None => prepared,
        };
        let resources = current
            .resources
            .capture_on_control(self.limits.storage.max_retained_bytes)?;
        let snapshot = self.finalize_snapshot(
            resources,
            current.file_sources.clone(),
            prepared,
            sink,
            held,
            context,
        )?;
        Ok(Some(Snapshot {
            continues,
            ..snapshot
        }))
    }

    pub(super) fn prepare_file_sources(
        &self,
        project: &Project,
        media: &MediaBank,
        sink: &mut dyn WorkerAudioSink,
        resources: &PreparedDeviceResources,
        held_construction_bytes: usize,
        context: hex_engine::AudioSourceContext,
    ) -> Result<Option<ResidentFileSet>, SessionError> {
        let file_refs = media.required_verified_sources(project);
        self.check_cancelled()?;
        if file_refs.is_empty() {
            return Ok(None);
        }
        let pitches = media.required_verified_pitches(project)?;
        // Required bindings are ordered by asset ID. Plain clips have no derived handles.
        let file_for = |asset| {
            let index = file_refs.binary_search_by_key(&asset, |(id, _)| *id).ok()?;
            Some(file_refs[index].1)
        };
        let mut repitch_count = 0usize;
        let mut granular_count = 0usize;
        for clip in project.tracks().iter().flat_map(|track| track.clips()) {
            self.check_cancelled()?;
            let Some(edit) = clip.audio_edit() else {
                continue;
            };
            let repitch = edit.is_streamed_repitch_root();
            let granular = edit.is_streamed_granular_root();
            if (repitch || granular) && file_for(clip.asset()).is_some() {
                repitch_count += usize::from(repitch);
                granular_count += usize::from(granular);
            }
        }
        let count = repitch_count
            .checked_add(granular_count)
            .ok_or(SessionError::Invalid("derived source count overflow"))?;
        let mut repitch_handles = Vec::new();
        let mut granular_handles = Vec::new();
        let mut keys = Vec::new();
        if count != 0 {
            let reserve = repitch_count
                .checked_mul(std::mem::size_of::<
                    hex_engine::audio_transform::StreamedRepitchRequirement,
                >())
                .and_then(|bytes| {
                    bytes.checked_add(granular_count.checked_mul(std::mem::size_of::<
                        hex_engine::audio_transform::StreamedGranularRequirement,
                    >())?)
                })
                .and_then(|bytes| {
                    bytes.checked_add(
                        count.checked_mul(std::mem::size_of::<hex_engine::StreamSourceKey>())?,
                    )
                })
                .and_then(|bytes| {
                    bytes.checked_add(
                        std::mem::size_of::<
                            hex_engine::audio_transform::StreamedRepitchRequirements,
                        >() + std::mem::size_of::<
                            hex_engine::audio_transform::StreamedGranularRequirements,
                        >(),
                    )
                })
                .ok_or(SessionError::Invalid("derived handle allowance overflow"))?;
            self.admit(
                resources,
                None,
                &sink.resident_admission(),
                held_construction_bytes,
                reserve,
            )?;
            repitch_handles
                .try_reserve_exact(repitch_count)
                .map_err(|_| SessionError::Invalid("repitch handle reservation failed"))?;
            granular_handles
                .try_reserve_exact(granular_count)
                .map_err(|_| SessionError::Invalid("granular handle reservation failed"))?;
            keys.try_reserve_exact(count)
                .map_err(|_| SessionError::Invalid("derived key reservation failed"))?;
        }
        let mut repitches =
            hex_engine::audio_transform::StreamedRepitchRequirements::new(repitch_handles)?;
        let mut granulars =
            hex_engine::audio_transform::StreamedGranularRequirements::new(granular_handles)?;
        if count != 0 {
            self.check_cancelled()?;
            let workspace = hex_engine::audio_transform::native_metadata_workspace_bytes()
                .and_then(|bytes| {
                    bytes.checked_add(
                        keys.capacity()
                            .checked_mul(std::mem::size_of::<hex_engine::StreamSourceKey>())?,
                    )
                })
                .ok_or(SessionError::Invalid(
                    "derived construction allowance overflow",
                ))?;
            let inventory = self.admit_with_requirements_inventory(
                resources,
                None,
                &sink.resident_admission(),
                held_construction_bytes,
                workspace,
                DeviceResourceAdmission::default()
                    .with_repitch_requirements(&repitches)
                    .with_granular_requirements(&granulars),
            )?;
            // Both handle vectors and the key storage are preallocated. Each
            // distinct key retains one fresh Arc and adds one ledger row.
            let add_root = |total: usize, size: Option<usize>| {
                size.and_then(|bytes| total.checked_add(bytes))
                    .ok_or(SessionError::Invalid("derived root size overflow"))
            };
            let mut root_bytes = 0usize;
            for clip in project.tracks().iter().flat_map(|track| track.clips()) {
                self.check_cancelled()?;
                let Some(edit) = clip.audio_edit().filter(|edit| {
                    edit.is_streamed_repitch_root() || edit.is_streamed_granular_root()
                }) else {
                    continue;
                };
                let Some(file) = file_for(clip.asset()) else {
                    continue;
                };
                // Previous roots overlap this constructor's workspace. The last
                // root instead participates in the full capture admission below.
                inventory.additional.check(keys.len(), root_bytes)?;
                let raw = file.source_metadata(clip.asset(), media.epoch)?;
                if edit.is_streamed_repitch_root() {
                    let requirement = hex_engine::audio_transform::StreamedRepitchRequirement::new(
                        &raw,
                        edit,
                        project.tempo_map(),
                        self.shutdown,
                    )?;
                    let key = requirement.metadata_for(&raw)?.key();
                    if let Err(index) = keys.binary_search(&key) {
                        root_bytes = add_root(root_bytes, requirement.retained_bytes())?;
                        repitches.try_push(requirement)?;
                        keys.insert(index, key);
                    }
                } else {
                    let requirement =
                        hex_engine::audio_transform::StreamedGranularRequirement::new(
                            &raw,
                            edit,
                            project.tempo_map(),
                            self.shutdown,
                        )?;
                    let key = requirement.metadata_for(&raw)?.key();
                    if let Err(index) = keys.binary_search(&key) {
                        root_bytes = add_root(root_bytes, requirement.retained_bytes())?;
                        granulars.try_push(requirement)?;
                        keys.insert(index, key);
                    }
                }
            }
        }
        drop(keys);
        if count != 0 {
            let clone_allowance = repitches
                .handle_capacity_bytes()
                .and_then(|bytes| bytes.checked_add(granulars.handle_capacity_bytes()?))
                .and_then(|bytes| {
                    bytes.checked_add(
                        std::mem::size_of::<
                            hex_engine::audio_transform::StreamedRepitchRequirements,
                        >() + std::mem::size_of::<
                            hex_engine::audio_transform::StreamedGranularRequirements,
                        >(),
                    )
                })
                .and_then(|bytes| {
                    bytes.checked_add(
                        count.checked_mul(std::mem::size_of::<hex_engine::StreamSourceKey>())?,
                    )
                })
                .ok_or(SessionError::Invalid("derived capture allowance overflow"))?;
            self.admit_with_requirements(
                resources,
                None,
                &sink.resident_admission(),
                held_construction_bytes,
                clone_allowance,
                DeviceResourceAdmission::default()
                    .with_repitch_requirements(&repitches)
                    .with_granular_requirements(&granulars),
            )?;
        }
        let input = ResidentFileInput {
            context,
            semantic_source_epoch: media.epoch,
            files: &file_refs,
            pitches: &pitches,
            repitches: repitches.requirements(),
            granulars: granulars.requirements(),
        };
        let metadata = sink
            .prepare_resident_file_metadata(ResidentFileInput { ..input })
            .map_err(SessionError::NativeAudio)?
            .ok_or(SessionError::Invalid(
                "ordinary file source metadata unavailable",
            ))?;
        let files = ResidentFileSet::capture(input, metadata)?;
        drop(repitches);
        drop(granulars);
        if !files.repitches().requirements().is_empty()
            || !files.granulars().requirements().is_empty()
        {
            let compiler_allowance = resources
                .compiler_construction_allowance_bytes()?
                .checked_add(
                    PreparedRevision::device_handoff_metadata_construction_bytes_with_input(
                        project,
                        self.native_parameter_input,
                    )?,
                )
                .ok_or(SessionError::Invalid(
                    "resident metadata allowance overflow",
                ))?;
            self.admit_with_requirements(
                resources,
                None,
                &sink.resident_admission(),
                held_construction_bytes,
                compiler_allowance,
                files.include_requirements(DeviceResourceAdmission::default()),
            )?;
        }
        Ok(Some(files))
    }

    pub(super) fn compile_hosted_revision(
        &self,
        project: &Project,
        sink: &mut dyn WorkerAudioSink,
        inputs: HostedCompileInputs<'_>,
    ) -> Result<PreparedRevision, SessionError> {
        let HostedCompileInputs {
            media,
            table,
            transforms,
            waveforms,
            resources,
            file_sources,
            options,
            context,
        } = inputs;
        let offline = options.offline;
        let is_offline = options.is_offline_bounce || offline.is_some();
        let work = resources.compiler_scan_work_on_control(project)?;
        // Keep live controls ready on every resident graph. The UI gates writes
        // so toggling either switch never has to replace sounding processors.
        let external_inputs = if !is_offline {
            hex_engine::global_native_parameter_targets(project)?
        } else {
            Vec::new()
        };
        let prepare = |effects: Option<&hex_engine::AudioCandidateEffects<'_, '_>>| {
            let compile_revision = || {
                media.prepare_with_device_resources_catalog_and_inputs(
                    project,
                    hex_engine::PreparedDeviceResourcesInputs {
                        sine_table: Arc::clone(&table),
                        previous_session: self
                            .current
                            .filter(|_| !is_offline)
                            .map(|s| s.prepared.session().as_ref()),
                        transforms,
                        resources,
                        max_scan_frames: work,
                        cancel: self.shutdown,
                    },
                    file_sources.map(|sources| sources.metadata()),
                    effects,
                    self.native_parameter_input,
                    &external_inputs,
                )
            };
            if is_offline {
                crate::session_prepare::prepare_for_offline_bounce_using(
                    project,
                    media,
                    transforms,
                    compile_revision,
                )
            } else {
                crate::prepare_with_waveforms_using(
                    project,
                    media,
                    transforms,
                    waveforms,
                    compile_revision,
                )
            }
        };
        let mut invoked = false;
        let mut compile = |effects: &hex_engine::AudioCandidateEffects<'_, '_>| {
            if invoked {
                return Err(hex_engine::Invalid(
                    "host effect compiler was invoked more than once",
                ));
            }
            invoked = true;
            prepare(Some(effects))
        };
        let hosted = if let Some(offline) = offline {
            offline.prepare(&mut compile).map(Some)
        } else if is_offline {
            Ok(None)
        } else {
            sink.prepare_resident_effects(
                ResidentEffectPreparation {
                    import_cancellation: options.import_cancellation,
                    project,
                    context,
                    restoring_plugin_state: self.restoring_plugin_state,
                    preparing_edit: self.preparing_edit,
                    reload_plugin_device: self.reload_plugin_device,
                    power_on: self.power_on,
                    running_power_off: self.running_power_off,
                    hosted_move: self.hosted_move,
                },
                &mut compile,
            )
        }
        .map_err(SessionError::NativeAudio)?;
        match (hosted, invoked) {
            (Some(prepared), true) => Ok(prepared),
            (None, false) => prepare(None).map_err(SessionError::from),
            _ => Err(SessionError::Invalid(
                "host effect compiler result differs from its invocation",
            )),
        }
    }
}

fn automation_writing_owners_changed(source: &Project, project: &Project) -> bool {
    if source.main_automation_mode().is_writing() != project.main_automation_mode().is_writing() {
        return true;
    }
    if source.return_tracks().len() != project.return_tracks().len()
        || source
            .return_tracks()
            .iter()
            .zip(project.return_tracks().iter())
            .any(|(a, b)| {
                a.id() != b.id()
                    || a.automation_mode().is_writing() != b.automation_mode().is_writing()
            })
    {
        return true;
    }
    source.tracks().len() != project.tracks().len()
        || source
            .tracks()
            .iter()
            .zip(project.tracks().iter())
            .any(|(a, b)| {
                a.id() != b.id()
                    || a.automation_mode().is_writing() != b.automation_mode().is_writing()
            })
}

#[cfg(test)]
mod tests;
