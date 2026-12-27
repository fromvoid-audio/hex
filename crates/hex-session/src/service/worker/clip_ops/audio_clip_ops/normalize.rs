//! Render on the control worker and use the same publication gate as imports.
use super::*;

pub(super) fn normalize(
    ctx: &mut WorkerDispatch<'_>,
    generation: u64,
    revision: u64,
    targets: &[hex_project::NormalizeTarget],
) -> Result<(), String> {
    let worker = &mut ctx.worker;
    let doc = &mut worker.doc;
    if generation != doc.project_generation || revision != doc.revision {
        return Err("normalize cancelled · project changed".into());
    }
    if worker.devices.pending_sampler_parameter.is_some()
        || worker.devices.device_gesture.snapshot().is_some()
        || worker.devices.tuning_gesture.snapshot().is_some()
    {
        return Err("finish the active gesture before normalizing".into());
    }
    let directory = project_save::bounce_directory(doc.document.as_ref(), doc.recovery.as_deref())?;
    let cancellation = RequestCancellation::new(
        Arc::clone(&doc.session.shutdown),
        Arc::clone(&doc.document_intent),
        ctx.meta.request_document_intent,
    );
    let cancelled = || cancellation.is_cancelled();
    let mut admit = || {
        if cancelled() {
            Err(SessionError::Invalid(
                "normalize cancelled · project changed",
            ))
        } else {
            Ok(())
        }
    };
    let (created, prepared) = if let Some(sink) = worker.io.events.resident_audio() {
        let context = hex_engine::AudioSourceContext {
            project_generation: generation,
            editor_revision: revision.saturating_add(1),
        };
        let admission = worker.io.export_lane.admission_with_resident_owners(
            worker.media.compiled.as_ref().map(|(_, prepared)| {
                hex_engine::native_device_resources::ControlSamplerSelection {
                    sources: worker.media.current_sources.as_ref(),
                    prepared: Some(prepared),
                }
            }),
            worker.media.resident_seek.as_ref(),
            worker.media.resident_preview.as_ref(),
        );
        let current = worker.media.resident_snapshot.as_ref();
        let budget = resident_audio::import_frame_allowance(&doc.session, sink, admission, current)
            .map_err(project_save::display)?;
        let (created, snapshot) = doc.session.normalize_audio_with(
            targets,
            &directory,
            current.map(|s| s.prepared.as_ref()),
            Some(budget),
            &cancelled,
            |input| {
                resident_audio::prepare_bounce_import(
                    input, context, sink, admission, current, None, &mut admit,
                )
            },
        )?;
        let prepared = Arc::clone(&snapshot.prepared);
        worker.media.resident_snapshot = Some(snapshot);
        (created, prepared)
    } else {
        doc.session.normalize_audio_with(
            targets,
            &directory,
            worker.media.compiled.as_ref().map(|(_, p)| p.as_ref()),
            None,
            &cancelled,
            |input| crate::import_batch::prepare_asset_free(input, &mut admit),
        )?
    };
    doc.unsaved = true;
    ctx.outcome.canonical.replacement_revision = Some(prepared);
    ctx.outcome.canonical.created = Some(created);
    ctx.outcome.status = Some("normalized audio".into());
    Ok(())
}
