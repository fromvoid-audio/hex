//! Project document handle, Save/Save As/Export persistence helpers, and worker save/export handlers.

use super::*;
use std::ops::ControlFlow;

pub(crate) struct DocumentHandle {
    pub(crate) path: PathBuf,
    pub(crate) token: FileToken,
    pub(crate) build_bpm: Option<hex_project::Tempo>,
    pub(crate) build_start: Option<std::time::SystemTime>,
    pub(crate) saved_quality: hex_engine::SavedOperatorQuality,
    /// Only the original file still holds the devices omitted during open.
    pub(in crate::service) opened_without_devices: bool,
    saved_media: Vec<PathBuf>,
    pub(crate) root_identity: Option<Arc<hex_storage::project_folder::RootIdentity>>,
    pub(crate) collected: project_save::CollectedSamples,
    pub(crate) relocated_media: project_save::RelocatedMedia,
}

impl DocumentHandle {
    pub(in crate::service) fn requires_save_confirmation(&self) -> bool {
        self.opened_without_devices || self.token.requires_format_upgrade()
    }

    pub(crate) fn bound(path: PathBuf, token: FileToken, project: &Project) -> Self {
        let base = path.parent().unwrap_or(Path::new("."));
        let saved_media = project
            .assets()
            .map(|asset| {
                let source = asset.path();
                if source.is_absolute() {
                    source.to_owned()
                } else {
                    base.join(source)
                }
            })
            .collect();
        Self {
            root_identity: hex_storage::project_folder::RootIdentity::for_document(&path)
                .ok()
                .flatten()
                .map(Arc::new),
            collected: Default::default(),
            relocated_media: Default::default(),
            build_bpm: hex_storage::project_name::build_bpm(&path),
            build_start: hex_storage::project_name::build_start(&path),
            path,
            token,
            saved_media,
            opened_without_devices: false,
            saved_quality: hex_engine::SavedOperatorQuality::for_project(project),
        }
    }
}

pub(crate) struct SaveCurrentCommit {
    pub(crate) dirty: bool,
    pub(crate) status: String,
    pub(crate) error: Option<String>,
}

/// Save As onto the open document would skip Save's format-upgrade and
/// older-reader consent checks, so it is refused; Save owns that replacement.
pub(crate) fn is_open_document(document: &DocumentHandle, destination: &Path) -> bool {
    document.path == destination || matches_reserved_paths(destination, [&document.path])
}

/// Also reserve future checkpoints. An export there would prevent the next
/// autosave even if the journal or previous-save file does not exist yet.
fn is_recovery_destination(
    destination: &Path,
    document: Option<&Path>,
    untitled: Option<&Path>,
    active: Option<&Path>,
) -> bool {
    let previous = document.and_then(|p| hex_storage::recovery_path(p).ok());
    let saved_slot = document.and_then(|p| hex_storage::journal_path(p).ok());
    let owner = untitled.and_then(|p| hex_storage::untitled_owner_path(p).ok());
    let slots = [saved_slot.as_deref(), untitled, active];
    let locks = slots.map(|slot| slot.and_then(|p| hex_storage::journal_lock_path(p).ok()));
    matches_reserved_paths(
        destination,
        [previous.as_deref(), owner.as_deref()]
            .into_iter()
            .chain(slots)
            .chain(locks.iter().map(Option::as_deref))
            .flatten(),
    )
}

/// Save As can collect distinct copies while the live session retains its
/// original sources for playback and history. Protect the actual saved paths.
fn check_saved_export_destination(
    document: &DocumentHandle,
    destination: &Path,
    replacing: bool,
    signal: &ExportSignal,
) -> Result<(), String> {
    const REFUSAL: &str = "export destination is saved project media; choose another path";
    if matches_reserved_paths(destination, &document.saved_media) {
        return Err(REFUSAL.into());
    }
    if replacing
        && document.root_identity.is_some()
        && let Some(root) = document.path.parent()
        && !matches!(signal, ExportSignal::Main)
        && let Ok(Some(preview)) = project_exports::latest_project_mix(root)
        && matches_reserved_paths(destination, [preview])
    {
        return Err("this file is the current project preview · choose another destination".into());
    }
    // For a confirmed replacement also protect new references authored by
    // another writer. The usual unchanged case needs no project decode.
    if !replacing || document.token.check_unchanged(&document.path).is_ok() {
        return Ok(());
    }
    let saved = hex_storage::load(&document.path).map_err(|error| {
        format!(
            "could not check saved project media · {}",
            project_save::display(error)
        )
    })?;
    if export_destination_is_original_media(&saved, destination, document.path.parent()) {
        return Err(REFUSAL.into());
    }
    Ok(())
}

