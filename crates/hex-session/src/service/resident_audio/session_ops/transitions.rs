//! Section history/marker operations and resident audio command/history transitions.
use super::super::*;

impl Session {
    /// Validate a structural no-op without invoking the resource-free legacy
    /// compiler on private sampler sources. The existing admitted prepared owner
    /// remains authoritative; neither publication nor history is created.
    pub(in crate::service) fn section_noop_revision(
        &mut self,
        command: Command,
        current: &Snapshot,
    ) -> Result<(Created, Arc<PreparedRevision>), SessionError> {
        self.editor
            .execute_prepared_transition(command, |source, target| {
                if source != target {
                    return Err(SessionError::Invalid(
                        "section no-op changed canonical state",
                    ));
                }
                Ok(Arc::clone(&current.prepared))
            })
    }

    /// The next Undo/Redo step changes only section markers (Pulse #3823).
    pub(in crate::service) fn section_history_marker_only(&self, redo: bool) -> bool {
        !self.editor.next_section_history_requires_publication(redo)
            && self
                .editor
                .inspect_history(redo, |source, target| {
                    source.arrangement_sections() != target.arrangement_sections()
                        && source.differs_only_in_arrangement_sections(target)
                })
                .unwrap_or(false)
    }
    /// Marker-only section edits and their history steps change no playback
    /// input (Pulse #3823). Commit canonically and republish the current
    /// resident preparation under the new editor revision. Publication still
    /// runs because the native source context must follow the revision; only
    /// `prepare_transition` is skipped. A failed publication leaves the current
    /// snapshot and history unchanged.
    pub(in crate::service) fn section_marker_transition(
        &mut self,
        command: Option<Command>,
        redo: bool,
        resident: ResidentSinkContext<'_>,
        current: &mut Snapshot,
        phases: &mut crate::service::diagnostics::SectionPhases,
    ) -> Result<Option<(Created, Arc<PreparedRevision>)>, SessionError> {
        let ResidentSinkContext {
            context,
            sink,
            admission,
        } = resident;
        let started = Instant::now();
        let mut publish_time = Duration::ZERO;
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
            stopped_history: false,
            predecessor: None,
            native: NativeSamplerSources::Committed(&self.native_assets),
            limits: self.native_reservation.ok_or(SessionError::Invalid(
                "resident resource reservation unavailable",
            ))?,
            max_frames: self.max_resident_frames,
            shutdown: &self.shutdown,
            cancel: None,
            admission,
            current: None,
            legacy: self
                .media
                .values()
                .flat_map(|m| [&m.source_audio, &m.audio])
                .collect(),
        };
        let publish = |source: &Project, project: &Project| {
            if !source.differs_only_in_arrangement_sections(project) {
                return Err(SessionError::Invalid(
                    "section marker edit changed playback input",
                ));
            }
            let publish_started = Instant::now();
            inputs.publish(current, project, sink, context)?;
            publish_time = publish_started.elapsed();
            Ok(Arc::clone(&current.prepared))
        };
        let result = match command {
            Some(command) => self
                .editor
                .execute_prepared_transition(command, publish)
                .map(Some),
            None => if redo {
                self.editor.redo_prepared_transition(publish)
            } else {
                self.editor.undo_prepared_transition(publish)
            }
            .map(|prepared| prepared.map(|prepared| (Created::None, prepared))),
        };
        let finish_started = Instant::now();
        sink.finish_resident_effect_edit(context, result.is_ok());
        phases.finish = finish_started.elapsed();
        phases.publish = publish_time;
        phases.edit = (finish_started - started).saturating_sub(publish_time);
        result
    }
    pub(in crate::service) fn section_history_requires_publication(&self, redo: bool) -> bool {
        self.editor.next_section_history_requires_publication(redo)
            || self
                .editor
                .inspect_history(redo, |source, target| {
                    // Automatic first-section creation/resize/clearing tracks ordinary clip,
                    // tempo, and meter edits in the same undo step while both endpoints remain
                    // non-Manual. Structural section edits always set `section_publication` and
                    // transition to `Manual`.
                    let auto_only = source.auto_first_section()
                        != hex_project::AutoFirstSection::Manual
                        && target.auto_first_section() != hex_project::AutoFirstSection::Manual;
                    !auto_only
                        && source.arrangement_sections() != target.arrangement_sections()
                        && (source.tracks() != target.tracks()
                            || source.tempo_map() != target.tempo_map()
                            || source.meter_map() != target.meter_map())
                })
                .unwrap_or(false)
    }
    pub(in crate::service) fn section_snapshot(
        &mut self,
        command: Option<Command>,
        redo: bool,
        position: ArrangementEditPosition,
        resident: ResidentSinkContext<'_>,
        current: Option<&Snapshot>,
        phases: &mut crate::service::diagnostics::SectionPhases,
    ) -> Result<Option<(Created, Snapshot)>, SessionError> {
        let cursor = if position.playing {
            None
        } else {
            Some(self.project().tempo_map().frame_to_beat(position.frame)?)
        };
        let section_loop = position
            .section_loop
            .map(|region| -> Result<_, SessionError> {
                Ok((
                    self.project().tempo_map().frame_to_beat(region.start())?,
                    self.project().tempo_map().frame_to_beat(region.end())?,
                ))
            })
            .transpose()?;
        let transition = match command {
            Some(command) => Transition::SectionCommand {
                command: Box::new(command),
                cursor,
                section_loop,
            },
            None => Transition::SectionHistory {
                redo,
                cursor,
                section_loop,
            },
        };
        self.resident_transition_timed(transition, resident, current, None, Some(phases))
    }
    pub(in crate::service) fn command_resident_snapshot(
        &mut self,
        command: Command,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<(Created, Snapshot), SessionError> {
        self.command_resident_snapshot_timed(
            command,
            None,
            ResidentSinkContext {
                context,
                sink,
                admission,
            },
            current,
            None,
        )
    }

    /// Keep the same input only across adoption of its delivered take. A
    /// replacement output must publish the exact target at its new revision.
    pub(in crate::service) fn device_take_resident_snapshot(
        &mut self,
        command: Command,
        target: crate::service::native_automation_recording::TakePublication,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<(Created, Snapshot), SessionError> {
        self.command_resident_snapshot_timed(
            command,
            Some(target),
            ResidentSinkContext {
                context,
                sink,
                admission,
            },
            current,
            None,
        )
    }

    pub(in crate::service) fn command_resident_snapshot_timed(
        &mut self,
        command: Command,
        take: Option<crate::service::native_automation_recording::TakePublication>,
        resident: ResidentSinkContext<'_>,
        current: Option<&Snapshot>,
        phases: Option<&mut crate::service::diagnostics::SectionPhases>,
    ) -> Result<(Created, Snapshot), SessionError> {
        let command = Box::new(command);
        let (transition, missing) = match take {
            Some(target) => (
                Transition::DeviceAutomationTake { command, target },
                "native automation take produced no transition",
            ),
            None => (
                Transition::Command(command),
                "resident command produced no transition",
            ),
        };
        self.resident_transition_timed(transition, resident, current, None, phases)?
            .ok_or(SessionError::Invalid(missing))
    }

    pub(in crate::service) fn plugin_parameter_resident_snapshot(
        &mut self,
        commit: PluginParameterCommit,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<Snapshot, SessionError> {
        self.resident_transition(
            Transition::PluginParameter(commit),
            context,
            sink,
            admission,
            current,
            None,
        )?
        .map(|(_, snapshot)| snapshot)
        .ok_or(SessionError::Invalid(
            "plugin parameter produced no transition",
        ))
    }

    pub(in crate::service) fn plugin_effect_resident_snapshot(
        &mut self,
        command: Command,
        control: Arc<PluginEffectControl>,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<(Created, Snapshot), SessionError> {
        self.resident_transition(
            Transition::PluginEffect {
                command: Box::new(command),
                control,
            },
            context,
            sink,
            admission,
            current,
            None,
        )?
        .ok_or(SessionError::Invalid(
            "plugin effect produced no transition",
        ))
    }
    /// A same-audio A/B edge retains its proved compiler owner and existing correlation binding.
    /// An audible edge constructs/admit/enqueues before the Editor's reserved canonical commit.
    pub(in crate::service) fn comparison_resident_snapshot(
        &mut self,
        command: Command,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
        reuse: bool,
    ) -> Result<
        (
            Created,
            crate::comparison_transition::ComparisonTransition<Snapshot>,
        ),
        SessionError,
    > {
        if !matches!(command, Command::CompareDevice { .. }) {
            return Err(SessionError::Invalid("comparison command required"));
        }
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
        let media = self.media_bank();
        let table = self.sine_table();
        let transforms = &self.audio_transforms;
        let waveforms = &self.audio_clip_waveforms;
        let mut finish_context = context;
        let result = self
            .editor
            .execute_prepared_transition(command, |source, target| {
                crate::comparison_transition::prepare_comparison(
                    source,
                    target,
                    current.filter(|_| reuse).map(|snapshot| &snapshot.prepared),
                    || {
                        // Unknown previous audio correlation cannot justify reusing a no-op compiler
                        // owner, but it still must publish at the unchanged authored revision.
                        let context = if source == target {
                            hex_engine::AudioSourceContext {
                                editor_revision: context.editor_revision.saturating_sub(1),
                                ..context
                            }
                        } else {
                            context
                        };
                        finish_context = context;
                        let mut snapshot = inputs.prepare(
                            target,
                            sink,
                            CompileResources {
                                media: &media,
                                table: Arc::clone(&table),
                                transforms,
                                waveforms,
                            },
                            context,
                        )?;
                        inputs.publish(&mut snapshot, target, sink, context)?;
                        Ok((Arc::clone(&snapshot.prepared), snapshot))
                    },
                )
            });
        sink.finish_resident_effect_edit(finish_context, result.is_ok());
        result
    }
    pub(in crate::service) fn history_resident_snapshot(
        &mut self,
        redo: bool,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<Option<Snapshot>, SessionError> {
        self.resident_transition(
            Transition::History { redo },
            context,
            sink,
            admission,
            current,
            None,
        )
        .map(|result| result.map(|(_, snapshot)| snapshot))
    }
    pub(super) fn resident_transition(
        &mut self,
        transition: Transition,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Option<(Created, Snapshot)>, SessionError> {
        self.resident_transition_timed(
            transition,
            ResidentSinkContext {
                context,
                sink,
                admission,
            },
            current,
            cancel,
            None,
        )
    }
    /// `phases` receives control-worker durations; `edit` is the remainder of
    /// the canonical transition around preparation and publication.
    pub(in crate::service::resident_audio) fn resident_transition_timed(
        &mut self,
        transition: Transition,
        resident: ResidentSinkContext<'_>,
        current: Option<&Snapshot>,
        cancel: Option<&AtomicBool>,
        phases: Option<&mut crate::service::diagnostics::SectionPhases>,
    ) -> Result<Option<(Created, Snapshot)>, SessionError> {
        let ResidentSinkContext {
            context,
            sink,
            admission,
        } = resident;
        let started = Instant::now();
        let mut prepare_time = Duration::ZERO;
        let mut publish_time = Duration::ZERO;
        if let Transition::Command(command)
        | Transition::DeviceAutomationTake { command, .. }
        | Transition::PluginEffect { command, .. }
        | Transition::MidiCommand(command)
        | Transition::SectionCommand { command, .. } = &transition
        {
            crate::validate_command_media(command)?;
            match command.as_ref() {
                Command::PlaceClip { asset, .. }
                    if self.native_assets.contains(*asset) && !self.media.contains_key(asset) =>
                {
                    return Err(SessionError::DeviceAssetClipUnsupported(*asset));
                }
                Command::FreezeTrackWithAsset { asset, .. } => {
                    if self.native_assets.contains(*asset) {
                        return Err(SessionError::DeviceAssetClipUnsupported(*asset));
                    }
                    if !self.media.contains_key(asset) && !self.verified_sources.contains_key(asset)
                    {
                        return Err(SessionError::Invalid(
                            "frozen track asset requires resident or verified prepared media",
                        ));
                    }
                }
                _ => {}
            }
        }
        let plugin_control = match &transition {
            Transition::PluginEffect { control, .. } => Some(Arc::clone(control)),
            _ => None,
        };
        let native_parameter_input = match &transition {
            Transition::DeviceAutomationTake { target, .. } => target.native(),
            _ => None,
        };
        let inputs = Inputs {
            native_parameter_input,
            plugin_effect: plugin_control.as_deref(),
            device_insert_control: None,
            restoring_plugin_state: false,
            preparing_edit: !matches!(&transition, Transition::PluginEffect { .. }),
            power_on: None,
            running_power_off: None,
            hosted_move: None,
            reload_plugin_device: None,
            stopped_history: !matches!(
                &transition,
                Transition::BounceHistory { .. }
                    | Transition::SectionCommand { .. }
                    | Transition::SectionHistory { .. }
            ),
            predecessor: None,
            native: NativeSamplerSources::Committed(&self.native_assets),
            limits: self.native_reservation.ok_or(SessionError::Invalid(
                "resident resource reservation unavailable",
            ))?,
            max_frames: self.max_resident_frames,
            shutdown: &self.shutdown,
            cancel,
            admission,
            current,
            legacy: self
                .media
                .values()
                .flat_map(|m| [&m.source_audio, &m.audio])
                .collect(),
        };
        let media = self.media_bank();
        let table = self.sine_table();
        let transforms = &self.audio_transforms;
        let waveforms = &self.audio_clip_waveforms;
        let bounce_position = match &transition {
            Transition::BounceHistory { position, .. } => Some(*position),
            _ => None,
        };
        let stopped_cursor = match &transition {
            Transition::SectionCommand { cursor, .. }
            | Transition::SectionHistory { cursor, .. } => *cursor,
            _ => None,
        };
        let section_loop = match &transition {
            Transition::SectionCommand { section_loop, .. }
            | Transition::SectionHistory { section_loop, .. } => *section_loop,
            _ => None,
        };
        let section_transition = matches!(
            &transition,
            Transition::SectionCommand { .. } | Transition::SectionHistory { .. }
        );
        let plugin_parameter = matches!(&transition, Transition::PluginParameter(_))
            || matches!(
                &transition,
                Transition::DeviceAutomationTake {
                    target: crate::service::native_automation_recording::TakePublication::Vst3,
                    ..
                }
            );
        let explicit_tuning = matches!(&transition, Transition::Command(command)
            if matches!(command.as_ref(), Command::SetTuning(..)));
        let mut finish_context = context;
        let prepare = |source: &Project, project: &Project| {
            let changed = !std::ptr::eq(source, project);
            let context = if !changed {
                hex_engine::AudioSourceContext {
                    editor_revision: context.editor_revision.saturating_sub(1),
                    ..context
                }
            } else {
                context
            };
            finish_context = context;
            let prepare_started = Instant::now();
            let mut snapshot = inputs.prepare_transition(
                source,
                project,
                explicit_tuning,
                sink,
                CompileResources {
                    media: &media,
                    table: Arc::clone(&table),
                    transforms,
                    waveforms,
                },
                context,
            )?;
            snapshot.source_origin = ResidentSourceOrigin::CanonicalCandidate;
            let publish_started = Instant::now();
            prepare_time = publish_started - prepare_started;
            if let Some(position) = bounce_position {
                inputs.publish_fenced_bounce(&mut snapshot, project, sink, context, position)?;
            } else if let Some(cursor) = stopped_cursor {
                let accepted = inputs.publish_stopped_section(
                    &mut snapshot,
                    project,
                    sink,
                    context,
                    cursor,
                )?;
                sink.confirm_section_edit_recovery(context, accepted)
                    .map_err(SessionError::NativeAudio)?;
            } else if section_transition {
                // A changed tempo map or relocated instrument MIDI no longer
                // refuses here: the callback's live handoff restarts audio at
                // the musically equivalent cursor instead (Pulse #3774).
                // Keep the launched loop at its musical timeline range. A section
                // move changes the music under that range, never teleports transport.
                let region = section_loop
                    .map(|(start, end)| -> Result<_, SessionError> {
                        Ok(hex_project::LoopRegion::new(
                            project.tempo_map().beat_to_frame(start)?,
                            project.tempo_map().beat_to_frame(end)?,
                            true,
                        )?)
                    })
                    .transpose()?;
                let requires_preroll = snapshot.prepared.arrangement_seek_requires_preroll();
                let accepted = inputs.publish_tagged_with_loop(
                    &mut snapshot,
                    project,
                    sink,
                    ResidentPublicationMetadata {
                        source_origin: crate::service::ResidentSourceOrigin::Unknown,
                        clip_preview: None,
                        context,
                        device_preview: None,
                        tuning_preview: None,
                        seek_request: None,
                        stopped_restore: false,
                        computer_keyboard_request: None,
                        gain_recording_track: None,
                        requires_preroll,
                    },
                    ResidentPublicationPolicy::ArrangementEdit,
                    region,
                )?;
                sink.confirm_section_edit_recovery(context, accepted)
                    .map_err(SessionError::NativeAudio)?;
            } else {
                let accepted = inputs.publish(&mut snapshot, project, sink, context)?;
                if plugin_parameter {
                    sink.confirm_plugin_parameter_publication(context, accepted)
                        .map_err(|error| match error {
                            crate::service::PluginParameterGestureError::Refused(reason) => {
                                SessionError::NativeAudio(reason)
                            }
                            crate::service::PluginParameterGestureError::SourceLost(reason) => {
                                SessionError::PluginSourceLost(reason)
                            }
                        })?;
                } else if changed
                    && [source, project].into_iter().any(|project| {
                        project.native_sources().iter().any(|unit| {
                            unit.receiver().is_some() && !unit.post_instrument_effects().is_empty()
                        })
                    })
                {
                    sink.confirm_source_effect_publication(context, accepted)
                        .map_err(SessionError::NativeAudio)?;
                }
            }
            publish_time = publish_started.elapsed();
            Ok(snapshot)
        };
        let result = match transition {
            Transition::PluginParameter(PluginParameterCommit::Captured { device, capture }) => {
                let PluginParameterCapture { before, after } = *capture;
                self.editor
                    .replace_captured_device_state(device, before, after, prepare)
                    .map(|snapshot| Some((Created::None, snapshot)))
            }
            Transition::Command(command)
            | Transition::PluginParameter(PluginParameterCommit::Override(command))
            | Transition::DeviceAutomationTake { command, .. }
            | Transition::PluginEffect { command, .. }
            | Transition::SectionCommand { command, .. } => self
                .editor
                .execute_prepared_transition(*command, prepare)
                .map(Some),
            Transition::MidiCommand(command) => self
                .editor
                .execute_midi_prepared_transition(*command, prepare)
                .map(Some),
            Transition::History { redo }
            | Transition::SectionHistory { redo, .. }
            | Transition::BounceHistory { redo, .. } => {
                let result = if redo {
                    self.editor.redo_prepared_transition(prepare)
                } else {
                    self.editor.undo_prepared_transition(prepare)
                };
                result.map(|result| result.map(|snapshot| (Created::None, snapshot)))
            }
        };
        let finish_started = Instant::now();
        sink.finish_resident_effect_edit(finish_context, result.is_ok());
        if let Some(phases) = phases {
            phases.finish = finish_started.elapsed();
            phases.prepare = prepare_time;
            phases.publish = publish_time;
            phases.edit = (finish_started - started)
                .saturating_sub(prepare_time)
                .saturating_sub(publish_time);
        }
        result
    }
}
