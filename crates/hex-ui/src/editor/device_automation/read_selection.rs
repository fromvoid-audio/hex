//! Read selection is queried from canonical/accepted preview state. The only
//! local selection overlay is an exact, source-stamped pending edit receipt.
use super::*;
use hex_lattice_contract::ParameterId;
use hex_project::AutomationReadSelection;
use hex_session::service::DeviceAutomationControlEdit;

#[derive(Default)]
pub(super) struct ReadSummary(std::cell::RefCell<Option<(std::sync::Weak<Project>, bool)>>);
impl ReadSummary {
    fn has_overrides(&self, project: &std::sync::Arc<Project>) -> bool {
        if let Some((source, value)) = &*self.0.borrow()
            && source.as_ptr() == std::sync::Arc::as_ptr(project)
        {
            return *value;
        }
        let value = project.has_overridden_device_automation();
        *self.0.borrow_mut() = Some((std::sync::Arc::downgrade(project), value));
        value
    }
}

pub(super) struct PendingRead {
    pub(super) generation: u64,
    pub(super) revision: u64,
    pub(super) edit: DeviceAutomationControlEdit,
    pub(super) receipt: Receipt,
}

impl EditorView {
    pub(in crate::editor) fn automation_read_project(&self) -> Option<&std::sync::Arc<Project>> {
        let state = self.state.as_ref()?;
        if let Some(active) = self.device_panel.gesture.snapshot()
            && let Some(preview) = self
                .device_panel
                .resident_preview
                .as_ref()
                .filter(|preview| {
                    preview.identity.key == active.key
                        && preview.identity.sequence <= active.sequence
                        && preview.identity.project_generation == self.project_generation
                        && preview.identity.canonical_revision == state.revision
                })
        {
            return Some(&preview.state.project);
        }
        Some(&state.project)
    }

    fn current_read_pending(&self) -> Option<&PendingRead> {
        let pending = self.tracks.automation_view.devices.read_pending.as_ref()?;
        (pending.generation == self.project_generation
            && self
                .state
                .as_ref()
                .is_some_and(|state| state.revision == pending.revision))
        .then_some(pending)
    }

    pub(in crate::editor) fn pending_device_automation_read_selection(
        &self,
        device: DeviceId,
        target: hex_lattice_contract::DeviceAutomationTarget,
        vst3_class: Option<[u8; 16]>,
        canonical: AutomationReadSelection,
    ) -> AutomationReadSelection {
        let Some(pending) = self.current_read_pending() else {
            return canonical;
        };
        match pending.edit {
            DeviceAutomationControlEdit::ReadSelection {
                device: pending_device,
                target: pending_target,
                vst3_class: pending_class,
                selection,
            } if pending_device == device
                && pending_target == target
                && pending_class == vst3_class =>
            {
                selection
            }
            DeviceAutomationControlEdit::Reenable => AutomationReadSelection::Authored,
            _ => canonical,
        }
    }

    pub(in crate::editor) fn device_automation_read_selection(
        &self,
        target: Target,
    ) -> Option<AutomationReadSelection> {
        let project = self.automation_read_project()?;
        target.current(project, self.project_generation)?;
        // A track inside a group cannot switch the group's lane off.
        if target.inside.is_some() {
            return None;
        }
        let lane = project
            .device(target.device)?
            .automation_target(target.kind)?;
        Some(self.pending_device_automation_read_selection(
            target.device,
            target.kind,
            target.vst3_class,
            lane.read_selection,
        ))
    }

    pub(in crate::editor) fn has_overridden_device_automation(&self) -> bool {
        let Some(project) = self.automation_read_project() else {
            return false;
        };
        if let Some(pending) = self.current_read_pending() {
            match pending.edit {
                DeviceAutomationControlEdit::Reenable => return false,
                DeviceAutomationControlEdit::ReadSelection {
                    selection: AutomationReadSelection::Base,
                    ..
                } => return true,
                DeviceAutomationControlEdit::ReadSelection {
                    device,
                    target,
                    vst3_class,
                    selection: AutomationReadSelection::Authored,
                } => {
                    return project.automation_devices().any(|entry| {
                        entry.automation().iter().any(|lane| {
                            let cleared = entry.id() == device
                                && lane.target == target
                                && lane.vst3_class == vst3_class;
                            !lane.is_reading() && !cleared
                        })
                    });
                }
                DeviceAutomationControlEdit::ManualParameter { .. } => {}
            }
        }
        self.tracks
            .automation_view
            .devices
            .read_summary
            .has_overrides(project)
    }
    pub(in crate::editor) fn manual_device_parameter_request(
        &self,
        device: DeviceId,
        parameter: ParameterId,
        value: ParameterValue,
    ) -> Result<Request, &'static str> {
        let state = self.state.as_ref().ok_or("project is unavailable")?;
        Ok(Request::DeviceAutomationControl {
            project_generation: self.project_generation,
            revision: state.revision,
            edit: DeviceAutomationControlEdit::ManualParameter {
                device,
                parameter,
                value,
            },
        })
    }
    pub(in crate::editor) fn reenable_device_automation(
        &mut self,
        target: Option<Target>,
        cx: &mut Context<Self>,
    ) {
        self.select_device_automation_read(target, AutomationReadSelection::Authored, cx);
    }

    pub(super) fn device_automation_read_action(
        &self,
        target: Target,
    ) -> Option<(&'static str, Action)> {
        match self.device_automation_read_selection(target)? {
            AutomationReadSelection::Base => {
                Some(("re-enable automation", Action::Reenable(target)))
            }
            AutomationReadSelection::Authored if target.vst3_class.is_some() => {
                Some(("override automation", Action::Override(target)))
            }
            AutomationReadSelection::Authored => None,
        }
    }

    pub(super) fn select_device_automation_read(
        &mut self,
        target: Option<Target>,
        selection: AutomationReadSelection,
        cx: &mut Context<Self>,
    ) {
        if self.edit_pending()
            || self.tracks.automation_view.devices.pending.is_some()
            || self.tracks.automation_view.devices.read_pending.is_some()
            || !super::super::device_panel::finalize_controls(self, cx)
        {
            return;
        }
        let edit = if let Some(target) = target {
            if self
                .device_automation_read_selection(target)
                .is_none_or(|current| current == selection)
            {
                return;
            }
            DeviceAutomationControlEdit::ReadSelection {
                device: target.device,
                target: target.kind,
                vst3_class: target.vst3_class,
                selection,
            }
        } else {
            if selection != AutomationReadSelection::Authored
                || !self.has_overridden_device_automation()
            {
                return;
            }
            DeviceAutomationControlEdit::Reenable
        };
        let Some(state) = &self.state else {
            return;
        };
        let generation = self.project_generation;
        let revision = state.revision;
        let request = Request::DeviceAutomationControl {
            project_generation: generation,
            revision,
            edit: edit.clone(),
        };
        self.tracks.automation_view.devices.read_pending = Some(PendingRead {
            generation,
            revision,
            edit,
            receipt: Receipt::new(generation),
        });
        if !self.enqueue(request) {
            self.tracks.automation_view.devices.read_pending = None;
        }
        cx.notify();
    }
}