/// Save As: create `path`, or replace it when it already exists. The UI only
/// sends an existing path after the OS replace prompt for that exact path.
/// Both outcomes bind the document, including a published file whose
/// durability could not be confirmed, so the next Save replaces it in place.
pub(crate) fn save_document_as(
    path: PathBuf,
    project: &hex_project::Project,
) -> Result<(DocumentHandle, SaveCurrentCommit), String> {
    let lower = |error: hex_storage::StorageError| {
        hex_storage::text::lowercase_outside_verbatim(&error.to_string())
    };
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {
            let outcome = hex_storage::replace_confirmed(&path, project).map_err(lower)?;
            Ok(bind_replaced_save(outcome, project))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let outcome = hex_storage::save_new_with_outcome(&path, project).map_err(lower)?;
            Ok(bind_new_save(outcome, project))
        }
        Err(error) => Err(hex_storage::text::lowercase_outside_verbatim(
            &error.to_string(),
        )),
    }
}

pub(crate) fn bind_new_save(
    outcome: hex_storage::SaveNewOutcome,
    project: &hex_project::Project,
) -> (DocumentHandle, SaveCurrentCommit) {
    let retained_note = outcome.retained_stage.as_ref().map(|stage| {
        format!(
            "staging path {} was retained; inspect it before removing it",
            hex_storage::text::verbatim(stage.display())
        )
    });
    let commit = match outcome.warning {
        Some(warning) => {
            let mut message = format!(
                "complete project was published at {}, but could not {}: {}",
                hex_storage::text::verbatim(outcome.path.display()),
                warning.operation,
                warning.source
            );
            if let Some(note) = retained_note {
                message.push_str("; ");
                message.push_str(&note);
            }
            SaveCurrentCommit {
                dirty: true,
                status: "project was published, but durability could not be confirmed".into(),
                error: Some(message),
            }
        }
        None => SaveCurrentCommit {
            dirty: false,
            status: match retained_note {
                Some(note) => format!("{} · {note}", save_status::SAVED),
                None => save_status::SAVED.into(),
            },
            error: None,
        },
    };
    (
        DocumentHandle::bound(outcome.path, outcome.token, project),
        commit,
    )
}

/// Binds the replaced document and reports the save. A durability warning
/// keeps the document dirty with an error; lost file attributes only extend the
/// success status, because the project itself was saved.
pub(crate) fn apply_current_save_outcome(
    document: &mut DocumentHandle,
    outcome: hex_storage::ReplaceOutcome,
    project: &hex_project::Project,
) -> SaveCurrentCommit {
    let (mut bound, commit) = bind_replaced_save(outcome, project);
    bound.build_start = document.build_start;
    bound.build_bpm = document.build_bpm;
    bound.collected = std::mem::take(&mut document.collected);
    bound.relocated_media = std::mem::take(&mut document.relocated_media);
    *document = bound;
    commit
}

