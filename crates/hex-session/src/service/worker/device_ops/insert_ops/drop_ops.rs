//! Browser and native device drag/drop worker operations.
use super::super::super::*;
use super::super::{arrangement_device_command, native_device_name};

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) {
    match request {
        Request::DropBrowserDeviceOnArrangement {
            project_generation: expected_generation,
            revision: expected_revision,
            source,
            destination,
            new_track_gain,
            ..
        } => {
            let command = if ctx.worker.devices.device_gesture.snapshot().is_some() {
                Err("device edit is still applying; drag again".to_owned())
            } else if expected_generation != ctx.worker.doc.project_generation
                || expected_revision != ctx.worker.doc.revision
            {
                Err("device drag canceled · project changed".to_owned())
            } else {
                let session = &ctx.worker.doc.session;
                let root = ctx.worker.defaults_root;
                let resolved = match source {
                    ArrangementDeviceSource::Catalog { class, type_id } => {
                        Ok((class, type_id, None))
                    }
                    ArrangementDeviceSource::Preset(path) => preset::load_for_insertion(&path)
                        .map(|(class, type_id, contents)| (class, type_id, Some(contents))),
                };
                resolved.and_then(|(class, type_id, contents)| {
                    let command = arrangement_device_command(
                        session.project(),
                        class,
                        type_id,
                        destination,
                        new_track_gain,
                    )?;
                    device_defaults::initialize_from(session, command, class, root, contents)
                })
            };
            match command.and_then(|prepared| {
                let auto_color = ctx
                    .worker
                    .doc
                    .auto_color_group_tracks
                    .load(Ordering::Acquire);
                resident_audio::device_insert::submit_browser_edit_with_originals(
                    &mut ctx.worker.doc.session,
                    prepared.command.with_auto_group_color(auto_color),
                    prepared.originals,
                    resident_audio::device_insert::BrowserEditRequest {
                        state: &ctx.worker.doc.state,
                        project_generation: ctx.worker.doc.project_generation,
                        previous: ctx
                            .worker
                            .media
                            .compiled
                            .as_ref()
                            .map(|(_, artifact)| artifact.as_ref()),
                        events: ctx.worker.io.events,
                        resident: &mut ctx.worker.media.resident_snapshot,
                        admission: ctx.worker.io.export_lane.admission_with_resident_owners(
                            ctx.worker.media.compiled.as_ref().map(|(_, prepared)| {
                                hex_engine::native_device_resources::ControlSamplerSelection {
                                    sources: ctx.worker.media.current_sources.as_ref(),
                                    prepared: Some(prepared),
                                }
                            }),
                            ctx.worker.media.resident_seek.as_ref(),
                            ctx.worker.media.resident_preview.as_ref(),
                        ),
                        document_intent: ctx.meta.request_document_intent,
                        proposal_control: ctx.outcome.device_insert_proposal(),
                    },
                )
                .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))
            }) {
                Ok(BrowserEdit::Pending(mut staged)) => {
                    staged.publish_created = false;
                    staged.proposal_control = ctx.outcome.take_device_insert_proposal();
                    ctx.worker.devices.pending_device_insert = Some(*staged);
                    ctx.outcome.request_complete = false;
                    ctx.outcome.status = Some("device edit pending · waiting for audio".into());
                }
                Ok(BrowserEdit::Applied(_, prepared)) => {
                    // No Created::Track focus response: this drop preserves prior selection.
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(prepared);
                    ctx.outcome
                        .with_device_insert(|insert| insert.proposal_accepted = true);
                    ctx.outcome.status = Some("device added to arrangement".into());
                }
                Ok(BrowserEdit::Unchanged) => ctx.outcome.status = Some("no change".into()),
                Err(reason) => ctx.outcome.error = Some(reason),
            }
        }

        Request::DropNativeDevice {
            project_generation: expected_generation,
            revision: expected_revision,
            source,
            track,
            before,
            replace,
            ..
        } => {
            let command = if ctx.worker.devices.device_gesture.snapshot().is_some() {
                Err("device edit is still applying; drag again".to_owned())
            } else if expected_generation != ctx.worker.doc.project_generation
                || expected_revision != ctx.worker.doc.revision
            {
                Err("device drag canceled · project changed".to_owned())
            } else if before.is_some_and(|anchor| {
                !ctx.worker
                    .doc
                    .session
                    .project()
                    .track(track)
                    .is_some_and(|target| {
                        target.ordered_device_chain().any(|node| match node {
                            hex_project::TrackDeviceRef::MidiProcessor(device)
                            | hex_project::TrackDeviceRef::Instrument(device)
                            | hex_project::TrackDeviceRef::Effect(device) => device.id() == anchor,
                        })
                    })
            }) {
                Err("device insertion anchor no longer exists".to_owned())
            } else if replace.is_some() && before.is_some() {
                Err("device replacement cannot include an insertion anchor".to_owned())
            } else if replace.is_some()
                && !matches!(
                    source,
                    NativeDeviceDropSource::Browser {
                        class: hex_engine::NativeDeviceClass::Instrument,
                        ..
                    }
                )
            {
                Err("only a browser instrument drop can replace an instrument".to_owned())
            } else {
                match source {
                    NativeDeviceDropSource::Browser { class, type_id } => match class {
                        hex_engine::NativeDeviceClass::MidiProcessor => ctx
                            .worker
                            .doc
                            .session
                            .project()
                            .track(track)
                            .ok_or_else(|| "track no longer exists".to_owned())
                            .and_then(|_target| {
                                let state = hex_engine::default_native_device_state_for_class(
                                    class, type_id,
                                )
                                .map_err(|reason| {
                                    hex_storage::text::lowercase_outside_verbatim(
                                        &reason.to_string(),
                                    )
                                })?;
                                Ok(Command::from(
                                    hex_project::DeviceCommand::InsertMidiProcessor {
                                        track,
                                        state,
                                    },
                                ))
                            }),
                        hex_engine::NativeDeviceClass::Effect => {
                            hex_engine::default_native_device_state_for_class(class, type_id)
                                .map(|state| {
                                    Command::from(hex_project::DeviceCommand::InsertDevice {
                                        track,
                                        before,
                                        state,
                                    })
                                })
                                .map_err(|reason| {
                                    hex_storage::text::lowercase_outside_verbatim(
                                        &reason.to_string(),
                                    )
                                })
                        }
                        hex_engine::NativeDeviceClass::Instrument => ctx
                            .worker
                            .doc
                            .session
                            .project()
                            .track(track)
                            .ok_or_else(|| "track no longer exists".to_owned())
                            .and_then(|target| {
                                let state = hex_engine::default_native_device_state_for_class(
                                    class, type_id,
                                )
                                .map_err(|reason| {
                                    hex_storage::text::lowercase_outside_verbatim(
                                        &reason.to_string(),
                                    )
                                })?;
                                if let Some(replacement) = replace {
                                    let Some(instrument) = ctx
                                        .worker
                                        .doc
                                        .session
                                        .project()
                                        .own_instrument(target.id())
                                    else {
                                        return Err(
                                            "instrument replacement target no longer exists".into(),
                                        );
                                    };
                                    if instrument.id() != replacement {
                                        return Err("instrument replacement target changed".into());
                                    }
                                } else if ctx
                                    .worker
                                    .doc
                                    .session
                                    .project()
                                    .own_instrument(target.id())
                                    .is_some()
                                {
                                    return Err("instrument slot is already occupied".into());
                                }
                                Ok(Command::from(hex_project::DeviceCommand::LoadInstrument {
                                    track,
                                    replacing: replace,
                                    state,
                                    device_name: native_device_name(class, type_id)?,
                                }))
                            }),
                    }
                    .and_then(|command| {
                        device_defaults::initialize(
                            &ctx.worker.doc.session,
                            command,
                            class,
                            ctx.worker.defaults_root,
                        )
                    }),
                    NativeDeviceDropSource::Existing {
                        device,
                        class,
                        type_id,
                    } => ctx
                        .worker
                        .doc
                        .session
                        .native_device_class(device)
                        .map_err(|reason| {
                            hex_storage::text::lowercase_outside_verbatim(&reason.to_string())
                        })
                        .and_then(|actual_class| {
                            if actual_class != class {
                                return Err("device drag class changed".to_owned());
                            }
                            let actual_type = ctx
                                .worker
                                .doc
                                .session
                                .project()
                                .device(device)
                                .map(|device| device.state().type_id())
                                .ok_or_else(|| "device no longer exists".to_owned())?;
                            if actual_type != type_id {
                                return Err("device drag type changed".to_owned());
                            }
                            Ok(preset::PreparedCommand::plain(Command::from(
                                hex_project::DeviceCommand::MoveTrackDevice {
                                    device,
                                    track,
                                    before,
                                },
                            )))
                        }),
                }
            };
            match command {
                Ok(prepared) => {
                    let before_project = ctx.worker.doc.session.project_arc();
                    match resident_audio::device_insert::submit_browser_edit_with_originals(
                        &mut ctx.worker.doc.session,
                        prepared.command,
                        prepared.originals,
                        resident_audio::device_insert::BrowserEditRequest {
                            state: &ctx.worker.doc.state,
                            project_generation: ctx.worker.doc.project_generation,
                            previous: ctx
                                .worker
                                .media
                                .compiled
                                .as_ref()
                                .map(|(_, artifact)| artifact.as_ref()),
                            events: ctx.worker.io.events,
                            resident: &mut ctx.worker.media.resident_snapshot,
                            admission: ctx.worker.io.export_lane.admission_with_resident_owners(
                                ctx.worker.media.compiled.as_ref().map(|(_, prepared)| {
                                    hex_engine::native_device_resources::ControlSamplerSelection {
                                        sources: ctx.worker.media.current_sources.as_ref(),
                                        prepared: Some(prepared),
                                    }
                                }),
                                ctx.worker.media.resident_seek.as_ref(),
                                ctx.worker.media.resident_preview.as_ref(),
                            ),
                            document_intent: ctx.meta.request_document_intent,
                            proposal_control: ctx.outcome.device_insert_proposal(),
                        },
                    ) {
                        Ok(BrowserEdit::Pending(mut staged)) => {
                            staged.publish_created = false;
                            staged.proposal_control = ctx.outcome.take_device_insert_proposal();
                            ctx.worker.devices.pending_device_insert = Some(*staged);
                            ctx.outcome.request_complete = false;
                            ctx.outcome.status =
                                Some("device edit pending · waiting for audio".into());
                        }
                        Ok(BrowserEdit::Applied(_, prepared))
                            if ctx
                                .worker
                                .doc
                                .session
                                .project_changed_since(&before_project) =>
                        {
                            ctx.worker.doc.unsaved = true;
                            ctx.outcome.canonical.replacement_revision = Some(prepared);
                            ctx.outcome
                                .with_device_insert(|insert| insert.proposal_accepted = true);
                            ctx.outcome.status = Some(match source {
                                NativeDeviceDropSource::Browser { .. } if replace.is_some() => {
                                    "instrument replaced".into()
                                }
                                NativeDeviceDropSource::Browser { .. } => "device added".into(),
                                NativeDeviceDropSource::Existing { .. } => "device moved".into(),
                            });
                        }
                        Ok(BrowserEdit::Applied(..) | BrowserEdit::Unchanged) => {
                            ctx.outcome.status = Some("no change".into())
                        }
                        Err(reason) => {
                            ctx.outcome.error = Some(hex_storage::text::lowercase_outside_verbatim(
                                &reason.to_string(),
                            ))
                        }
                    }
                }
                Err(reason) => ctx.outcome.error = Some(reason),
            }
        }

        _ => {
            ctx.outcome.error = Some("unexpected worker dispatch route".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::arrangement_device_command;
    use super::*;

    #[test]
    fn arrangement_device_command_rejects_missing_target_track() {
        let mut session = Session::new(48_000, 8, 1024).unwrap();
        session
            .command(Command::from(hex_project::TrackCommand::AddTrack {
                name: "track".to_owned(),
            }))
            .unwrap();
        let track = session.project().tracks()[0].id();
        session
            .command(Command::from(hex_project::TrackCommand::RemoveTrack(track)))
            .unwrap();
        let first =
            hex_engine::native_device_catalog_for_class(hex_engine::NativeDeviceClass::Effect)
                .unwrap()
                .into_iter()
                .next()
                .unwrap();
        let err = arrangement_device_command(
            session.project(),
            hex_engine::NativeDeviceClass::Effect,
            first.type_id,
            ArrangementDeviceDestination::ExistingTrack {
                track,
                instrument: None,
            },
            None,
        )
        .unwrap_err();
        assert_eq!(err, "device drop track no longer exists");
    }
}
