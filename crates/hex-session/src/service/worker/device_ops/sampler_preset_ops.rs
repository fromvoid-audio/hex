//! Sampler loading, asset import, sampler editing and device preset worker operations.
use super::super::*;
use std::ops::ControlFlow;

fn pad_destination(
    project: &hex_project::Project,
    rack: hex_project::TrackId,
    device: hex_project::DeviceId,
    expected_state: hex_lattice_contract::NativeDeviceState,
    pad: std::num::NonZeroU64,
    frames: u64,
    path: &std::path::Path,
) -> Result<crate::native_assets::NativeAssetDestination, SessionError> {
    use crate::native_assets::NativeAssetDestination;
    use hex_project::{InstrumentLoadDestination, InstrumentLoadPlacement};
    let slot = hex_engine::drum_rack_drop::full_grid(&expected_state)?
        .into_iter()
        .find(|slot| slot.pad_id == pad)
        .ok_or(SessionError::Invalid("pad no longer exists"))?;
    let name = path.file_stem().and_then(|n| n.to_str());
    let destination = if let Some(channel) = project.drum_pad_track(rack, slot.receive_note) {
        let current = channel
            .instrument()
            .ok_or(SessionError::Invalid("pad instrument no longer exists"))?;
        InstrumentLoadDestination::Track {
            track: channel.id(),
            placement: InstrumentLoadPlacement::Replace(current.id()),
        }
    } else if slot.occupied_type.is_some() {
        // Embedded kits keep the pad's effects, playback and output settings.
        let expected_asset = project.peek_next_asset_id()?;
        let next_state = hex_engine::drum_rack_drop::build_pad_sampler_state(
            &expected_state,
            pad,
            expected_asset,
            frames,
            name,
        )?;
        return Ok(NativeAssetDestination::DeviceStateUpdate {
            device,
            expected_state,
            expected_asset,
            next_state,
        });
    } else {
        InstrumentLoadDestination::DrumPad {
            rack,
            receive_note: slot.receive_note,
            play_note: slot.play_note,
            name: name
                .filter(|n| !n.trim().is_empty() && !n.chars().any(char::is_control))
                .unwrap_or("sampler")
                .to_owned(),
        }
    };
    let (state, source_slot) = hex_devices::drum_rack_drop::pad_sampler_template(frames)
        .map_err(|error| SessionError::Invalid(error.message()))?;
    Ok(NativeAssetDestination::NewInstrument {
        destination,
        state,
        source_slot,
    })
}

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) -> ControlFlow<()> {
    match request {
        Request::LoadFirstSampler {
            request_id: _,
            project_generation: target_generation,
            revision: target_revision,
            target,
            path,
            cancel,
        } => {
            let mut loaded_resident = None;
            let result = (|| -> Result<_, SessionError> {
                if target_generation != ctx.worker.doc.project_generation
                    || super::reconcile_barrier_revision(
                        target_revision,
                        ctx.meta.revision_before_request,
                        ctx.worker.doc.revision,
                    ) != ctx.worker.doc.revision
                {
                    return Err(SessionError::Invalid("sampler load target changed"));
                }
                validate_sampler_load_target(ctx.worker.doc.session.project(), &target)?;
                if matches!(target, SamplerLoadTarget::Slices { .. })
                    && !ctx.worker.io.events.resident_publication_enabled()
                {
                    return Err(SessionError::Invalid(
                        "slicing requires resident sampler playback and history",
                    ));
                }
                let sample_slot = match &target {
                    SamplerLoadTarget::Track {
                        slot: SamplerLoadSlot::Existing { expected_state, .. },
                        ..
                    } => SamplerLoadSlot::device_sample_slot(expected_state),
                    _ => None,
                };
                if sample_slot.is_some() && !ctx.worker.io.events.resident_publication_enabled() {
                    return Err(SessionError::Invalid(
                        "device samples require resident playback",
                    ));
                }
                // The legacy export-only sidecar can bind a top-level sampler only.
                // Rack assets require the ordinary staged device-resource graph.
                if matches!(
                    &target,
                    SamplerLoadTarget::Track {
                        slot: SamplerLoadSlot::DrumPad { .. },
                        ..
                    }
                ) && !ctx.worker.io.events.resident_publication_enabled()
                {
                    return Err(SessionError::Invalid(
                        "drum rack sample loading requires resident device resources",
                    ));
                }
                if ctx.meta.private_sampler && !ctx.worker.io.events.resident_publication_enabled()
                {
                    return Err(SessionError::Invalid(
                        "first sampler load only; active sampler replacement is unavailable",
                    ));
                }
                if ctx.worker.doc.session.native_reservation.is_none() {
                    return Err(SessionError::Invalid(
                        "sampler requires explicit native document admission",
                    ));
                }
                if cancel.load(Ordering::Acquire) {
                    return Err(SessionError::Invalid("sampler load cancelled"));
                }
                let current = ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                    hex_engine::native_device_resources::ControlSamplerSelection {
                        sources: ctx.worker.media.current_sources.as_ref(),
                        prepared: Some(p),
                    }
                });
                let (decoded, destination) = if let SamplerLoadTarget::Slices { clip } = target {
                    super::slice::prepare_resident_slice(&ctx.worker.doc.session, clip, &cancel)?
                } else {
                    let decoded = hex_media::decode_wav_file_cancellable(
                        path,
                        Limits::new(IMPORT_FILE_LIMIT, IMPORT_FRAME_LIMIT),
                        &cancel,
                    )?;
                    if cancel.load(Ordering::Acquire) {
                        return Err(SessionError::Invalid("sampler load cancelled"));
                    }
                    let frames = decoded.audio().frames().len();
                    let destination = match target {
                        SamplerLoadTarget::Track {
                            slot:
                                SamplerLoadSlot::DrumPad {
                                    device,
                                    expected_state,
                                    pad,
                                },
                            track,
                        } => pad_destination(
                            ctx.worker.doc.session.project(),
                            track,
                            device,
                            *expected_state,
                            pad,
                            frames as u64,
                            decoded.path(),
                        )?,
                        SamplerLoadTarget::Track {
                            track,
                            slot: SamplerLoadSlot::New(placement),
                        } => new_sampler_load_destination(
                            frames,
                            hex_project::InstrumentLoadDestination::Track { track, placement },
                        )?,
                        SamplerLoadTarget::NewTrack { before_track } => {
                            new_sampler_load_destination(
                                frames,
                                hex_project::InstrumentLoadDestination::NewTrack { before_track },
                            )?
                        }
                        SamplerLoadTarget::Track {
                            track,
                            slot:
                                SamplerLoadSlot::Existing {
                                    device,
                                    expected_state,
                                },
                        } => {
                            let (state, source_slot) = if let Some(slot) =
                                sample_slot.filter(|_| {
                                    !hex_devices::device_previews::is_sampler(
                                        expected_state.type_id(),
                                    )
                                }) {
                                let template = if expected_state.type_id()
                                    == hex_devices::wavetable::WAVETABLE_TYPE_ID
                                {
                                    hex_devices::wavetable::WavetableState::sample_template(&expected_state, slot, frames)
                                        .map_err(|_| SessionError::Invalid("wavetable requires a wav file with 64 to 524288 frames"))?
                                } else {
                                    expected_state.clone()
                                };
                                (template, slot)
                            } else {
                                hex_engine::sampler_replacement_template_on_control(
                                    &expected_state,
                                    frames,
                                )?
                            };
                            crate::native_assets::NativeAssetDestination::ExistingInstrument {
                                owner: hex_project::InstrumentAssetOwner::Track(track),
                                device,
                                expected_state,
                                state,
                                source_slot,
                            }
                        }
                        SamplerLoadTarget::Slices { .. } => {
                            return Err(SessionError::Invalid("unexpected slice target"));
                        }
                    };
                    (decoded, destination)
                };
                if let Some(sink) = ctx.worker.io.events.resident_audio() {
                    let (created, snapshot) = ctx.worker.doc.session.import_resident_sampler(
                        decoded,
                        &cancel,
                        destination,
                        resident_audio::ResidentSinkContext {
                            context: hex_engine::AudioSourceContext {
                                project_generation: ctx.worker.doc.project_generation,
                                editor_revision: ctx.worker.doc.revision.saturating_add(1),
                            },
                            sink,
                            admission: ctx.worker.io.export_lane.admission_with_resident_owners(
                                current,
                                ctx.worker.media.resident_seek.as_ref(),
                                ctx.worker.media.resident_preview.as_ref(),
                            ),
                        },
                        ctx.worker.media.resident_snapshot.as_ref(),
                    )?;
                    let prepared = Arc::clone(&snapshot.prepared);
                    loaded_resident = Some(snapshot);
                    return Ok((
                        created,
                        sampler_export::ServiceExportSnapshot {
                            prepared,
                            sources: None,
                        },
                    ));
                }
                ctx.worker.doc.session.import_service_snapshot_destination(
                    decoded,
                    &cancel,
                    ctx.worker.io.export_lane.admission_with_resident_owners(
                        current,
                        ctx.worker.media.resident_seek.as_ref(),
                        ctx.worker.media.resident_preview.as_ref(),
                    ),
                    destination,
                    None,
                )
            })();
            match result {
                Ok((asset, snapshot)) => {
                    if let Some(snapshot) = loaded_resident {
                        ctx.worker.media.resident_snapshot = Some(snapshot);
                    }
                    ctx.outcome.canonical.created = Some(asset);
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(snapshot.prepared);
                    ctx.outcome.canonical.replacement_sources = Some(snapshot.sources);
                    ctx.outcome.status = Some(if ctx.worker.io.events.native_audio_requested() {
                        "sample loaded into sampler · preparing audio"
                    } else { "sample loaded into sampler · offline export supported · native playback unavailable" }.into());
                }
                Err(reason) => {
                    ctx.outcome.error = Some(hex_storage::text::lowercase_outside_verbatim(
                        &reason.to_string(),
                    ))
                }
            }
        }

        Request::AssignSampler { track, asset } => {
            let current = ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                hex_engine::native_device_resources::ControlSamplerSelection {
                    sources: ctx.worker.media.current_sources.as_ref(),
                    prepared: Some(p.as_ref()),
                }
            });
            let admission = ctx.worker.io.export_lane.admission_with_resident_owners(
                current,
                ctx.worker.media.resident_seek.as_ref(),
                ctx.worker.media.resident_preview.as_ref(),
            );
            let assignment = if ctx.worker.doc.session.native_reservation.is_none() {
                Err(SessionError::Invalid(
                    "sampler requires an explicit resident reservation",
                ))
            } else {
                ctx.worker
                    .doc
                    .session
                    .native_assets
                    .sampler_state_on_control(asset)
                    .map_err(SessionError::from)
            };
            let result = assignment.and_then(|state| {
                let target = ctx
                    .worker
                    .doc
                    .session
                    .project()
                    .track(track)
                    .ok_or(SessionError::Invalid("sampler track no longer exists"))?;
                let command = target.instrument().map_or(
                    Command::from(hex_project::DeviceCommand::InsertInstrument {
                        track,
                        state: state.clone(),
                    }),
                    |device| {
                        Command::from(hex_project::DeviceCommand::ReplaceDeviceState {
                            device: device.id(),
                            state,
                        })
                    },
                );
                if ctx.worker.io.events.resident_publication_enabled()
                    && (ctx
                        .worker
                        .doc
                        .session
                        .uses_ordinary_worker_publication_for_command(&command)
                        || ctx.worker.media.resident_snapshot.is_some())
                {
                    resident_audio::execute_command(
                        &mut ctx.worker.doc.session,
                        command,
                        ctx.worker
                            .media
                            .compiled
                            .as_ref()
                            .map(|(_, prepared)| prepared.as_ref()),
                        hex_engine::AudioSourceContext {
                            project_generation: ctx.worker.doc.project_generation,
                            editor_revision: ctx.worker.doc.revision.saturating_add(1),
                        },
                        ctx.worker.io.events,
                        &mut ctx.worker.media.resident_snapshot,
                        admission,
                    )
                    .map(|(new, prepared)| {
                        (
                            new,
                            sampler_export::ServiceExportSnapshot {
                                prepared,
                                sources: None,
                            },
                        )
                    })
                } else {
                    ctx.worker
                        .doc
                        .session
                        .command_service_snapshot(command, admission)
                }
            });
            match result {
                Ok((new, snapshot)) => {
                    ctx.outcome.canonical.created = Some(new);
                    if ctx.worker.doc.session.project() != ctx.worker.doc.state.project.as_ref() {
                        ctx.worker.doc.unsaved = true;
                        ctx.outcome.canonical.replacement_revision = Some(snapshot.prepared);
                        ctx.outcome.canonical.replacement_sources = Some(snapshot.sources);
                    }
                    ctx.outcome.status = Some(
                        if ctx.worker.io.events.resident_publication_enabled() {
                            "sampler assigned · waiting for audio"
                        } else if ctx.worker.io.events.native_audio_requested() {
                            "sampler assigned · preparing frame-zero native arrangement"
                        } else {
                            "sampler offline export supported · native playback unavailable"
                        }
                        .into(),
                    );
                }
                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
            }
        }

        Request::ImportDeviceAsset { path, cancel }
            if ctx.worker.io.events.resident_publication_enabled()
                && ctx.worker.doc.session.native_reservation.is_some() =>
        {
            let result = (|| {
                if cancel.load(Ordering::Acquire) {
                    return Err(SessionError::Invalid("native source import canceled"));
                }
                let decoded = hex_media::decode_wav_file_cancellable(
                    path,
                    Limits::new(IMPORT_FILE_LIMIT, IMPORT_FRAME_LIMIT),
                    &cancel,
                )?;
                let sink = ctx
                    .worker
                    .io
                    .events
                    .resident_audio()
                    .ok_or(SessionError::Invalid("native worker unavailable"))?;
                ctx.worker.doc.session.import_resident_sampler(
                    decoded,
                    &cancel,
                    crate::native_assets::NativeAssetDestination::Unassigned,
                    resident_audio::ResidentSinkContext {
                        context: hex_engine::AudioSourceContext {
                            project_generation: ctx.worker.doc.project_generation,
                            editor_revision: ctx.worker.doc.revision.saturating_add(1),
                        },
                        sink,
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
                    },
                    ctx.worker.media.resident_snapshot.as_ref(),
                )
            })();
            match result {
                Ok((asset, snapshot)) => {
                    ctx.outcome.canonical.created = Some(asset);
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision =
                        Some(Arc::clone(&snapshot.prepared));
                    ctx.outcome.canonical.replacement_sources = Some(None);
                    ctx.worker.media.resident_snapshot = Some(snapshot);
                    ctx.outcome.status = Some("native device source imported".into());
                }
                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
            }
        }

        Request::ImportDeviceAsset { path, cancel } => {
            let result = if cancel.load(Ordering::Relaxed) {
                Err("native source import canceled".to_owned())
            } else if ctx.worker.doc.session.native_reservation.is_none() {
                Err("native source import requires an explicit resident reservation".to_owned())
            } else {
                let current = ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                    hex_engine::native_device_resources::ControlSamplerSelection {
                        sources: ctx.worker.media.current_sources.as_ref(),
                        prepared: Some(p.as_ref()),
                    }
                });
                let admission = ctx.worker.io.export_lane.admission_with_resident_owners(
                    current,
                    ctx.worker.media.resident_seek.as_ref(),
                    ctx.worker.media.resident_preview.as_ref(),
                );
                decode_resident_import_cancellable(path, &cancel)
                    .map_err(|reason| reason.to_string())
                    .and_then(|decoded| {
                        ctx.worker
                            .doc
                            .session
                            .import_service_snapshot(decoded, &cancel, admission)
                            .map_err(|reason| reason.to_string())
                    })
            };
            match result {
                Ok((asset, snapshot)) => {
                    ctx.outcome.canonical.created = Some(asset);
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(snapshot.prepared);
                    ctx.outcome.canonical.replacement_sources = Some(snapshot.sources);
                    ctx.outcome.status = Some("native device source imported".into());
                }
                Err(reason) => ctx.outcome.error = Some(reason),
            }
        }

        Request::SamplerEdit(mut edit)
            if ctx.worker.io.events.resident_publication_enabled()
                && (ctx.worker.doc.session.uses_ordinary_worker_publication()
                    || ctx.worker.media.resident_snapshot.is_some()) =>
        {
            ctx.outcome.async_lanes.sampler_edit_complete = Some(edit.request_id());
            let result = (|| {
                if !edit
                    .validate_resident(
                        &ctx.worker.doc.session,
                        ctx.worker.doc.project_generation,
                        ctx.worker.doc.revision,
                    )
                    .map_err(SessionError::NativeAudio)?
                {
                    return Ok(None);
                }
                let sink = ctx
                    .worker
                    .io
                    .events
                    .resident_audio()
                    .ok_or(SessionError::Invalid("native worker unavailable"))?;
                ctx.worker.doc.session.sampler_resident_edit(
                    edit,
                    hex_engine::AudioSourceContext {
                        project_generation: ctx.worker.doc.project_generation,
                        editor_revision: ctx.worker.doc.revision.saturating_add(1),
                    },
                    sink,
                    ctx.worker.io.export_lane.admission_with_resident_owners(
                        ctx.worker.media.compiled.as_ref().map(|(_, prepared)| {
                            hex_engine::native_device_resources::ControlSamplerSelection {
                                sources: ctx.worker.media.current_sources.as_ref(),
                                prepared: Some(prepared),
                            }
                        }),
                        ctx.worker.media.resident_seek.as_ref(),
                        ctx.worker.media.resident_preview.as_ref(),
                    ),
                    ctx.worker.media.resident_snapshot.as_ref(),
                )
            })();
            match result {
                Ok(Some((new, snapshot))) => {
                    ctx.outcome.canonical.created = Some(new);
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision =
                        Some(Arc::clone(&snapshot.prepared));
                    ctx.worker.media.resident_snapshot = Some(snapshot);
                    ctx.outcome.status = Some("sampler edit committed".into());
                }
                Ok(None) => ctx.outcome.status = Some("no change".into()),
                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
            }
        }

        Request::SamplerEdit(mut edit) => {
            let result = (|| -> Result<bool, String> {
                if ctx.worker.devices.pending_sampler_parameter.is_some() {
                    return Err("sampler edit is already preparing".into());
                }
                if !edit.validate(
                    &ctx.worker.doc.session,
                    ctx.worker.doc.project_generation,
                    ctx.worker.doc.revision,
                )? {
                    return Ok(false);
                }
                ctx.worker
                    .io
                    .events
                    .sampler_edit_audio()
                    .ok_or("sampler edit requires native audio")?
                    .begin_sampler_edit(hex_engine::AudioSourceContext {
                        project_generation: ctx.worker.doc.project_generation,
                        editor_revision: ctx.worker.doc.revision,
                    })?;
                Ok(true)
            })();
            match result {
                Ok(true) => {
                    ctx.worker.devices.pending_sampler_parameter = Some(edit);
                    ctx.outcome.status =
                        Some("preparing sampler edit · waiting for stopped audio".into());
                }
                Ok(false) => {
                    ctx.outcome.async_lanes.sampler_edit_complete = Some(edit.request_id());
                    ctx.outcome.status = Some("no change".into());
                }
                Err(reason) => {
                    ctx.outcome.async_lanes.sampler_edit_complete = Some(edit.request_id());
                    ctx.outcome.error = Some(reason);
                }
            }
        }

        Request::ContinueSamplerEdit => {
            if let Some(mut edit) = ctx.worker.devices.pending_sampler_parameter.take() {
                ctx.outcome.async_lanes.sampler_edit_complete = Some(edit.request_id());
                let result =
                    (|| -> Result<(Created, sampler_export::ServiceExportSnapshot), String> {
                        if !edit.validate(
                            &ctx.worker.doc.session,
                            ctx.worker.doc.project_generation,
                            ctx.worker.doc.revision,
                        )? {
                            return Err("sampler edit no longer changes this revision".into());
                        }
                        let next = ctx
                            .worker
                            .doc
                            .revision
                            .checked_add(1)
                            .ok_or("sampler edit revision exhausted")?;
                        let context = hex_engine::AudioSourceContext {
                            project_generation: ctx.worker.doc.project_generation,
                            editor_revision: next,
                        };
                        let audio = ctx
                            .worker
                            .io
                            .events
                            .sampler_edit_audio()
                            .ok_or("sampler edit output is unavailable")?;
                        audio
                            .sampler_edit_ready()
                            .ok_or("sampler edit fence is not ready")??;
                        let current = ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                            hex_engine::native_device_resources::ControlSamplerSelection {
                                sources: ctx.worker.media.current_sources.as_ref(),
                                prepared: Some(p),
                            }
                        });
                        let prepared = edit
                            .prepare(
                                &mut ctx.worker.doc.session,
                                ctx.worker.io.export_lane.admission_with_resident_owners(
                                    current,
                                    ctx.worker.media.resident_seek.as_ref(),
                                    ctx.worker.media.resident_preview.as_ref(),
                                ),
                                context,
                                audio,
                            )
                            .map_err(|e| e.to_string())?;
                        // Authored commit is complete. Audio failure from here is truthful
                        // unavailability, never an invented rollback of the exclusive output.
                        if let Err(reason) = audio.commit_sampler_edit(context) {
                            ctx.outcome.error = Some(reason);
                        }
                        Ok(prepared)
                    })();
                match result {
                    Ok((new, snapshot)) => {
                        ctx.outcome.canonical.created = Some(new);
                        ctx.worker.doc.unsaved = true;
                        ctx.outcome.canonical.replacement_revision = Some(snapshot.prepared);
                        ctx.outcome.canonical.replacement_sources = Some(snapshot.sources);
                        ctx.outcome.status = Some("sampler edit changed · preparing audio".into());
                    }
                    Err(reason) => {
                        if let Some(audio) = ctx.worker.io.events.sampler_edit_audio() {
                            audio.cancel_sampler_edit();
                        }
                        ctx.outcome.error = Some(reason);
                    }
                }
            } else if let Some(audio) = ctx.worker.io.events.sampler_edit_audio() {
                audio.cancel_sampler_edit();
            }
        }

        Request::SaveDevicePreset { mut owner, path } => {
            owner.revision = super::reconcile_barrier_revision(
                owner.revision,
                ctx.meta.revision_before_request,
                ctx.worker.doc.revision,
            );
            match preset::save(
                &ctx.worker.doc.session,
                ctx.worker.doc.project_generation,
                ctx.worker.doc.revision,
                owner,
                &path,
            ) {
                Ok(()) => ctx.outcome.status = Some("device preset saved".into()),
                Err(reason) => ctx.outcome.error = Some(reason),
            }
        }

        Request::SaveTrackDefault {
            project_generation,
            revision,
            track,
            root,
            reply,
        } => {
            let doc = &ctx.worker.doc;
            let revision = super::reconcile_barrier_revision(
                revision,
                ctx.meta.revision_before_request,
                doc.revision,
            );
            if project_generation != doc.project_generation || revision != doc.revision {
                ctx.outcome.error = Some("track changed · save the default again".into());
            } else {
                match preset::publish_track_default(&doc.session, track, &root) {
                    Ok((template, warning)) => {
                        let _ = reply.try_send(template.map(Arc::new));
                        ctx.outcome.status = Some(
                            if track.is_some() {
                                "default track saved"
                            } else {
                                "default track cleared"
                            }
                            .into(),
                        );
                        ctx.outcome.error = warning;
                    }
                    Err(reason) => ctx.outcome.error = Some(reason),
                }
            }
        }
        Request::SaveDeviceDefault { mut owner, root } => {
            owner.revision = super::reconcile_barrier_revision(
                owner.revision,
                ctx.meta.revision_before_request,
                ctx.worker.doc.revision,
            );
            match preset::save_default(
                &ctx.worker.doc.session,
                ctx.worker.doc.project_generation,
                ctx.worker.doc.revision,
                owner,
                &root,
            ) {
                Ok(()) => ctx.outcome.status = Some("device default saved".into()),
                Err(reason) => ctx.outcome.error = Some(reason),
            }
        }

        Request::SaveDeviceUnitPreset { mut owner, path } => {
            owner.revision = super::reconcile_barrier_revision(
                owner.revision,
                ctx.meta.revision_before_request,
                ctx.worker.doc.revision,
            );
            match preset::save_complete(
                &ctx.worker.doc.session,
                ctx.worker.doc.project_generation,
                ctx.worker.doc.revision,
                owner,
                preset::CompleteDestination::Preset(&path),
                ctx.worker.defaults_root,
            ) {
                Ok(()) => ctx.outcome.status = Some("device preset saved".into()),
                Err(reason) => ctx.outcome.error = Some(reason),
            }
        }

        Request::SaveDeviceUnitDefault { mut owner, root } => {
            owner.revision = super::reconcile_barrier_revision(
                owner.revision,
                ctx.meta.revision_before_request,
                ctx.worker.doc.revision,
            );
            match preset::save_complete(
                &ctx.worker.doc.session,
                ctx.worker.doc.project_generation,
                ctx.worker.doc.revision,
                owner,
                preset::CompleteDestination::Default(&root),
                ctx.worker.defaults_root,
            ) {
                Ok(()) => ctx.outcome.status = Some("device default saved".into()),
                Err(reason) => ctx.outcome.error = Some(reason),
            }
        }

        Request::SaveChainPreset {
            project_generation,
            revision,
            track,
            selected,
            path,
        } => {
            if project_generation != ctx.worker.doc.project_generation
                || super::reconcile_barrier_revision(
                    revision,
                    ctx.meta.revision_before_request,
                    ctx.worker.doc.revision,
                ) != ctx.worker.doc.revision
            {
                ctx.outcome.error = Some("chain preset source changed".into());
            } else {
                match preset::save_chain(
                    &ctx.worker.doc.session,
                    track,
                    &selected,
                    &path,
                    ctx.worker.defaults_root,
                ) {
                    Ok(()) => ctx.outcome.status = Some("device chain saved".into()),
                    Err(reason) => ctx.outcome.error = Some(reason),
                }
            }
        }
        Request::AppendChainPreset {
            project_generation,
            revision,
            track,
            path,
        } => {
            if project_generation != ctx.worker.doc.project_generation
                || super::reconcile_barrier_revision(
                    revision,
                    ctx.meta.revision_before_request,
                    ctx.worker.doc.revision,
                ) != ctx.worker.doc.revision
            {
                ctx.outcome.error = Some("chain preset destination changed".into());
            } else {
                let candidate = preset::append_chain(
                    &ctx.worker.doc.session,
                    track,
                    &path,
                    ctx.worker.defaults_root,
                );
                install_preset(ctx, candidate);
            }
        }
        Request::LoadPackagePreset { mut owner, index } => {
            owner.revision = super::reconcile_barrier_revision(
                owner.revision,
                ctx.meta.revision_before_request,
                ctx.worker.doc.revision,
            );
            let candidate = preset::package_command(
                &ctx.worker.doc.session,
                ctx.worker.doc.project_generation,
                ctx.worker.doc.revision,
                owner,
                index,
            );
            install_preset(ctx, candidate);
        }
        Request::LoadDevicePreset { mut owner, path } => {
            owner.revision = super::reconcile_barrier_revision(
                owner.revision,
                ctx.meta.revision_before_request,
                ctx.worker.doc.revision,
            );
            let candidate = preset::load_command(
                &ctx.worker.doc.session,
                ctx.worker.doc.project_generation,
                ctx.worker.doc.revision,
                owner,
                &path,
                ctx.worker.defaults_root,
            );
            install_preset(ctx, candidate);
        }

        _ => {
            ctx.outcome.error = Some("unexpected worker dispatch route".into());
        }
    }
    ControlFlow::Continue(())
}