fn bind_replaced_save(
    outcome: hex_storage::ReplaceOutcome,
    project: &Project,
) -> (DocumentHandle, SaveCurrentCommit) {
    let commit = match outcome.warning {
        Some(warning) => SaveCurrentCommit {
            dirty: true,
            status: "project was published, but durability could not be confirmed".into(),
            error: Some(format!(
                "complete project was published at {}, but could not {}: {}; recovery copy is at {}",
                hex_storage::text::verbatim(outcome.path.display()),
                warning.operation,
                warning.source,
                hex_storage::text::verbatim(outcome.recovery_path.display())
            )),
        },
        // Lost file attributes are non-fatal: the project is saved and clean.
        None => SaveCurrentCommit {
            dirty: false,
            status: save_status::saved_status(&outcome.metadata_warnings),
            error: None,
        },
    };
    (
        DocumentHandle::bound(outcome.path, outcome.token, project),
        commit,
    )
}

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) -> ControlFlow<()> {
    // A correlated save names an exact revision, so an edit must not overtake it.
    let repeat = (ctx.meta.save_correlation.is_none()
        && ctx.worker.devices.pending_device_insert.is_none())
    .then(|| postponed_save::repeatable(&request))
    .flatten();
    // Earlier source intent may cancel the edit ahead of Save,
    // but FIFO still saves its resulting canonical project.
    // Only a new intent during this capture cancels this Save.
    let save_cancellation = RequestCancellation::new(
        Arc::clone(&ctx.worker.doc.session.shutdown),
        Arc::clone(&ctx.worker.doc.document_intent),
        ctx.worker.doc.document_intent.load(Ordering::Acquire),
    )
    .with_preemption(
        repeat
            .as_ref()
            .and_then(|_| ctx.worker.io.events.save_preemption()),
    );
    let flow = if save_cancellation.is_postponed() {
        ControlFlow::Continue(())
    } else {
        attempt(ctx, request, &save_cancellation)
    };
    if save_cancellation.is_postponed()
        && let Some(request) = repeat
    {
        ctx.outcome.payload = OutcomePayload::None;
        ctx.outcome.status = None;
        ctx.outcome.error = None;
        ctx.outcome.request_complete = false;
        ctx.worker
            .io
            .events
            .postpone_save(QueuedRequest::continuation(
                request,
                &ctx.worker.doc.document_intent,
            ));
    }
    flow
}

