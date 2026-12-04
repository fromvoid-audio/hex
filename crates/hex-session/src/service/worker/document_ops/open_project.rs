//! Project creation and saved/recovered document opening worker handlers.

use super::*;
use std::ops::ControlFlow;

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) -> ControlFlow<()> {
    match request {
        Request::NewWithAudioMode { mode, reservation } => {
            ctx.outcome.open_complete = true;
            let candidate = Session::new_with_audio_mode_in_overview_domain(
                ctx.worker
                    .events
                    .default_project_sample_rate()
                    .unwrap_or_else(|| ctx.worker.session.project().sample_rate()),
                ctx.worker.history_capacity,
                ctx.worker.session.max_resident_frames(),
                mode,
                reservation.or_else(|| {
                    (mode == DocumentAudioMode::Resident)
                        .then(|| ctx.worker.events.ordinary_source_reservation())
                        .flatten()
                }),
                ctx.worker.session.overview_budget.clone(),
            )
            .and_then(|candidate| match ctx.worker.session.native_reservation {
                Some(limits) => candidate.with_native_reservation(limits),
                None => Ok(candidate),
            })
            .and_then(|candidate| {
                project_rate::new_following_interface(candidate, ctx.worker.history_capacity)
            })
            .map(|candidate| candidate.with_shutdown(Arc::clone(&ctx.worker.session.shutdown)))
            .map_err(|reason| reason.to_string());
            let current = ctx.worker.compiled.as_ref().map(|(_, p)| {
                hex_engine::native_device_resources::ControlSamplerSelection {
                    sources: ctx.worker.current_sources.as_ref(),
                    prepared: Some(p.as_ref()),
                }
            });
            let admission = ctx.worker.export_lane.admission_with_resident_owners(
                current,
                ctx.worker.resident_seek.as_ref(),
                ctx.worker.resident_preview.as_ref(),
            );
            match candidate.and_then(|candidate| {
                let prepared = resident_audio::prepare_document_replacement(
                    &candidate,
                    &ctx.worker.session,
                    hex_engine::AudioSourceContext {
                        project_generation: ctx.worker.project_generation,
                        editor_revision: ctx.worker.revision,
                    },
                    &mut ctx.worker.events,
                    ctx.worker.resident_snapshot.as_ref(),
                    admission,
                )?;
                Ok((candidate, prepared))
            }) {
                Ok((candidate, prepared)) => {
                    // All fallible construction/admission is complete. These fixed moves
                    // immediately adopt the exact pending candidate and trigger teardown.
                    ctx.worker.session = candidate;
                    resident_audio::adopt_document_snapshot(
                        &mut ctx.worker.resident_snapshot,
                        prepared.resident,
                    );
                    ctx.worker.journal = None;
                    ctx.worker.media_base = None;
                    ctx.worker.document = None;
                    ctx.worker.unsaved = false;
                    ctx.outcome.project_replaced = true;
                    ctx.outcome.replacement_revision = Some(prepared.prepared);
                    ctx.outcome.replacement_sources = Some(prepared.sources);
                    ctx.outcome.status = Some("new project".into());
                }
                Err(reason) => ctx.outcome.error = Some(reason),
            }
        }

        request @ (Request::Open(_)
        | Request::OpenWith { .. }
        | Request::OpenWithAudioMode { .. }) => {
            ctx.outcome.open_complete = true;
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
            let current = ctx.worker.compiled.as_ref().map(|(_, p)| {
                hex_engine::native_device_resources::ControlSamplerSelection {
                    sources: ctx.worker.current_sources.as_ref(),
                    prepared: Some(p.as_ref()),
                }
            });
            let admission = ctx.worker.export_lane.admission_with_resident_owners(
                current,
                ctx.worker.resident_seek.as_ref(),
                ctx.worker.resident_preview.as_ref(),
            );
            let open_spec = resident_audio::OpenDocumentSpec {
                history_capacity: ctx.worker.history_capacity,
                source: &source,
                relinks: &relinks,
                mode,
                reservation,
            };
            let candidate = resident_audio::open_document(
                &ctx.worker.session,
                open_spec,
                resident_audio::ResidentWorkerContext {
                    events: &mut ctx.worker.events,
                    admission,
                },
                ctx.worker.resident_snapshot.as_ref(),
            );
            let prepared_open = candidate.and_then(|(candidate, base, document, dirty)| {
                let context = hex_engine::AudioSourceContext {
                    project_generation: ctx.worker.project_generation,
                    editor_revision: ctx.worker.revision,
                };
                match resident_audio::prepare_document_replacement(
                    &candidate,
                    &ctx.worker.session,
                    context,
                    &mut ctx.worker.events,
                    ctx.worker.resident_snapshot.as_ref(),
                    admission,
                ) {
                    Ok(snapshot) => Ok((candidate, base, document, dirty, snapshot)),
                    Err(reason)
                        if resident_audio::can_retry_replacement_file_backed(
                            &candidate, &reason,
                        ) =>
                    {
                        drop(candidate);
                        let (candidate, base, document, dirty) =
                            resident_audio::open_document_with_file_backing(
                                &ctx.worker.session,
                                open_spec,
                                resident_audio::ResidentWorkerContext {
                                    events: &mut ctx.worker.events,
                                    admission,
                                },
                                ctx.worker.resident_snapshot.as_ref(),
                                true,
                            )?;
                        let snapshot = resident_audio::prepare_document_replacement(
                            &candidate,
                            &ctx.worker.session,
                            context,
                            &mut ctx.worker.events,
                            ctx.worker.resident_snapshot.as_ref(),
                            admission,
                        )?;
                        Ok((candidate, base, document, dirty, snapshot))
                    }
                    Err(reason) => Err(reason),
                }
            });
            match prepared_open {
                Ok((candidate, candidate_base, candidate_document, dirty, snapshot)) => {
                    ctx.worker.journal = None;
                    ctx.worker.session = candidate;
                    resident_audio::adopt_document_snapshot(
                        &mut ctx.worker.resident_snapshot,
                        snapshot.resident,
                    );
                    ctx.worker.media_base = Some(candidate_base);
                    ctx.worker.document = candidate_document;
                    ctx.worker.unsaved = dirty;
                    ctx.outcome.project_replaced = true;
                    ctx.outcome.replacement_revision = Some(snapshot.prepared);
                    ctx.outcome.replacement_sources = Some(snapshot.sources);
                    ctx.outcome.status = Some(
                        if dirty {
                            "project recovered or relinked · save to keep changes"
                        } else {
                            "project opened"
                        }
                        .into(),
                    );
                }
                Err(reason) => ctx.outcome.error = Some(reason),
            }
        }

        _ => {
            ctx.outcome.error = Some("unexpected worker dispatch route".into());
        }
    }
    ControlFlow::Continue(())
}
