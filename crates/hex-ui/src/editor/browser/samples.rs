//! Sample catalog worker coordination and compact source filters.
use super::*;
use hex_library::catalog::{SampleCatalog, ScanControl, scan_samples_with};
use std::sync::atomic::{AtomicBool, Ordering};

mod persistence;
mod state;
pub(super) use state::{
    CUSTOM_TAG_GROUP, DurationFilter, ResultsMode, SampleBrowser, TAG_GROUP_COUNT,
};
mod collections_and_ui;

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

    /// Re-key moved sample metadata before rescanning. A scan already in flight
    /// captured the old paths and must not publish over the move.
    pub(super) fn relocate_catalog_entry(
        &mut self,
        source: &std::path::Path,
        destination: &std::path::Path,
        folder: bool,
    ) {
        if let Some((_, cancel)) = &self.browser.samples.scanning {
            cancel.store(true, Ordering::Relaxed);
        }
        let catalog = self.browser.samples.catalog_mut();
        if folder {
            catalog.relocate_root(source, destination);
        } else {
            catalog.relocate_file(source, destination);
        }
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

    #[cfg_attr(not(all(test, feature = "ui-test-support")), allow(dead_code))]
    pub(super) fn add_sample_tag(
        &mut self,
        path: &std::path::Path,
        tag: &str,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        self.bulk_add_browser_targets_tag(&[BrowserTagTarget::Path(path.to_path_buf())], tag, cx)
    }

    #[cfg_attr(not(all(test, feature = "ui-test-support")), allow(dead_code))]
    pub(super) fn remove_sample_tag(
        &mut self,
        path: &std::path::Path,
        tag: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        self.bulk_remove_browser_targets_tag(&[BrowserTagTarget::Path(path.to_path_buf())], tag, cx)
    }

    pub(super) fn tags_for_browser_target(
        &self,
        target: &BrowserTagTarget,
    ) -> Option<&std::collections::BTreeSet<String>> {
        match target {
            BrowserTagTarget::Path(path) => self.browser.samples.catalog.tags_for(path),
            BrowserTagTarget::Item(key) => self.browser.samples.catalog.tags_for_item(key),
        }
    }

    /// Atomic bulk tag update across one or more universal browser targets
    /// (audio samples, folders, presets, packages, projects, native devices, or plug-ins).
    /// If every target already carries `tag`, removes it from all; otherwise assigns it to all.
    pub(super) fn bulk_toggle_browser_targets_tag(
        &mut self,
        targets: &[BrowserTagTarget],
        tag: &str,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        self.require_sample_catalog(cx)?;
        if targets.is_empty() {
            return Ok(false);
        }
        let normalized = tag.trim().to_lowercase();
        let all_assigned = targets.iter().all(|target| {
            self.tags_for_browser_target(target)
                .is_some_and(|set| set.contains(&normalized))
        });
        let snapshot = Arc::clone(&self.browser.samples.catalog);
        let mut any_changed = false;
        for target in targets {
            let result = match (all_assigned, target) {
                (true, BrowserTagTarget::Path(path)) => {
                    Ok(self.browser.samples.catalog_mut().remove_tag(path, tag))
                }
                (true, BrowserTagTarget::Item(key)) => {
                    Ok(self.browser.samples.catalog_mut().remove_item_tag(key, tag))
                }
                (false, BrowserTagTarget::Path(path)) => {
                    self.browser.samples.catalog_mut().add_tag(path, tag)
                }
                (false, BrowserTagTarget::Item(key)) => {
                    self.browser.samples.catalog_mut().add_item_tag(key, tag)
                }
            };
            match result {
                Ok(changed) => any_changed |= changed,
                Err(err) => {
                    self.browser.samples.catalog = snapshot;
                    return Err(err);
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

    pub(super) fn bulk_add_browser_targets_tag(
        &mut self,
        targets: &[BrowserTagTarget],
        tag: &str,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        self.require_sample_catalog(cx)?;
        if targets.is_empty() {
            return Ok(false);
        }
        let snapshot = Arc::clone(&self.browser.samples.catalog);
        let mut any_changed = false;
        for target in targets {
            let result = match target {
                BrowserTagTarget::Path(path) => {
                    self.browser.samples.catalog_mut().add_tag(path, tag)
                }
                BrowserTagTarget::Item(key) => {
                    self.browser.samples.catalog_mut().add_item_tag(key, tag)
                }
            };
            match result {
                Ok(changed) => any_changed |= changed,
                Err(err) => {
                    self.browser.samples.catalog = snapshot;
                    return Err(err);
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

    pub(super) fn bulk_remove_browser_targets_tag(
        &mut self,
        targets: &[BrowserTagTarget],
        tag: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.require_sample_catalog(cx).is_err() || targets.is_empty() {
            return false;
        }
        let mut any_changed = false;
        for target in targets {
            any_changed |= match target {
                BrowserTagTarget::Path(path) => {
                    self.browser.samples.catalog_mut().remove_tag(path, tag)
                }
                BrowserTagTarget::Item(key) => {
                    self.browser.samples.catalog_mut().remove_item_tag(key, tag)
                }
            };
        }
        if any_changed {
            self.browser.samples.invalidate_visible();
            self.browser.samples.status = None;
            self.persist_sample_catalog(cx);
        }
        any_changed
    }

    pub(super) fn define_browser_tag(
        &mut self,
        name: &str,
        parent: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        self.require_sample_catalog(cx)?;
        let changed = self
            .browser
            .samples
            .catalog_mut()
            .define_tag(name, parent)?;
        if changed {
            self.browser.samples.invalidate_visible();
            self.browser.samples.status = None;
            self.persist_sample_catalog(cx);
        }
        Ok(changed)
    }

    pub(super) fn rename_browser_tag(
        &mut self,
        old: &str,
        new: &str,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        self.require_sample_catalog(cx)?;
        let old_norm = old.trim().to_lowercase();
        let new_norm = new.trim().to_lowercase();
        let changed = self
            .browser
            .samples
            .catalog_mut()
            .rename_tag(&old_norm, &new_norm)?;
        if changed {
            self.browser.samples.rename_active_tag(&old_norm, &new_norm);
            self.browser.samples.status = None;
            self.persist_sample_catalog(cx);
        }
        Ok(changed)
    }

    pub(super) fn merge_browser_tag(
        &mut self,
        source: &str,
        target: &str,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        self.require_sample_catalog(cx)?;
        let src_norm = source.trim().to_lowercase();
        let dst_norm = target.trim().to_lowercase();
        let changed = self
            .browser
            .samples
            .catalog_mut()
            .merge_tag(&src_norm, &dst_norm)?;
        if changed {
            self.browser.samples.rename_active_tag(&src_norm, &dst_norm);
            self.browser.samples.status = None;
            self.persist_sample_catalog(cx);
        }
        Ok(changed)
    }

    pub(super) fn delete_browser_tag(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        if self.require_sample_catalog(cx).is_err() {
            return false;
        }
        let norm = name.trim().to_lowercase();
        let changed = self.browser.samples.catalog_mut().delete_tag(&norm);
        if changed {
            self.browser.samples.remove_active_tag(&norm);
            self.browser.samples.status = None;
            self.persist_sample_catalog(cx);
        }
        changed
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
        let targets: Vec<_> = paths.iter().cloned().map(BrowserTagTarget::Path).collect();
        self.bulk_toggle_browser_targets_tag(&targets, tag, cx)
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
}
