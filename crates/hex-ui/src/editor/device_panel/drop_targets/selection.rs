//! Device chain selection listeners and multi-device drag duplicate/reorder helpers.
use super::*;

pub(in crate::editor) fn chain_ids(
    project: &hex_project::Project,
    owner: DevicePanelOwner,
) -> Vec<DeviceId> {
    match owner {
        DevicePanelOwner::Track(id) => project
            .track(id)
            .map(|track| {
                project
                    .own_device_chain(track)
                    .map(|node| match node {
                        hex_project::TrackDeviceRef::MidiProcessor(item)
                        | hex_project::TrackDeviceRef::Instrument(item)
                        | hex_project::TrackDeviceRef::Effect(item) => item.id(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        DevicePanelOwner::Main => project
            .main_devices()
            .iter()
            .map(hex_project::Device::id)
            .collect(),
        DevicePanelOwner::Return(id) => project
            .return_tracks()
            .iter()
            .find(|track| track.id() == id)
            .map(|track| {
                track
                    .devices()
                    .iter()
                    .map(hex_project::Device::id)
                    .collect()
            })
            .unwrap_or_default(),
        DevicePanelOwner::Source(_) => Vec::new(),
    }
}

pub(in crate::editor) fn section_chain_ids(
    project: &hex_project::Project,
    owner: DevicePanelOwner,
    section: hex_project::DeviceChainSection,
) -> Vec<DeviceId> {
    match owner {
        DevicePanelOwner::Track(id) => project
            .track(id)
            .map(|track| match section {
                hex_project::DeviceChainSection::Main => {
                    let out_start = track.out_section_start();
                    let mut effect_idx = 0usize;
                    let mut ids = Vec::new();
                    for node in project.own_device_chain(track) {
                        match node {
                            hex_project::TrackDeviceRef::MidiProcessor(item)
                            | hex_project::TrackDeviceRef::Instrument(item) => {
                                ids.push(item.id());
                            }
                            hex_project::TrackDeviceRef::Effect(item) => {
                                if effect_idx < out_start {
                                    ids.push(item.id());
                                }
                                effect_idx += 1;
                            }
                        }
                    }
                    ids
                }
                hex_project::DeviceChainSection::Out => track
                    .out_devices()
                    .iter()
                    .map(hex_project::Device::id)
                    .collect(),
            })
            .unwrap_or_default(),
        DevicePanelOwner::Main => project
            .main_section_devices(section)
            .iter()
            .map(hex_project::Device::id)
            .collect(),
        DevicePanelOwner::Return(id) => project
            .return_tracks()
            .iter()
            .find(|track| track.id() == id)
            .map(|track| {
                match section {
                    hex_project::DeviceChainSection::Main => track.main_devices(),
                    hex_project::DeviceChainSection::Out => track.out_devices(),
                }
                .iter()
                .map(hex_project::Device::id)
                .collect()
            })
            .unwrap_or_default(),
        DevicePanelOwner::Source(_) => Vec::new(),
    }
}

pub(in crate::editor) fn project_owner(
    owner: DevicePanelOwner,
) -> Option<hex_project::DeviceChainOwner> {
    match owner {
        DevicePanelOwner::Track(id) => Some(hex_project::DeviceChainOwner::Track(id)),
        DevicePanelOwner::Main => Some(hex_project::DeviceChainOwner::Main),
        DevicePanelOwner::Return(id) => Some(hex_project::DeviceChainOwner::Return(id)),
        DevicePanelOwner::Source(_) => None,
    }
}

// Capture selection before nested controls consume their pointer event. Selection
// is local view state and never finalizes or dispatches a parameter edit.
pub(in crate::editor) fn device_selection_listener(
    device: DeviceId,
    generation: u64,
    owner: Option<DevicePanelOwner>,
    cx: &Context<EditorView>,
) -> impl Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + 'static {
    cx.listener(move |view, event: &gpui::MouseDownEvent, _, cx| {
        if event.button != MouseButton::Left
            || view.project_generation != generation
            || view.device_panel.owner != owner
        {
            return;
        }
        if event.click_count == 2
            && event.modifiers == gpui::Modifiers::default()
            && fold::header_selection(view, device).is_some()
        {
            return;
        }
        let Some(state) = view.state.as_ref() else {
            return;
        };
        let Some(owner) = owner else {
            return;
        };
        let order = chain_ids(&state.project, owner);
        view.device_panel
            .capture_drag_selection(generation, state.revision, owner, device, &order);
        if event.modifiers.alt && view.device_panel.is_selected(device) {
            view.device_panel.cancel_duplicate_selection_update();
            if let Some(previous) = view.device_panel.selected_device {
                view.device_panel.selected_others.insert(previous);
            }
            view.device_panel.selected_others.remove(&device);
            view.device_panel.selected_device = Some(device);
        } else {
            view.device_panel
                .select_click(device, &order, event.modifiers);
        }
        cx.notify();
    })
}

impl DevicePanelState {
    pub(in crate::editor::device_panel) fn capture_drag_selection(
        &mut self,
        generation: u64,
        revision: u64,
        owner: DevicePanelOwner,
        device: DeviceId,
        order: &[DeviceId],
    ) {
        let members: Vec<_> = if self.is_selected(device) {
            order
                .iter()
                .copied()
                .filter(|id| self.is_selected(*id))
                .collect()
        } else {
            vec![device]
        };
        self.drag_selection = hex_project::DeviceSelectionIds::new(&members)
            .ok()
            .map(|selected| DeviceDragSelection {
                generation,
                revision,
                owner,
                device,
                selected,
            });
    }
}

pub(in crate::editor) fn duplicate_device_action_in_section(
    project: &hex_project::Project,
    owner: DevicePanelOwner,
    selected: hex_project::DeviceSelectionIds,
    destination: hex_project::DeviceChainOwner,
    section: hex_project::DeviceChainSection,
    before: Option<DeviceId>,
) -> Result<hex_session::service::DeviceClipboardAction, &'static str> {
    let copies_instrument = match owner {
        DevicePanelOwner::Track(id) => project
            .track(id)
            .and_then(|track| track.instrument())
            .is_some_and(|device| selected.ids().contains(&device.id())),
        _ => false,
    };
    if copies_instrument
        && (section == hex_project::DeviceChainSection::Out
            || !matches!(
                destination,
                hex_project::DeviceChainOwner::Track(id)
                    if project.track(id).is_some_and(|track|
                        project.own_instrument(track.id()).is_none())
            ))
    {
        return Err(if section == hex_project::DeviceChainSection::Out {
            "out section accepts effects only"
        } else {
            "destination cannot accept another instrument"
        });
    }
    let source = project_owner(owner).ok_or("source view does not support device copying")?;
    Ok(if section == hex_project::DeviceChainSection::Out {
        hex_session::service::DeviceClipboardAction::DuplicateInSection {
            source,
            selected,
            destination,
            section,
            before,
        }
    } else {
        hex_session::service::DeviceClipboardAction::Duplicate {
            source,
            selected,
            destination,
            before,
        }
    })
}

impl EditorView {
    pub(in crate::editor) fn device_drag_selection(
        &self,
        drag: &drag::NativeDeviceDrag,
    ) -> Option<(DevicePanelOwner, &hex_project::DeviceSelectionIds)> {
        let drag::NativeDeviceDragSource::Existing { device, .. } = drag.source else {
            return None;
        };
        let snapshot = self.device_panel.drag_selection.as_ref()?;
        (snapshot.device == device
            && snapshot.generation == drag.project_generation
            && snapshot.revision == drag.revision)
            .then_some((snapshot.owner, &snapshot.selected))
    }

    pub(in crate::editor) fn duplicate_device_drag_request(
        &self,
        drag: &drag::NativeDeviceDrag,
        destination: hex_project::DeviceChainOwner,
        section: hex_project::DeviceChainSection,
        before: Option<DeviceId>,
    ) -> Result<Request, &'static str> {
        let (owner, selected) = self
            .device_drag_selection(drag)
            .ok_or("device copy canceled · selection changed")?;
        let project = &self
            .state
            .as_ref()
            .ok_or("device copy canceled · project changed")?
            .project;
        Ok(Request::DeviceClipboard {
            project_generation: drag.project_generation,
            revision: drag.revision,
            action: duplicate_device_action_in_section(
                project,
                owner,
                selected.clone(),
                destination,
                section,
                before,
            )?,
        })
    }

    pub(in crate::editor) fn reorder_selected_devices_on_drop(
        &mut self,
        drag: &drag::NativeDeviceDrag,
        owner: DevicePanelOwner,
        section: hex_project::DeviceChainSection,
        before: Option<DeviceId>,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        let drag::NativeDeviceDragSource::Existing { device, .. } = drag.source else {
            return None;
        };
        let (source, selected) = self.device_drag_selection(drag)?;
        if source != owner || selected.ids().len() < 2 {
            return None;
        }
        let selected = selected.clone();
        self.clear_native_device_drag(drag);
        let project_owner = project_owner(owner)?;
        let request = if section == hex_project::DeviceChainSection::Out
            || self.state.as_ref().is_some_and(|state| {
                selected
                    .ids()
                    .iter()
                    .any(|id| state.project.device_section(project_owner, *id) != Some(section))
            }) {
            Request::ReorderDevicesInSection {
                project_generation: drag.project_generation,
                revision: drag.revision,
                owner: project_owner,
                section,
                selected: selected.clone(),
                before,
            }
        } else {
            Request::ReorderDevices {
                project_generation: drag.project_generation,
                revision: drag.revision,
                owner: project_owner,
                selected: selected.clone(),
                before,
            }
        };
        let admitted = self.enqueue_device_barrier(request);
        if admitted {
            self.device_panel.select_only(Some(device));
            self.device_panel
                .selected_others
                .extend(selected.ids().iter().copied().filter(|id| *id != device));
            self.error = None;
            self.device_panel.message = None;
            self.status = "moving devices".into();
        }
        cx.notify();
        Some(admitted)
    }
}