fn attempt(
    ctx: &mut WorkerDispatch<'_>,
    request: Request,
    save_cancellation: &RequestCancellation,
) -> ControlFlow<()> {
    // A normal Save may reuse a recent numbered file. Ask before either
    // save path can replace the only copy that still contains these devices.
    if matches!(
        &request,
        Request::SaveCurrent
            | Request::SaveVersion(crate::service::BuildTarget { chosen: None, .. })
    ) && ctx
        .worker
        .doc
        .document
        .as_ref()
        .is_some_and(|handle| handle.opened_without_devices)
    {
        ctx.outcome.payload = OutcomePayload::Document(DocumentOutcome::Save {
            confirmation_required: true,
        });
        ctx.outcome.error = Some(
            "overwriting will discard devices removed on open · choose save as to preserve the original or confirm overwrite".into(),
        );
        return ControlFlow::Continue(());
    }
    let mut request = request;
    if matches!(
        request,
        Request::SaveVersion(crate::service::BuildTarget { chosen: None, .. })
    ) && let Some(handle) = ctx.worker.doc.document.as_ref()
    {
        match project_save::reuse_build(handle, std::time::SystemTime::now(), save_cancellation) {
            Ok(true) => request = Request::SaveCurrent,
            Ok(false) => {}
            Err(reason) => {
                ctx.outcome.payload = OutcomePayload::Document(DocumentOutcome::Save {
                    confirmation_required: false,
                });
                ctx.outcome.error = Some(reason);
                return ControlFlow::Continue(());
            }
        }
    }
    match request {
        Request::SaveCommittedParameterCopy {
            path,
            revision,
            key,
            sequence,
            reply,
        } => {
            let result = committed_copy::save(ctx, path, revision, key, sequence);
            if let Err(reason) = &result {
                ctx.outcome.error = Some(reason.clone());
            }
            let _ = reply.try_send(result);
        }
        request @ (Request::SaveNew(_)
        | Request::SaveProjectAs { .. }
        | Request::CollectSamples(_)
        | Request::SaveVersion(_)) => {
            ctx.outcome.payload = OutcomePayload::Document(DocumentOutcome::Save {
                confirmation_required: false,
            });
            let save_context = hex_engine::AudioSourceContext {
                project_generation: ctx.worker.doc.project_generation,
                editor_revision: ctx.worker.doc.revision,
            };
            let mut save_committed = false;
            match plugin_state_save::project_for_save_with_capture(
                &ctx.worker.doc.session,
                ctx.worker.doc.media_base.as_deref(),
                save_context,
                save_cancellation,
                ctx.worker.io.events.sampler_edit_audio(),
            ) {
                Ok(project) => {
                    let source = ctx.worker.doc.document.as_ref();
                    let recovery = ctx.worker.doc.recovery.as_deref();
                    let collect = matches!(request, Request::CollectSamples(_));
                    let result = match request {
                        // A stale UI compatibility flag must still surface the
                        // existing older-format decision before saving.
                        Request::SaveVersion(crate::service::BuildTarget { chosen: None, .. })
                            if source.is_some_and(|handle| handle.token.requires_format_upgrade()) =>
                        {
                            ctx.outcome.payload = OutcomePayload::Document(DocumentOutcome::Save {
                                confirmation_required: true,
                            });
                            Err("older project format · choose save as or confirm overwrite".into())
                        }
                        Request::CollectSamples(base) | Request::SaveVersion(base) => project_save::save_version(
                            base, project, source, recovery, save_cancellation, collect,
                        ),
                        Request::SaveNew(ref path) | Request::SaveProjectAs { ref path, .. } => {
                            absolute_document_path(path).and_then(|path| {
                                if source.is_some_and(|handle| is_open_document(handle, &path)) {
                                    return Err("save as chose the open project · use save or choose a new name".into());
                                }
                                if let Request::SaveProjectAs { extension_added, include_bpm, .. } = request {
                                    project_save::save_as(path, extension_added, include_bpm, project, source, recovery, save_cancellation)
                                } else {
                                    save_cancellation.start_writing()?;
                                    save_document_as(path, &project)
                                }
                            })
                        }
                        _ => return ControlFlow::Break(()),
                    };
                    // The project file is already published. Keep the previous
                    // document and its originals bound until the copy is complete,
                    // so another Save As can retry from the same source folder.
                    let result = result.and_then(|(handle, commit)| {
                        if let Err(error) = bounced_tracks::follow_save(
                            &mut ctx.worker.doc.bounced_tracks,
                            ctx.worker.doc.project_generation,
                            ctx.worker.doc.document.as_ref(),
                            &handle,
                            ctx.worker.doc.recovery.as_deref(),
                            save_cancellation,
                        ) {
                            let mut message = format!(
                                "project written to {} without all bounced tracks · {error} · original project stays open · fix the problem and retry save as",
                                hex_storage::text::verbatim(handle.path.display()),
                            );
                            if let Some(warning) = commit.error {
                                message.push_str(" · ");
                                message.push_str(&warning);
                            }
                            return Err(message);
                        }
                        Ok((handle, commit))
                    });
                    match result {
                        Ok((handle, commit)) => {
                            ctx.worker.doc.document = Some(handle);
                            ctx.worker.doc.unsaved = commit.dirty;
                            save_committed = !commit.dirty;
                            ctx.outcome.error = commit.error;
                            ctx.worker.doc.state = view_state_bound(
                                &ctx.worker.doc.session,
                                Arc::clone(&ctx.worker.media.midi_preview),
                                ctx.worker.doc.revision,
                                ctx.worker.doc.project_generation,
                                ctx.worker.doc.unsaved,
                                ctx.worker
                                    .doc
                                    .document
                                    .as_ref()
                                    .map(|handle| handle.path.as_path()),
                                ctx.worker.doc.state.canonical_audio_source.as_ref().map(
                                    |source| {
                                        (
                                            Arc::clone(source),
                                            ctx.worker.doc.state.comparison_audio.clone(),
                                        )
                                    },
                                ),
                            );
                            ctx.outcome.status =
                                Some(if collect && commit.status == save_status::SAVED {
                                    "samples collected · project saved".into()
                                } else {
                                    commit.status
                                });
                        }
                        Err(reason) => ctx.outcome.error = Some(reason),
                    }
                }
                Err(reason) => ctx.outcome.error = Some(reason),
            }
            if let Some(audio) = ctx.worker.io.events.sampler_edit_audio() {
                audio.finish_plugin_state_save(save_context, save_committed);
            }
        }

        request @ (Request::SaveCurrent | Request::SaveCurrentWithFormatUpgrade { .. }) => {
            ctx.outcome.payload = OutcomePayload::Document(DocumentOutcome::Save {
                confirmation_required: false,
            });
            let consent = match &request {
                Request::SaveCurrentWithFormatUpgrade {
                    project_generation: expected,
                    path,
                } => {
                    *expected == ctx.worker.doc.project_generation
                        && ctx
                            .worker
                            .doc
                            .document
                            .as_ref()
                            .is_some_and(|handle| handle.path == *path)
                }
                _ => false,
            };
            let stale_consent =
                matches!(request, Request::SaveCurrentWithFormatUpgrade { .. }) && !consent;
            let save_context = hex_engine::AudioSourceContext {
                project_generation: ctx.worker.doc.project_generation,
                editor_revision: ctx.worker.doc.revision,
            };
            let mut save_committed = false;
            let save_project = if stale_consent {
                Err("project changed · format upgrade cancelled".to_owned())
            } else if ctx.worker.doc.document.is_none() {
                Err("cannot save current project before it has a file path".to_owned())
            } else {
                plugin_state_save::project_for_save_with_capture(
                    &ctx.worker.doc.session,
                    ctx.worker.doc.media_base.as_deref(),
                    save_context,
                    save_cancellation,
                    ctx.worker.io.events.sampler_edit_audio(),
                )
            };
            let image = save_project.and_then(|project| {
                let handle = ctx
                    .worker
                    .doc
                    .document
                    .as_ref()
                    .ok_or("project has no file path")?;
                project_save::Image::for_document(
                    project,
                    &handle.path,
                    Some(handle),
                    ctx.worker.doc.recovery.as_deref(),
                    (consent || handle.token.supports_asset_fingerprints())
                        .then_some(save_cancellation),
                )
            });
            match image {
                Err(reason) => ctx.outcome.error = Some(reason),
                Ok(image) => {
                    if let Some(handle) = ctx.worker.doc.document.as_mut() {
                        if !consent
                            && (handle.token.requires_schema_upgrade_for(&image.project)
                                || handle.saved_quality.needs_confirmation(&image.project))
                        {
                            ctx.outcome.payload = OutcomePayload::Document(DocumentOutcome::Save {
                                confirmation_required: true,
                            });
                            ctx.outcome.error = Some(
                                if handle.saved_quality.needs_confirmation(&image.project) {
                                    "saving makes this file incompatible with older hex readers and enables vector interpolation and antialiasing (higher quality); use save as to preserve it, or explicitly confirm overwrite"
                                } else {
                                    "saving makes this file incompatible with older hex readers; use save as to preserve it, or explicitly confirm overwrite"
                                }
                                .into(),
                            );
                        } else {
                            match hex_storage::prepare_replacement_within(
                                &handle.path,
                                &handle.token,
                                &image.project,
                                ctx.worker.io.events.legacy_reader_limit(),
                            ) {
                                Ok(prepared) if !consent && prepared.requires_confirmation() => {
                                    ctx.outcome.payload =
                                        OutcomePayload::Document(DocumentOutcome::Save {
                                            confirmation_required: true,
                                        });
                                    ctx.outcome.error = Some("saving makes this file incompatible with older hex readers; use save as to preserve it, or explicitly confirm overwrite".into());
                                }
                                Ok(prepared) => {
                                    match save_cancellation
                                        .start_writing()
                                        .and_then(|()| image.collect(save_cancellation))
                                        .and_then(|()| {
                                            prepared.publish().map_err(project_save::display)
                                        }) {
                                        Ok(outcome) => {
                                            let commit = apply_current_save_outcome(
                                                handle,
                                                outcome,
                                                &image.project,
                                            );
                                            ctx.worker.doc.unsaved = commit.dirty;
                                            save_committed = !commit.dirty;
                                            ctx.outcome.status = Some(commit.status);
                                            ctx.outcome.error = commit.error;
                                            ctx.worker.doc.state = view_state_bound(
                                                &ctx.worker.doc.session,
                                                Arc::clone(&ctx.worker.media.midi_preview),
                                                ctx.worker.doc.revision,
                                                ctx.worker.doc.project_generation,
                                                ctx.worker.doc.unsaved,
                                                ctx.worker
                                                    .doc
                                                    .document
                                                    .as_ref()
                                                    .map(|current| current.path.as_path()),
                                                ctx.worker
                                                    .doc
                                                    .state
                                                    .canonical_audio_source
                                                    .as_ref()
                                                    .map(|source| {
                                                        (
                                                            Arc::clone(source),
                                                            ctx.worker
                                                                .doc
                                                                .state
                                                                .comparison_audio
                                                                .clone(),
                                                        )
                                                    }),
                                            );
                                        }
                                        Err(reason) => ctx.outcome.error = Some(reason),
                                    }
                                }
                                Err(reason) => {
                                    ctx.outcome.error =
                                        Some(hex_storage::text::lowercase_outside_verbatim(
                                            &reason.to_string(),
                                        ))
                                }
                            }
                        }
                    } else {
                        ctx.outcome.error =
                            Some("cannot save current project before it has a file path".into());
                    }
                }
            }
            if let Some(audio) = ctx.worker.io.events.sampler_edit_audio() {
                audio.finish_plugin_state_save(save_context, save_committed);
            }
        }

        request @ (Request::Export(_) | Request::ExportRange { .. }) => {
            // Both spellings are export requests, so their parts always exist.
            if let Some((path, frames, controlled)) = request.into_export_range() {
                let job = if ctx
                    .worker
                    .doc
                    .document
                    .as_ref()
                    .is_some_and(|document| is_open_document(document, &path))
                {
                    Err("export destination is the open project; choose another path".to_owned())
                } else if is_recovery_destination(
                    &path,
                    ctx.worker
                        .doc
                        .document
                        .as_ref()
                        .map(|doc| doc.path.as_path()),
                    ctx.worker.doc.recovery.as_deref(),
                    ctx.worker
                        .doc
                        .journal
                        .as_ref()
                        .map(hex_storage::Journal::path),
                ) {
                    Err(
                        "export destination is project recovery data; choose another path"
                            .to_owned(),
                    )
                } else if export_destination_is_original_media(
                    ctx.worker.doc.session.project(),
                    &path,
                    ctx.worker.doc.media_base.as_deref(),
                ) {
                    Err("export destination is original media; choose another path".to_owned())
                } else if let Some(document) = ctx.worker.doc.document.as_ref()
                    && let Err(error) = check_saved_export_destination(
                        document,
                        &path,
                        matches!(controlled.publication, hex_export::Publication::Replace(_)),
                        &controlled.signal,
                    )
                {
                    Err(error)
                } else {
                    match ctx.worker.media.compiled.as_ref() {
                        Some((compiled_revision, prepared))
                            if *compiled_revision == ctx.worker.doc.revision =>
                        {
                            hex_export::controlled_frame_count(
                                prepared.arrangement(),
                                controlled.start,
                                frames,
                                &controlled.signal,
                            )
                            .map_err(|error| error.to_string())
                            .map(|frames| ExportJob {
                                job_id: 0,
                                project_copy: ctx.worker.doc.document.as_ref().and_then(
                                    |document| {
                                        project_exports::ProjectCopy::capture(
                                            document,
                                            &controlled.signal,
                                            controlled.format,
                                        )
                                    },
                                ),
                                streamed: None,
                                foreign: None,
                                sources: None,
                                resources: None,
                                revision: ctx.worker.doc.revision,
                                path: path.clone(),
                                prepared: Arc::clone(prepared),
                                frames,
                                controlled: Some(controlled),
                            })
                        }
                        _ => Err("latest project revision has not compiled".to_owned()),
                    }
                }
                .and_then(|mut job| {
                    if ctx.worker.doc.session.audio_mode() == DocumentAudioMode::VerifiedStreaming
                        || job.prepared.arrangement().contains_streamed_sources()
                    {
                        job.streamed = Some(streamed_export::StreamedExportJob::capture(
                            &ctx.worker.doc.session,
                            &ctx.worker.doc.state.project,
                            ctx.worker.doc.project_generation,
                            ctx.worker.doc.revision,
                            ctx.worker.io.events.streamed_exporter(),
                        )?);
                    }
                    Ok(job)
                });
                match job {
                    Ok(job) => {
                        ctx.outcome.status = Some("export queued".into());
                        ctx.outcome.payload =
                            OutcomePayload::Document(DocumentOutcome::ExportJob(Box::new(job)));
                    }
                    Err(reason) => {
                        ctx.outcome.payload = OutcomePayload::Document(
                            DocumentOutcome::ExportCompletion(ExportEvent {
                                revision: ctx.worker.doc.revision,
                                path,
                                result: Err(reason.into()),
                            }),
                        )
                    }
                }
            }
        }

        _ => {
            ctx.outcome.error = Some("unexpected worker dispatch route".into());
        }
    }
    ControlFlow::Continue(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_reserves_untitled_recovery_and_its_siblings() {
        let slot = Path::new("untitled.hex-journal");
        for path in [
            slot.to_owned(),
            hex_storage::journal_lock_path(slot).unwrap(),
            hex_storage::untitled_owner_path(slot).unwrap(),
        ] {
            assert!(is_recovery_destination(&path, None, Some(slot), None));
        }
        assert!(!is_recovery_destination(
            Path::new("mix.wav"),
            None,
            Some(slot),
            None
        ));
    }
}
