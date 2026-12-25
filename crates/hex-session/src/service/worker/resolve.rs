//! Source-bound UI edit resolution prior to gesture barriers and domain dispatch.
use super::*;

mod automation;
mod clips;
mod devices_and_tracks;

impl WorkerLoop {
    pub(super) fn resolve_source_bound_edit(
        &mut self,
        request: Request,
        exec: &mut RequestExecution,
    ) -> (Request, Option<String>) {
        exec.meta.device_automation_take_complete = None;
        exec.meta.adopted_device_draft = None;
        exec.meta.failed_plugin_adoption = None;
        exec.outcome.canonical.failed_plugin_publication_confirmed = false;

        let resolved_edit = self
            .resolve_automation_edit(&request, exec)
            .or_else(|| self.resolve_device_and_track_edit(&request, exec))
            .or_else(|| self.resolve_clip_edit(&request, exec));

        let request = match resolved_edit {
            Some(Ok(command)) => Request::Edit(command),
            Some(Err(reason)) => return (request, Some(reason)),
            None => request,
        };
        let Request::Edit(command) = &request else {
            return (request, None);
        };
        let project = self.core.doc.session.project();
        match project.resolve_clip_edit_length(command) {
            Ok(None) => (request, None),
            Ok(Some(command)) => (Request::Edit(command), None),
            // Keep the text a refused commit has. The editor recognizes it,
            // for example to consolidate when a time range cannot be grouped.
            Err(error) => (request, Some(SessionError::from(error).to_string())),
        }
    }
}
