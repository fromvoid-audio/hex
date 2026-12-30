//! Sampler import/edit, seek admission/publication, runtime inputs, and paused monitoring.
use super::super::*;

impl Session {
    pub(in crate::service) fn import_resident_sampler(
        &mut self,
        decoded: hex_media::DecodedAudio,
        cancel: &AtomicBool,
        destination: crate::native_assets::NativeAssetDestination,
        resident: ResidentSinkContext<'_>,
        current: Option<&Snapshot>,
    ) -> Result<(Created, Snapshot), SessionError> {
        let ResidentSinkContext {
            context,
            sink,
            admission,
        } = resident;
        let legacy = self
            .media
            .values()
            .flat_map(|media| [&media.source_audio, &media.audio])
            .chain(std::iter::once(decoded.audio()))
            .collect::<Vec<_>>();
        let current_view = current.map_or(DeviceResourceAdmission::default(), Snapshot::admission);
        let views = sink.resident_admission();
        let registered = [current_view, views[0], views[1], views[2]];
        sampler_export::Admission {
            native: sink.native_sampler_hold(),
            ..admission
        }
        .check_native_originals_registered(
            NativeSamplerSources::Committed(&self.native_assets),
            &legacy,
            self.native_reservation,
            self.max_resident_frames,
            None,
            &registered,
        )?;
        let limits = self.native_reservation.ok_or(SessionError::Invalid(
            "resident resource reservation unavailable",
        ))?;
        let max_frames = self.max_resident_frames;
        let shutdown = Arc::clone(&self.shutdown);
        let legacy = self
            .media
            .values()
            .flat_map(|media| [&media.source_audio, &media.audio])
            .cloned()
            .collect::<Vec<_>>();
        let legacy_refs = legacy.iter().collect::<Vec<_>>();
        // Both closures run synchronously and never overlap. Checked borrows preserve an explicit
        // failure if that contract changes, without storing a sink in Session or a UI event.
        let sink = std::cell::RefCell::new(sink);
        let preview = admission.preview.and_then(|preview| {
            let crate::native_assets::NativeAssetDestination::ExistingInstrument {
                owner,
                device,
                ..
            } = &destination
            else {
                return None;
            };
            let resident_preview::Identity::Clip(clip_audition::Target::Sampler(file)) =
                &preview.identity
            else {
                return None;
            };
            (file.owner == *owner && file.device == *device && file.path == decoded.path())
                .then_some(&preview.snapshot.resources)
        });
        let result = self.import_device_asset_prepared(
            decoded,
            cancel,
            preview,
            destination,
            |project, media, table, transforms, waveforms, stage, _| {
                let inputs = Inputs {
                    native_parameter_input: None,
                    plugin_effect: None,
                    device_insert_control: None,
                    restoring_plugin_state: false,
                    preparing_edit: false,
                    power_on: None,
                    running_power_off: None,
                    hosted_move: None,
                    reload_plugin_device: None,
                    stopped_history: true,
                    predecessor: None,
                    native: NativeSamplerSources::Staged(stage),
                    limits,
                    max_frames,
                    shutdown: &shutdown,
                    cancel: Some(cancel),
                    admission,
                    current,
                    legacy: legacy_refs.clone(),
                };
                let mut sink = sink.try_borrow_mut().map_err(|_| {
                    SessionError::Invalid("resident publication is already borrowed")
                })?;
                inputs.prepare(
                    project,
                    &mut **sink,
                    CompileResources {
                        media,
                        table,
                        transforms,
                        waveforms,
                    },
                    context,
                )
            },
            |project, snapshot, stage| {
                let inputs = Inputs {
                    native_parameter_input: None,
                    plugin_effect: None,
                    device_insert_control: None,
                    restoring_plugin_state: false,
                    preparing_edit: false,
                    power_on: None,
                    running_power_off: None,
                    hosted_move: None,
                    reload_plugin_device: None,
                    stopped_history: true,
                    predecessor: None,
                    native: NativeSamplerSources::Staged(stage),
                    limits,
                    max_frames,
                    shutdown: &shutdown,
                    cancel: Some(cancel),
                    admission,
                    current,
                    legacy: legacy_refs.clone(),
                };
                let mut sink = sink.try_borrow_mut().map_err(|_| {
                    SessionError::Invalid("resident publication is already borrowed")
                })?;
                inputs.publish(snapshot, project, &mut **sink, context)?;
                Ok(())
            },
        );
        sink.into_inner()
            .finish_resident_effect_edit(context, result.is_ok());
        result
    }

