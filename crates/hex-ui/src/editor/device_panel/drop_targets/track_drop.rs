//! Drop handling onto ordinary track device chains.
use super::*;

impl EditorView {
    pub(in crate::editor) fn drop_native_device(
        &mut self,
        drag: &drag::NativeDeviceDrag,
        drop_target: drag::NativeDeviceDropTarget,
        window: &mut Window,
        cx: &mut Context<EditorView>,
    ) -> bool {
        cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
        let owns_drag = self
            .device_panel
            .active_native_drag
            .as_ref()
            .is_some_and(|active| {
                active.project_generation == drag.project_generation
                    && active.revision == drag.revision
                    && active.source == drag.source
                    && std::rc::Rc::ptr_eq(&active.destination, &drag.destination)
            });
        let stale = !owns_drag || !self.native_device_drag_is_current(drag);
        if stale {
            self.error = Some("device drag canceled · project or source changed".into());
            self.device_panel.message =
                Some("device drag canceled · project or source changed".into());
            self.clear_native_device_drag(drag);
            cx.notify();
            return false;
        }

        let pending_edit = self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.export_pending
            || self.worker_requests_pending != 0
            || !self.pending_requests.is_empty()
            || !self.device_panel.gesture_barriers.is_empty()
            || self.device_panel.gesture.snapshot().is_some()
            || self.device_panel.has_pending_draft(cx);
        if pending_edit {
            let _ = finalize_controls(self, cx);
            let message = "device edit is still applying; drag again";
            self.error = Some(message.into());
            self.device_panel.message = Some(message.into());
            self.clear_native_device_drag(drag);
            cx.notify();
            return false;
        }
        if !finalize_controls(self, cx) {
            self.clear_native_device_drag(drag);
            cx.notify();
            return false;
        }

        let still_current = self.native_device_drag_is_current(drag)
            && self.state.as_ref().is_some_and(|state| {
                state.revision == drag.revision && state.project.track(drop_target.track).is_some()
            });
        if !still_current {
            self.error = Some("device drag canceled · project or source changed".into());
            self.device_panel.message =
                Some("device drag canceled · project or source changed".into());
            self.clear_native_device_drag(drag);
            cx.notify();
            return false;
        }

        // A Console slot can belong to a different track than the open rail.
        let track = drop_target.track;
        let Some(state) = self.state.as_ref() else {
            self.clear_native_device_drag(drag);
            return false;
        };
        let Some(target_track) = state.project.track(track) else {
            self.error = Some("device drop target is no longer available".into());
            self.device_panel.message = self.error.as_ref().map(ToString::to_string);
            self.clear_native_device_drag(drag);
            cx.notify();
            return false;
        };
        if let Some(anchor) = drop_target.before
            && !state
                .project
                .own_device_chain(target_track)
                .any(|node| match node {
                    hex_project::TrackDeviceRef::MidiProcessor(device)
                    | hex_project::TrackDeviceRef::Instrument(device)
                    | hex_project::TrackDeviceRef::Effect(device) => device.id() == anchor,
                })
        {
            self.error = Some("device drop target changed; drag again".into());
            self.device_panel.message = self.error.as_ref().map(ToString::to_string);
            self.clear_native_device_drag(drag);
            cx.notify();
            return false;
        }

        let target_section = drop_target.section;
        let is_midi_processor_drag = matches!(
            drag.source,
            drag::NativeDeviceDragSource::Browser {
                class: NativeDeviceClass::MidiProcessor,
                ..
            } | drag::NativeDeviceDragSource::Existing {
                class: NativeDeviceClass::MidiProcessor,
                ..
            }
        );
        let is_existing_instrument_drag = matches!(
            drag.source,
            drag::NativeDeviceDragSource::Existing {
                class: NativeDeviceClass::Instrument,
                ..
            }
        );
        let is_instrument_drag = matches!(
            drag.source,
            drag::NativeDeviceDragSource::Browser {
                class: NativeDeviceClass::Instrument,
                ..
            }
        ) || drag.source.is_catalog_vst3_instrument();
        if target_section == hex_project::DeviceChainSection::Out
            && (is_instrument_drag || is_existing_instrument_drag || is_midi_processor_drag)
        {
            let message = "out section accepts effects only";
            self.error = Some(message.into());
            self.device_panel.message = Some(message.into());
            self.clear_native_device_drag(drag);
            cx.notify();
            return false;
        }
        let before = if is_instrument_drag && drop_target.replace.is_none() {
            state
                .project
                .own_device_chain(target_track)
                .next()
                .map(|node| match node {
                    hex_project::TrackDeviceRef::MidiProcessor(device)
                    | hex_project::TrackDeviceRef::Instrument(device)
                    | hex_project::TrackDeviceRef::Effect(device) => device.id(),
                })
        } else {
            drop_target.before
        };
        if is_instrument_drag
            && state.project.own_instrument(track).is_some()
            && drop_target.replace.is_none()
        {
            self.error = Some("instrument slot is already occupied".into());
            self.device_panel.message = self.error.as_ref().map(ToString::to_string);
            self.clear_native_device_drag(drag);
            cx.notify();
            return false;
        }
        if drag.source.is_catalog_vst3_instrument()
            && state.project.own_instrument(track).is_some()
            && !target_track.receives_source_audio()
        {
            self.error = Some("select the track that owns the instrument".into());
            self.device_panel.message = self.error.as_ref().map(ToString::to_string);
            self.clear_native_device_drag(drag);
            cx.notify();
            return false;
        }
        if let Some(replacement) = drop_target.replace {
            let (valid_target, message) = if drag.source.is_catalog_vst3_effect() {
                (
                    is_track_vst3_replacement_leaf(target_track, replacement),
                    "effect replacement target changed · drag again",
                )
            } else {
                (
                    is_instrument_drag
                        && state
                            .project
                            .own_instrument(track)
                            .is_some_and(|instrument| instrument.id() == replacement),
                    "instrument replacement target changed; drag again",
                )
            };
            if !valid_target || drop_target.before.is_some() {
                self.error = Some(message.into());
                self.device_panel.message = self.error.as_ref().map(ToString::to_string);
                self.clear_native_device_drag(drag);
                cx.notify();
                return false;
            }
        }
        let copy = window.modifiers().alt;
        let transfer_group = self
            .device_drag_selection(drag)
            .is_some_and(|(source, ids)| {
                source != DevicePanelOwner::Track(track) && ids.ids().len() > 1
            });
        if (copy || transfer_group)
            && matches!(drag.source, drag::NativeDeviceDragSource::Existing { .. })
        {
            let request = if copy {
                self.duplicate_device_drag_request(
                    drag,
                    hex_project::DeviceChainOwner::Track(track),
                    target_section,
                    before,
                )
            } else if before.is_none() && target_section == hex_project::DeviceChainSection::Main {
                // A cross-track group transfer appends the entire selection atomically.
                self.existing_track_device_append_request(drag, track, false, cx)
            } else {
                Err("drop selected devices at the end of the destination track")
            };
            self.clear_native_device_drag(drag);
            let admitted = match request {
                Ok(request) => {
                    if self.enqueue_device_barrier(request) {
                        self.error = None;
                        self.status = if copy {
                            "copying devices"
                        } else {
                            "moving devices"
                        }
                        .into();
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
        if let Some(admitted) = self.reorder_selected_devices_on_drop(
            drag,
            DevicePanelOwner::Track(track),
            target_section,
            before,
            cx,
        ) {
            return admitted;
        }
        if let drag::NativeDeviceDragSource::Existing { device, .. } = drag.source
            && self.state.as_ref().is_some_and(|state| {
                device_move_would_be_noop_in_section(
                    &state.project,
                    device,
                    track,
                    target_section,
                    before,
                )
            })
        {
            self.status = "device order unchanged".into();
            self.clear_native_device_drag(drag);
            cx.notify();
            return false;
        }

        let source = match drag.source {
            drag::NativeDeviceDragSource::Preset { .. } => {
                self.clear_native_device_drag(drag);
                self.error = Some("drop the preset in arrangement".into());
                cx.notify();
                return false;
            }
            drag::NativeDeviceDragSource::Browser { class, type_id } => {
                if target_section == hex_project::DeviceChainSection::Out {
                    let request = Request::LoadTrackCatalogDevice {
                        project_generation: drag.project_generation,
                        revision: drag.revision,
                        track,
                        class,
                        type_id,
                        placement: hex_session::service::TrackCatalogPlacement::InsertInOut {
                            before,
                        },
                        control: std::sync::Arc::new(
                            hex_session::service::PluginEffectControl::default(),
                        ),
                    };
                    self.clear_native_device_drag(drag);
                    let admitted = self.enqueue_catalog_device(request);
                    if admitted {
                        self.error = None;
                        self.device_panel.message = None;
                        self.status = "adding device".into();
                    }
                    cx.notify();
                    return admitted;
                }
                NativeDeviceDropSource::Browser { class, type_id }
            }
            drag::NativeDeviceDragSource::PluginEffect(ref selection) => {
                use hex_plugin_catalog::PluginRole;
                use hex_session::service::PluginEffectDestination;
                let (destination, insert_before) =
                    match (selection.role(), drop_target.replace, target_section) {
                        (PluginRole::Instrument, Some(instrument), _) => (
                            PluginEffectDestination::ReplaceInstrument {
                                track: drop_target.track,
                                instrument,
                            },
                            None,
                        ),
                        (PluginRole::Instrument, None, _) => {
                            (PluginEffectDestination::Instrument(drop_target.track), None)
                        }
                        (PluginRole::Effect, Some(replacing), _) => (
                            PluginEffectDestination::ReplaceTrackEffect {
                                track: drop_target.track,
                                replacing,
                            },
                            None,
                        ),
                        (PluginRole::Effect, None, hex_project::DeviceChainSection::Out) => {
                            (PluginEffectDestination::TrackOut(drop_target.track), before)
                        }
                        (PluginRole::Effect, None, hex_project::DeviceChainSection::Main) => {
                            (PluginEffectDestination::Track(drop_target.track), before)
                        }
                    };
                self.clear_native_device_drag(drag);
                self.error = None;
                self.insert_dragged_plugin(selection, destination, insert_before, cx);
                let admitted = self.error.is_none()
                    && (self.device_panel.pending_plugin_effect.is_some()
                        || self.device_panel.insert_confirmation.is_some());
                cx.notify();
                return admitted;
            }
            drag::NativeDeviceDragSource::Existing {
                device,
                class,
                type_id,
            } => {
                let current_section = self
                    .state
                    .as_ref()
                    .and_then(|state| state.project.track(track))
                    .and_then(|t| t.device_section(device));
                if (target_section == hex_project::DeviceChainSection::Out
                    || current_section == Some(hex_project::DeviceChainSection::Out))
                    && let Ok(selected) = hex_project::DeviceSelectionIds::new(&[device])
                {
                    let request = Request::ReorderDevicesInSection {
                        project_generation: drag.project_generation,
                        revision: drag.revision,
                        owner: hex_project::DeviceChainOwner::Track(track),
                        section: target_section,
                        selected,
                        before,
                    };
                    self.clear_native_device_drag(drag);
                    let admitted = self.enqueue_device_barrier(request);
                    if admitted {
                        self.error = None;
                        self.device_panel.message = None;
                        self.status = "moving device".into();
                    }
                    cx.notify();
                    return admitted;
                }
                NativeDeviceDropSource::Existing {
                    device,
                    class,
                    type_id,
                }
            }
        };
        let request = Request::DropNativeDevice {
            project_generation: drag.project_generation,
            revision: drag.revision,
            source,
            track,
            before,
            replace: drop_target.replace,
            control: None,
        };
        self.clear_native_device_drag(drag);
        let admitted = self.enqueue_catalog_device(request);
        if admitted {
            self.error = None;
            self.device_panel.message = None;
            self.status = match source {
                NativeDeviceDropSource::Browser { .. } if drop_target.replace.is_some() => {
                    "replacing instrument".into()
                }
                NativeDeviceDropSource::Browser { .. } => "adding device".into(),
                NativeDeviceDropSource::Existing { .. } => "moving device".into(),
            };
        }
        cx.notify();
        admitted
    }
}
