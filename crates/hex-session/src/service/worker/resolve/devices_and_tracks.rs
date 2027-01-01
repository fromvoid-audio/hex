//! Resolution of device/track reorder, clipboard, catalog insertion, and modulation edits.
use super::*;

impl WorkerLoop {
    pub(super) fn resolve_device_and_track_edit(
        &mut self,
        request: &Request,
        exec: &mut RequestExecution,
    ) -> Option<Result<Command, String>> {
        let Self { events, core, .. } = self;
        let WorkerLoopCore {
            doc:
                CoreDocumentState {
                    session,
                    document,
                    recovery,
                    document_intent,
                    revision,
                    track_clipboard,
                    device_clipboard,
                    auto_color_group_tracks,
                    project_generation,
                    ..
                },
            devices:
                CoreDeviceState {
                    device_gesture,
                    tuning_gesture,
                    pending_sampler_parameter,
                    ..
                },
            ..
        } = core;
        let revision = *revision;
        let project_generation = *project_generation;
        let auto_color = auto_color_group_tracks.load(Ordering::Acquire);
        let defaults_root = exec
            .meta
            .defaults_directory
            .as_deref()
            .map(PathBuf::as_path);
        match request {
            Request::Edit(command) => {
                let hex_project::DeviceCommand::RecallTrackSound { track, slot, .. } =
                    command.as_device()?
                else {
                    return None;
                };
                crate::service::preset::validate_track_recall(session, *track, *slot)
                    .err()
                    .map(Err)
            }
            Request::MoveTrackDevices {
                project_generation: generation,
                revision: source_revision,
                source,
                selected,
                destination,
            } => Some(
                if *generation != project_generation || *source_revision != revision {
                    Err("device move canceled · project changed".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Err("finish or cancel the active gesture before moving devices".into())
                } else {
                    Ok(Command::from(
                        hex_project::DeviceCommand::MoveTrackDevices {
                            source: *source,
                            selected: selected.clone(),
                            destination: *destination,
                        },
                    ))
                },
            ),
            Request::ReorderDevices {
                project_generation: generation,
                revision: source_revision,
                owner,
                selected,
                before,
            } => Some(
                if *generation != project_generation || *source_revision != revision {
                    Err("device reorder canceled · project changed".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Err("finish or cancel the active gesture before reordering devices".into())
                } else {
                    Ok(Command::from(hex_project::DeviceCommand::ReorderDevices {
                        owner: *owner,
                        selected: selected.clone(),
                        before: *before,
                    }))
                },
            ),
            Request::ReorderDevicesInSection {
                project_generation: generation,
                revision: source_revision,
                owner,
                section,
                selected,
                before,
            } => Some(
                if *generation != project_generation || *source_revision != revision {
                    Err("device reorder canceled · project changed".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Err("finish or cancel the active gesture before reordering devices".into())
                } else {
                    Ok(Command::from(
                        hex_project::DeviceCommand::ReorderDevicesInSection {
                            owner: *owner,
                            section: *section,
                            selected: selected.clone(),
                            before: *before,
                        },
                    ))
                },
            ),
            Request::DeviceClipboard {
                project_generation: generation,
                revision: source_revision,
                action,
            } => {
                if *generation != project_generation || *source_revision != revision {
                    Some(Err("device clipboard canceled · project changed".into()))
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Some(Err(
                        "finish or cancel the active gesture before copying devices".into(),
                    ))
                } else {
                    match action {
                        DeviceClipboardAction::Copy { .. } => None,
                        DeviceClipboardAction::Cut { owner, selected } => Some((|| {
                            let cancellation = RequestCancellation::new(
                                Arc::clone(&session.shutdown),
                                Arc::clone(document_intent),
                                exec.meta.request_document_intent,
                            );
                            let captured = plugin_state_save::capture_devices_for_clipboard(
                                session.project(),
                                *owner,
                                selected,
                                hex_engine::AudioSourceContext {
                                    project_generation,
                                    editor_revision: revision,
                                },
                                &cancellation,
                                events.sampler_edit_audio(),
                                "device cut cancelled",
                            )?;
                            exec.outcome.canonical.cut_device_clipboard = Some(Arc::new(captured));
                            Ok(Command::from(hex_project::DeviceCommand::RemoveDevices {
                                owner: *owner,
                                selected: selected.clone(),
                            }))
                        })(
                        )),
                        DeviceClipboardAction::Paste { owner, before } => Some(
                            device_clipboard
                                .as_ref()
                                .ok_or_else(|| {
                                    "device clipboard is empty · copy devices first".to_owned()
                                })
                                .map(|clipboard| {
                                    Command::from(hex_project::DeviceCommand::PasteDevices {
                                        clipboard: Arc::clone(clipboard),
                                        owner: *owner,
                                        before: *before,
                                    })
                                }),
                        ),
                        DeviceClipboardAction::PasteInSection {
                            owner,
                            section,
                            before,
                        } => Some(
                            device_clipboard
                                .as_ref()
                                .ok_or_else(|| {
                                    "device clipboard is empty · copy devices first".to_owned()
                                })
                                .map(|clipboard| {
                                    Command::from(
                                        hex_project::DeviceCommand::PasteDevicesInSection {
                                            clipboard: Arc::clone(clipboard),
                                            owner: *owner,
                                            section: *section,
                                            before: *before,
                                        },
                                    )
                                }),
                        ),
                        DeviceClipboardAction::Duplicate {
                            source,
                            selected,
                            destination,
                            before,
                        } => Some((|| {
                            let cancellation = RequestCancellation::new(
                                Arc::clone(&session.shutdown),
                                Arc::clone(document_intent),
                                exec.meta.request_document_intent,
                            );
                            let clipboard = plugin_state_save::capture_devices_for_clipboard(
                                session.project(),
                                *source,
                                selected,
                                hex_engine::AudioSourceContext {
                                    project_generation,
                                    editor_revision: revision,
                                },
                                &cancellation,
                                events.sampler_edit_audio(),
                                "device duplication cancelled",
                            )?;
                            Ok(Command::from(hex_project::DeviceCommand::PasteDevices {
                                clipboard: Arc::new(clipboard),
                                owner: *destination,
                                before: *before,
                            }))
                        })()),
                        DeviceClipboardAction::DuplicateInSection {
                            source,
                            selected,
                            destination,
                            section,
                            before,
                        } => Some((|| {
                            let cancellation = RequestCancellation::new(
                                Arc::clone(&session.shutdown),
                                Arc::clone(document_intent),
                                exec.meta.request_document_intent,
                            );
                            let clipboard = plugin_state_save::capture_devices_for_clipboard(
                                session.project(),
                                *source,
                                selected,
                                hex_engine::AudioSourceContext {
                                    project_generation,
                                    editor_revision: revision,
                                },
                                &cancellation,
                                events.sampler_edit_audio(),
                                "device duplication cancelled",
                            )?;
                            Ok(Command::from(
                                hex_project::DeviceCommand::PasteDevicesInSection {
                                    clipboard: Arc::new(clipboard),
                                    owner: *destination,
                                    section: *section,
                                    before: *before,
                                },
                            ))
                        })()),
                    }
                }
            }
            Request::TrackClipboard {
                project_generation: generation,
                revision: source_revision,
                action,
            } => {
                if *generation != project_generation || *source_revision != revision {
                    Some(Err("track clipboard canceled · project changed".into()))
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Some(Err(
                        "finish or cancel the active gesture before copying tracks".into(),
                    ))
                } else {
                    match action {
                        TrackClipboardAction::Copy(_) => None,
                        TrackClipboardAction::Import { source, before } => Some(source.command(
                            session.project(),
                            *before,
                            document.as_ref(),
                            recovery.as_deref(),
                            || session.shutdown.load(Ordering::Acquire),
                        )),
                        TrackClipboardAction::Cut(tracks) => Some((|| {
                            let cancellation = RequestCancellation::new(
                                Arc::clone(&session.shutdown),
                                Arc::clone(document_intent),
                                exec.meta.request_document_intent,
                            );
                            let captured = plugin_state_save::capture_tracks_for_clipboard(
                                session.project(),
                                tracks,
                                false,
                                hex_engine::AudioSourceContext {
                                    project_generation,
                                    editor_revision: revision,
                                },
                                &cancellation,
                                events.sampler_edit_audio(),
                                "track cut cancelled",
                            )?;
                            exec.outcome.canonical.cut_clipboard = Some(Arc::new(captured));
                            Ok(Command::from(hex_project::TrackCommand::RemoveTracks(
                                tracks.ids().to_vec(),
                            )))
                        })()),
                        TrackClipboardAction::Paste { before } => Some(
                            track_clipboard
                                .as_ref()
                                .ok_or_else(|| {
                                    "track clipboard is empty · copy tracks first".to_owned()
                                })
                                .and_then(|clipboard| {
                                    session
                                        .project()
                                        .track_destination_before(*before)
                                        .map(|destination| {
                                            Command::from(hex_project::TrackCommand::PasteTracks {
                                                clipboard: Arc::clone(clipboard),
                                                destination,
                                            })
                                            .with_auto_group_color(auto_color)
                                        })
                                        .map_err(|error| error.to_string())
                                }),
                        ),
                        TrackClipboardAction::Duplicate {
                            tracks,
                            without_clips,
                        } => Some((|| {
                            let project = session.project();
                            let destination = project
                                .track_destination_after_selection(tracks)
                                .map_err(|error| error.to_string())?;
                            let cancellation = RequestCancellation::new(
                                Arc::clone(&session.shutdown),
                                Arc::clone(document_intent),
                                exec.meta.request_document_intent,
                            );
                            let clipboard = plugin_state_save::capture_tracks_for_clipboard(
                                project,
                                tracks,
                                *without_clips,
                                hex_engine::AudioSourceContext {
                                    project_generation,
                                    editor_revision: revision,
                                },
                                &cancellation,
                                events.sampler_edit_audio(),
                                "track duplication cancelled",
                            )?;
                            Ok(Command::from(hex_project::TrackCommand::PasteTracks {
                                clipboard: Arc::new(clipboard),
                                destination,
                            }))
                        })()),
                    }
                }
            }

            Request::ReorderTracks {
                project_generation: captured_generation,
                revision: captured_revision,
                tracks,
                before,
            } => Some(
                if *captured_generation != project_generation || *captured_revision != revision {
                    Err("track reorder canceled · project changed".to_owned())
                } else if tracks
                    .ids()
                    .iter()
                    .any(|id| session.project().track(*id).is_none())
                    || before.is_some_and(|anchor| session.project().track(anchor).is_none())
                {
                    Err("track reorder target no longer exists".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Err("finish or cancel the active gesture before reordering tracks".into())
                } else {
                    let project = session.project();
                    project
                        .track_destination_before(*before)
                        .map(|destination| {
                            // A gap can change routing as well as row order. Use
                            // the same destination and receipt as a Group drop.
                            if let [id] = tracks.ids()
                                && project.track(*id).is_some_and(|track| {
                                    track.parent_group() != destination.parent_group
                                })
                            {
                                Command::from(hex_project::TrackCommand::ReparentTracks {
                                    tracks: tracks.clone(),
                                    destination,
                                })
                                .with_auto_group_color(auto_color)
                            } else {
                                Command::from(hex_project::TrackCommand::MoveTracksBefore {
                                    tracks: tracks.clone(),
                                    before: *before,
                                })
                                .with_auto_group_color(auto_color)
                            }
                        })
                        .map_err(|error| error.to_string())
                },
            ),
            Request::ReparentTracks {
                project_generation: captured_generation,
                revision: captured_revision,
                tracks,
                destination,
            } => Some(
                if *captured_generation != project_generation || *captured_revision != revision {
                    Err("track reparent canceled · project changed".to_owned())
                } else if tracks
                    .ids()
                    .iter()
                    .any(|id| session.project().track(*id).is_none())
                    || destination
                        .before
                        .is_some_and(|id| session.project().track(id).is_none())
                    || destination
                        .parent_group
                        .is_some_and(|id| session.project().track(id).is_none())
                {
                    Err("track reparent target no longer exists".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Err("finish or cancel the active gesture before reparenting tracks".into())
                } else {
                    Ok(Command::from(hex_project::TrackCommand::ReparentTracks {
                        tracks: tracks.clone(),
                        destination: *destination,
                    })
                    .with_auto_group_color(auto_color))
                },
            ),
            Request::InsertBrowserInstrumentTrack {
                project_generation: expected_generation,
                revision: expected_revision,
                class,
                type_id,
                new_track_gain,
                ..
            } => Some(
                if *expected_generation != project_generation || *expected_revision != revision {
                    Err("instrument insertion canceled · project changed".to_owned())
                } else if device_gesture.snapshot().is_some() || tuning_gesture.snapshot().is_some()
                {
                    Err(
                        "finish or cancel the active device edit before inserting an instrument"
                            .into(),
                    )
                } else if *class != hex_engine::NativeDeviceClass::Instrument {
                    Err("browser selection is not an instrument".into())
                } else {
                    hex_engine::default_native_device_state_for_class(*class, *type_id)
                        .map_err(|reason| {
                            hex_storage::text::lowercase_outside_verbatim(&reason.to_string())
                        })
                        .and_then(|state| {
                            device_defaults::initialize(
                                session,
                                device_track_command(
                                    None,
                                    hex_project::TrackDeviceSlot::Instrument,
                                    state,
                                    native_device_name(*class, *type_id)?,
                                    *new_track_gain,
                                ),
                                *class,
                                defaults_root,
                            )
                        })
                        .map(|prepared| {
                            exec.meta.pending_unit_originals = prepared.originals;
                            prepared.command.with_auto_group_color(auto_color)
                        })
                },
            ),
            Request::InsertEffectBusDevice {
                project_generation: expected_generation,
                revision: expected_revision,
                destination,
                class,
                type_id,
                before,
                ..
            } => Some(
                if *expected_generation != project_generation || *expected_revision != revision {
                    Err("effect insertion canceled · project changed".to_owned())
                } else if device_gesture.snapshot().is_some() || tuning_gesture.snapshot().is_some()
                {
                    Err("finish or cancel the active device edit before inserting an effect".into())
                } else {
                    effect_bus::insertion_command(
                        session.project(),
                        *destination,
                        *class,
                        *type_id,
                        *before,
                    )
                    .and_then(|command| {
                        device_defaults::initialize(session, command, *class, defaults_root)
                    })
                    .map(|prepared| {
                        exec.meta.pending_unit_originals = prepared.originals;
                        prepared.command
                    })
                },
            ),
            Request::InsertNestedCatalogDevice {
                project_generation: expected_generation,
                revision: expected_revision,
                parent,
                class,
                type_id,
                ..
            } => Some(
                if *expected_generation != project_generation || *expected_revision != revision {
                    Err("nested device insertion canceled · project changed".to_owned())
                } else if device_gesture.snapshot().is_some() || tuning_gesture.snapshot().is_some()
                {
                    Err(
                        "finish or cancel the active device edit before inserting a nested device"
                            .into(),
                    )
                } else if *class != hex_engine::NativeDeviceClass::Effect {
                    Err("nested device slots accept compatible effects only".into())
                } else {
                    hex_engine::native_effect_admitted_for_nested_parent(
                        session.project(),
                        *parent,
                        *type_id,
                    )
                    .map_err(str::to_owned)
                    .and_then(|()| {
                        hex_engine::default_native_device_state_for_class(*class, *type_id).map_err(
                            |error| {
                                hex_storage::text::lowercase_outside_verbatim(&error.to_string())
                            },
                        )
                    })
                    .and_then(|state| {
                        device_defaults::initialize(
                            session,
                            Command::from(hex_project::DeviceCommand::InsertNestedDevice {
                                parent: *parent,
                                state,
                            }),
                            *class,
                            defaults_root,
                        )
                    })
                    .map(|prepared| {
                        exec.meta.pending_unit_originals = prepared.originals;
                        prepared.command
                    })
                },
            ),
            Request::LoadTrackCatalogDevice {
                project_generation: expected_generation,
                revision: expected_revision,
                track,
                class,
                type_id,
                placement,
                ..
            } => Some(
                if *expected_generation != project_generation || *expected_revision != revision {
                    Err("device picker load canceled · project changed".into())
                } else if device_gesture.snapshot().is_some() || tuning_gesture.snapshot().is_some()
                {
                    Err("finish or cancel the active device edit before loading a device".into())
                } else {
                    device_defaults::track_picker_command(
                        session,
                        *track,
                        *class,
                        *type_id,
                        *placement,
                        defaults_root,
                    )
                    .map(|prepared| {
                        exec.meta.pending_unit_originals = prepared.originals;
                        prepared.command
                    })
                },
            ),
            Request::ReplaceDeviceModulation {
                project_generation: captured_generation,
                revision: captured_revision,
                device,
                modulation,
            } => Some(
                if *captured_generation != project_generation || *captured_revision != revision {
                    Err("modulation edit cancelled · project changed".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Err("finish or cancel the active gesture before editing modulation".into())
                } else {
                    Ok(Command::from(
                        hex_project::DeviceCommand::ReplaceDeviceModulation {
                            device: *device,
                            modulation: modulation.clone(),
                        },
                    ))
                },
            ),
            _ => None,
        }
    }
}
