//! Resident-graph staging and Undo/Redo history helpers on `Session`.

use super::*;

fn is_recording_effect_insert(command: &Command) -> bool {
    use hex_project::DeviceCommand;
    let device = match command.unwrap_auto_group_color().as_device() {
        Some(DeviceCommand::InitializeDevice(initialization)) => {
            initialization.command().as_device()
        }
        other => other,
    };
    matches!(
        device,
        Some(
            DeviceCommand::InsertDevice { .. }
                | DeviceCommand::InsertDeviceInSection { .. }
                | DeviceCommand::InsertReturnDevice { .. }
                | DeviceCommand::InsertMainDevice { .. }
                | DeviceCommand::InsertNestedDevice { .. }
        )
    )
}

struct ResidentStageContext<'a> {
    context: hex_engine::AudioSourceContext,
    sink: &'a mut dyn WorkerAudioSink,
    admission: sampler_export::Admission<'a>,
    current: Option<&'a Snapshot>,
    fence: Option<ResidentEditFence>,
    power_on: Option<ResidentPowerOn>,
    running_power_off: Option<ResidentRunningPowerOff>,
    plugin: Option<&'a PluginEffectControl>,
    proposal_control: Option<&'a PluginEffectControl>,
    document_intent: u64,
    recording_effect_edit: bool,
    removed_effect: Option<hex_project::DeviceId>,
}

/// Borrowed editor, audio, and worker inputs for [`Session::stage_resident_device_insert`].
pub(in crate::service) struct ResidentDeviceInsertRequest<'a> {
    pub(in crate::service) context: hex_engine::AudioSourceContext,
    pub(in crate::service) sink: &'a mut dyn WorkerAudioSink,
    pub(in crate::service) admission: sampler_export::Admission<'a>,
    pub(in crate::service) current: Option<&'a Snapshot>,
    pub(in crate::service) plugin: Option<&'a PluginEffectControl>,
    pub(in crate::service) proposal_control: Option<&'a PluginEffectControl>,
    pub(in crate::service) document_intent: u64,
}

