//! Resident graph admission, derived stream requirement collection, and
//! `PreparedRevision` compilation (`Inputs::prepare*`).
use super::*;

mod sources;

/// Continuation metadata applied to a compiled resident revision before finalization.
struct RevisionContinuations<'a> {
    tuning_source: Option<(&'a Project, bool)>,
    gain_recording: Option<hex_project::TrackId>,
    is_offline: bool,
    context: hex_engine::AudioSourceContext,
}

/// Inputs required to compile one hosted resident revision.
struct HostedCompileInputs<'a> {
    media: &'a MediaBank,
    table: Arc<hex_devices::SineTable>,
    transforms: &'a hex_engine::audio_transform::AudioTransformPreparation,
    waveforms: &'a std::cell::RefCell<BTreeMap<hex_project::ClipId, AudioClipWaveform>>,
    resources: &'a PreparedDeviceResources,
    file_sources: Option<&'a ResidentFileSet>,
    options: &'a PrepareOptions<'a>,
    context: hex_engine::AudioSourceContext,
}

/// Audited base totals from one `admit_with_requirements_inventory` pass,
/// excluding the caller's scalar runtime and construction-growth allowances.
/// Valid only while the inspected resource union itself has not changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct AdmittedInventory {
    base_retained_bytes: usize,
    base_construction_bytes: usize,
    additional: AdditionalStorage,
}

/// Space for fresh, unshared data declarations while the inspected owners,
/// vector capacities and construction workspace remain unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AdditionalStorage {
    rows: usize,
    bytes: usize,
}

impl AdditionalStorage {
    fn after_inspection(
        inventory: &hex_engine::native_device_resources::DeviceResourceInventory,
        limits: hex_engine::AudioStorageLedgerReservation,
    ) -> Self {
        let rows_used = inventory
            .retained
            .data_rows_used
            .max(inventory.construction.data_rows_used);
        let peak = inventory
            .retained
            .construction_peak_bytes
            .max(inventory.construction.construction_peak_bytes);
        // Both phases already passed the limits, including staged growth.
        Self {
            rows: limits.data_rows - rows_used,
            bytes: (limits.max_retained_bytes - inventory.retained.retained_bytes)
                .min(limits.max_construction_peak_bytes - peak),
        }
    }

    fn check(self, rows: usize, bytes: usize) -> Result<(), SessionError> {
        use hex_engine::{AudioStorageError, native_device_resources::ResourcePreparationError};
        if rows > self.rows {
            return Err(ResourcePreparationError::Storage(AudioStorageError::Capacity).into());
        }
        if bytes > self.bytes {
            return Err(
                ResourcePreparationError::Storage(AudioStorageError::ReservationExceeded).into(),
            );
        }
        Ok(())
    }
}

impl AdmittedInventory {
    /// Re-verify scalar runtime and construction-growth limits against the exact
    /// same resource union without walking the storage ledger a second time.
    pub(super) fn recheck_allowances(
        self,
        checked_runtime_bytes: usize,
        construction_bytes: usize,
        limits: hex_engine::AudioStorageLedgerReservation,
    ) -> Result<(), SessionError> {
        use hex_engine::{AudioStorageError, native_device_resources::ResourcePreparationError};
        let check_phase =
            |base: usize, max_retained: usize, max_peak: usize| -> Result<(), SessionError> {
                let retained = base.checked_add(checked_runtime_bytes).ok_or(
                    ResourcePreparationError::Storage(AudioStorageError::Overflow),
                )?;
                let peak = retained.checked_add(construction_bytes).ok_or(
                    ResourcePreparationError::Storage(AudioStorageError::Overflow),
                )?;
                if retained > max_retained || peak > max_peak {
                    return Err(ResourcePreparationError::Storage(
                        AudioStorageError::ReservationExceeded,
                    )
                    .into());
                }
                Ok(())
            };
        check_phase(
            self.base_retained_bytes,
            limits.max_retained_bytes,
            limits.max_construction_peak_bytes,
        )?;
        check_phase(
            self.base_construction_bytes,
            limits.max_construction_peak_bytes,
            limits.max_construction_peak_bytes,
        )?;
        Ok(())
    }
}

