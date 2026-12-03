//! Global background persistence and completion tracking for recently used devices.
use super::EditorView;
use gpui::Context;
use hex_preferences::{RecentDevice, RecentDevices};
use hex_session::service::PluginEffectControl;
#[cfg(all(test, feature = "ui-test-support"))]
use std::path::Path;
use std::{path::PathBuf, sync::Arc};

const MAX_PENDING_TRACKED_INSERTIONS: usize = 16;

pub(super) struct RecentDevicesState {
    path: Option<PathBuf>,
    pub(super) devices: RecentDevices,
    loading: bool,
    writable: bool,
    changed_while_loading: bool,
    save_needed: bool,
    save_in_flight: bool,
    pending_save: Option<RecentDevices>,
    pending_insertions: Vec<(Arc<PluginEffectControl>, RecentDevice)>,
}

impl RecentDevicesState {
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn test_path(&self) -> &Path {
        self.path.as_deref().unwrap_or(Path::new(""))
    }

    pub(super) fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            devices: RecentDevices::default(),
            loading: true,
            writable: true,
            changed_while_loading: false,
            save_needed: false,
            save_in_flight: false,
            pending_save: None,
            pending_insertions: Vec::new(),
        }
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn io_idle(&self) -> bool {
        !self.loading && !self.save_needed && !self.save_in_flight && self.pending_save.is_none()
    }
}

pub(super) fn native_recent_device(
    type_id: hex_lattice_contract::DeviceTypeId,
) -> Option<RecentDevice> {
    type_id.as_str().ok().map(|id| RecentDevice::Native {
        type_id: id.to_owned(),
    })
}

pub(super) fn vst3_recent_device(selection: &hex_plugin_catalog::PluginSelection) -> RecentDevice {
    RecentDevice::Vst3 {
        module: selection.module.clone(),
        cid: selection.cid,
    }
}

impl EditorView {
    pub(super) fn start_recent_devices_load(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.settings.recent_devices.path.clone() else {
            self.settings.recent_devices.loading = false;
            self.settings.recent_devices.writable = false;
            return;
        };
        #[cfg(test)]
        let test_environment = Arc::clone(&self.test_environment);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _test_environment = test_environment;
                    hex_preferences::load_recent_devices(&path)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.recent_devices_loaded(result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn recent_devices_loaded(
        &mut self,
        result: Result<RecentDevices, hex_preferences::PreferencesError>,
        cx: &mut Context<Self>,
    ) {
        self.settings.recent_devices.loading = false;
        match result {
            Err(error) => {
                self.settings.recent_devices.writable = false;
                self.error = Some(
                    format!(
                        "could not load recent devices · {}",
                        hex_session::service::text::lowercase_outside_verbatim(&error.to_string())
                    )
                    .into(),
                );
            }
            Ok(loaded) => {
                if self.settings.recent_devices.changed_while_loading {
                    let mut merged = loaded;
                    for device in self.settings.recent_devices.devices.devices().iter().rev() {
                        if let Err(error) = merged.record_used(device.clone()) {
                            self.settings.recent_devices.writable = false;
                            self.error = Some(
                                hex_session::service::text::lowercase_outside_verbatim(
                                    &error.to_string(),
                                )
                                .into(),
                            );
                            break;
                        }
                    }
                    self.settings.recent_devices.devices = merged;
                } else {
                    self.settings.recent_devices.devices = loaded;
                }
                if self.settings.recent_devices.changed_while_loading {
                    self.settings.recent_devices.changed_while_loading = false;
                    self.settings.recent_devices.save_needed = false;
                    self.queue_recent_devices_save(cx);
                }
            }
        }
    }

    pub(super) fn track_pending_recent_device(
        &mut self,
        control: Arc<PluginEffectControl>,
        device: RecentDevice,
    ) {
        let pending = &mut self.settings.recent_devices.pending_insertions;
        pending.retain(|(existing, _)| !existing.is_cancelled());
        if pending.len() >= MAX_PENDING_TRACKED_INSERTIONS {
            pending.remove(0);
        }
        pending.push((control, device));
    }

    pub(super) fn observe_recent_device_completions(
        &mut self,
        event: &hex_session::service::Event,
    ) {
        if event.project_replaced {
            self.settings.recent_devices.pending_insertions.clear();
            return;
        }
        if self.settings.recent_devices.pending_insertions.is_empty() {
            return;
        }
        let mut accepted_devices = Vec::new();
        for terminal in event
            .plugin_effect_complete
            .iter()
            .chain(event.device_insert_proposal_complete.iter())
        {
            if let Some(index) = self
                .settings
                .recent_devices
                .pending_insertions
                .iter()
                .position(|(control, _)| Arc::ptr_eq(control, &terminal.control))
            {
                let (_, device) = self
                    .settings
                    .recent_devices
                    .pending_insertions
                    .remove(index);
                if terminal.accepted {
                    accepted_devices.push(device);
                }
            }
        }
        for device in accepted_devices {
            self.record_recent_device_deferred(device);
        }
    }

    fn record_recent_device_deferred(&mut self, device: RecentDevice) {
        match self.settings.recent_devices.devices.record_used(device) {
            Ok(false) => return,
            Ok(true) => {}
            Err(error) => {
                self.error = Some(
                    format!(
                        "could not add recent device · {}",
                        hex_session::service::text::lowercase_outside_verbatim(&error.to_string())
                    )
                    .into(),
                );
                return;
            }
        }
        if self.settings.recent_devices.loading {
            self.settings.recent_devices.changed_while_loading = true;
        } else {
            self.settings.recent_devices.save_needed = true;
        }
    }

    pub(super) fn flush_recent_devices_save(&mut self, cx: &mut Context<Self>) {
        if self.settings.recent_devices.save_needed && !self.settings.recent_devices.loading {
            self.settings.recent_devices.save_needed = false;
            self.queue_recent_devices_save(cx);
        }
    }

    fn queue_recent_devices_save(&mut self, cx: &mut Context<Self>) {
        if !self.settings.recent_devices.writable {
            return;
        }
        self.settings.recent_devices.pending_save =
            Some(self.settings.recent_devices.devices.clone());
        self.start_recent_devices_save(cx);
    }

    fn start_recent_devices_save(&mut self, cx: &mut Context<Self>) {
        if self.settings.recent_devices.loading || self.settings.recent_devices.save_in_flight {
            return;
        }
        let Some(devices) = self.settings.recent_devices.pending_save.take() else {
            return;
        };
        let Some(path) = self.settings.recent_devices.path.clone() else {
            self.settings.recent_devices.writable = false;
            return;
        };
        self.settings.recent_devices.save_in_flight = true;
        #[cfg(test)]
        let test_environment = Arc::clone(&self.test_environment);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _test_environment = test_environment;
                    hex_preferences::save_recent_devices(&path, &devices)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.recent_devices_saved(result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn recent_devices_saved(
        &mut self,
        result: Result<(), hex_preferences::PreferencesError>,
        cx: &mut Context<Self>,
    ) {
        self.settings.recent_devices.save_in_flight = false;
        if self.settings.recent_devices.pending_save.is_some() {
            self.start_recent_devices_save(cx);
        } else if let Err(error) = result {
            self.error = Some(
                format!(
                    "could not save recent devices · {}",
                    hex_session::service::text::lowercase_outside_verbatim(&error.to_string())
                )
                .into(),
            );
        }
    }
}
