//! Document open/save/new, recovery, sample-rate, undo/redo, export and tuning-library worker operations.

use super::*;
use std::ops::ControlFlow;

mod committed_copy;
pub(in crate::service) mod default_template;
mod lifecycle;
mod open_project;
mod save;
mod tuning_library;

#[cfg(test)]
pub(crate) use save::apply_current_save_outcome;
pub(crate) use save::{
    DocumentHandle, SaveCurrentCommit, bind_new_save, is_open_document, save_document_as,
};
pub(crate) use tuning_library::tuning_library_directory;
#[cfg(test)]
pub(crate) use tuning_library::{
    TuningLibraryContext, run_tuning_library_operation_in, run_tuning_library_operation_in_using,
};

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) -> ControlFlow<()> {
    match request {
        Request::ContinueRecovery
        | Request::ChangeProjectSampleRate { .. }
        | Request::Undo
        | Request::Redo
        | Request::TakeBackSplit { .. }
        | Request::RecoverTruncatedImport(_)
        | Request::RestartRecovery(_)
        | Request::RelinkMedia(_) => {
            lifecycle::handle(ctx, request);
            ControlFlow::Continue(())
        }
        Request::TuningLibrary { .. } => {
            tuning_library::handle(ctx, request);
            ControlFlow::Continue(())
        }
        Request::NewWithAudioMode { .. }
        | Request::Open(_)
        | Request::OpenWith { .. }
        | Request::OpenWithAudioMode { .. } => open_project::handle(ctx, request),
        Request::SaveCommittedParameterCopy { .. }
        | Request::SaveNew(_)
        | Request::CollectSamples(_)
        | Request::SaveVersion(_)
        | Request::SaveProjectAs { .. }
        | Request::SaveCurrent
        | Request::SaveCurrentWithFormatUpgrade { .. }
        | Request::Export(_)
        | Request::ExportRange { .. } => save::handle(ctx, request),
        Request::SetMetronomeSettings {
            project_generation,
            settings,
        } => {
            if project_generation != ctx.worker.doc.project_generation {
                ctx.outcome.error = Some("project changed · metronome not saved".into());
            } else {
                match ctx
                    .worker
                    .doc
                    .session
                    .editor
                    .set_metronome_settings(settings)
                {
                    Ok(true) => {
                        ctx.worker.doc.unsaved = true;
                        ctx.outcome.canonical.preference_changed = true;
                    }
                    Ok(false) => {}
                    Err(error) => ctx.outcome.error = Some(error.to_string()),
                }
            }
            ControlFlow::Continue(())
        }
        Request::SetSceneMetronome {
            project_generation,
            scene,
        } => {
            if project_generation != ctx.worker.doc.project_generation {
                ctx.outcome.error = Some("project changed · metronome not saved".into());
            } else if ctx.worker.doc.session.editor.set_scene_metronome(scene) {
                ctx.worker.doc.unsaved = true;
                ctx.outcome.canonical.preference_changed = true;
            }
            ControlFlow::Continue(())
        }
        Request::SetAutomationWriteStyle {
            project_generation,
            style,
        } => {
            if project_generation != ctx.worker.doc.project_generation {
                ctx.outcome.error = Some("project changed · automation mode not saved".into());
            } else if ctx
                .worker
                .doc
                .session
                .editor
                .set_automation_write_style(style)
            {
                ctx.worker.doc.unsaved = true;
                ctx.outcome.canonical.preference_changed = true;
            }
            ControlFlow::Continue(())
        }
        Request::SaveDefaultTemplate | Request::ResetDefaultTemplate => {
            default_template::handle(ctx, request)
        }
        _ => {
            ctx.outcome.error = Some("unexpected worker dispatch route".into());
            ControlFlow::Continue(())
        }
    }
}