fn install_preset(
    ctx: &mut WorkerDispatch<'_>,
    candidate: Result<preset::PreparedCommand, String>,
) {
    match candidate {
        Ok(prepared_cmd) => {
            let before = ctx.worker.doc.session.project_arc();
            match resident_audio::execute_command_with_originals(
                &mut ctx.worker.doc.session,
                prepared_cmd.command,
                prepared_cmd.originals,
                ctx.worker
                    .media
                    .compiled
                    .as_ref()
                    .map(|(_, artifact)| artifact.as_ref()),
                hex_engine::AudioSourceContext {
                    project_generation: ctx.worker.doc.project_generation,
                    editor_revision: ctx.worker.doc.revision.saturating_add(1),
                },
                resident_audio::ResidentWorkerContext {
                    events: ctx.worker.io.events,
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
                },
                &mut ctx.worker.media.resident_snapshot,
            ) {
                Ok((_, prepared)) if ctx.worker.doc.session.project_changed_since(&before) => {
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(prepared);
                    ctx.outcome.status =
                        Some("device preset loaded · undo restores previous state".into());
                }
                Ok(_) => ctx.outcome.status = Some("device preset already matches".into()),
                Err(reason) => {
                    ctx.outcome.error = Some(format!("device preset refused · {reason}"))
                }
            }
        }
        Err(reason) => ctx.outcome.error = Some(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::super::device_track_command;

    #[test]
    fn device_track_command_selects_gain_variant_when_gain_provided() {
        let first =
            hex_engine::native_device_catalog_for_class(hex_engine::NativeDeviceClass::Effect)
                .unwrap()
                .into_iter()
                .next()
                .unwrap();
        let state = hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Effect,
            first.type_id,
        )
        .unwrap();
        let cmd = device_track_command(
            None,
            hex_project::TrackDeviceSlot::Effect,
            state,
            first.name,
            Some(0.5),
        );
        assert!(matches!(
            (cmd).as_track(),
            Some(hex_project::TrackCommand::InsertDefaultTrackWithDeviceAndGain { .. })
        ));
    }
}