impl Session {
    /// Stage the exact replacement graph. An unchanged move leaves the
    /// existing audio submission and project history alone.
    pub(in crate::service) fn stage_resident_device_insert(
        &mut self,
        command: Command,
        request: ResidentDeviceInsertRequest<'_>,
    ) -> Result<Option<Pending>, SessionError> {
        let ResidentDeviceInsertRequest {
            context,
            sink,
            admission,
            current,
            plugin,
            proposal_control,
            document_intent,
        } = request;
        let effect_control = recording_effect_operation(self.project(), &command);
        let removed_effect = match command.unwrap_auto_group_color().as_device() {
            Some(hex_project::DeviceCommand::RemoveDevice(device)) => Some(*device),
            Some(hex_project::DeviceCommand::RemoveDevices { selected, .. }) => {
                match selected.ids() {
                    [device] => Some(*device),
                    _ => None,
                }
            }
            _ => None,
        };
        let running_power_on = running_main_power_on(self.project(), &command, context, sink)
            .or_else(|| running_return_power_on(self.project(), &command, context, sink));
        let stopped_power = if running_power_on.is_none() {
            stopped_hosted_power(self.project(), &command, context, sink)?
        } else {
            None
        };
        let stopped_fence = stopped_power.as_ref().map(|power| power.fence);
        let power_on = running_power_on.or_else(|| stopped_power.and_then(|power| power.power_on));
        let running_power_target =
            if stopped_fence.is_none() && stages_main_power_off(self.project(), &command, sink) {
                let device = self
                    .project()
                    .main_devices()
                    .first()
                    .ok_or(SessionError::Invalid("main power target changed"))?
                    .id()
                    .value();
                Some((hex_engine::ProcessorChainOwner::Main, device))
            } else {
                running_return_power_target(self.project(), &command, sink)
            };
        let running_power_off = running_power_target
            .map(|(owner, device)| {
                sink.running_resident_power_off(context, owner, device)
                    .map_err(SessionError::NativeAudio)?
                    .ok_or(SessionError::Invalid(
                        "running power off is unavailable for this source",
                    ))
            })
            .transpose()?;
        let ordinary_resident = self.uses_ordinary_worker_publication() || current.is_some();
        let hosted_instrument_move = if ordinary_resident {
            hosted_instrument_move::Intent::from_command(&command)
        } else {
            None
        };
        let reorder_track = match command.as_device() {
            Some(
                hex_project::DeviceCommand::ReorderDevices {
                    owner: hex_project::DeviceChainOwner::Track(track),
                    ..
                }
                | hex_project::DeviceCommand::ReorderDevicesInSection {
                    owner: hex_project::DeviceChainOwner::Track(track),
                    ..
                },
            ) if ordinary_resident => Some(*track),
            _ => None,
        };
        self.stage_resident_graph_change(
            ResidentStageContext {
                context,
                sink,
                admission,
                current,
                fence: stopped_fence.map(ResidentEditFence::Stopped),
                power_on,
                running_power_off,
                plugin,
                proposal_control,
                document_intent,
                removed_effect,
                recording_effect_edit: effect_control.is_some()
                    || is_recording_effect_insert(&command),
            },
            |session| {
                crate::validate_command_media(&command)?;
                let operation = if stopped_fence.is_some()
                    || power_on.is_some()
                    || running_power_off.is_some()
                    || effect_control == Some(GraphEditOperation::PowerDevice)
                {
                    Operation::Device(GraphEditOperation::PowerDevice)
                } else if plugin.is_some() {
                    Operation::Device(match command.as_device() {
                        Some(
                            hex_project::DeviceCommand::ReplaceTrackInstrument { .. }
                            | hex_project::DeviceCommand::ReplaceTrackDevice { .. }
                            | hex_project::DeviceCommand::ReplaceMainDevice { .. }
                            | hex_project::DeviceCommand::ReplaceReturnDevice { .. },
                        ) => GraphEditOperation::ReplaceDevice,
                        _ => GraphEditOperation::InsertDevice,
                    })
                } else {
                    staged_resident_operation(
                        session.project(),
                        &command,
                        proposal_control.is_some(),
                    )
                    .ok_or(SessionError::Invalid("unsupported staged graph edit"))?
                };
                let edit = session.editor.stage_edit(command)?;
                if (matches!(
                    operation,
                    Operation::HostedClipRange
                        | Operation::Device(
                            GraphEditOperation::MoveDevice
                                | GraphEditOperation::MoveTrack
                                | GraphEditOperation::PowerDevice
                                | GraphEditOperation::RouteSidechain
                        )
                ) || proposal_control.is_some())
                    && edit.project() == session.project()
                {
                    return Ok(None);
                }
                Ok(Some(StagedResidentChange {
                    edit: StagedChange::Command(edit),
                    operation,
                    hosted_instrument_move,
                    reorder_track,
                }))
            },
        )
    }

