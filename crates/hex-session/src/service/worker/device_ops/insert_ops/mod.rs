//! Device insertion, replacement, drag/drop, clipboard and A/B comparison worker operations.
use super::super::*;
use std::ops::ControlFlow;

mod continue_insert;
mod drop_ops;
mod native_ops;

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) -> ControlFlow<()> {
    match request {
        Request::MoveTrackDevices { .. } => {
            ctx.outcome.error = Some("device move was not resolved".into());
        }

        Request::ReorderDevices { .. } | Request::ReorderDevicesInSection { .. } => {
            ctx.outcome.error = Some("device reorder was not resolved".into());
        }

        Request::AppendSourceUtility { .. }
        | Request::MoveSourceUtility { .. }
        | Request::RemoveSourceUtility { .. }
        | Request::BindUnassignedNativeSource { .. }
        | Request::RebindNativeSource { .. }
        | Request::ChooseNativeSourceReceiver { .. }
        | Request::RenameRetainedSource { .. }
        | Request::DeleteRetainedSource { .. }
        | Request::CreateRetainedNativeSource { .. } => {
            ctx.outcome.error = Some("source assignment was not resolved".into());
        }

        Request::InsertBrowserInstrumentTrack { .. } => {
            ctx.outcome.error =
                Some("instrument insertion request was not prepared; select it again".into());
        }

        Request::ContinueDeviceInsert => {
            return continue_insert::handle(ctx);
        }

        Request::InsertEffectBusDevice { .. } | Request::InsertNestedCatalogDevice { .. } => {
            ctx.outcome.error =
                Some("effect insertion request was not prepared; select it again".into());
        }

        Request::LoadTrackCatalogDevice { .. } => {
            ctx.outcome.error =
                Some("device picker request was not prepared; select it again".into());
        }

        Request::DropBrowserDeviceOnArrangement { .. } | Request::DropNativeDevice { .. } => {
            drop_ops::handle(ctx, request);
        }

        Request::DeviceClipboard {
            action: DeviceClipboardAction::Copy { owner, selected },
            ..
        } => {
            let cancellation = RequestCancellation::new(
                Arc::clone(&ctx.worker.doc.session.shutdown),
                Arc::clone(&ctx.worker.doc.document_intent),
                ctx.meta.request_document_intent,
            );
            match plugin_state_save::capture_devices_for_clipboard(
                ctx.worker.doc.session.project(),
                owner,
                &selected,
                hex_engine::AudioSourceContext {
                    project_generation: ctx.worker.doc.project_generation,
                    editor_revision: ctx.worker.doc.revision,
                },
                &cancellation,
                ctx.worker.io.events.sampler_edit_audio(),
                "device copy cancelled",
            ) {
                Ok(captured) => {
                    ctx.worker.doc.device_clipboard = Some(Arc::new(captured));
                    ctx.outcome.status = Some("devices copied".into());
                }
                Err(reason) => ctx.outcome.error = Some(reason),
            }
        }

        Request::DeviceClipboard { .. } => {
            ctx.outcome.error = Some("device clipboard request was not resolved".into())
        }

        Request::AddNativeDevice { .. }
        | Request::ReplaceNativeDevice { .. }
        | Request::CompareDevice { .. } => {
            native_ops::handle(ctx, request);
        }

        _ => {
            ctx.outcome.error = Some("unexpected worker dispatch route".into());
        }
    }
    ControlFlow::Continue(())
}
