use super::*;

impl AudioPreparationCustody {
    pub(super) fn reserve_stages_with_resources(
        &mut self,
        project: &hex_project::Project,
        generation: u64,
        inputs: &OwnedAudioInputs,
        stages: Stages,
        resources: ConstructorResources<'_>,
    ) -> Result<ReservedStages, Box<AudioArrangementStartRefusal>> {
        let ConstructorResources {
            sampler,
            effects,
            native_input,
        } = resources;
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
        let mut slots = Vec::new();
        let mut capacity = AudioArrangementCapacity::default();
        let foreign_bytes = match crate::foreign_automation::candidate::quote(project) {
            Ok((bytes, _)) => bytes,
            Err(reason) => return Err(Box::new(AudioArrangementStartRefusal { reason, capacity })),
        };
        if foreign_bytes != 0 && (!assemble_revision || effects.is_none()) {
            return Err(Box::new(AudioArrangementStartRefusal {
                reason: AudioStorageError::UnsupportedGraph,
                capacity,
            }));
        }
        let result = self.preflight(
            project,
            generation,
            inputs,
            &mut slots,
            &mut capacity,
            resources,
        );
        let next = match result {
            Ok(next) => next,
            Err(reason) => {
                return Err(Box::new(AudioArrangementStartRefusal { reason, capacity }));
            }
        };
        if capacity
            .retained_stage_bytes
            .checked_add(foreign_bytes)
            .is_none_or(|bytes| bytes > inputs.reservation.max_prepared_data_bytes)
            || capacity
                .construction_peak_bytes
                .checked_add(foreign_bytes)
                .is_none_or(|bytes| bytes > inputs.reservation.max_construction_data_bytes)
        {
            return Err(Box::new(AudioArrangementStartRefusal {
                reason: AudioStorageError::ReservationExceeded,
                capacity,
            }));
        }
        if native_input.is_some() && !assemble_revision {
            return Err(Box::new(AudioArrangementStartRefusal {
                reason: AudioStorageError::UnsupportedGraph,
                capacity,
            }));
        }
        let transformed_workspace = capacity.native_compiler_workspace_bytes;
        self.source_context = None;
        if include_session {
            let previous_session_bytes = capacity.session.bytes().and_then(|n| {
                capacity
                    .structure
                    .bytes()
                    .and_then(|m| n.checked_add(m).ok_or(AudioStorageError::Overflow))
                    .and_then(|n| {
                        n.checked_add(capacity.tempo.bytes()?)
                            .and_then(|n| n.checked_add(capacity.shared.bytes().ok()?))
                            .and_then(|n| n.checked_add(capacity.assembly.bytes().ok()?))
                            .and_then(|n| {
                                n.checked_add(capacity.arrangement_clips.bytes().ok()?)
                                    .and_then(|n| n.checked_add(capacity.revision_roots.bytes()))
                            })
                            .ok_or(AudioStorageError::Overflow)
                    })
            });
            // Persistent destinations BEFORE fallible names/helper work. Bank
            // remains borrowed, so every pre-transfer refusal returns it intact.
            self.phase = AudioPreparationPhase::Constructing;
            self.structure.capacity.previous_growth_backing_bytes = 0;

            let result = catch_unwind(AssertUnwindSafe(|| {
                if let Some((work, cancel)) = sampler {
                    let allowance = inputs
                        .reservation
                        .max_prepared_data_bytes
                        .checked_sub(capacity.retained_stage_bytes)
                        .zip(
                            inputs
                                .reservation
                                .max_construction_data_bytes
                                .checked_sub(capacity.construction_peak_bytes),
                        )
                        .map(|(a, b)| a.min(b))
                        .ok_or(AudioStorageError::ReservationExceeded)?;
                    self.current_sampler.prepare_metadata(
                        inputs,
                        project,
                        work,
                        allowance,
                        cancel,
                        effects.is_some(),
                    )?;
                }

                if self.current_sampler.metadata().is_some() {
                    self.session.reserve_current_sampler(
                        project,
                        generation,
                        inputs,
                        slots.len(),
                        effects.is_some(),
                    )?;
                } else {
                    self.session
                        .reserve(project, generation, inputs, slots.len())?;
                }

                if self.current_sampler.metadata().is_some() {
                    self.structure
                        .reserve_current_sampler(project, &self.session)?;
                } else {
                    self.structure.reserve(project, &self.session)?;
                }

                self.tempo.reserve(project)?;
                if assemble_revision {
                    if let Some(metadata) = self.current_sampler.metadata() {
                        self.revision.reserve_with_sampler_and_effects(
                            project,
                            Some(metadata.id),
                            effects.is_some(),
                            native_input,
                        )?;
                    } else {
                        self.revision.reserve_with_sampler_and_effects(
                            project,
                            None,
                            effects.is_some(),
                            native_input,
                        )?;
                    }
                }
                let track_handles = if assemble_tracks {
                    project
                        .tracks()
                        .len()
                        .checked_mul(2)
                        .ok_or(AudioStorageError::Overflow)?
                } else {
                    0
                };
                let device_handles = if assemble_tracks {
                    project
                        .tracks()
                        .iter()
                        .map(|t| t.devices())
                        .chain(project.return_tracks().iter().map(|r| r.devices()))
                        .chain(std::iter::once(project.main_devices()))
                        .try_fold(0usize, |n, devices| {
                            n.checked_add(devices.len().checked_mul(4)?)?.checked_add(
                                devices
                                    .iter()
                                    .filter(|device| {
                                        crate::foreign_automation::candidate::has_authored(device)
                                    })
                                    .count(),
                            )
                        })
                        .ok_or(AudioStorageError::Overflow)?
                } else {
                    0
                };
                let return_handles = if assemble_returns {
                    project.return_tracks().len()
                } else {
                    0
                };
                let handles = inputs
                    .owning_handle_count()
                    .checked_add(slots.len())
                    .and_then(|n| n.checked_add(transformed::transformed_count(project)))
                    .and_then(|n| n.checked_add(self.session.capacity.reserved_handle_destinations))
                    .and_then(|n| n.checked_add(track_handles))
                    .and_then(|n| {
                        n.checked_add(
                            self.current_sampler
                                .metadata()
                                .map_or(0, |m| m.configurations().len() * 2 + 2),
                        )
                    })
                    .and_then(|n| {
                        n.checked_add(if self.current_sampler.metadata().is_some() {
                            project
                                .session_cells()
                                .iter()
                                .filter(|c| {
                                    matches!(c.content(), hex_project::SessionCellContent::Midi(_))
                                })
                                .count()
                                .checked_mul(4)?
                        } else {
                            0
                        })
                    })
                    .and_then(|n| n.checked_add(device_handles))
                    .and_then(|n| n.checked_add(return_handles))
                    .and_then(|n| n.checked_add(usize::from(assemble_preview)))
                    .and_then(|n| n.checked_add(if assemble_revision { 4 } else { 0 }))
                    .ok_or(AudioStorageError::Overflow)?;

                if let Some(metadata) = self.current_sampler.metadata() {
                    self.shared.reserve_current_sampler(
                        handles,
                        inputs.reservation.handle_obligations,
                        metadata.tuning,
                    )?;
                } else {
                    self.shared
                        .reserve(handles, inputs.reservation.handle_obligations)?;
                }
                if assemble_session {
                    self.assembly.reserve(
                        project,
                        &self.structure,
                        &self.session,
                        self.shared.inventory_handles(),
                    )?;

                    if let Some(metadata) = self.current_sampler.metadata() {
                        self.assembly.reserve_current_sampler_factories(
                            metadata,
                            self.shared.current_sampler_contexts()?,
                        )?;
                        self.assembly.reserve_current_sampler_midi_rows(project)?;
                    }
                }
                if assemble_arrangement {
                    let samplers = self
                        .current_sampler
                        .metadata()
                        .map(|metadata| {
                            self.shared
                                .current_sampler_contexts()
                                .map(|contexts| (metadata, contexts))
                        })
                        .transpose()?;

                    self.arrangement_clips.reserve_with_effects(
                        &slots,
                        inputs,
                        project,
                        stages,
                        arrangement_clips::ArrangementEffectsReservation {
                            samplers,
                            effects,
                            native_input,
                        },
                    )?;
                }
                Ok(())
            }));

            capacity.session = self.session.capacity;
            let structure_observation = self.structure.observe().map(|mut report| {
                report.previous_growth_backing_bytes =
                    self.structure.capacity.previous_growth_backing_bytes;
                report
            });
            if let Ok(report) = structure_observation {
                capacity.structure = report;
            }
            let tempo_observation = self.tempo.observe(true);
            if let Ok(report) = tempo_observation {
                capacity.tempo = report;
            }
            let shared_observation = self.assembly.shared_storage().and_then(|view| {
                self.shared
                    .observe_at(self.arrangement_clips.root_context(), view)
            });
            if let Ok(report) = shared_observation {
                capacity.shared = report;
            }
            let assembly_observation = self.assembly.capacity(assemble_session);
            if let Ok(report) = assembly_observation {
                capacity.assembly = report;
            }
            let arrangement_observation = self.arrangement_clips.capacity(assemble_arrangement);
            if let Ok(report) = arrangement_observation {
                capacity.arrangement_clips = report;
            }
            let revision_observation = self.revision.capacity();
            if let Ok(report) = revision_observation {
                capacity.revision_roots = report;
            }
            let result = match result {
                Ok(result) => result.and_then(|()| {
                    revision_observation?;
                    arrangement_observation?;
                    structure_observation?;
                    tempo_observation?;
                    shared_observation?;
                    assembly_observation?;
                    if assemble_project {
                        // Quote the actual selected Main chain BEFORE its birth.
                        capacity.arrangement_clips.root.main_prepared_bytes =
                            self.arrangement_clips.main_quote(project, native_input)?.0;
                    }
                    capacity.native_source_metadata_bytes = self.current_sampler.bytes()?;
                    let mut current = capacity
                        .session
                        .bytes()?
                        .checked_add(capacity.structure.bytes()?)
                        .and_then(|n| n.checked_add(capacity.native_source_metadata_bytes))
                        .and_then(|n| n.checked_add(capacity.tempo.bytes().ok()?))
                        .and_then(|n| n.checked_add(capacity.shared.bytes().ok()?))
                        .and_then(|n| n.checked_add(capacity.assembly.bytes().ok()?))
                        .and_then(|n| {
                            n.checked_add(capacity.arrangement_clips.bytes().ok()?)
                                .and_then(|n| n.checked_add(capacity.revision_roots.bytes()))
                        })
                        .ok_or(AudioStorageError::Overflow)?;
                    let mut compiler_reservation = None;
                    if let Some(metadata) = self.current_sampler.metadata() {
                        let (arrangement_midi, arrangement_scratch) =
                            arrangement_clips::sampler_compiler_quote(project)?;
                        let (session_midi, session_scratch) =
                            crate::session_inventory::audio_assembly::current_midi::compiler_quote(
                                project,
                            )?;
                        let final_midi = arrangement_midi
                            .checked_add(session_midi)
                            .ok_or(AudioStorageError::Overflow)?;
                        let scratch = arrangement_scratch
                            .checked_add(session_scratch)
                            .ok_or(AudioStorageError::Overflow)?;
                        let retained_base = capacity
                            .retained_stage_bytes
                            .checked_sub(previous_session_bytes?)
                            .and_then(|n| n.checked_add(current))
                            .ok_or(AudioStorageError::Overflow)?;
                        let growth = capacity
                            .session
                            .previous_backing_bytes
                            .checked_add(capacity.structure.previous_growth_backing_bytes)
                            .and_then(|n| {
                                n.checked_add(capacity.tempo.previous_growth_backing_bytes)
                            })
                            .and_then(|n| {
                                n.checked_add(capacity.assembly.previous_growth_backing_bytes)
                            })
                            .and_then(|n| {
                                n.checked_add(
                                    capacity.arrangement_clips.previous_growth_backing_bytes,
                                )
                            })
                            .ok_or(AudioStorageError::Overflow)?;
                        let peak_base = capacity
                            .construction_peak_bytes
                            .checked_sub(previous_session_bytes?)
                            .and_then(|n| n.checked_add(current))
                            .and_then(|n| n.checked_add(growth))
                            .ok_or(AudioStorageError::Overflow)?;
                        let retained_reservation = retained_base
                            .checked_add(final_midi)
                            .ok_or(AudioStorageError::Overflow)?;
                        let peak_reservation = peak_base
                            .checked_add(final_midi)
                            .and_then(|n| n.checked_add(scratch))
                            .ok_or(AudioStorageError::Overflow)?;
                        if retained_reservation > inputs.reservation.max_prepared_data_bytes
                            || peak_reservation > inputs.reservation.max_construction_data_bytes
                        {
                            return Err(AudioStorageError::ReservationExceeded);
                        }
                        compiler_reservation = Some((retained_reservation, peak_reservation));
                        // Every other fixed backing and all tracks' final MIDI
                        // overlap this conservative maximum scratch reservation.
                        // Check precedes the compiler, even for empty MIDI clips.
                        capacity.native_compiler_workspace_bytes = capacity
                            .native_compiler_workspace_bytes
                            .checked_add(scratch)
                            .ok_or(AudioStorageError::Overflow)?;
                        let old_assembly = capacity.assembly.bytes()?;
                        self.assembly.prepare_current_sampler_midi(
                            project,
                            metadata,
                            self.shared.current_sampler_contexts()?,
                        )?;
                        capacity.assembly = self.assembly.capacity(true)?;
                        current = current
                            .checked_sub(old_assembly)
                            .and_then(|n| n.checked_add(capacity.assembly.bytes().ok()?))
                            .ok_or(AudioStorageError::Overflow)?;
                        let old = capacity.arrangement_clips.bytes()?;
                        self.arrangement_clips.compile_current_sampler_tracks(
                            project,
                            metadata,
                            self.shared.current_sampler_contexts()?,
                        )?;
                        capacity.arrangement_clips = self.arrangement_clips.capacity(true)?;
                        if assemble_project {
                            capacity.arrangement_clips.root.main_prepared_bytes =
                                self.arrangement_clips.main_quote(project, native_input)?.0;
                        }
                        current = current
                            .checked_sub(old)
                            .and_then(|n| n.checked_add(capacity.arrangement_clips.bytes().ok()?))
                            .ok_or(AudioStorageError::Overflow)?;
                    }
                    capacity
                        .arrangement_clips
                        .root
                        .main_construction_overlap_bytes =
                        self.arrangement_clips.main_quote(project, native_input)?.1;
                    capacity.retained_stage_bytes = capacity
                        .retained_stage_bytes
                        .checked_sub(previous_session_bytes?)
                        .ok_or(AudioStorageError::Overflow)?
                        .checked_add(current)
                        .ok_or(AudioStorageError::Overflow)?;
                    capacity.construction_peak_bytes = capacity
                        .construction_peak_bytes
                        .checked_sub(previous_session_bytes?)
                        .ok_or(AudioStorageError::Overflow)?
                        .checked_add(current)
                        .and_then(|n| {
                            n.checked_add(
                                capacity
                                    .native_compiler_workspace_bytes
                                    .checked_sub(transformed_workspace)?,
                            )
                        })
                        .and_then(|n| n.checked_add(capacity.session.previous_backing_bytes))
                        .and_then(|n| {
                            n.checked_add(capacity.structure.previous_growth_backing_bytes)
                        })
                        .and_then(|n| n.checked_add(capacity.tempo.previous_growth_backing_bytes))
                        .and_then(|n| {
                            n.checked_add(capacity.assembly.previous_growth_backing_bytes)
                        })
                        .and_then(|n| {
                            n.checked_add(capacity.arrangement_clips.previous_growth_backing_bytes)
                        })
                        .and_then(|n| {
                            n.checked_add(
                                capacity
                                    .arrangement_clips
                                    .root
                                    .main_construction_overlap_bytes
                                    .checked_add(
                                        capacity
                                            .arrangement_clips
                                            .root
                                            .signal_graph_construction_overlap_bytes,
                                    )?,
                            )
                        })
                        .ok_or(AudioStorageError::Overflow)?;
                    // Keep the admitted conservative compiler reservation in
                    // the aggregate report even when actual vectors are smaller.
                    // Reusing the reported exact caps must still admit preflight.
                    if let Some((retained, peak)) = compiler_reservation {
                        capacity.retained_stage_bytes = capacity.retained_stage_bytes.max(retained);
                        capacity.construction_peak_bytes =
                            capacity.construction_peak_bytes.max(peak);
                    }
                    if capacity.retained_stage_bytes > inputs.reservation.max_prepared_data_bytes
                        || capacity.construction_peak_bytes
                            > inputs.reservation.max_construction_data_bytes
                    {
                        return Err(AudioStorageError::ReservationExceeded);
                    }
                    if assemble_project {
                        self.arrangement_clips.reserve_main_carrier(
                            project,
                            effects,
                            native_input,
                        )?;
                    }
                    Ok(())
                }),
                Err(payload) => {
                    self.first_panic = Some(payload);
                    self.phase = AudioPreparationPhase::FailedIncomplete;
                    Err(AudioStorageError::UnknownStorage)
                }
            };
            if let Err(reason) = result {
                if self.tempo.incomplete() {
                    self.phase = AudioPreparationPhase::FailedIncomplete;
                }
                if self.phase != AudioPreparationPhase::FailedIncomplete {
                    if self.dispose_arrangement_clips_on_control()
                        && self.arrangement_clips.clear_disposed().is_ok()
                        && self.dispose_assembly_on_control()
                        && self.assembly.clear_disposed().is_ok()
                        && self.dispose_session_on_control()
                        && self.dispose_structure_on_control()
                        && self.dispose_tempo_on_control()
                        && self.dispose_shared_on_control()
                        && self.shared.clear_disposed().is_ok()
                        && self.session.clear_disposed_rows().is_ok()
                        && self.structure.clear_disposed_rows().is_ok()
                        && self.current_sampler.clear_metadata().is_ok()
                    {
                        self.phase = AudioPreparationPhase::Vacant;
                    } else {
                        self.phase = AudioPreparationPhase::FailedIncomplete;
                    }
                }
                return Err(Box::new(AudioArrangementStartRefusal { reason, capacity }));
            }
        }
        Ok(ReservedStages {
            slots,
            capacity,
            next,
            signal_graph: effects.is_some() || project.has_group_tracks(),
        })
    }
}