impl Inputs<'_> {
    pub(in crate::service) fn admit(
        &self,
        resources: &PreparedDeviceResources,
        prepared: Option<&PreparedRevision>,
        native: &[DeviceResourceAdmission<'_>],
        runtime_bytes: usize,
        construction_bytes: usize,
    ) -> Result<(), SessionError> {
        self.admit_with_requirements(
            resources,
            prepared,
            native,
            runtime_bytes,
            construction_bytes,
            DeviceResourceAdmission::default(),
        )
    }
    pub(in crate::service) fn admit_with_requirements<'a>(
        &'a self,
        resources: &'a PreparedDeviceResources,
        prepared: Option<&'a PreparedRevision>,
        native: &[DeviceResourceAdmission<'a>],
        runtime_bytes: usize,
        construction_bytes: usize,
        requirements: DeviceResourceAdmission<'a>,
    ) -> Result<(), SessionError> {
        self.admit_with_requirements_inventory(
            resources,
            prepared,
            native,
            runtime_bytes,
            construction_bytes,
            requirements,
        )
        .map(|_| ())
    }
    pub(super) fn admit_with_requirements_inventory<'a>(
        &'a self,
        resources: &'a PreparedDeviceResources,
        prepared: Option<&'a PreparedRevision>,
        native: &[DeviceResourceAdmission<'a>],
        runtime_bytes: usize,
        construction_bytes: usize,
        requirements: DeviceResourceAdmission<'a>,
    ) -> Result<AdmittedInventory, SessionError> {
        let candidate_sets = [resources];
        let candidate_revisions = prepared.map(|prepared| [prepared]);
        let candidate = DeviceResourceAdmission::new(&candidate_sets, &[])
            .with_prepared_revisions(candidate_revisions.as_ref().map_or(&[], |r| r.as_slice()));
        let current = self
            .current
            .map_or(DeviceResourceAdmission::default(), Snapshot::admission);
        let external = self.admission.registered_views();
        let mut registered = Vec::new();
        registered
            .try_reserve_exact(
                native
                    .len()
                    .checked_add(external.len())
                    .ok_or(SessionError::Invalid("resident admission count overflow"))?
                    .checked_add(3)
                    .ok_or(SessionError::Invalid("resident admission count overflow"))?,
            )
            .map_err(|_| SessionError::Invalid("resident admission allocation failed"))?;
        registered.extend([candidate, current, requirements]);
        registered.extend_from_slice(native);
        registered.extend_from_slice(&external);
        let selections = self
            .admission
            .current
            .into_iter()
            .chain(self.admission.export)
            .chain(prepared.map(|prepared| {
                hex_engine::native_device_resources::ControlSamplerSelection {
                    sources: None,
                    prepared: Some(prepared),
                }
            }))
            .collect::<Vec<_>>();
        let outbound = self.admission.outbound.into_iter().collect::<Vec<_>>();
        let predecessor_store = self.predecessor.map(|old| [&old.native_assets]);
        let legacy = self
            .legacy
            .iter()
            .copied()
            .chain(self.predecessor.into_iter().flat_map(|old| {
                old.media
                    .values()
                    .flat_map(|media| [&media.source_audio, &media.audio])
            }))
            .collect::<Vec<_>>();
        let checked_runtime_bytes = self
            .admission
            .runtime_bytes
            .checked_add(runtime_bytes)
            .ok_or(SessionError::Invalid("resident runtime allowance overflow"))?;
        let phase = DeviceResourcePhase {
            stores: predecessor_store
                .as_ref()
                .map_or(&[], |stores| stores.as_slice()),
            registered: &registered,
            selections: &selections,
            outbound: &outbound,
            legacy: &legacy,
            checked_runtime_bytes,
            construction_bytes,
        };
        let inventory = self.native.inspect(&phase, self.limits.storage)?;
        if inventory.retained_frames > self.max_frames
            || inventory.construction_frames > self.max_frames
        {
            return Err(SessionError::Invalid("resident audio frame limit reached"));
        }
        let base_retained_bytes = inventory
            .retained
            .retained_bytes
            .checked_sub(checked_runtime_bytes)
            .ok_or(SessionError::Invalid(
                "resident retained inventory underflow",
            ))?;
        let base_construction_bytes = inventory
            .construction
            .retained_bytes
            .checked_sub(checked_runtime_bytes)
            .ok_or(SessionError::Invalid(
                "resident construction inventory underflow",
            ))?;
        Ok(AdmittedInventory {
            additional: AdditionalStorage::after_inspection(&inventory, self.limits.storage),
            base_retained_bytes,
            base_construction_bytes,
        })
    }
    pub(in crate::service) fn prepare(
        &self,
        project: &Project,
        sink: &mut dyn WorkerAudioSink,
        compile: CompileResources<'_>,
        context: hex_engine::AudioSourceContext,
    ) -> Result<Snapshot, SessionError> {
        self.prepare_with_gain(project, sink, compile, PrepareOptions::default(), context)
    }
    pub(in crate::service) fn prepare_for_session(
        &self,
        project: &Project,
        session: &Session,
        sink: &mut dyn WorkerAudioSink,
        context: hex_engine::AudioSourceContext,
    ) -> Result<Snapshot, SessionError> {
        let media = session.media_bank();
        self.prepare(
            project,
            sink,
            CompileResources {
                media: &media,
                table: session.sine_table(),
                transforms: &session.audio_transforms,
                waveforms: &session.audio_clip_waveforms,
            },
            context,
        )
    }
    /// Validate a canonical tuning transition before Arc publication. Explicit
    /// tuning previews/commits also retain the family when returning exactly to
    /// the canonical value; document replacement never enters this path.
    pub(in crate::service) fn prepare_transition(
        &self,
        source: &Project,
        project: &Project,
        explicit_tuning: bool,
        sink: &mut dyn WorkerAudioSink,
        compile: CompileResources<'_>,
        context: hex_engine::AudioSourceContext,
    ) -> Result<Snapshot, SessionError> {
        self.prepare_with_gain(
            project,
            sink,
            compile,
            PrepareOptions {
                tuning_source: Some((source, explicit_tuning)),
                ..PrepareOptions::default()
            },
            context,
        )
    }
    pub(in crate::service) fn prepare_with_gain(
        &self,
        project: &Project,
        sink: &mut dyn WorkerAudioSink,
        compile: CompileResources<'_>,
        options: PrepareOptions<'_>,
        context: hex_engine::AudioSourceContext,
    ) -> Result<Snapshot, SessionError> {
        self.prepare_with_deferred_resources(project, sink, || compile, options, context)
            .map(|(snapshot, _)| snapshot)
    }

    /// The incremental path reuses its predecessor's file set. Materialize
    /// media and waveform inputs only if we actually need the full compiler.
    pub(super) fn prepare_with_deferred_resources<'a>(
        &self,
        project: &Project,
        sink: &mut dyn WorkerAudioSink,
        compile: impl FnOnce() -> CompileResources<'a>,
        options: PrepareOptions<'_>,
        context: hex_engine::AudioSourceContext,
    ) -> Result<(Snapshot, bool), SessionError> {
        let PrepareOptions {
            gain_recording,
            tuning_source,
            offline,
            is_offline_bounce,
            ..
        } = options;
        let is_offline = is_offline_bounce || offline.is_some();
        self.check_cancelled()?;
        if !is_offline
            && let Some(snapshot) = self.try_prepare_incremental(
                project,
                sink,
                gain_recording,
                tuning_source,
                offline,
                context,
            )?
        {
            return Ok((snapshot, true));
        }
        let CompileResources {
            media,
            table,
            transforms,
            waveforms,
        } = compile();
        let resources = self.prepare_device_resources(project)?;
        let held = sink.native_sampler_hold();
        self.admit(
            &resources,
            None,
            &sink.resident_admission(),
            held.construction_bytes,
            resources
                .compiler_construction_allowance_bytes()?
                .checked_add(
                    PreparedRevision::device_handoff_metadata_construction_bytes_with_input(
                        project,
                        self.native_parameter_input,
                    )?,
                )
                .ok_or(SessionError::Invalid(
                    "resident metadata allowance overflow",
                ))?,
        )?;
        let file_sources = self.prepare_file_sources(
            project,
            media,
            sink,
            &resources,
            held.construction_bytes,
            context,
        )?;
        let prepared = self.compile_hosted_revision(
            project,
            sink,
            HostedCompileInputs {
                media,
                table,
                transforms,
                waveforms,
                resources: &resources,
                file_sources: file_sources.as_ref(),
                options: &options,
                context,
            },
        )?;
        let (prepared, continues) = self.apply_revision_continuations(
            prepared,
            project,
            sink,
            RevisionContinuations {
                tuning_source,
                gain_recording,
                is_offline,
                context,
            },
        )?;
        let snapshot =
            self.finalize_snapshot(resources, file_sources, prepared, sink, held, context)?;
        Ok((
            Snapshot {
                continues,
                ..snapshot
            },
            false,
        ))
    }

    fn check_cancelled(&self) -> Result<(), SessionError> {
        if self.shutdown.load(Ordering::Acquire)
            || self
                .cancel
                .is_some_and(|cancel| cancel.load(Ordering::Acquire))
        {
            Err(SessionError::Invalid("resident preparation cancelled"))
        } else {
            Ok(())
        }
    }

    fn prepare_device_resources(
        &self,
        project: &Project,
    ) -> Result<PreparedDeviceResources, SessionError> {
        match self.native {
            NativeSamplerSources::Committed(store) => PreparedDeviceResources::prepare_on_control(
                store,
                project,
                self.limits.storage.max_retained_bytes,
                self.shutdown,
            )
            .map_err(Into::into),
            NativeSamplerSources::Staged(stage) => {
                PreparedDeviceResources::prepare_staged_on_control(
                    stage,
                    project,
                    self.limits.storage.max_retained_bytes,
                    self.shutdown,
                )
                .map_err(Into::into)
            }
        }
    }

    fn apply_revision_continuations(
        &self,
        prepared: PreparedRevision,
        project: &Project,
        sink: &mut dyn WorkerAudioSink,
        continuations: RevisionContinuations<'_>,
    ) -> Result<(PreparedRevision, Option<Arc<PreparedRevision>>), SessionError> {
        let RevisionContinuations {
            tuning_source,
            gain_recording,
            is_offline,
            context,
        } = continuations;
        let prepared = if let Some((source, explicit)) = tuning_source {
            match self.current {
                Some(current) if explicit => {
                    prepared.with_tuning_continuation_from(project, source, &current.prepared)?
                }
                previous => crate::tuning_prepared_transition(
                    prepared,
                    source,
                    project,
                    previous.map(|snapshot| snapshot.prepared.as_ref()),
                )?,
            }
        } else {
            prepared
        };
        // A queued preview can already own a newer program received by the
        // worker. Keep its history while preparing the canonical edit.
        let predecessor = self.current.filter(|_| !is_offline).map(|current| {
            self.admission
                .preview
                .filter(|preview| preview.follows(current))
                .map_or(current, |preview| &preview.snapshot)
        });
        // A refused graph never reached the worker, so its programs are not
        // part of the history. Continue the graph that still plays.
        let readiness = predecessor.map(|_| sink.resident_publication_readiness());
        let playing = predecessor
            .zip(readiness)
            .map(|(previous, readiness)| previous.playing_graph(readiness));
        if self.stopped_history
            && let Some(previous) = predecessor
            && let Some(playing) = playing
            && let Some(submission) = previous.submission
            && prepared.needs_foreign_history_pruning_from(playing)
            && readiness
                .is_some_and(|readiness| submission.matches_stopped_history_predecessor(readiness))
        {
            sink.begin_stopped_foreign_history(submission, context)
                .map_err(SessionError::NativeAudio)?;
        }
        let prepared = match playing {
            Some(playing) => prepared.with_foreign_program_history_from(playing, |binding| {
                sink.received_foreign_program_on_control(binding)
            })?,
            None => prepared,
        };
        let continues = playing
            .filter(|playing| {
                prepared.has_arrangement_foreign_programs()
                    || playing.has_arrangement_foreign_programs()
            })
            .cloned();
        let prepared = match gain_recording {
            Some(track) => prepared.arm_gain_recording(project, track)?,
            None => prepared,
        };
        Ok((prepared, continues))
    }

    fn finalize_snapshot(
        &self,
        resources: PreparedDeviceResources,
        file_sources: Option<ResidentFileSet>,
        prepared: PreparedRevision,
        sink: &dyn WorkerAudioSink,
        held: NativeSamplerReservationHold,
        context: hex_engine::AudioSourceContext,
    ) -> Result<Snapshot, SessionError> {
        let snapshot = Snapshot {
            source_origin: ResidentSourceOrigin::Unknown,
            prepared_context: context,
            submission: None,
            first_submission: None,
            loop_predecessor: None,
            recording_delay: None,
            file_sources,
            resources,
            prepared: Arc::new(prepared),
            continues: None,
            inputs: if self.predecessor.is_some() {
                RuntimeInputs::default()
            } else {
                self.current
                    .map_or_else(RuntimeInputs::default, |current| current.inputs.clone())
            },
        };
        let runtime = runtime_allowance(&snapshot.prepared, snapshot.inputs.allowance(&snapshot)?)?;
        self.admit_with_requirements(
            &snapshot.resources,
            Some(&snapshot.prepared),
            &sink.resident_admission(),
            held.construction_bytes
                .checked_add(runtime)
                .ok_or(SessionError::Invalid("resident runtime allowance overflow"))?,
            0,
            snapshot.file_requirements(),
        )?;
        Ok(snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_engine::{AudioStorageError, native_device_resources::ResourcePreparationError};

    fn limits(
        max_retained_bytes: usize,
        max_construction_peak_bytes: usize,
    ) -> hex_engine::AudioStorageLedgerReservation {
        hex_engine::AudioStorageLedgerReservation {
            data_rows: 16,
            handle_rows: 16,
            root_rows: 16,
            max_retained_bytes,
            max_construction_peak_bytes,
        }
    }

    #[test]
    fn derived_admission_uses_the_tightest_retained_staged_and_row_budgets() {
        let inventory = hex_engine::native_device_resources::DeviceResourceInventory {
            retained: hex_engine::AudioRootStorageSummary {
                data_rows_used: 10,
                retained_bytes: 1000,
                construction_peak_bytes: 1200,
                ..Default::default()
            },
            construction: hex_engine::AudioRootStorageSummary {
                data_rows_used: 14,
                retained_bytes: 1100,
                construction_peak_bytes: 1500,
                ..Default::default()
            },
            retained_frames: 0,
            construction_frames: 0,
        };
        for reservation in [limits(1300, 2000), limits(1500, 1800)] {
            let room = AdditionalStorage::after_inspection(&inventory, reservation);
            room.check(2, 300).unwrap();
            assert!(matches!(
                room.check(3, 300),
                Err(SessionError::NativeResource(
                    ResourcePreparationError::Storage(AudioStorageError::Capacity)
                ))
            ));
            assert!(matches!(
                room.check(2, 301),
                Err(SessionError::NativeResource(
                    ResourcePreparationError::Storage(AudioStorageError::ReservationExceeded)
                ))
            ));
        }
    }

    #[test]
    fn admitted_inventory_recheck_enforces_retained_peak_staged_and_overflow_limits() {
        let inventory = AdmittedInventory {
            additional: AdditionalStorage { rows: 0, bytes: 0 },
            base_retained_bytes: 1_000,
            base_construction_bytes: 1_200,
        };
        let reservation = limits(1_500, 2_000);
        assert!(inventory.recheck_allowances(500, 300, reservation).is_ok());

        let retained_err = inventory
            .recheck_allowances(501, 0, reservation)
            .unwrap_err();
        assert!(matches!(
            retained_err,
            SessionError::NativeResource(ResourcePreparationError::Storage(
                AudioStorageError::ReservationExceeded
            ))
        ));

        let peak_err = inventory
            .recheck_allowances(400, 601, reservation)
            .unwrap_err();
        assert!(matches!(
            peak_err,
            SessionError::NativeResource(ResourcePreparationError::Storage(
                AudioStorageError::ReservationExceeded
            ))
        ));

        let staged_peak_err = inventory
            .recheck_allowances(400, 401, reservation)
            .unwrap_err();
        assert!(matches!(
            staged_peak_err,
            SessionError::NativeResource(ResourcePreparationError::Storage(
                AudioStorageError::ReservationExceeded
            ))
        ));

        let overflow_err = inventory
            .recheck_allowances(usize::MAX, 0, reservation)
            .unwrap_err();
        assert!(matches!(
            overflow_err,
            SessionError::NativeResource(ResourcePreparationError::Storage(
                AudioStorageError::Overflow
            ))
        ));
    }
}
