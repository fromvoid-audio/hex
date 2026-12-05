//! Sample catalog worker coordination and compact source filters.
use super::*;
use hex_library::catalog::{SampleCatalog, ScanControl, scan_samples_with};
use std::sync::atomic::{AtomicBool, Ordering};

mod persistence;
mod state;
pub(super) use state::{ResultsMode, SampleBrowser};

#[cfg(target_os = "macos")]
pub(super) const MACOS_FILES_AND_FOLDERS_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders";

fn permission_folder_label(path: &std::path::Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(hex_session::service::text::verbatim)
        .unwrap_or_else(|| "folder".to_owned())
}

fn permission_recovery_detail() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "allow hex in system settings → privacy & security → files and folders, then retry"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "check folder read permissions for hex, then retry"
    }
}

pub(super) struct PermissionCardSpec {
    pub(super) card_selector: &'static str,
    pub(super) open_settings_id: &'static str,
    pub(super) retry_id: &'static str,
    pub(super) headline: String,
    pub(super) detail: &'static str,
    pub(super) retry_directory: Option<PathBuf>,
    pub(super) dismiss_id: Option<&'static str>,
}

impl EditorView {
    pub(super) fn sample_roots(&self) -> Vec<PathBuf> {
        // Home remains a navigation shortcut; never recursively scan a user's
        // entire home merely because that shortcut exists by default.
        self.browser
            .places
            .iter()
            .filter(|path| **path != self.browser.home)
            .cloned()
            .collect()
    }