    /// Execute one canonical command while staging a verified batch of preset
    /// or default original-rate audio files into `self.native_assets` and
    /// publishing the resulting resident snapshot atomically.
    pub(in crate::service) fn execute_resident_command_with_originals(
        &mut self,
        command: Command,
        originals: Vec<(hex_project::AssetId, hex_media::DecodedAudio)>,
        resident: ResidentSinkContext<'_>,
        current: Option<&Snapshot>,
    ) -> Result<(Created, Snapshot), SessionError> {
        self.execute_resident_command_with_verified_originals(
            command,
            originals,
            resident,
            current,
            |_| Ok(()),
        )
    }

    /// Execute one canonical command while optionally staging verified original-rate
    /// audio files into `self.native_assets`, checking `verify_stage` against the
    /// staged native bank before preparing or committing, and publishing atomically.
    pub(in crate::service) fn execute_resident_command_with_verified_originals(
        &mut self,
        command: Command,
        originals: Vec<(hex_project::AssetId, hex_media::DecodedAudio)>,
        resident: ResidentSinkContext<'_>,
        current: Option<&Snapshot>,
        verify_stage: impl FnOnce(
            &hex_engine::native_device_resources::StagedNativeAssetView<'_>,
        ) -> Result<(), SessionError>,
    ) -> Result<(Created, Snapshot), SessionError> {
        let ResidentSinkContext {
            context,
            sink,
            admission,
        } = resident;
        let limits = self.native_reservation.ok_or(SessionError::Invalid(
            "resident resource reservation unavailable",
        ))?;
        let max_frames = self.max_resident_frames;
        let shutdown = Arc::clone(&self.shutdown);
        let legacy = self
            .media
            .values()
            .flat_map(|media| [&media.source_audio, &media.audio])
            .cloned()
            .collect::<Vec<_>>();
        let legacy_refs = legacy.iter().collect::<Vec<_>>();
        if originals.is_empty() {
            let media = self.media_bank();
            let table = self.sine_table();
            let transforms = &self.audio_transforms;
            let waveforms = &self.audio_clip_waveforms;
            let native_assets = &self.native_assets;
            let result = self
                .editor
                .execute_prepared_transition(command, |source, project| {
                    let inputs = Inputs {
                        native_parameter_input: None,
                        plugin_effect: None,
                        device_insert_control: None,
                        restoring_plugin_state: false,
                        preparing_edit: true,
                        power_on: None,
                        running_power_off: None,
                        hosted_move: None,
                        reload_plugin_device: None,
                        stopped_history: true,
                        predecessor: None,
                        native: NativeSamplerSources::Committed(native_assets),
                        limits,
                        max_frames,
                        shutdown: &shutdown,
                        cancel: None,
                        admission,
                        current,
                        legacy: legacy_refs.clone(),
                    };
                    let mut snapshot = inputs.prepare_transition(
                        source,
                        project,
                        false,
                        sink,
                        CompileResources {
                            media: &media,
                            table,
                            transforms,
                            waveforms,
                        },
                        context,
                    )?;
                    snapshot.source_origin = ResidentSourceOrigin::CanonicalCandidate;
                    inputs.publish(&mut snapshot, project, sink, context)?;
                    Ok(snapshot)
                });
            sink.finish_resident_effect_edit(context, result.is_ok());
            return result;
        }
        let legacy_precheck = self
            .media
            .values()
            .flat_map(|media| [&media.source_audio, &media.audio])
            .chain(originals.iter().map(|(_, decoded)| decoded.audio()))
            .collect::<Vec<_>>();
        let current_view = current.map_or(DeviceResourceAdmission::default(), Snapshot::admission);
        let views = sink.resident_admission();
        let registered = [current_view, views[0], views[1], views[2]];
        sampler_export::Admission {
            native: sink.native_sampler_hold(),
            ..admission
        }
        .check_native_originals_registered(
            NativeSamplerSources::Committed(&self.native_assets),
            &legacy_precheck,
            self.native_reservation,
            self.max_resident_frames,
            None,
            &registered,
        )?;
        let cancel = AtomicBool::new(false);
        let sink = std::cell::RefCell::new(sink);
        let result = self.execute_command_with_native_originals_prepared(
            command,
            originals,
            &cancel,
            |source, project, media, table, transforms, waveforms, stage, _| {
                verify_stage(stage)?;
                let inputs = Inputs {
                    native_parameter_input: None,
                    plugin_effect: None,
                    device_insert_control: None,
                    restoring_plugin_state: false,
                    preparing_edit: true,
                    power_on: None,
                    running_power_off: None,
                    hosted_move: None,
                    reload_plugin_device: None,
                    stopped_history: true,
                    predecessor: None,
                    native: NativeSamplerSources::Staged(stage),
                    limits,
                    max_frames,
                    shutdown: &shutdown,
                    cancel: None,
                    admission,
                    current,
                    legacy: legacy_refs.clone(),
                };
                let mut sink = sink.try_borrow_mut().map_err(|_| {
                    SessionError::Invalid("resident publication is already borrowed")
                })?;
                let mut snapshot = inputs.prepare_transition(
                    source,
                    project,
                    false,
                    &mut **sink,
                    CompileResources {
                        media,
                        table,
                        transforms,
                        waveforms,
                    },
                    context,
                )?;
                snapshot.source_origin = ResidentSourceOrigin::CanonicalCandidate;
                Ok(snapshot)
            },
            |project, snapshot, stage| {
                let inputs = Inputs {
                    native_parameter_input: None,
                    plugin_effect: None,
                    device_insert_control: None,
                    restoring_plugin_state: false,
                    preparing_edit: true,
                    power_on: None,
                    running_power_off: None,
                    hosted_move: None,
                    reload_plugin_device: None,
                    stopped_history: true,
                    predecessor: None,
                    native: NativeSamplerSources::Staged(stage),
                    limits,
                    max_frames,
                    shutdown: &shutdown,
                    cancel: None,
                    admission,
                    current,
                    legacy: legacy_refs.clone(),
                };
                let mut sink = sink.try_borrow_mut().map_err(|_| {
                    SessionError::Invalid("resident publication is already borrowed")
                })?;
                inputs.publish(snapshot, project, &mut **sink, context)?;
                Ok(())
            },
        );
        sink.into_inner()
            .finish_resident_effect_edit(context, result.is_ok());
        result
    }
    pub(in crate::service) fn sampler_resident_edit(
        &mut self,
        edit: SamplerEdit,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<Option<(Created, Snapshot)>, SessionError> {
        match edit {
            SamplerEdit::Parameter(edit) => {
                let original = self
                    .project()
                    .device(edit.device)
                    .ok_or(SessionError::Invalid("sampler target is unavailable"))?
                    .state();
                let state = hex_engine::patch_sampler_parameter_on_control(
                    edit.parameter,
                    original,
                    edit.value,
                )?;
                self.resident_transition(
                    Transition::Command(Box::new(Command::from(
                        hex_project::DeviceCommand::ReplaceDeviceState {
                            device: edit.device,
                            state,
                        },
                    ))),
                    context,
                    sink,
                    admission,
                    current,
                    Some(&edit.cancel),
                )
            }
            SamplerEdit::Slice(edit) => {
                let original = self
                    .project()
                    .device(edit.device)
                    .ok_or(SessionError::Invalid("sampler target is unavailable"))?
                    .state();
                let state = hex_engine::patch_sampler_slices_on_control(
                    edit.edit.into_markers()?,
                    original,
                )?;
                self.resident_transition(
                    Transition::Command(Box::new(Command::from(
                        hex_project::DeviceCommand::ReplaceDeviceState {
                            device: edit.device,
                            state,
                        },
                    ))),
                    context,
                    sink,
                    admission,
                    current,
                    Some(&edit.cancel),
                )
            }
            SamplerEdit::LoopRegion(edit) => {
                let original = self
                    .project()
                    .device(edit.device)
                    .ok_or(SessionError::Invalid("sampler target is unavailable"))?
                    .state();
                let state = crate::service::sampler_parameter::patch_sampler_loop_region_state(
                    original,
                    edit.loop_start,
                    edit.loop_end,
                )?;
                self.resident_transition(
                    Transition::Command(Box::new(Command::from(
                        hex_project::DeviceCommand::ReplaceDeviceState {
                            device: edit.device,
                            state,
                        },
                    ))),
                    context,
                    sink,
                    admission,
                    current,
                    Some(&edit.cancel),
                )
            }
            SamplerEdit::Clear(edit) => {
                let original = self
                    .project()
                    .device(edit.device)
                    .ok_or(SessionError::Invalid("sampler target is unavailable"))?
                    .state();
                let state = crate::service::sampler_parameter::clear_sampler_state(original)
                    .map_err(|_| SessionError::Invalid("sampler cannot be cleared"))?;
                self.resident_transition(
                    Transition::Command(Box::new(Command::from(
                        hex_project::DeviceCommand::ReplaceDeviceState {
                            device: edit.device,
                            state,
                        },
                    ))),
                    context,
                    sink,
                    admission,
                    current,
                    Some(&edit.cancel),
                )
            }
            SamplerEdit::Midi(edit) => self.resident_transition(
                Transition::MidiCommand(edit.command),
                context,
                sink,
                admission,
                current,
                Some(&edit.cancel),
            ),
            SamplerEdit::History(edit) => self.resident_transition(
                Transition::History { redo: edit.redo },
                context,
                sink,
                admission,
                current,
                Some(&edit.cancel),
            ),
            SamplerEdit::Replacement(edit) => {
                if edit.cancel.load(Ordering::Acquire) {
                    return Err(SessionError::Invalid("sampler replacement cancelled"));
                }
                let decoded = hex_media::decode_wav_file_cancellable(
                    &edit.path,
                    Limits::new(IMPORT_FILE_LIMIT, IMPORT_FRAME_LIMIT),
                    &edit.cancel,
                )?;
                let (state, source_slot) = hex_engine::sampler_replacement_template_on_control(
                    &edit.expected_state,
                    decoded.audio().frames().len(),
                )?;
                self.import_resident_sampler(
                    decoded,
                    &edit.cancel,
                    crate::native_assets::NativeAssetDestination::ExistingInstrument {
                        owner: edit.owner,
                        device: edit.device,
                        expected_state: edit.expected_state,
                        state,
                        source_slot,
                    },
                    ResidentSinkContext {
                        context,
                        sink,
                        admission,
                    },
                    current,
                )
                .map(Some)
            }
        }
    }
    pub(in crate::service) fn admit_resident_seek(
        &self,
        current: &Snapshot,
        sink: &dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        extra_bytes: usize,
    ) -> Result<(), SessionError> {
        let inputs = self.resident_seek_inputs(admission, None, None)?;
        inputs.admit(
            &current.resources,
            Some(&current.prepared),
            &sink.resident_admission(),
            sink.native_sampler_hold()
                .construction_bytes
                .checked_add(extra_bytes)
                .ok_or(SessionError::Invalid("seek storage allowance overflow"))?,
            0,
        )
    }
    pub(in crate::service) fn publish_resident_seek(
        &self,
        snapshot: &Snapshot,
        project: &Project,
        current: &mut Snapshot,
        mut playback: Playback,
        publish: ResidentPublishContext<'_>,
        cancelled: &AtomicBool,
    ) -> Result<ResidentPublicationAcceptance, SessionError> {
        let ResidentPublishContext {
            sink,
            admission,
            metadata,
            policy,
        } = publish;
        let mut selected = snapshot.inputs.clone();
        let extra = selected.allowance(snapshot)?;
        let input_bytes = extra
            .arrangement
            .checked_add(extra.monitor)
            .ok_or(SessionError::Invalid("seek storage allowance overflow"))?;
        self.admit_resident_seek(current, sink, admission, input_bytes)?;
        selected.attach(project, &mut playback, &snapshot.resources)?;
        selected.selected_after(&current.inputs)?;
        let accepted = self
            .resident_seek_inputs(admission, Some(current), Some(cancelled))?
            .publish_runtime(
                snapshot,
                playback,
                sink,
                PublicationDirective { metadata, policy },
                extra,
                None,
            )?;
        if Arc::ptr_eq(&current.prepared, &snapshot.prepared) {
            current.record_submission(metadata.context, accepted);
        } else {
            current.submission = None;
        }
        selected.cancel_retired_from(&current.inputs);
        current.inputs = selected;
        Ok(accepted)
    }
    pub(in crate::service) fn publish_resident_runtime_inputs(
        &self,
        snapshot: &mut Snapshot,
        publish: ResidentPublishContext<'_>,
        selected: RuntimeInputs,
        required: Option<RequiredInput>,
    ) -> Result<Option<hex_engine::live_keyboard_runtime::ComputerKeyboardTuningHint>, SessionError>
    {
        let context = publish.metadata.context;
        let (hint, accepted, submission) = self.prepare_resident_runtime_inputs(
            snapshot,
            self.project(),
            publish,
            selected,
            required,
        )?;
        snapshot.record_submission(context, submission);
        accepted.cancel_retired_from(&snapshot.inputs);
        snapshot.inputs = accepted;
        Ok(hint)
    }
    pub(in crate::service) fn prepare_resident_runtime_inputs(
        &self,
        snapshot: &Snapshot,
        project: &Project,
        publish: ResidentPublishContext<'_>,
        mut selected: RuntimeInputs,
        required: Option<RequiredInput>,
    ) -> Result<
        (
            Option<hex_engine::live_keyboard_runtime::ComputerKeyboardTuningHint>,
            RuntimeInputs,
            ResidentPublicationAcceptance,
        ),
        SessionError,
    > {
        let ResidentPublishContext {
            sink,
            admission,
            metadata,
            policy,
        } = publish;
        let inputs = self.resident_seek_inputs(admission, None, None)?;
        let (policy, section_loop) = inherited_runtime(sink, metadata.context, policy)?;
        let quote = runtime_allowance_with_loop(
            &snapshot.prepared,
            selected.allowance(snapshot)?,
            section_loop,
        )?;
        inputs.admit(
            &snapshot.resources,
            Some(&snapshot.prepared),
            &sink.resident_admission(),
            sink.native_sampler_hold()
                .construction_bytes
                .checked_add(quote)
                .ok_or(SessionError::Invalid("runtime input allowance overflow"))?,
            0,
        )?;
        let mut playback = playback_with_loop(snapshot, section_loop)?;
        let requested = selected.clone();
        selected.attach(project, &mut playback, &snapshot.resources)?;
        if let Some(required) = required
            && !selected.satisfies(&requested, required)
        {
            return Err(SessionError::Invalid(
                requested.unbound_reason(project, &playback, required),
            ));
        }
        selected.selected_after(&snapshot.inputs)?;
        if matches!(required, Some(RequiredInput::Keyboard))
            && metadata.computer_keyboard_request.is_some()
        {
            playback.request_keyboard_selection();
        }
        let hint = playback.computer_keyboard_tuning_hint();
        let accepted = inputs.publish_runtime(
            snapshot,
            playback,
            sink,
            PublicationDirective { metadata, policy },
            selected.allowance(snapshot)?,
            None,
        )?;
        Ok((hint, selected, accepted))
    }
    pub(in crate::service) fn prepare_resident_paused_input_monitor(
        &self,
        request: PausedInputMonitorRequest,
        snapshot: &Snapshot,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
    ) -> Result<hex_engine::PausedTrackMonitor, String> {
        if snapshot.submission != Some(request.source)
            || !request
                .source
                .matches_applied(sink.resident_publication_readiness())
            || self
                .project()
                .track(request.track)
                .is_none_or(|track| track.is_group())
        {
            return Err("paused input monitor source changed".into());
        }
        if snapshot.file_sources.is_some() {
            return Err("paused input monitor requires an in-memory graph".into());
        }
        let inputs = self
            .resident_seek_inputs(admission, None, None)
            .map_err(|error| error.to_string())?;
        let native_runtime = sink.native_sampler_hold().construction_bytes;
        sink.prepare_paused_input_monitor(
            request,
            &snapshot.prepared,
            &snapshot.resources,
            &mut |native| {
                inputs
                    .admit(
                        &snapshot.resources,
                        Some(&snapshot.prepared),
                        native,
                        native_runtime,
                        0,
                    )
                    .map_err(|error| error.to_string())
            },
        )
    }

    pub(in crate::service) fn poll_resident_paused_notes(
        &self,
        snapshot: Option<&Snapshot>,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        cancellation: &RequestCancellation,
    ) -> bool {
        let graph = snapshot.and_then(|snapshot| {
            let source = snapshot.submission?;
            (snapshot.file_sources.is_none() && self.uses_ordinary_worker_publication()).then_some(
                PausedNoteGraph {
                    source,
                    revision: &snapshot.prepared,
                    resources: &snapshot.resources,
                    cancellation,
                },
            )
        });
        let native_runtime = sink.native_sampler_hold().construction_bytes;
        sink.poll_paused_note_monitor(graph, &mut |native| {
            let snapshot = snapshot.ok_or("paused note graph changed")?;
            if cancellation.is_cancelled() {
                return Err("paused note graph changed".into());
            }
            self.resident_seek_inputs(admission, None, None)
                .and_then(|inputs| {
                    inputs.admit(
                        &snapshot.resources,
                        Some(&snapshot.prepared),
                        native,
                        native_runtime,
                        0,
                    )
                })
                .map_err(|error| error.to_string())
        })
    }

    pub(in crate::service::resident_audio) fn resident_seek_inputs<'a>(
        &'a self,
        admission: sampler_export::Admission<'a>,
        current: Option<&'a Snapshot>,
        cancelled: Option<&'a AtomicBool>,
    ) -> Result<Inputs<'a>, SessionError> {
        Ok(Inputs {
            native_parameter_input: None,
            plugin_effect: None,
            device_insert_control: None,
            restoring_plugin_state: false,
            preparing_edit: false,
            power_on: None,
            running_power_off: None,
            hosted_move: None,
            reload_plugin_device: None,
            stopped_history: false,
            predecessor: None,
            native: NativeSamplerSources::Committed(&self.native_assets),
            limits: self.native_reservation.ok_or(SessionError::Invalid(
                "resident resource reservation unavailable",
            ))?,
            max_frames: self.max_resident_frames,
            shutdown: &self.shutdown,
            cancel: cancelled,
            admission,
            current,
            legacy: self
                .media
                .values()
                .flat_map(|media| [&media.source_audio, &media.audio])
                .collect(),
        })
    }
}
