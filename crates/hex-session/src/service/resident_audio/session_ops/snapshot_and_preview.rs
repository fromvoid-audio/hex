//! Document replacement, snapshot publish/restore, preview, recording, and bounce history.
use super::super::*;

impl Session {
    /// Prepare the complete candidate before its reserved Session swap. Every predecessor owner,
    /// including unused originals/media, remains admitted through the replacement attempt.
    /// No old monitor client is attached to a new document merely because its TrackId is reused.
    pub(in crate::service) fn prepare_resident_document_replacement(
        &self,
        old: &Session,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Snapshot, SessionError> {
        let mut inputs = self.document_replacement_inputs(old, admission, current)?;
        inputs.cancel = cancel;
        let mut snapshot = inputs.prepare_for_session(self.project(), self, sink, context)?;
        let metadata = ResidentPublicationMetadata {
            source_origin: crate::service::ResidentSourceOrigin::Unknown,
            clip_preview: None,
            context,
            device_preview: None,
            tuning_preview: None,
            seek_request: None,
            stopped_restore: false,
            computer_keyboard_request: None,
            gain_recording_track: None,
            requires_preroll: snapshot.prepared.arrangement_seek_requires_preroll(),
        };
        inputs.publish_tagged_with_policy(
            &mut snapshot,
            self.project(),
            sink,
            metadata,
            ResidentPublicationPolicy::ReplaceDocument {
                requires_plugin_profile: crate::service::audio_sink::requires_plugin_profile(
                    self.project(),
                ),
            },
        )?;
        sink.finish_resident_document_replacement()
            .map_err(SessionError::NativeAudio)?;
        // The caller now performs only fixed canonical/document moves.
        Ok(snapshot)
    }

    /// Bind the exact candidate and predecessor owners before preparation.
    pub(in crate::service) fn document_replacement_inputs<'a>(
        &'a self,
        old: &'a Session,
        admission: sampler_export::Admission<'a>,
        current: Option<&'a Snapshot>,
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
            native: NativeSamplerSources::Committed(&self.native_assets),
            limits: self.native_reservation.ok_or(SessionError::Invalid(
                "resident resource reservation unavailable",
            ))?,
            max_frames: self.max_resident_frames,
            shutdown: &self.shutdown,
            cancel: None,
            admission,
            current,
            predecessor: Some(old),
            legacy: self
                .media
                .values()
                .flat_map(|media| [&media.source_audio, &media.audio])
                .collect(),
        })
    }

    pub(in crate::service) fn publish_resident_snapshot(
        &self,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<Snapshot, SessionError> {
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
            native: NativeSamplerSources::Committed(&self.native_assets),
            limits: self.native_reservation.ok_or(SessionError::Invalid(
                "resident resource reservation unavailable",
            ))?,
            max_frames: self.max_resident_frames,
            shutdown: &self.shutdown,
            cancel: None,
            admission,
            current,
            legacy: self
                .media
                .values()
                .flat_map(|media| [&media.source_audio, &media.audio])
                .collect(),
        };
        let result = (|| {
            let mut snapshot = inputs.prepare_for_session(self.project(), self, sink, context)?;
            snapshot.source_origin = ResidentSourceOrigin::CanonicalCandidate;
            inputs.publish(&mut snapshot, self.project(), sink, context)?;
            Ok(snapshot)
        })();
        sink.finish_resident_effect_edit(context, result.is_ok());
        result
    }

    /// Respawn a single degraded VST3 plugin from its last confirmed canonical
    /// `NativeDeviceState` and republish the unchanged canonical project without
    /// modifying Undo history or interrupting healthy plugins.
    pub(in crate::service) fn reload_plugin_snapshot(
        &self,
        context: hex_engine::AudioSourceContext,
        device: hex_project::DeviceId,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<Snapshot, SessionError> {
        let mut inputs = self.resident_seek_inputs(admission, current, None)?;
        inputs.preparing_edit = true;
        inputs.reload_plugin_device = Some(device.value());
        let result = (|| {
            let mut snapshot = inputs.prepare_for_session(self.project(), self, sink, context)?;
            snapshot.source_origin = ResidentSourceOrigin::CanonicalCandidate;
            inputs.publish(&mut snapshot, self.project(), sink, context)?;
            Ok(snapshot)
        })();
        sink.finish_resident_effect_edit(context, result.is_ok());
        result
    }

    /// Recompile the same canonical project after the native owner renewed its
    /// endpoints. No editor command, revision advance or history entry occurs.
    pub(in crate::service) fn restore_resident_snapshot(
        &self,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<Snapshot, SessionError> {
        self.restore_resident_snapshot_with_metadata(context, sink, admission, current, true)
    }

    /// Recompile only after the fresh output restored the same opaque plugin
    /// state. This changes neither the canonical revision nor musical history.
    pub(in crate::service) fn restore_plugin_state_snapshot(
        &self,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<Snapshot, SessionError> {
        self.restore_resident_snapshot_with_metadata(context, sink, admission, current, false)
    }

    fn restore_resident_snapshot_with_metadata(
        &self,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
        stopped_restore: bool,
    ) -> Result<Snapshot, SessionError> {
        let mut inputs = self.resident_seek_inputs(admission, current, None)?;
        inputs.restoring_plugin_state = !stopped_restore;
        let mut snapshot = inputs.prepare_for_session(self.project(), self, sink, context)?;
        let metadata = ResidentPublicationMetadata {
            source_origin: crate::service::ResidentSourceOrigin::Unknown,
            clip_preview: None,
            context,
            device_preview: None,
            tuning_preview: None,
            seek_request: None,
            stopped_restore,
            computer_keyboard_request: None,
            gain_recording_track: snapshot.prepared.gain_recording_track(),
            requires_preroll: snapshot.prepared.arrangement_seek_requires_preroll(),
        };
        let selected = snapshot.inputs.clone();
        self.publish_resident_runtime_inputs(
            &mut snapshot,
            ResidentPublishContext {
                sink,
                admission,
                metadata,
                policy: if stopped_restore {
                    ResidentPublicationPolicy::InstallFreshRuntime
                } else {
                    ResidentPublicationPolicy::RestorePluginState
                },
            },
            selected,
            None,
        )?;
        Ok(snapshot)
    }

    pub(in crate::service) fn prepare_resident_preview(
        &self,
        edit: resident_preview::Edit,
        identity: resident_preview::Identity,
        resident: ResidentSinkContext<'_>,
        current: &Snapshot,
        cancel: Option<&AtomicBool>,
        phases: Option<&mut crate::service::diagnostics::SectionPhases>,
    ) -> Result<(Arc<Project>, Snapshot), SessionError> {
        let ResidentSinkContext {
            context,
            sink,
            admission,
        } = resident;
        let prepare = |command: Command,
                       staged: Option<crate::PreparedImport>,
                       native: NativeSamplerSources<'_>| {
            let mut inputs = self.resident_seek_inputs(admission, Some(current), cancel)?;
            inputs.stopped_history = true;
            inputs.native = native;
            let start = phases.as_ref().map(|_| std::time::Instant::now());
            let project = self.editor.stage_preview(command)?;
            let media = std::cell::OnceCell::new();
            if let Some(member) = &staged {
                let mut bank = self.media_bank();
                // A retained event can change media without changing the container asset.
                let asset =
                    crate::session_import::new_import_asset(self.project(), &project, &bank)?;
                if bank.insert(asset, member.audio.clone()).is_some() {
                    return Err(SessionError::Invalid("preview asset already exists"));
                }
                media.get_or_init(|| bank);
                inputs.legacy.extend([&member.source_audio, &member.audio]);
            }
            let edited = start.map(|_| std::time::Instant::now());
            let (mut snapshot, incremental) = inputs.prepare_with_deferred_resources(
                &project,
                sink,
                || CompileResources {
                    media: media.get_or_init(|| self.media_bank()),
                    table: self.sine_table(),
                    transforms: &self.audio_transforms,
                    waveforms: &self.audio_clip_waveforms,
                },
                PrepareOptions {
                    tuning_source: Some((
                        self.project(),
                        matches!(identity, resident_preview::Identity::Tuning(_)),
                    )),
                    ..Default::default()
                },
                context,
            )?;
            snapshot.source_origin = identity.source_origin();
            if cancel.is_some_and(|cancel| cancel.load(Ordering::Acquire)) {
                return Err(SessionError::Invalid("clip audition cancelled"));
            }
            let metadata = ResidentPublicationMetadata {
                source_origin: ResidentSourceOrigin::Unknown,
                clip_preview: match &identity {
                    resident_preview::Identity::Clip(target) => target.move_identity(),
                    _ => None,
                },
                context,
                device_preview: match identity {
                    resident_preview::Identity::Device(id) => Some(id),
                    _ => None,
                },
                tuning_preview: match identity {
                    resident_preview::Identity::Tuning(id) => Some(id),
                    _ => None,
                },
                seek_request: None,
                stopped_restore: false,
                computer_keyboard_request: None,
                gain_recording_track: snapshot.prepared.gain_recording_track(),
                requires_preroll: snapshot.prepared.arrangement_seek_requires_preroll(),
            };
            let prepared = start.map(|_| std::time::Instant::now());
            let published = inputs.publish_tagged(&mut snapshot, &project, sink, metadata);
            if let (Some(phases), Some(start), Some(edited), Some(prepared)) =
                (phases, start, edited, prepared)
            {
                phases.incremental = Some(incremental);
                phases.edit += edited.duration_since(start);
                phases.prepare += prepared.duration_since(edited);
                phases.publish += prepared.elapsed();
            }
            published?;
            Ok::<_, SessionError>((project, snapshot))
        };
        let committed = NativeSamplerSources::Committed(&self.native_assets);
        let result = match edit {
            resident_preview::Edit::SamplerControl(edit) => {
                if edit.context != context {
                    return Err(SessionError::Invalid("sampler preview target changed"));
                }
                prepare(edit.command(self.project())?, None, committed)
            }
            resident_preview::Edit::Sampler(file) => {
                if file.context != context {
                    return Err(SessionError::Invalid("sampler preview target changed"));
                }
                self.with_sampler_preview(
                    file,
                    cancel.unwrap_or(&self.shutdown),
                    |command, stage| prepare(command, None, NativeSamplerSources::Staged(stage)),
                )
            }
            resident_preview::Edit::Command(command) => prepare(command, None, committed),
            resident_preview::Edit::File(file) => {
                if self.audio_mode() != DocumentAudioMode::Resident || !file.path.is_absolute() {
                    return Err(SessionError::Invalid(
                        "file audition requires resident audio and an absolute path",
                    ));
                }
                if let Some(member) = self.unchanged_resident_import(&file.path)
                    && let Some(asset) = self.reusable_import_asset(&member)
                {
                    prepare(
                        Command::from(hex_project::ClipCommand::ReplaceAudioClipAsset {
                            clip: file.clip,
                            event: file.event.map(hex_project::AudioEventSampleTarget::Replace),
                            expected_asset: file.expected_asset,
                            asset,
                        }),
                        None,
                        committed,
                    )
                } else {
                    let remaining = self
                        .max_resident_frames()
                        .saturating_sub(self.resident_frames());
                    let member = truncated_import::ImportDecode::default().prepare_cancellable(
                        self,
                        file.path,
                        remaining,
                        cancel.unwrap_or(&self.shutdown),
                    )?;
                    admission.check_legacy_stage(self, std::slice::from_ref(&member))?;
                    prepare(
                        member.replacement_command(
                            file.clip,
                            file.event.map(hex_project::AudioEventSampleTarget::Replace),
                            file.expected_asset,
                        )?,
                        Some(member),
                        committed,
                    )
                }
            }
        };
        sink.finish_resident_effect_edit(context, result.is_ok());
        result
    }

    /// Source-bound worker-side preparation for a transient verified clip move
    /// using the real Session media bank, current native device resources, and
    /// host file catalog without publishing a graph, transferring ownership, or
    /// mutating canonical project/history.
    pub(in crate::service) fn prepare_verified_clip_move_snapshot(
        &self,
        command: Command,
        resident: ResidentSinkContext<'_>,
        current: &Snapshot,
        cancel: &Arc<AtomicBool>,
    ) -> Result<(Arc<Project>, Snapshot), SessionError> {
        let ResidentSinkContext {
            context,
            sink,
            admission,
        } = resident;
        let mut inputs =
            self.resident_seek_inputs(admission, Some(current), Some(cancel.as_ref()))?;
        inputs.stopped_history = true;
        let result = self.audio_transforms.with_preview_cancellation(cancel, || {
            let project = self.editor.stage_preview(command)?;
            let media = self.media_bank();
            let mut snapshot = inputs.prepare_transition(
                self.project(),
                &project,
                false,
                sink,
                CompileResources {
                    media: &media,
                    table: self.sine_table(),
                    transforms: &self.audio_transforms,
                    waveforms: &self.audio_clip_waveforms,
                },
                context,
            )?;
            snapshot.source_origin = ResidentSourceOrigin::ClipMovePreview;
            if cancel.load(Ordering::Acquire) || self.shutdown.load(Ordering::Acquire) {
                return Err(SessionError::Invalid("clip audition cancelled"));
            }
            Ok::<_, SessionError>((project, snapshot))
        });
        sink.finish_resident_effect_edit(context, result.is_ok());
        result
    }

    /// Publish an already-prepared transient verified clip move snapshot through
    /// the ordinary native publication owner without re-running preparation.
    pub(in crate::service) fn publish_verified_clip_move_snapshot(
        &self,
        project: &Project,
        snapshot: &mut Snapshot,
        identity: ClipMovePreviewIdentity,
        resident: ResidentSinkContext<'_>,
        current: &Snapshot,
        cancel: &AtomicBool,
    ) -> Result<(), SessionError> {
        let ResidentSinkContext {
            context,
            sink,
            admission,
        } = resident;
        let mut inputs = self.resident_seek_inputs(admission, Some(current), Some(cancel))?;
        inputs.stopped_history = true;
        if cancel.load(Ordering::Acquire) || self.shutdown.load(Ordering::Acquire) {
            return Err(SessionError::Invalid("clip audition cancelled"));
        }
        let metadata = ResidentPublicationMetadata {
            source_origin: ResidentSourceOrigin::Unknown,
            clip_preview: Some(identity),
            context,
            device_preview: None,
            tuning_preview: None,
            seek_request: None,
            stopped_restore: false,
            computer_keyboard_request: None,
            gain_recording_track: snapshot.prepared.gain_recording_track(),
            requires_preroll: snapshot.prepared.arrangement_seek_requires_preroll(),
        };
        inputs.publish_tagged(snapshot, project, sink, metadata)?;
        Ok(())
    }
    /// Restore canonical audio as a successor to a preview that may have
    /// advanced a foreign worker. The older canonical graph can lack the
    /// program of an unfinished quantum.
    pub(in crate::service) fn restore_resident_preview_with_foreign_programs(
        &self,
        current: &Snapshot,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        context: hex_engine::AudioSourceContext,
    ) -> Result<Snapshot, SessionError> {
        let inputs = Inputs {
            native_parameter_input: current.prepared.native_parameter_input_target(),
            stopped_history: true,
            ..self.resident_seek_inputs(admission, Some(current), None)?
        };
        let project = self.project();
        let result = (|| {
            let media = self.media_bank();
            let mut snapshot = inputs.prepare_with_gain(
                project,
                sink,
                CompileResources {
                    media: &media,
                    table: self.sine_table(),
                    transforms: &self.audio_transforms,
                    waveforms: &self.audio_clip_waveforms,
                },
                PrepareOptions {
                    gain_recording: current.prepared.gain_recording_track(),
                    ..PrepareOptions::default()
                },
                context,
            )?;
            inputs.publish(&mut snapshot, project, sink, context)?;
            Ok(snapshot)
        })();
        sink.finish_resident_effect_edit(context, result.is_ok());
        result
    }

    fn prepare_with_recording_targets(
        &self,
        gain_recording: Option<hex_project::TrackId>,
        native_parameter_input: Option<hex_engine::NativeParameterInputTarget>,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: &Snapshot,
    ) -> Result<Snapshot, SessionError> {
        let inputs = Inputs {
            native_parameter_input,
            stopped_history: true,
            ..self.resident_seek_inputs(admission, Some(current), None)?
        };
        let result = (|| {
            let media = self.media_bank();
            let mut snapshot = inputs.prepare_with_gain(
                self.project(),
                sink,
                CompileResources {
                    media: &media,
                    table: self.sine_table(),
                    transforms: &self.audio_transforms,
                    waveforms: &self.audio_clip_waveforms,
                },
                PrepareOptions {
                    gain_recording,
                    ..PrepareOptions::default()
                },
                context,
            )?;
            inputs.publish(&mut snapshot, self.project(), sink, context)?;
            Ok(snapshot)
        })();
        sink.finish_resident_effect_edit(context, result.is_ok());
        result
    }

    pub(in crate::service) fn prepare_resident_gain_recording(
        &self,
        track: hex_project::TrackId,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: &Snapshot,
    ) -> Result<Snapshot, SessionError> {
        self.prepare_with_recording_targets(
            Some(track),
            current.prepared.native_parameter_input_target(),
            context,
            sink,
            admission,
            current,
        )
    }

    pub(in crate::service) fn prepare_resident_native_parameter_recording(
        &self,
        input: Option<hex_engine::NativeParameterInputTarget>,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: &Snapshot,
    ) -> Result<Snapshot, SessionError> {
        self.prepare_with_recording_targets(
            current.prepared.gain_recording_track(),
            input,
            context,
            sink,
            admission,
            current,
        )
    }

    pub(in crate::service) fn bounce_history_snapshot(
        &mut self,
        redo: bool,
        position: ArrangementEditPosition,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<Option<(Created, Snapshot)>, SessionError> {
        self.resident_transition(
            Transition::BounceHistory { redo, position },
            context,
            sink,
            admission,
            current,
            None,
        )
    }
}