    pub(super) fn start_sample_catalog(&mut self, cx: &mut Context<Self>) {
        self.refresh_sample_catalog(cx);
        #[cfg(not(test))]
        {
            let this = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                loop {
                    // Read before sleeping; a scan finishing meanwhile adjusts
                    // the following interval.
                    let Ok(interval) =
                        this.update(cx, |view, _| view.browser.samples.rescan.interval)
                    else {
                        break;
                    };
                    cx.background_executor().timer(interval).await;
                    if this
                        .update(cx, |view, cx| view.refresh_sample_catalog(cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    pub(super) fn refresh_sample_catalog(&mut self, cx: &mut Context<Self>) {
        if self.browser.preferences_loading {
            return;
        }
        let roots = self.sample_roots();
        if self.browser.samples.in_flight {
            if let Some((scanning, cancel)) = &self.browser.samples.scanning
                && *scanning != roots
            {
                // Its result would be discarded anyway; stop reading files now.
                cancel.store(true, Ordering::Relaxed);
            }
            self.browser.samples.pending = true;
            return;
        }
        self.browser.samples.in_flight = true;
        let cancel = Arc::new(AtomicBool::new(false));
        self.browser.samples.scanning = Some((roots.clone(), Arc::clone(&cancel)));
        self.browser.samples.progress.store(0, Ordering::Relaxed);
        let progress = Arc::clone(&self.browser.samples.progress);
        #[cfg(not(test))]
        self.repaint_sample_scan_progress(cx);
        cx.notify();
        let load = !self.browser.samples.loaded;
        let home = self.browser.home.clone();
        let database = self
            .browser
            .preferences_path
            .as_ref()
            .map(|path| path.with_extension("samples-v1.db"));
        #[cfg(test)]
        let test_environment = Arc::clone(&self.test_environment);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let mut load_error = None;
            if load {
                let cached = if let Some(path) = database.clone() {
                    #[cfg(test)]
                    let load_environment = Arc::clone(&test_environment);
                    Some(
                        cx.background_executor()
                            .spawn(async move {
                                #[cfg(test)]
                                let _test_environment = load_environment;
                                persistence::load_for_scan(&path)
                            })
                            .await,
                    )
                } else {
                    None
                };
                if this
                    .update(cx, |view, cx| {
                        if view.browser.samples.loaded {
                            return;
                        }
                        match cached {
                            Some(Ok(mut catalog)) => {
                                catalog.retain_roots(&view.sample_roots());
                                view.apply_sample_catalog(catalog, cx);
                                view.browser.samples.loaded = true;
                            }
                            Some(Err(error)) => {
                                load_error =
                                    Some(format!("sample database is read-only · {error}"));
                                view.browser.samples.status.clone_from(&load_error);
                            }
                            None => view.browser.samples.loaded = true,
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            let Ok((previous, write)) = this.update(cx, |view, _| {
                let samples = &mut view.browser.samples;
                (Arc::clone(&samples.catalog), samples.writes.reserve())
            }) else {
                return;
            };
            let database = database.filter(|_| load_error.is_none());
            let scan_roots = roots.clone();
            let scan_home = (!home.as_os_str().is_empty()).then_some(home);
            let scanned_snapshot = Arc::downgrade(&previous);
            let (scan, replacement, saved) = cx
                .background_executor()
                .spawn(async move {
                    let mut scan = scan_samples_with(
                        &scan_roots,
                        ScanControl {
                            previous: Some(&previous),
                            cancel: Some(&cancel),
                            progress: Some(&progress),
                            home: scan_home.as_deref(),
                        },
                    );
                    #[cfg(test)]
                    let gate = test_environment.before_catalog_save().await;
                    // A cancelled scan is partial; keep the last complete cache.
                    // An unchanged catalog is not rewritten or synced.
                    let saved = if scan.cancelled || cancel.load(Ordering::Relaxed) {
                        Ok(false)
                    } else if let Some(path) = database.as_deref() {
                        write.and_then(|write| write.save(&scan.catalog, path, Some(&cancel)))
                    } else {
                        Ok(false)
                    };
                    #[cfg(test)]
                    if let Some(gate) = gate {
                        gate.did_save(saved.is_ok(), test_environment.root().is_dir());
                    }
                    // Return scan diagnostics even when its large duplicate catalog
                    // can be retired here, before waking the editor.
                    let catalog = std::mem::take(&mut scan.catalog);
                    let replacement = (!scan.cancelled
                        && !cancel.load(Ordering::Relaxed)
                        && catalog != *previous)
                        .then_some(catalog);
                    (scan, replacement, saved)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.browser.samples.in_flight = false;
                let superseded = view
                    .browser
                    .samples
                    .scanning
                    .take()
                    .is_some_and(|(_, cancel)| cancel.load(Ordering::Relaxed));
                // A move or root change can supersede even a fully enumerated scan.
                if roots == view.sample_roots()
                    && !scan.cancelled
                    && !superseded
                    && std::ptr::eq(
                        scanned_snapshot.as_ptr(),
                        Arc::as_ptr(&view.browser.samples.catalog),
                    )
                {
                    view.browser.samples.scan_limited = scan.truncated;
                    view.browser.samples.missing_roots =
                        scan.missing_roots.iter().cloned().collect();
                    view.browser.samples.permission_denied_roots = scan.permission_denied_roots;
                    view.browser.samples.permission_denied_subdirs = scan.permission_denied_subdirs;
                    if view.browser.samples.permission_denied_subdirs.is_empty() {
                        view.browser.samples.dismissed_permission_subdirs.clear();
                    }
                    let mut status: Vec<_> = load_error.into_iter().collect();
                    if scan.truncated {
                        status.push("sample scan limit reached".to_owned());
                    }
                    if let Some(error) = scan.errors.first() {
                        status.push(error.clone());
                    }
                    if let Err(error) = saved {
                        status.push(format!("could not save sample database · {error}"));
                    }
                    view.browser.samples.status = if status.is_empty() {
                        None
                    } else {
                        Some(status.join(" · "))
                    };
                    let changed = replacement.is_some();
                    if let Some(catalog) = replacement {
                        view.install_sample_catalog(catalog, cx);
                    }
                    view.browser.samples.rescan.completed(changed);
                } else {
                    view.browser.samples.pending = true;
                }
                if std::mem::take(&mut view.browser.samples.pending) {
                    view.refresh_sample_catalog(cx);
                }
                view.refresh_missing_media_offer(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Re-key the sample's metadata before rescanning. A scan already in flight
    /// captured the old paths and must not publish over the move.
    pub(super) fn relocate_catalog_file(
        &mut self,
        source: &std::path::Path,
        destination: &std::path::Path,
    ) {
        if let Some((_, cancel)) = &self.browser.samples.scanning {
            cancel.store(true, Ordering::Relaxed);
        }
        self.browser
            .samples
            .catalog_mut()
            .relocate_file(source, destination);
        self.browser.samples.invalidate_visible();
    }

    /// Redraw the progress count a few times a second while a scan runs. The
    /// count is an atomic read; the UI never walks folders itself.
    #[cfg(not(test))]
    fn repaint_sample_scan_progress(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(250))
                    .await;
                let scanning = this
                    .update(cx, |view, cx| {
                        cx.notify();
                        view.browser.samples.in_flight
                    })
                    .unwrap_or(false);
                if !scanning {
                    break;
                }
            }
        })
        .detach();
    }

    /// Publish `catalog`; returns whether it differed from the shown one.
    pub(super) fn apply_sample_catalog(
        &mut self,
        catalog: SampleCatalog,
        cx: &mut Context<Self>,
    ) -> bool {
        if *self.browser.samples.catalog == catalog {
            return false;
        }
        self.install_sample_catalog(catalog, cx);
        true
    }

    fn install_sample_catalog(&mut self, catalog: SampleCatalog, cx: &mut Context<Self>) {
        let remap = match self.browser.section {
            BrowserSection::All | BrowserSection::Samples => true,
            BrowserSection::Place(_) => !self.browser_place_unavailable(),
            BrowserSection::Collection(_) => self.browser.results_focused,
            _ => false,
        };
        let selection = remap.then(|| self.browser_selected_item(cx)).flatten();
        self.browser.samples.replace(catalog);
        if remap {
            self.restore_browser_selection(selection, cx);
        }
    }

    pub(super) fn persist_sample_catalog(&mut self, cx: &mut Context<Self>) {
        // The scan's snapshot predates this edit. Its completion will rescan
        // using the updated tags and collections instead of installing stale ones.
        if let Some((_, cancel)) = &self.browser.samples.scanning {
            cancel.store(true, Ordering::Relaxed);
        }
        let Some(database) = self
            .browser
            .preferences_path
            .as_ref()
            .map(|path| path.with_extension("samples-v1.db"))
        else {
            return;
        };
        let snapshot = Arc::clone(&self.browser.samples.catalog);
        let write = self.browser.samples.writes.reserve();
        #[cfg(test)]
        let test_environment = Arc::clone(&self.test_environment);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _test_environment = test_environment;
                    write.and_then(|write| write.save(&snapshot, &database, None))
                })
                .await;
            if let Err(error) = result {
                let _ = this.update(cx, |view, cx| {
                    view.browser.samples.status = Some(format!(
                        "could not save tag changes · {}",
                        hex_session::service::text::lowercase_outside_verbatim(&error.to_string())
                    ));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn require_sample_catalog(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if self.browser.samples.loaded || self.browser.preferences_path.is_none() {
            return Ok(());
        }
        let message = "sample database unavailable for edits · retry after refresh";
        self.status = message.into();
        cx.notify();
        Err(message)
    }

    pub(super) fn add_sample_tag(
        &mut self,
        path: &std::path::Path,
        tag: &str,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        self.require_sample_catalog(cx)?;
        let changed = self.browser.samples.catalog_mut().add_tag(path, tag)?;
        if changed {
            self.browser.samples.invalidate_visible();
            self.browser.samples.status = None;
            self.persist_sample_catalog(cx);
        }
        Ok(changed)
    }

    pub(super) fn remove_sample_tag(
        &mut self,
        path: &std::path::Path,
        tag: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.require_sample_catalog(cx).is_err() {
            return false;
        }
        let changed = self.browser.samples.catalog_mut().remove_tag(path, tag);
        if changed {
            self.browser.samples.invalidate_visible();
            self.browser.samples.status = None;
            self.persist_sample_catalog(cx);
        }
        changed
    }

    pub(super) fn toggle_sample_tag(
        &mut self,
        path: &std::path::Path,
        tag: &str,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        self.require_sample_catalog(cx)?;
        let assigned = self
            .browser
            .samples
            .catalog
            .tags_for(path)
            .is_some_and(|set| set.contains(tag));
        if assigned {
            Ok(self.remove_sample_tag(path, tag, cx))
        } else {
            self.add_sample_tag(path, tag, cx)
        }
    }

    /// Atomic bulk tag update across multiple sample paths. If every item already
    /// carries `tag`, removes it from all; otherwise assigns it to every item.
    /// Validation failure leaves the entire catalog unchanged.
    #[cfg_attr(not(all(test, feature = "ui-test-support")), allow(dead_code))]
    pub(super) fn bulk_toggle_sample_tag(
        &mut self,
        paths: &[PathBuf],
        tag: &str,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        self.require_sample_catalog(cx)?;
        if paths.is_empty() {
            return Ok(false);
        }
        let all_assigned = paths.iter().all(|path| {
            self.browser
                .samples
                .catalog
                .tags_for(path)
                .is_some_and(|set| set.contains(tag))
        });
        let snapshot = Arc::clone(&self.browser.samples.catalog);
        let mut any_changed = false;
        for path in paths {
            if all_assigned {
                any_changed |= self.browser.samples.catalog_mut().remove_tag(path, tag);
            } else {
                match self.browser.samples.catalog_mut().add_tag(path, tag) {
                    Ok(changed) => any_changed |= changed,
                    Err(err) => {
                        self.browser.samples.catalog = snapshot;
                        return Err(err);
                    }
                }
            }
        }
        if any_changed {
            self.browser.samples.invalidate_visible();
            self.browser.samples.status = None;
            self.persist_sample_catalog(cx);
        }
        Ok(any_changed)
    }

    pub(super) fn toggle_sample_collection(
        &mut self,
        path: &std::path::Path,
        collection: &str,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        self.require_sample_catalog(cx)?;
        let assigned = self
            .browser
            .samples
            .catalog
            .collection_members(collection)
            .is_some_and(|members| members.contains(path));
        let changed = if assigned {
            self.browser
                .samples
                .catalog_mut()
                .remove_from_collection(collection, path)
        } else {
            self.browser
                .samples
                .catalog_mut()
                .add_to_collection(collection, path)?
        };
        if changed {
            self.browser.samples.invalidate_visible();
            self.browser.samples.status = None;
            self.persist_sample_catalog(cx);
        }
        Ok(changed)
    }

    pub(super) fn add_sample_to_collection(
        &mut self,
        path: &std::path::Path,
        collection_index: usize,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        self.require_sample_catalog(cx)?;
        let Some(collection) = self.browser.layout.collection_name(collection_index) else {
            return Err("collection not found");
        };
        // Only this exact spelling was already validated. Path equality alone
        // also matches alternate spellings that can exceed the encoded limit.
        if self
            .browser
            .samples
            .catalog
            .collection_members(collection)
            .and_then(|members| members.get(path))
            .is_some_and(|stored| stored.as_os_str() == path.as_os_str())
        {
            return Ok(false);
        }
        let changed = self
            .browser
            .samples
            .catalog_mut()
            .add_to_collection(collection, path)?;
        if changed {
            self.browser.samples.invalidate_visible();
            self.browser.samples.status = None;
            self.persist_sample_catalog(cx);
        }
        Ok(changed)
    }

    pub(super) fn add_device_to_collection(
        &mut self,
        class: hex_engine::NativeDeviceClass,
        type_id: hex_lattice_contract::DeviceTypeId,
        collection_index: usize,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        let key =
            layout::collection_device_key(class, type_id).ok_or("invalid device identifier")?;
        let Some(item) = self.browser.layout.collections.get_mut(collection_index) else {
            return Err("collection not found");
        };
        if item.devices.contains(&key) {
            return Ok(false);
        }
        if item.devices.len() >= hex_preferences::MAX_COLLECTION_DEVICES {
            return Err("collection device limit reached");
        }
        item.devices.push(key);
        self.sync_sidebar_preferences_and_save(cx);
        Ok(true)
    }

    pub(super) fn toggle_device_collection(
        &mut self,
        class: hex_engine::NativeDeviceClass,
        type_id: hex_lattice_contract::DeviceTypeId,
        collection_index: usize,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        let key =
            layout::collection_device_key(class, type_id).ok_or("invalid device identifier")?;
        let Some(item) = self.browser.layout.collections.get_mut(collection_index) else {
            return Err("collection not found");
        };
        if let Some(pos) = item.devices.iter().position(|existing| existing == &key) {
            item.devices.remove(pos);
            self.sync_sidebar_preferences_and_save(cx);
            return Ok(true);
        }
        if item.devices.len() >= hex_preferences::MAX_COLLECTION_DEVICES {
            return Err("collection device limit reached");
        }
        item.devices.push(key);
        self.sync_sidebar_preferences_and_save(cx);
        Ok(true)
    }

    pub(super) fn add_plugin_to_collection(
        &mut self,
        module: PathBuf,
        cid: [u8; 16],
        collection_index: usize,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        let entry = hex_preferences::BrowserCollectionPlugin { module, cid };
        let Some(item) = self.browser.layout.collections.get_mut(collection_index) else {
            return Err("collection not found");
        };
        if item.plugins.contains(&entry) {
            return Ok(false);
        }
        if item.plugins.len() >= hex_preferences::MAX_COLLECTION_DEVICES {
            return Err("collection plugin limit reached");
        }
        Arc::make_mut(&mut item.plugins).push(entry);
        self.sync_sidebar_preferences_and_save(cx);
        Ok(true)
    }

    pub(super) fn toggle_plugin_collection(
        &mut self,
        module: PathBuf,
        cid: [u8; 16],
        collection_index: usize,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        let entry = hex_preferences::BrowserCollectionPlugin { module, cid };
        let Some(item) = self.browser.layout.collections.get_mut(collection_index) else {
            return Err("collection not found");
        };
        if let Some(pos) = item.plugins.iter().position(|existing| existing == &entry) {
            Arc::make_mut(&mut item.plugins).remove(pos);
            self.sync_sidebar_preferences_and_save(cx);
            return Ok(true);
        }
        if item.plugins.len() >= hex_preferences::MAX_COLLECTION_DEVICES {
            return Err("collection plugin limit reached");
        }
        Arc::make_mut(&mut item.plugins).push(entry);
        self.sync_sidebar_preferences_and_save(cx);
        Ok(true)
    }

    /// Returns `(available, missing)` counts across samples, native devices,
    /// and scanned VST3 plugins in the collection at `index`.
    pub(super) fn collection_item_counts(&self, index: usize) -> (usize, usize) {
        let Some(item) = self.browser.layout.collections.get(index) else {
            return (0, 0);
        };
        let (sample_avail, sample_miss) = self.browser.samples.collection_counts(&item.name);
        let (device_avail, device_miss) = if item.devices.is_empty() {
            (0, 0)
        } else if let Some(Ok(catalog)) = self.browser.device_catalog.as_ref() {
            let avail = layout::available_collection_devices(&item.devices, catalog);
            (avail, item.devices.len().saturating_sub(avail))
        } else {
            (0, item.devices.len())
        };
        let plugin_avail = self
            .browser
            .plugins
            .available_collection_plugins(&item.plugins);
        let plugin_miss = item.plugins.len() - plugin_avail;
        (
            sample_avail + device_avail + plugin_avail,
            sample_miss + device_miss + plugin_miss,
        )
    }

    pub(super) fn create_browser_collection(
        &mut self,
        name: &str,
        color: hex_project::ElementColor,
        cx: &mut Context<Self>,
    ) -> Result<usize, &'static str> {
        self.require_sample_catalog(cx)?;
        let normalized = name.trim().to_lowercase();
        if normalized.is_empty()
            || normalized.len() > hex_preferences::MAX_COLLECTION_NAME_BYTES
            || normalized.chars().any(char::is_control)
        {
            return Err("invalid collection name");
        }
        if self
            .browser
            .layout
            .collections
            .iter()
            .any(|item| item.name.as_ref() == normalized)
        {
            return Err("collection already exists");
        }
        if self.browser.layout.collections.len() >= layout::MAX_EDITABLE_COLLECTIONS {
            return Err("maximum of 8 collections reached");
        }
        self.browser
            .samples
            .catalog_mut()
            .create_collection(&normalized)?;
        self.browser
            .layout
            .collections
            .push(layout::CollectionItem {
                name: normalized.into(),
                color,
                enabled: true,
                devices: Vec::new(),
                plugins: Arc::default(),
            });
        let index = self.browser.layout.collections.len() - 1;
        self.browser.samples.invalidate_visible();
        self.persist_sample_catalog(cx);
        self.sync_sidebar_preferences_and_save(cx);
        Ok(index)
    }

    pub(super) fn set_browser_collection_enabled(
        &mut self,
        index: usize,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(item) = self.browser.layout.collections.get_mut(index) else {
            return false;
        };
        if item.enabled == enabled {
            return false;
        }
        item.enabled = enabled;
        self.reconcile_browser_source_visibility(cx);
        self.sync_sidebar_preferences_and_save(cx);
        true
    }

    pub(super) fn rename_browser_collection(
        &mut self,
        index: usize,
        new_name: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        self.require_sample_catalog(cx)?;
        let Some(current) = self.browser.layout.collections.get(index) else {
            return Err("collection not found");
        };
        let old_name = current.name.clone();
        let normalized = new_name.trim().to_lowercase();
        if normalized.is_empty()
            || normalized.len() > hex_preferences::MAX_COLLECTION_NAME_BYTES
            || normalized.chars().any(char::is_control)
        {
            return Err("invalid collection name");
        }
        if normalized == old_name.as_ref() {
            return Ok(());
        }
        if self
            .browser
            .layout
            .collections
            .iter()
            .enumerate()
            .any(|(i, item)| i != index && item.name.as_ref() == normalized)
        {
            return Err("collection already exists");
        }
        if self
            .browser
            .samples
            .catalog
            .collection_members(&old_name)
            .is_some()
        {
            self.browser
                .samples
                .catalog_mut()
                .rename_collection(&old_name, &normalized)?;
        }
        if let Some(item) = self.browser.layout.collections.get_mut(index) {
            item.name = normalized.into();
        }
        self.browser.samples.invalidate_visible();
        self.persist_sample_catalog(cx);
        self.sync_sidebar_preferences_and_save(cx);
        Ok(())
    }

    pub(super) fn recolor_browser_collection(
        &mut self,
        index: usize,
        color: hex_project::ElementColor,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(item) = self.browser.layout.collections.get_mut(index) else {
            return false;
        };
        if item.color == color {
            return false;
        }
        item.color = color;
        self.sync_sidebar_preferences_and_save(cx);
        true
    }

    pub(super) fn reorder_browser_collection(
        &mut self,
        from: usize,
        to: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        let len = self.browser.layout.collections.len();
        if from >= len || to >= len || from == to {
            return false;
        }
        let item = self.browser.layout.collections.remove(from);
        self.browser.layout.collections.insert(to, item);
        for section in
            std::iter::once(&mut self.browser.section).chain(self.browser.history.sections_mut())
        {
            if let BrowserSection::Collection(index) = section {
                if *index == from {
                    *index = to;
                } else if from < *index && *index <= to {
                    *index -= 1;
                } else if to <= *index && *index < from {
                    *index += 1;
                }
            }
        }
        self.sync_sidebar_preferences_and_save(cx);
        true
    }

    pub(super) fn delete_browser_collection(
        &mut self,
        index: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.require_sample_catalog(cx).is_err() {
            return false;
        }
        if index >= self.browser.layout.collections.len() {
            return false;
        }
        let deleting_active = self.browser.section == BrowserSection::Collection(index);
        if deleting_active {
            self.checkpoint_browser_history(cx);
        }
        self.browser.history.remove_collection(index);
        let removed = self.browser.layout.collections.remove(index);
        self.browser
            .samples
            .catalog_mut()
            .delete_collection(&removed.name);
        if deleting_active {
            self.cancel_browser_sample_playback();
            let fallback = self.browser.layout.first_visible_section();
            self.apply_browser_source(fallback, cx);
            self.record_browser_location(cx);
        } else if let BrowserSection::Collection(active) = &mut self.browser.section
            && *active > index
        {
            *active -= 1;
        }
        self.browser.samples.invalidate_visible();
        self.persist_sample_catalog(cx);
        self.sync_sidebar_preferences_and_save(cx);
        true
    }

    pub(super) fn sample_results_count_text(&self, cx: &App) -> String {
        let count = self.browser_visible_entries(cx).len();
        let samples = &self.browser.samples;
        let progress = samples
            .in_flight
            .then(|| samples.progress.load(Ordering::Relaxed));
        samples
            .results_mode(self.browser.search.read(cx).text())
            .count_label(count, progress)
    }

    pub(super) fn sample_filters(&self, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let control = self.browser_random_button(cx);
        let mut content = div().flex().flex_col().flex_shrink_0().child(
            div()
                .h(px(23.0))
                .px_1()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                        .child(theme::text(self.sample_results_count_text(cx))),
                )
                .child(self.browser_icon(
                    "+",
                    "add sample folder",
                    |view, _, cx| {
                        view.browser.results_focused = false;
                        view.open_browser_folder(cx);
                    },
                    cx,
                ))
                .child(control),
        );
        let mut filters = div().flex().flex_wrap().px_1().gap_1();
        for (index, source) in std::iter::once(None)
            .chain(self.sample_roots().into_iter().map(Some))
            .enumerate()
        {
            let selected = source.as_ref().map_or(BrowserSection::Samples, |path| {
                BrowserSection::Place(path.clone())
            });
            let active = self.browser.section == selected;
            let label = source.as_ref().map_or_else(
                || "all folders".to_owned(),
                |path| {
                    path.file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy()
                        .into_owned()
                },
            );
            filters = filters.child(
                div()
                    .id(("sample-source", index))
                    .max_w(px(120.0))
                    .overflow_hidden()
                    .text_ellipsis()
                    .line_clamp(1)
                    .h(px(22.0))
                    .px_1()
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(active_theme.color(if active {
                        theme::PaletteRole::Secondary
                    } else {
                        theme::PaletteRole::Muted
                    })))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _, cx| {
                            view.select_browser_source(selected.clone(), cx);
                            cx.notify();
                        }),
                    )
                    .child(theme::text(label)),
            );
        }
        content = content.child(filters);
        if !self.browser.samples.permission_denied_roots.is_empty() {
            let roots = &self.browser.samples.permission_denied_roots;
            let headline = if roots.len() == 1 {
                format!(
                    "folder access needed · {}",
                    permission_folder_label(&roots[0])
                )
            } else {
                format!("folder access needed · {} folders", roots.len())
            };
            content = content.child(self.browser_permission_recovery_card(
                PermissionCardSpec {
                    card_selector: "browser-sample-permission-card",
                    open_settings_id: "browser-sample-open-settings",
                    retry_id: "browser-sample-retry-access",
                    headline,
                    detail: permission_recovery_detail(),
                    retry_directory: None,
                    dismiss_id: None,
                },
                cx,
            ));
        } else if !self.browser.samples.permission_denied_subdirs.is_empty()
            && self.browser.samples.permission_denied_subdirs
                != self.browser.samples.dismissed_permission_subdirs
        {
            let count = self.browser.samples.permission_denied_subdirs.len();
            let headline = if count == 1 {
                "1 protected subfolder skipped".to_owned()
            } else {
                format!("{count} protected subfolders skipped")
            };
            content = content.child(self.browser_permission_recovery_card(
                PermissionCardSpec {
                    card_selector: "browser-sample-subdir-permission-notice",
                    open_settings_id: "browser-sample-open-settings",
                    retry_id: "browser-sample-retry-access",
                    headline,
                    detail: permission_recovery_detail(),
                    retry_directory: None,
                    dismiss_id: Some("browser-sample-dismiss-subdir-notice"),
                },
                cx,
            ));
        }
        if let Some(status) = self.browser.samples.status.as_ref() {
            content = content.child(
                div()
                    .px_1()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text(status)),
            );
        }
        content
    }

    pub(super) fn open_folder_access_settings(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            cx.open_url(MACOS_FILES_AND_FOLDERS_SETTINGS_URL);
            self.status = "opened system settings · privacy & security".into();
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.status = "check folder read permissions in your system settings".into();
        }
        cx.notify();
    }

    pub(super) fn retry_browser_folder_access(
        &mut self,
        retry_directory: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.browser.samples.dismissed_permission_subdirs.clear();
        self.refresh_sample_catalog(cx);
        if let Some(directory) = retry_directory {
            self.request_browser_scan(directory, cx);
        }
        self.status = "retrying folder access…".into();
        cx.notify();
    }

    pub(super) fn dismiss_sample_subdir_permission_notice(&mut self, cx: &mut Context<Self>) {
        self.browser.samples.dismissed_permission_subdirs =
            self.browser.samples.permission_denied_subdirs.clone();
        cx.notify();
    }

    pub(super) fn browser_folder_permission_card(
        &self,
        directory: &std::path::Path,
        cx: &mut Context<Self>,
    ) -> Div {
        let headline = format!(
            "folder access needed · {}",
            permission_folder_label(directory)
        );
        self.browser_permission_recovery_card(
            PermissionCardSpec {
                card_selector: "browser-folder-permission-card",
                open_settings_id: "browser-folder-open-settings",
                retry_id: "browser-folder-retry-access",
                headline,
                detail: permission_recovery_detail(),
                retry_directory: Some(directory.to_path_buf()),
                dismiss_id: None,
            },
            cx,
        )
    }

    pub(super) fn browser_permission_recovery_card(
        &self,
        spec: PermissionCardSpec,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let PermissionCardSpec {
            card_selector,
            open_settings_id,
            retry_id,
            headline,
            detail,
            retry_directory,
            dismiss_id,
        } = spec;
        let mut header = div().flex().items_center().gap_1().child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                .child(theme::text(headline)),
        );
        if let Some(dismiss_id) = dismiss_id {
            header = header.child(
                div()
                    .id(dismiss_id)
                    .debug_selector(move || dismiss_id.to_owned())
                    .w(px(16.0))
                    .h(px(16.0))
                    .rounded(px(3.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .hover(move |style| {
                        style
                            .bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
                            .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, _, cx| {
                            view.dismiss_sample_subdir_permission_notice(cx);
                        }),
                    )
                    .child(theme::text("×")),
            );
        }
        let mut actions = div().flex().flex_wrap().items_center().gap_1().pt_1();
        #[cfg(target_os = "macos")]
        {
            actions = actions.child(
                div()
                    .id(open_settings_id)
                    .debug_selector(move || open_settings_id.to_owned())
                    .h(px(20.0))
                    .px_2()
                    .rounded(px(3.0))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
                    .hover(move |style| {
                        style.bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
                    })
                    .border_1()
                    .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Secondary)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, _, cx| {
                            view.open_folder_access_settings(cx);
                        }),
                    )
                    .child(theme::text("open settings")),
            );
        }
        #[cfg(not(target_os = "macos"))]
        let _ = open_settings_id;
        actions = actions.child(
            div()
                .id(retry_id)
                .debug_selector(move || retry_id.to_owned())
                .h(px(20.0))
                .px_2()
                .rounded(px(3.0))
                .flex()
                .items_center()
                .cursor_pointer()
                .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
                .hover(move |style| style.bg(rgb(active_theme.color(theme::PaletteRole::Hover))))
                .border_1()
                .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                .text_xs()
                .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, _, cx| {
                        view.retry_browser_folder_access(retry_directory.clone(), cx);
                    }),
                )
                .child(theme::text("retry")),
        );
        div()
            .debug_selector(move || card_selector.to_owned())
            .mx_1()
            .my_1()
            .p_2()
            .rounded(px(4.0))
            .bg(rgb(active_theme.color(theme::PaletteRole::Raised)))
            .border_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .flex()
            .flex_col()
            .gap_1()
            .child(header)
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text(detail)),
            )
            .child(actions)
    }
}
