//! Project creation and saved/recovered document opening worker handlers.

use super::*;
use std::ops::ControlFlow;

type PreparedOpen = (
    Session,
    PathBuf,
    Option<DocumentHandle>,
    bool,
    resident_audio::PreparedDocumentReplacement,
);

#[allow(clippy::too_many_arguments)]
fn prepare_opened_source(
    ctx: &mut WorkerDispatch<'_>,
    source: &ProjectSource,
    relinks: &BTreeMap<hex_project::AssetId, PathBuf>,
    mode: DocumentAudioMode,
    reservation: Option<SourcePlanReservation>,
    open_guard: &open_progress::ProjectOpenGuard,
    deferred_cache: &mut Vec<cache_warmer::DeferredCacheTask>,
) -> Result<PreparedOpen, String> {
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
    let candidate = resident_audio::open_document(
        &ctx.worker.doc.session,
        resident_audio::OpenDocumentSpec {
            history_capacity: ctx.worker.doc.history_capacity,
            source,
            relinks,
            mode,
            reservation,
            progress: Some(open_guard),
            deferred_cache: Some(deferred_cache),
        },
        resident_audio::ResidentWorkerContext {
            events: ctx.worker.io.events,
            admission,
        },
        ctx.worker.media.resident_snapshot.as_ref(),
    );
    candidate.and_then(|(candidate, base, document, dirty)| {
        if open_guard.is_cancelled(&ctx.worker.doc.session.shutdown) {
            return Err(PROJECT_OPEN_CANCELLED.into());
        }
        open_guard.set_stage(ProjectOpenStage::PreparingAudio);
        let context = hex_engine::AudioSourceContext {
            project_generation: ctx.worker.doc.project_generation,
            editor_revision: ctx.worker.doc.revision,
        };
        match resident_audio::prepare_document_replacement_with_cancel(
            &candidate,
            &ctx.worker.doc.session,
            context,
            ctx.worker.io.events,
            ctx.worker.media.resident_snapshot.as_ref(),
            admission,
            Some(open_guard.cancel_flag()),
        ) {
            Ok(snapshot) => Ok((candidate, base, document, dirty, snapshot)),
            Err(reason)
                if !open_guard.is_cancelled(&ctx.worker.doc.session.shutdown)
                    && resident_audio::can_retry_replacement_file_backed(&candidate, &reason) =>
            {
                drop(candidate);
                deferred_cache.clear();
                let (candidate, base, document, dirty) =
                    resident_audio::open_document_with_file_backing(
                        &ctx.worker.doc.session,
                        resident_audio::OpenDocumentSpec {
                            history_capacity: ctx.worker.doc.history_capacity,
                            source,
                            relinks,
                            mode,
                            reservation,
                            progress: Some(open_guard),
                            deferred_cache: Some(deferred_cache),
                        },
                        resident_audio::ResidentWorkerContext {
                            events: ctx.worker.io.events,
                            admission,
                        },
                        ctx.worker.media.resident_snapshot.as_ref(),
                        true,
                    )?;
                if open_guard.is_cancelled(&ctx.worker.doc.session.shutdown) {
                    return Err(PROJECT_OPEN_CANCELLED.into());
                }
                open_guard.set_stage(ProjectOpenStage::PreparingAudio);
                let snapshot = resident_audio::prepare_document_replacement_with_cancel(
                    &candidate,
                    &ctx.worker.doc.session,
                    context,
                    ctx.worker.io.events,
                    ctx.worker.media.resident_snapshot.as_ref(),
                    admission,
                    Some(open_guard.cancel_flag()),
                )?;
                Ok((candidate, base, document, dirty, snapshot))
            }
            Err(reason) => Err(reason),
        }
    })
}

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) -> ControlFlow<()> {
    match request {
        Request::NewWithAudioMode { mode, reservation } => {
            ctx.worker.io.cache_warmer.cancel_active();
            ctx.outcome.payload = OutcomePayload::Document(DocumentOutcome::OpenComplete);
            let open_guard = match ctx
                .worker
                .io
                .open_progress
                .begin(ctx.meta.open_token, &ctx.worker.doc.session.shutdown)
            {
                Ok(guard) => guard,
                Err(reason) => {
                    ctx.outcome.error = Some(reason.into());
                    return ControlFlow::Continue(());
                }
            };
            // When a saved default template exists, open it as a clean untitled
            // document. If the template is unreadable or unsupported, preserve
            // the file untouched and fall back to a blank project with a clear
            // diagnostic error (unless the user explicitly cancelled the open).
            let mut template_warning: Option<String> = None;
            if let Some(template_path) = ctx
                .worker
                .doc
                .default_template
                .as_ref()
                .filter(|path| default_template::exists(path))
                .cloned()
            {
                let source = ProjectSource::Template(template_path);
                let relinks = BTreeMap::new();
                let mut deferred_cache = Vec::new();
                let template_reservation = reservation.or_else(|| {
                    (mode == DocumentAudioMode::Resident)
                        .then(|| ctx.worker.io.events.ordinary_source_reservation())
                        .flatten()
                });
                match prepare_opened_source(
                    ctx,
                    &source,
                    &relinks,
                    mode,
                    template_reservation,
                    &open_guard,
                    &mut deferred_cache,
                ) {
                    Ok((candidate, candidate_base, _document, _dirty, prepared)) => {
                        ctx.worker.doc.session = candidate;
                        resident_audio::adopt_document_snapshot(
                            &mut ctx.worker.media.resident_snapshot,
                            prepared.resident,
                        );
                        ctx.worker.doc.journal = None;
                        ctx.worker.doc.media_base = Some(candidate_base);
                        ctx.worker.doc.document = None;
                        ctx.worker.doc.unsaved = false;
                        ctx.outcome.canonical.project_replaced = true;
                        ctx.outcome.canonical.replacement_revision = Some(prepared.prepared);
                        ctx.outcome.canonical.replacement_sources = Some(prepared.sources);
                        ctx.outcome.status = Some("new project from default template".into());
                        ctx.worker.io.cache_warmer.replace_batch(deferred_cache);
                        return ControlFlow::Continue(());
                    }
                    Err(_) if open_guard.is_cancelled(&ctx.worker.doc.session.shutdown) => {
                        ctx.outcome.error = Some(PROJECT_OPEN_CANCELLED.into());
                        return ControlFlow::Continue(());
                    }
                    Err(reason) => {
                        template_warning = Some(format!(
                            "could not load default template ({reason}) · opened blank project"
                        ));
                    }
                }
            }

            open_guard.set_stage(ProjectOpenStage::PreparingAudio);
            let candidate = Session::new_with_audio_mode_in_overview_domain(
                ctx.worker
                    .io
                    .events
                    .default_project_sample_rate()
                    .unwrap_or_else(|| ctx.worker.doc.session.project().sample_rate()),
                ctx.worker.doc.history_capacity,
                ctx.worker.doc.session.max_resident_frames(),
                mode,
                reservation.or_else(|| {
                    (mode == DocumentAudioMode::Resident)
                        .then(|| ctx.worker.io.events.ordinary_source_reservation())
                        .flatten()
                }),
                ctx.worker.doc.session.overview_budget.clone(),
            )
            .and_then(
                |candidate| match ctx.worker.doc.session.native_reservation {
                    Some(limits) => candidate.with_native_reservation(limits),
                    None => Ok(candidate),
                },
            )
            .and_then(|candidate| {
                project_rate::new_following_interface(candidate, ctx.worker.doc.history_capacity)
            })
            .map(|candidate| {
                candidate
                    .with_shutdown(Arc::clone(&ctx.worker.doc.session.shutdown))
                    .with_wake_signal(Arc::clone(&ctx.worker.doc.session.wake_signal))
            })
            .map_err(|reason| reason.to_string());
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
            match candidate.and_then(|candidate| {
                let prepared = resident_audio::prepare_document_replacement_with_cancel(
                    &candidate,
                    &ctx.worker.doc.session,
                    hex_engine::AudioSourceContext {
                        project_generation: ctx.worker.doc.project_generation,
                        editor_revision: ctx.worker.doc.revision,
                    },
                    ctx.worker.io.events,
                    ctx.worker.media.resident_snapshot.as_ref(),
                    admission,
                    Some(open_guard.cancel_flag()),
                )?;
                Ok((candidate, prepared))
            }) {
                Ok((candidate, prepared)) => {
                    // All fallible construction/admission is complete. These fixed moves
                    // immediately adopt the exact pending candidate and trigger teardown.
                    ctx.worker.doc.session = candidate;
                    resident_audio::adopt_document_snapshot(
                        &mut ctx.worker.media.resident_snapshot,
                        prepared.resident,
                    );
                    ctx.worker.doc.journal = None;
                    ctx.worker.doc.media_base = None;
                    ctx.worker.doc.document = None;
                    ctx.worker.doc.unsaved = false;
                    ctx.outcome.canonical.project_replaced = true;
                    ctx.outcome.canonical.replacement_revision = Some(prepared.prepared);
                    ctx.outcome.canonical.replacement_sources = Some(prepared.sources);
                    ctx.outcome.status = Some("new project".into());
                    ctx.outcome.error = template_warning;
                }
                Err(reason) => {
                    ctx.outcome.error = Some(
                        if open_guard.is_cancelled(&ctx.worker.doc.session.shutdown) {
                            PROJECT_OPEN_CANCELLED.into()
                        } else {
                            reason
                        },
                    );
                }
            }
        }

        request @ (Request::Open(_)
        | Request::OpenWith { .. }
        | Request::OpenWithAudioMode { .. }) => {
            ctx.worker.io.cache_warmer.cancel_active();
            ctx.outcome.payload = OutcomePayload::Document(DocumentOutcome::OpenComplete);
            let open_guard = match ctx
                .worker
                .io
                .open_progress
                .begin(ctx.meta.open_token, &ctx.worker.doc.session.shutdown)
            {
                Ok(guard) => guard,
                Err(reason) => {
                    ctx.outcome.error = Some(reason.into());
                    return ControlFlow::Continue(());
                }
            };
            let (source, relinks, mode, reservation) = match request {
                Request::Open(path) => (
                    ProjectSource::Saved(path),
                    BTreeMap::new(),
                    DocumentAudioMode::Resident,
                    None,
                ),
                Request::OpenWith { source, relinks } => {
                    (source, relinks, DocumentAudioMode::Resident, None)
                }
                Request::OpenWithAudioMode {
                    source,
                    relinks,
                    mode,
                    reservation,
                } => (source, relinks, mode, reservation),
                _ => {
                    return ControlFlow::Break(());
                }
            };
            let mut deferred_cache = Vec::new();
            let prepared_open = prepare_opened_source(
                ctx,
                &source,
                &relinks,
                mode,
                reservation,
                &open_guard,
                &mut deferred_cache,
            );
            match prepared_open {
                Ok((candidate, candidate_base, candidate_document, dirty, snapshot)) => {
                    ctx.worker.doc.journal = None;
                    ctx.worker.doc.session = candidate;
                    resident_audio::adopt_document_snapshot(
                        &mut ctx.worker.media.resident_snapshot,
                        snapshot.resident,
                    );
                    ctx.worker.doc.media_base = Some(candidate_base);
                    ctx.worker.doc.document = candidate_document;
                    ctx.worker.doc.unsaved = dirty;
                    ctx.outcome.canonical.project_replaced = true;
                    ctx.outcome.canonical.replacement_revision = Some(snapshot.prepared);
                    ctx.outcome.canonical.replacement_sources = Some(snapshot.sources);
                    ctx.outcome.status = Some(
                        if dirty {
                            "project recovered or relinked · save to keep changes"
                        } else {
                            "project opened"
                        }
                        .into(),
                    );
                    ctx.worker.io.cache_warmer.replace_batch(deferred_cache);
                }
                Err(reason) => {
                    ctx.outcome.error = Some(
                        if open_guard.is_cancelled(&ctx.worker.doc.session.shutdown) {
                            PROJECT_OPEN_CANCELLED.into()
                        } else {
                            reason
                        },
                    );
                }
            }
        }

        _ => {
            ctx.outcome.error = Some("unexpected worker dispatch route".into());
        }
    }
    ControlFlow::Continue(())
}
