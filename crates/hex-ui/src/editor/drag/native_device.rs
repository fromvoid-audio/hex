//! Native and catalog device drag lifecycle and currency validation.

use super::payloads::{NativeDeviceDrag, NativeDeviceDragSource};
use crate::editor::EditorView;
use std::rc::Rc;

impl EditorView {
    pub(in crate::editor) fn begin_native_device_drag(&mut self, drag: &NativeDeviceDrag) {
        self.device_panel.arrangement_drop_preview = None;
        self.retire_active_clip_drag();
        self.browser.active_audio_drag = None;
        if matches!(
            drag.source,
            NativeDeviceDragSource::Browser { .. } | NativeDeviceDragSource::PluginEffect(_)
        ) {
            // Make the native-device receiver visible as soon as a catalog drag
            // becomes active. Keep the selected track/clip untouched: a missing
            // target remains an empty device pane and the eventual drop can refuse.
            self.device_panel.active = true;
            self.audio_detail.clip_view_open = true;
        }
        self.device_panel.active_native_drag = Some(drag.clone());
    }

    pub(in crate::editor) fn native_device_drag_is_current(&self, drag: &NativeDeviceDrag) -> bool {
        if self.persistence.opening_project || self.persistence.close_prompt_open {
            return false;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        if self.project_generation != drag.project_generation || state.revision != drag.revision {
            return false;
        }
        match drag.source {
            NativeDeviceDragSource::Preset { generation, .. } => {
                generation == self.browser.scan_generation()
            }
            NativeDeviceDragSource::Browser { .. } | NativeDeviceDragSource::PluginEffect(_) => {
                true
            }
            NativeDeviceDragSource::Existing {
                device,
                class,
                type_id,
            } => {
                state.project.tracks().iter().any(|track| {
                    state.project.own_device_chain(track).any(|node| {
                        let (candidate, candidate_class) = match node {
                            hex_project::TrackDeviceRef::MidiProcessor(device) => {
                                (device, hex_engine::NativeDeviceClass::MidiProcessor)
                            }
                            hex_project::TrackDeviceRef::Instrument(device) => {
                                (device, hex_engine::NativeDeviceClass::Instrument)
                            }
                            hex_project::TrackDeviceRef::Effect(device) => {
                                (device, hex_engine::NativeDeviceClass::Effect)
                            }
                        };
                        candidate.id() == device
                            && candidate_class == class
                            && candidate.state().type_id() == type_id
                    })
                }) || (class == hex_engine::NativeDeviceClass::Effect
                    && state.project.main_devices().iter().any(|candidate| {
                        candidate.id() == device && candidate.state().type_id() == type_id
                    }))
                    || state.project.return_tracks().iter().any(|track| {
                        class == hex_engine::NativeDeviceClass::Effect
                            && track.devices().iter().any(|candidate| {
                                candidate.id() == device && candidate.state().type_id() == type_id
                            })
                    })
            }
        }
    }

    pub(in crate::editor) fn clear_native_device_drag(&mut self, drag: &NativeDeviceDrag) {
        if self
            .device_panel
            .active_native_drag
            .as_ref()
            .is_some_and(|active| {
                active.project_generation == drag.project_generation
                    && active.revision == drag.revision
                    && active.source == drag.source
                    && Rc::ptr_eq(&active.destination, &drag.destination)
            })
        {
            self.device_panel.arrangement_drop_preview = None;
            self.device_panel.active_native_drag = None;
            self.device_panel.drag_selection = None;
        }
        drag.destination.set(None);
        drag.return_destination.set(None);
    }

    pub(in crate::editor) fn cancel_active_native_device_drag(&mut self) -> bool {
        self.device_panel.arrangement_drop_preview = None;
        let Some(drag) = self.device_panel.active_native_drag.take() else {
            return false;
        };
        self.device_panel.drag_selection = None;
        drag.destination.set(None);
        drag.return_destination.set(None);
        true
    }
}