    pub(in crate::service) fn stage_resident_graph_history(
        &mut self,
        redo: bool,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
        document_intent: u64,
    ) -> Result<Option<Pending>, SessionError> {
        use hex_engine::ProcessorChainOwner;

        if !sink.confirms_device_inserts()
            || matches!(
                sink.resident_publication_readiness(),
                ResidentPublicationReadiness::NoOutput
            )
        {
            return Ok(None);
        }
        let replacement = if let Some((edge, device)) =
            main_history::stage_enabled_main_replacement(&mut self.editor, redo)?
        {
            Some((
                edge,
                ProcessorChainOwner::Main,
                device.value(),
                self.project().main_devices().len() == 1,
            ))
        } else if let Some((edge, return_track, device)) =
            hosted_replacement_history::stage_enabled_return_replacement(&mut self.editor, redo)?
        {
            let sole_effect = self
                .project()
                .return_tracks()
                .iter()
                .find(|bus| bus.id() == return_track)
                .is_some_and(|bus| bus.devices().len() == 1);
            Some((
                edge,
                ProcessorChainOwner::Return(return_track.value()),
                device.value(),
                sole_effect,
            ))
        } else if let Some((edge, track, device)) =
            hosted_replacement_history::stage_enabled_track_replacement(&mut self.editor, redo)?
        {
            let sole_effect = self
                .project()
                .track(track)
                .is_some_and(|track| track.devices().len() == 1 && track.instrument().is_none());
            Some((
                edge,
                ProcessorChainOwner::Track(track.value()),
                device.value(),
                sole_effect,
            ))
        } else {
            None
        };
        let (replacement, fence) = if let Some((edge, owner, device, sole_effect)) = replacement {
            let stopped = if owner == ProcessorChainOwner::Main {
                sink.stopped_resident_power_fence(context, device)
                    .map_err(SessionError::NativeAudio)?
            } else {
                sink.stopped_resident_effect_history_fence(context, owner, device)
            };
            let fence = if let Some(stopped) = stopped {
                Some(ResidentEditFence::Stopped(stopped))
            } else if sole_effect {
                sink.running_resident_effect_history_source(context, owner, device)
                    .map(ResidentEditFence::RunningHistory)
            } else {
                None
            }
            .ok_or(SessionError::Invalid(
                "stop playback to undo or redo this vst3 replacement",
            ))?;
            (Some(edge), Some(fence))
        } else {
            (None, None)
        };
        if replacement.is_none()
            && let Some(command) = self
                .editor
                .inspect_history(redo, stopped_power::power_history_command)
                .flatten()
        {
            let running_power_on = running_main_power_on(self.project(), &command, context, sink)
                .or_else(|| running_return_power_on(self.project(), &command, context, sink));
            let stopped_power = if running_power_on.is_none() {
                stopped_hosted_power(self.project(), &command, context, sink)?
            } else {
                None
            };
            let stopped_fence = stopped_power.as_ref().map(|power| power.fence);
            let power_on =
                running_power_on.or_else(|| stopped_power.and_then(|power| power.power_on));
            let running_power_target = if stopped_fence.is_none()
                && stages_main_power_off(self.project(), &command, sink)
            {
                let device = self
                    .project()
                    .main_devices()
                    .first()
                    .ok_or(SessionError::Invalid("main power target changed"))?
                    .id()
                    .value();
                Some((ProcessorChainOwner::Main, device))
            } else {
                running_return_power_target(self.project(), &command, sink)
            };
            let running_power_off = running_power_target
                .map(|(owner, device)| {
                    sink.running_resident_power_off(context, owner, device)
                        .map_err(SessionError::NativeAudio)?
                        .ok_or(SessionError::Invalid(
                            "running power off is unavailable for this source",
                        ))
                })
                .transpose()?;
            if stopped_fence.is_some() || power_on.is_some() || running_power_off.is_some() {
                return self.stage_resident_graph_change(
                    ResidentStageContext {
                        context,
                        sink,
                        admission,
                        current,
                        fence: stopped_fence.map(ResidentEditFence::Stopped),
                        power_on,
                        running_power_off,
                        plugin: None,
                        proposal_control: None,
                        document_intent,
                        recording_effect_edit: false,
                        removed_effect: None,
                    },
                    |session| {
                        Ok(session
                            .editor
                            .stage_history(redo)?
                            .map(|edge| StagedResidentChange {
                                edit: StagedChange::History(edge),
                                operation: Operation::HostedHistory(
                                    GraphEditOperation::PowerDevice,
                                ),
                                hosted_instrument_move: None,
                                reorder_track: None,
                            }))
                    },
                );
            }
        }
        let running_resident = (self.uses_ordinary_worker_publication() || current.is_some())
            && sink.resident_playing();
        self.stage_resident_graph_change(
            ResidentStageContext {
                context,
                sink,
                admission,
                current,
                fence,
                power_on: None,
                running_power_off: None,
                plugin: None,
                proposal_control: None,
                document_intent,
                recording_effect_edit: false,
                removed_effect: None,
            },
            |session| {
                if let Some(edge) = replacement {
                    return Ok(Some(StagedResidentChange {
                        edit: StagedChange::History(edge),
                        operation: Operation::HostedHistory(GraphEditOperation::ReplaceDevice),
                        hosted_instrument_move: None,
                        reorder_track: None,
                    }));
                }
                let hosted = match detached_history::stage(&mut session.editor, redo)? {
                    Some(edge) => Some(edge),
                    None => match hosted_effect_history::stage(&mut session.editor, redo)? {
                        Some(edge) => Some(edge),
                        None => hosted_batch_history::stage(&mut session.editor, redo)?,
                    },
                };
                if let Some((edge, operation)) = hosted {
                    return Ok(Some(StagedResidentChange {
                        edit: StagedChange::History(edge),
                        operation: Operation::HostedHistory(operation),
                        hosted_instrument_move: None,
                        reorder_track: None,
                    }));
                }
                if running_resident
                    && let Some((edge, operation)) =
                        native_effect_history::stage(&mut session.editor, redo)?
                {
                    return Ok(Some(StagedResidentChange {
                        edit: StagedChange::History(edge),
                        operation: if operation == GraphEditOperation::MoveDevice {
                            Operation::ResidentMoveHistory
                        } else {
                            Operation::HostedHistory(operation)
                        },
                        hosted_instrument_move: None,
                        reorder_track: None,
                    }));
                }
                if running_resident
                    && let Some((track, edge)) =
                        session.editor.stage_track_device_reorder_history(redo)?
                    && hosted_effect_reorder::supports_history(
                        session.project(),
                        edge.project(),
                        track,
                    )
                {
                    return Ok(Some(StagedResidentChange {
                        edit: StagedChange::History(edge),
                        operation: Operation::ResidentMoveHistory,
                        hosted_instrument_move: None,
                        reorder_track: Some(track),
                    }));
                }
                if let Some(staged) =
                    move_history::stage(&mut session.editor, redo, running_resident)?
                {
                    return Ok(Some(StagedResidentChange {
                        edit: StagedChange::History(staged.edge),
                        operation: Operation::ResidentMoveHistory,
                        hosted_instrument_move: staged.hosted_instrument_move,
                        reorder_track: None,
                    }));
                }
                // A removal can change delay compensation for a surviving
                // instrument even when none of its own devices changed.
                if running_resident
                    && let Some(operation) = running_history_operation(&session.editor, redo)
                    && let Some(edge) = session.editor.stage_history(redo)?
                {
                    return Ok(Some(StagedResidentChange {
                        edit: StagedChange::History(edge),
                        operation: Operation::HostedHistory(operation),
                        hosted_instrument_move: None,
                        reorder_track: None,
                    }));
                }
                Ok(None)
            },
        )
    }

