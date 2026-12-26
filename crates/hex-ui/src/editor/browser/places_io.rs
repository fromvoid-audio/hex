//! Browser places persistence, reconciliation, source selection, and directory scan requests.
use super::*;

const SAVING_PLACES: &str = "saving browser places…";

impl EditorView {
    pub(in crate::editor) fn browser_scan_initial(&mut self, cx: &mut Context<Self>) {
        self.start_browser_places_load(cx);
        self.request_browser_scan(self.browser.directory.clone(), cx);
        self.start_sample_catalog(cx);
        self.start_plugin_catalog(cx);
    }

    pub(in crate::editor) fn start_browser_places_load(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.browser.preferences_path.clone() else {
            self.browser.preferences_loading = false;
            self.browser.preferences_writable = false;
            self.browser.places_status =
                Some("browser preferences unavailable · home directory is unset".into());
            return;
        };
        #[cfg(test)]
        let test_environment = std::sync::Arc::clone(&self.test_environment);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _test_environment = test_environment;
                    (
                        hex_preferences::load(&path),
                        hex_preferences::browser_ratings::Ratings::load(
                            &path.with_file_name("browser-ratings.json"),
                        ),
                    )
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.browser_places_loaded(result.0, cx);
                view.ratings_loaded(result.1, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn browser_places_loaded(
        &mut self,
        loaded: Result<BrowserPlaces, hex_preferences::PreferencesError>,
        cx: &mut Context<Self>,
    ) {
        self.browser.preferences_loading = false;
        match loaded {
            Err(error) => {
                self.browser.preferences_writable = false;
                self.browser.places_status =
                    Some(places_error("could not load browser places", &error));
            }
            Ok(loaded) => {
                self.browser.layout.apply_preferences(&loaded);
                self.browser.source_preferences = loaded.clone();
                self.browser.place_icons = loaded
                    .icon_assignments()
                    .map(|(path, id)| (path.to_owned(), id.to_owned()))
                    .collect();
                if self
                    .browser
                    .place_icons
                    .values()
                    .any(|id| !place_icons::known(id))
                    || [BrowserBuiltin::Home, BrowserBuiltin::Music]
                        .into_iter()
                        .filter_map(|source| loaded.builtin_icon(source))
                        .any(|id| !place_icons::known(id))
                    || hex_preferences::BrowserSidebarSection::ALL
                        .into_iter()
                        .filter_map(|section| loaded.sidebar_section_icon(section))
                        .any(|id| !place_icons::known(id))
                {
                    self.browser.places_status =
                        Some("some place icons unavailable · showing folder".into());
                }
                let additions = loaded
                    .additional()
                    .iter()
                    .filter(|path| !self.browser.places.contains(path))
                    .cloned()
                    .collect::<Vec<_>>();
                self.browser.places.extend(additions);
                if self.browser.preferences_dirty {
                    self.browser.preferences_dirty = false;
                    self.queue_browser_places_save(cx);
                }
            }
        }
        self.reconcile_browser_source_visibility(cx);
        if self.browser.section == BrowserSection::Projects && self.projects_folder().is_some() {
            self.apply_browser_source(BrowserSection::Projects, cx);
        }
        self.refresh_sample_catalog(cx);
    }

    pub(in crate::editor) fn queue_browser_places_save(&mut self, cx: &mut Context<Self>) {
        if self.browser.preferences_loading {
            self.browser.preferences_dirty = true;
            self.browser.places_status = Some(SAVING_PLACES.into());
            return;
        }
        if !self.browser.preferences_writable {
            return;
        }
        let additional = self
            .browser
            .places
            .iter()
            .filter(|path| **path != self.browser.home && **path != self.browser.music)
            .cloned();
        let places = BrowserPlaces::new(additional).and_then(|mut places| {
            places.copy_project_stages_from(&self.browser.source_preferences);
            places.set_include_project_bpm(self.include_project_bpm());
            places.set_projects_folder(self.projects_folder().map(PathBuf::from))?;
            places.set_vst3_scan_sources(
                self.browser.source_preferences.vst3_scan_sources().clone(),
            )?;
            for source in [
                BrowserBuiltin::Music,
                BrowserBuiltin::Home,
                BrowserBuiltin::Samples,
            ] {
                places.set_builtin_icon(
                    source,
                    self.browser.source_preferences.builtin_icon(source),
                )?;
                places.set_builtin_hidden(
                    source,
                    self.browser.source_preferences.builtin_hidden(source),
                );
            }
            let hidden = places
                .additional()
                .iter()
                .filter(|path| self.browser.source_preferences.place_hidden(path))
                .cloned()
                .collect::<Vec<_>>();
            for path in hidden {
                places.set_place_hidden(&path, true)?;
            }
            for (path, id) in &self.browser.place_icons {
                if places.additional().contains(path) {
                    places.set_icon(path, Some(id))?;
                }
            }
            self.browser.layout.write_preferences(&mut places)?;
            Ok(places)
        });
        match places {
            Ok(places) => {
                self.browser.source_preferences = places.clone();
                self.browser.pending_places_save = Some(places);
                self.browser.places_status = Some(SAVING_PLACES.into());
                self.start_browser_places_save(cx);
            }
            Err(error) => {
                self.browser.places_status =
                    Some(places_error("could not save browser places", &error));
            }
        }
    }

    pub(super) fn sync_sidebar_preferences_and_save(&mut self, cx: &mut Context<Self>) {
        if self.browser.preferences_loading
            || !self.browser.preferences_writable
            || self.browser.preferences_path.is_none()
        {
            return;
        }
        self.queue_browser_places_save(cx);
    }

    pub(super) fn start_browser_places_save(&mut self, cx: &mut Context<Self>) {
        if self.browser.places_save_in_flight || self.browser.preferences_loading {
            return;
        }
        let Some(places) = self.browser.pending_places_save.take() else {
            return;
        };
        let Some(path) = self.browser.preferences_path.clone() else {
            self.browser.preferences_writable = false;
            self.browser.places_status =
                Some("browser preferences unavailable · home directory is unset".into());
            return;
        };
        self.browser.places_save_in_flight = true;
        #[cfg(test)]
        let test_environment = std::sync::Arc::clone(&self.test_environment);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _test_environment = test_environment;
                    hex_preferences::save(&path, &places)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.browser_places_saved(result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn browser_places_saved(
        &mut self,
        result: Result<(), hex_preferences::PreferencesError>,
        cx: &mut Context<Self>,
    ) {
        self.browser.places_save_in_flight = false;
        let error = result
            .err()
            .map(|error| places_error("could not save browser places", &error));
        if self.browser.pending_places_save.is_some() {
            // A queued save supersedes the data, not the user's notice: show
            // the failure now and keep the latest one until it is reported.
            if let Some(error) = error {
                self.browser.places_status = Some(error.clone());
                self.browser.unreported_places_save_error = Some(error);
            }
            self.start_browser_places_save(cx);
            return;
        }
        let earlier = self.browser.unreported_places_save_error.take();
        self.browser.places_status = Some(match (error, earlier) {
            (Some(error), _) => error,
            (None, Some(earlier)) => format!("{earlier} · a later save succeeded"),
            (None, None) if self.browser.places_status.as_deref() == Some(SAVING_PLACES) => {
                "browser places saved".into()
            }
            // An ordinary success must not overwrite a newer navigation or error notice.
            (None, None) => return,
        });
    }

    pub(in crate::editor) fn include_project_bpm(&self) -> bool {
        self.browser.source_preferences.include_project_bpm()
    }

    pub(in crate::editor) fn toggle_project_bpm(&mut self, cx: &mut Context<Self>) {
        if self.browser.preferences_loading || !self.browser.preferences_writable {
            self.error = Some("project naming settings unavailable".into());
        } else {
            self.browser
                .source_preferences
                .set_include_project_bpm(!self.include_project_bpm());
            self.queue_browser_places_save(cx);
        }
        cx.notify();
    }

    pub(in crate::editor) fn projects_folder(&self) -> Option<&std::path::Path> {
        self.browser.source_preferences.projects_folder()
    }

    pub(in crate::editor) fn set_projects_folder(
        &mut self,
        folder: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if self.browser.preferences_loading || !self.browser.preferences_writable {
            self.error = Some("browser settings unavailable".into());
        } else if let Err(error) = self.browser.source_preferences.set_projects_folder(folder) {
            self.error = Some(places_error("could not set projects folder", &error).into());
        } else {
            self.queue_browser_places_save(cx);
            if self.browser.section == BrowserSection::Projects {
                self.apply_browser_source(BrowserSection::Projects, cx);
            }
        }
        cx.notify();
    }

    pub(in crate::editor) fn choose_projects_folder(&mut self, cx: &mut Context<Self>) {
        let response = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("choose projects folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = response.await;
            let _ = this.update(cx, |view, cx| match result {
                Ok(Ok(Some(mut paths))) if !paths.is_empty() => {
                    view.set_projects_folder(paths.pop(), cx)
                }
                Ok(Ok(_)) => {}
                _ => {
                    view.error = Some("could not choose projects folder".into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn select_browser_source(&mut self, source: BrowserSection, cx: &mut Context<Self>) {
        self.checkpoint_browser_history(cx);
        self.apply_browser_source(source, cx);
        self.record_browser_location(cx);
    }

    pub(super) fn apply_browser_source(&mut self, source: BrowserSection, cx: &mut Context<Self>) {
        self.browser.expansion = None;
        self.browser.scans.generation = self.browser.scans.generation.saturating_add(1);
        self.browser.scans.pending = None;
        self.browser.loading = false;
        self.browser.error = None;
        self.browser.error_permission_denied = false;
        self.browser.tree.source_changed();
        self.browser.file_name = None;
        self.browser.remap = None;
        self.browser.section = source;
        self.reset_browser_results();
        match &self.browser.section {
            BrowserSection::Place(path) => self.request_browser_scan(path.clone(), cx),
            BrowserSection::Instruments => self.request_browser_scan(self.library_folder(), cx),
            BrowserSection::All | BrowserSection::Projects => {
                if self.browser.section == BrowserSection::Projects
                    && let Some(path) = self.projects_folder()
                {
                    self.request_browser_scan(path.to_owned(), cx);
                } else if self
                    .browser
                    .listing
                    .as_ref()
                    .is_none_or(|listing| listing.directory != self.browser.directory)
                {
                    self.request_browser_scan(self.browser.directory.clone(), cx);
                }
            }
            _ => {}
        }
    }

    pub(super) fn reconcile_browser_source(&mut self, cx: &mut Context<Self>) {
        if matches!(&self.browser.section, BrowserSection::Place(path) if !self.browser.places.contains(path))
        {
            let roots = self.sample_roots();
            self.browser.samples.catalog_mut().retain_roots(&roots);
            self.browser.samples.invalidate_visible();
            self.select_browser_source(BrowserSection::Samples, cx);
            self.refresh_sample_catalog(cx);
            self.browser.places_status = Some("selected place removed · showing samples".into());
        }
    }

    pub(super) fn request_browser_scan(&mut self, directory: PathBuf, cx: &mut Context<Self>) {
        self.browser.expansion = None;
        if directory != self.browser.directory {
            self.browser.file_name = None;
            self.reset_browser_results();
        }
        if matches!(self.browser.section, BrowserSection::Place(_)) {
            // Retain identity privately while unavailable rows are hidden. Query/source
            // changes clear this snapshot through reset_browser_results.
            if !self.browser.loading {
                self.browser.pending_selection = self.browser_selected_item(cx);
            }
            // A random pick under a collapsed folder is not a validated row.
            self.browser.random_context_sample = None;
            if self.browser.playback_path.is_some() || self.browser.playback_pending.is_some() {
                self.cancel_browser_sample_playback();
                self.status = "sample preview stopped".into();
            }
        }
        let start = self.browser.scans.request(directory.clone());
        self.browser.directory = directory.clone();
        self.browser.error = None;
        self.browser.error_permission_denied = false;
        self.browser.loading = true;
        if let Some(request) = start {
            self.start_browser_scan(request, cx);
        }
    }

    pub(super) fn reset_browser_results(&mut self) {
        self.reset_replacement_choice();
        self.browser.pending_selection = None;
        if self.browser.playback_output.is_some() {
            self.cancel_browser_sample_playback();
            self.status = "sample preview stopped".into();
        }
        self.browser.reset_results();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn preferences_path_rejects_missing_or_empty_home_and_stays_under_home() {
        assert_eq!(preferences_path_for_home(None), None);
        assert_eq!(preferences_path_for_home(Some(Path::new(""))), None);
        let path = preferences_path_for_home(Some(Path::new("/Users/tester"))).unwrap();
        assert!(path.starts_with("/Users/tester"));
    }
}
