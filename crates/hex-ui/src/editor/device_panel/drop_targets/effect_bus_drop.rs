//! Drop handling onto Main and Return effect bus device chains.
use super::*;

impl EditorView {
    pub(in crate::editor) fn drop_native_device_to_effect_bus(
        &mut self,
        drag: &drag::NativeDeviceDrag,
        target: drag::ReturnDeviceDropTarget,
        window: &mut Window,
        cx: &mut Context<EditorView>,
    ) -> bool {
        use drag::EffectBusDropSlot;
        let owner = target.owner;
        let section = target.section;
        let before = match target.slot {
            EffectBusDropSlot::Before(before) => before,
            EffectBusDropSlot::Replace(_) => None,
        };
        cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
        let owns_drag = self
            .device_panel
            .active_native_drag
            .as_ref()
            .is_some_and(|active| std::rc::Rc::ptr_eq(&active.destination, &drag.destination));
        let current = owns_drag
            && self.native_device_drag_is_current(drag)
            && self.state.as_ref().is_some_and(|state| {
                state.revision == drag.revision
                    && owner
                        .devices(&state.project)
                        .is_some_and(|devices| match target.slot {
                            EffectBusDropSlot::Before(before) => before.is_none_or(|anchor| {
                                devices.iter().any(|device| device.id() == anchor)
                            }),
                            EffectBusDropSlot::Replace(replacing) => {
                                drag.source.is_catalog_vst3_effect()
                                    && devices.iter().any(|device| {
                                        device.id() == replacing
                                            && device.parent().is_none()
                                            && device.state().type_id()
                                                == hex_lattice_contract::VST3_DEVICE_TYPE_ID
                                    })
                            }
                        })
            });
        if !current {
            self.error = Some("device drag canceled · project or source changed".into());
            self.clear_native_device_drag(drag);
            cx.notify();
            return false;
        }
        if self.persistence.export_pending
            || self.worker_requests_pending != 0
            || !self.pending_requests.is_empty()
            || !self.device_panel.gesture_barriers.is_empty()
            || self.device_panel.gesture.snapshot().is_some()
            || self.device_panel.has_pending_draft(cx)
        {
            let _ = finalize_controls(self, cx);
            self.error = Some("device edit is still applying; drag again".into());
            self.clear_native_device_drag(drag);
            cx.notify();
            return false;
        }
        if !finalize_controls(self, cx) {
            self.clear_native_device_drag(drag);
            cx.notify();
            return false;
        }
        let panel_owner = match owner {
            EffectBusOwner::Main => DevicePanelOwner::Main,
            EffectBusOwner::Return(id) => DevicePanelOwner::Return(id),
        };
        if window.modifiers().alt
            && matches!(drag.source, drag::NativeDeviceDragSource::Existing { .. })
        {
            let Some(destination) = project_owner(panel_owner) else {
                return false;
            };
            let request = self.duplicate_device_drag_request(drag, destination, section, before);
            self.clear_native_device_drag(drag);
            let admitted = match request {
                Ok(request) => {
                    if self.enqueue_device_barrier(request) {
                        self.error = None;
                        self.status = "copying devices".into();
                        true
                    } else {
                        false
                    }
                }
                Err(reason) => {
                    self.error = Some(reason.into());
                    false
                }
            };
            cx.notify();
            return admitted;
        }
        if let Some(admitted) =
            self.reorder_selected_devices_on_drop(drag, panel_owner, section, before, cx)
        {
            return admitted;
        }
        let request = match drag.source {
            drag::NativeDeviceDragSource::Preset { .. } => {
                Err("drop the preset in arrangement".to_owned())
            }
            drag::NativeDeviceDragSource::Browser {
                class: NativeDeviceClass::Effect,
                type_id,
            } => Ok(owner.insert_request_in_section(
                drag.project_generation,
                drag.revision,
                section,
                before,
                type_id,
            )),
            drag::NativeDeviceDragSource::Browser {
                class: NativeDeviceClass::Instrument | NativeDeviceClass::MidiProcessor,
                ..
            } => Err("this effect chain accepts effects only".to_owned()),
            drag::NativeDeviceDragSource::PluginEffect(ref selection) => {
                use hex_session::service::PluginEffectDestination;
                let destination = match (owner, target.slot, section) {
                    (EffectBusOwner::Main, EffectBusDropSlot::Replace(replacing), _) => {
                        PluginEffectDestination::ReplaceMainEffect { replacing }
                    }
                    (
                        EffectBusOwner::Return(return_track),
                        EffectBusDropSlot::Replace(replacing),
                        _,
                    ) => PluginEffectDestination::ReplaceReturnEffect {
                        return_track,
                        replacing,
                    },
                    (EffectBusOwner::Main, _, hex_project::DeviceChainSection::Main) => {
                        PluginEffectDestination::Main
                    }
                    (EffectBusOwner::Main, _, hex_project::DeviceChainSection::Out) => {
                        PluginEffectDestination::MainOut
                    }
                    (EffectBusOwner::Return(id), _, hex_project::DeviceChainSection::Main) => {
                        PluginEffectDestination::Return(id)
                    }
                    (EffectBusOwner::Return(id), _, hex_project::DeviceChainSection::Out) => {
                        PluginEffectDestination::ReturnOut(id)
                    }
                };
                self.clear_native_device_drag(drag);
                self.error = None;
                self.insert_dragged_plugin(selection, destination, before, cx);
                let admitted = self.error.is_none()
                    && (self.device_panel.pending_plugin_effect.is_some()
                        || self.device_panel.insert_confirmation.is_some());
                cx.notify();
                return admitted;
            }
            drag::NativeDeviceDragSource::Existing { device, .. } => {
                let Some(project_chain_owner) = project_owner(panel_owner) else {
                    self.clear_native_device_drag(drag);
                    cx.notify();
                    return false;
                };
                let devices = self
                    .state
                    .as_ref()
                    .and_then(|state| owner.devices(&state.project));
                let owns_device = devices
                    .is_some_and(|devices| devices.iter().any(|effect| effect.id() == device));
                if owns_device {
                    let current_section = self.state.as_ref().and_then(|state| {
                        state.project.device_section(project_chain_owner, device)
                    });
                    let section_devices = self
                        .state
                        .as_ref()
                        .and_then(|state| owner.section_devices(&state.project, section));
                    let unchanged = current_section == Some(section)
                        && section_devices.is_some_and(|devices| {
                            before == Some(device)
                                || devices
                                    .iter()
                                    .position(|entry| entry.id() == device)
                                    .is_some_and(|index| {
                                        devices.get(index + 1).map(|next| next.id()) == before
                                    })
                        });
                    if unchanged {
                        self.status = "device order unchanged".into();
                        self.clear_native_device_drag(drag);
                        cx.notify();
                        return false;
                    }
                    if section == hex_project::DeviceChainSection::Out
                        || current_section == Some(hex_project::DeviceChainSection::Out)
                    {
                        hex_project::DeviceSelectionIds::new(&[device])
                            .map(|selected| Request::ReorderDevicesInSection {
                                project_generation: drag.project_generation,
                                revision: drag.revision,
                                owner: project_chain_owner,
                                section,
                                selected,
                                before,
                            })
                            .map_err(|error| error.to_string())
                    } else {
                        Ok(Request::Edit(owner.reorder(device, before)))
                    }
                } else {
                    Err("devices can only be reordered within their current owner".to_owned())
                }
            }
        };
        self.clear_native_device_drag(drag);
        let admitted = match request {
            Ok(request) => {
                if self.enqueue_catalog_device(request) {
                    self.error = None;
                    self.device_panel.message = None;
                    self.status = "updating effects".into();
                    true
                } else {
                    false
                }
            }
            Err(reason) => {
                self.error = Some(reason.clone().into());
                self.device_panel.message = Some(reason);
                false
            }
        };
        cx.notify();
        admitted
    }
}