    fn stage_resident_graph_change(
        &mut self,
        stage_ctx: ResidentStageContext<'_>,
        stage: impl FnOnce(&mut Self) -> Result<Option<StagedResidentChange>, SessionError>,
    ) -> Result<Option<Pending>, SessionError> {
        let ResidentStageContext {
            context,
            sink,
            admission,
            current,
            fence,
            power_on,
            running_power_off,
            plugin,
            proposal_control,
            document_intent,
            recording_effect_edit,
            removed_effect,
        } = stage_ctx;
        let preparation_deadline = device_edit_preparation_deadline();
        let staged = (|| {
            let Some(StagedResidentChange {
                edit,
                operation,
                hosted_instrument_move,
                reorder_track,
            }) = stage(self)?
            else {
                return Ok(None);
            };
            let installed = sink
                .resident_runtime_loop(context)
                .map_err(SessionError::NativeAudio)?
                .filter(|actual| {
                    // A delayed open may install the canonical offline graph
                    // on a fresh output without updating the Session submission.
                    // The sink supplies and revalidates the actual output/revision.
                    current.is_some_and(|snapshot| {
                        actual.audio_revision != 0
                            && actual.source_context == Some(snapshot.prepared_context)
                            && matches!(
                                actual.source_origin,
                                ResidentSourceOrigin::Unknown
                                    | ResidentSourceOrigin::CanonicalCandidate
                            )
                    })
                })
                .ok_or(SessionError::Invalid(
                    if matches!(operation, Operation::Device(GraphEditOperation::MoveTrack)) {
                        "track move needs the current installed audio graph"
                    } else if operation.device() == Some(GraphEditOperation::RouteSidechain) {
                        "sidechain edit needs the current installed audio graph"
                    } else if matches!(operation, Operation::HostedClipRange) {
                        "clip activation needs the current installed audio graph"
                    } else {
                        "device edit needs the current installed audio graph"
                    },
                ))?;
            let stopped_fence = match fence {
                Some(ResidentEditFence::Stopped(stopped)) => Some(stopped),
                Some(ResidentEditFence::RunningHistory(source)) => {
                    if installed.output_identity != source.output_identity
                        || installed.audio_revision != source.audio_revision
                        || installed.source_context != Some(source.context)
                    {
                        return Err(SessionError::Invalid(
                            "running replacement history source changed",
                        ));
                    }
                    None
                }
                None => None,
            };
            if let Some(power) = power_on
                && let ResidentPowerOnInterval::Running { owner, source } = power.interval()
                && (installed.output_identity != source.output_identity
                    || installed.audio_revision != source.audio_revision
                    || installed.source_context != Some(source.context))
            {
                return Err(SessionError::Invalid(
                    if owner == hex_engine::ProcessorChainOwner::Main {
                        "running main power on source changed"
                    } else {
                        "running return power on source changed"
                    },
                ));
            }
            let context = hex_engine::AudioSourceContext {
                editor_revision: context.editor_revision.saturating_add(1),
                ..context
            };
            let effect_predecessor = current.filter(|previous| {
                recording_effect_edit
                    && previous.submission.is_some_and(|source| {
                        installed.output_identity == source.output_identity
                            && installed.audio_revision == source.audio_revision
                            && installed.source_context == Some(source.context)
                    })
            });
            let inputs = Inputs {
                preparing_edit: plugin.is_none(),
                reload_plugin_device: None,
                power_on,
                running_power_off,
                hosted_move: hosted_instrument_move
                    .and_then(|intent| {
                        use audio_sink::ResidentHostedMove;
                        intent
                            .preparation(self.project(), edit.project(), installed)
                            .map(ResidentHostedMove::Instrument)
                            .or_else(|| {
                                if !sink.resident_playing() {
                                    return None;
                                }
                                intent
                                    .track_effect_preparation(
                                        self.project(),
                                        edit.project(),
                                        installed,
                                    )
                                    .map(ResidentHostedMove::TrackEffect)
                            })
                    })
                    .or_else(|| {
                        let track = reorder_track?;
                        if !sink.resident_playing() {
                            return None;
                        }
                        hosted_effect_reorder::preparation(
                            self.project(),
                            edit.project(),
                            track,
                            installed,
                        )
                        .map(audio_sink::ResidentHostedMove::Reorder)
                    })
                    .or_else(|| {
                        let removed = removed_effect?;
                        let previous = effect_predecessor?;
                        if !sink.resident_playing()
                            || self.project().device(removed)?.parent().is_some()
                            || edit.project().device(removed).is_some()
                        {
                            return None;
                        }
                        let track = previous.prepared.zero_latency_removal_track(removed)?;
                        Some(audio_sink::ResidentHostedMove::ShiftAfterRemoval {
                            track,
                            removed,
                            predecessor: previous.prepared_context,
                        })
                    }),
                device_insert_control: proposal_control,
                ..self.resident_seek_inputs(admission, current, None)?
            };
            let media = self.media_bank();
            let prepare_start = Instant::now();
            let mut snapshot = inputs.prepare_transition(
                self.project(),
                edit.project(),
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
            let prepare_time = prepare_start.elapsed();
            snapshot.source_origin = ResidentSourceOrigin::CanonicalCandidate;
            if plugin
                .or(proposal_control)
                .is_some_and(PluginEffectControl::is_cancelled)
            {
                return Err(SessionError::Invalid("device insertion was cancelled"));
            }
            let metadata = canonical_metadata(&snapshot, context);
            let publish_start = Instant::now();
            if Instant::now() >= preparation_deadline {
                return Err(SessionError::Invalid(
                    "resident graph edit preparation timed out",
                ));
            }
            // Only direct effect edits can follow a recording through
            // DeviceInsert. History, moves and replacements stay unmarked.
            let mut playback = playback_with_loop(&snapshot, installed.section_loop)?;
            if let Some(previous) = effect_predecessor {
                playback.mark_recording_effect_insert_on_control(&previous.prepared);
                if playback.recording_effect_insert()
                    && sink.resident_playing()
                    && let Some(epoch) = sink.resident_transport_epoch()
                {
                    // This snapshot names the actual predecessor above. A new
                    // take after Stop can have the same submission, so also
                    // require the exact transport generation before reuse.
                    let carried = previous
                        .recording_delay
                        .filter(|delay| delay.epoch == epoch);
                    let delay = carried.or_else(|| {
                        let removed = removed_effect?;
                        if !sink.bound_recording_active()
                            || edit.project().device(removed).is_some()
                        {
                            return None;
                        }
                        let (track, frames) = previous.prepared.retiring_track_input(removed)?;
                        Some(super::super::RecordingDelay {
                            epoch,
                            track,
                            frames,
                        })
                    });
                    if let Some(delay) = delay {
                        playback.retain_recording_input_on_control(delay.track, delay.frames)?;
                        snapshot.recording_delay = Some(delay);
                    }
                }
            }
            inputs.publish_tagged_playback(
                &mut snapshot,
                edit.project(),
                sink,
                metadata,
                ResidentPublicationPolicy::DeviceInsert {
                    predecessor: installed,
                    hosted: plugin.is_some(),
                    stopped_fence,
                    confirmation: None,
                    preparation_deadline,
                },
                playback,
            )?;
            let receipt = insert_receipt(&snapshot, sink)?;
            let publish_created = matches!(edit, StagedChange::Command(_));
            Ok(Some(Pending {
                edit,
                prepared: Prepared::Resident(Box::new(Resident {
                    prepare_time,
                    publish_time: publish_start.elapsed(),
                    snapshot,
                    receipt: Receipt(receipt),
                    predecessor: installed,
                    stopped_fence,
                    live_return_power_off: running_power_off.is_some_and(|intent| {
                        matches!(intent.owner, hex_engine::ProcessorChainOwner::Return(_))
                    }),
                })),
                confirmation: None,
                operation,
                cut_devices: None,
                cut_tracks: None,
                document_intent,
                plugin: None,
                proposal_control: None,
                publish_created,
            }))
        })();
        if staged.is_err() {
            sink.finish_resident_effect_edit(
                hex_engine::AudioSourceContext {
                    editor_revision: context.editor_revision.saturating_add(1),
                    ..context
                },
                false,
            );
        }
        staged
    }
}

fn running_history_operation(
    editor: &hex_project::Editor,
    redo: bool,
) -> Option<GraphEditOperation> {
    use hex_project::HistoryRemoval;

    match editor.next_history_removal(redo) {
        Some(HistoryRemoval::Track | HistoryRemoval::Tracks) => Some(if redo {
            GraphEditOperation::RemoveTrack
        } else {
            GraphEditOperation::RestoreTrack
        }),
        Some(HistoryRemoval::Device) => Some(if redo {
            GraphEditOperation::RemoveDevice
        } else {
            GraphEditOperation::InsertDevice
        }),
        None => editor
            .inspect_history(redo, |before, after| {
                before.sidechains() != after.sidechains()
            })?
            .then_some(GraphEditOperation::RouteSidechain),
    }
}
