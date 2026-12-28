//! Browser panel frame, scan lifecycle, toolbar buttons, and project opening.
mod content;
mod drag_ghost;
mod rows;

use super::*;

impl EditorView {
    pub(super) fn start_browser_scan(&mut self, request: ScanRequest, cx: &mut Context<Self>) {
        #[cfg(test)]
        let test_environment = std::sync::Arc::clone(&self.test_environment);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let path_for_scan = request.directory.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _test_environment = test_environment;
                    scan_directory(path_for_scan)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.browser_scan_finished(request, result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn browser_scan_finished(
        &mut self,
        request: ScanRequest,
        result: Result<DirectoryListing, ScanError>,
        cx: &mut Context<Self>,
    ) {
        let (is_current, pending) = self.browser.scans.complete(request.generation);
        let mut next = pending;
        if is_current {
            let selection = if self.browser.loading
                && matches!(self.browser.section, BrowserSection::Place(_))
            {
                self.browser.pending_selection.take()
            } else {
                self.browser_selected_item(cx)
            };
            self.browser.samples.invalidate_listing();
            match result {
                Ok(listing) => {
                    self.browser.listing = Some(listing);
                    self.browser.error = None;
                    self.browser.error_permission_denied = false;
                    self.browser.loading = false;
                }
                Err(ScanError::ReadDirectory { source, .. })
                    if self.browser.section == BrowserSection::Instruments
                        && source.kind() == std::io::ErrorKind::NotFound =>
                {
                    // Devices has no library folder until the first save.
                    self.browser.listing = None;
                    self.browser.loading = false;
                }
                Err(_)
                    if !matches!(self.browser.section, BrowserSection::Place(_))
                        && request.directory == self.browser.music
                        && self.browser.music != self.browser.home
                        && next.is_none() =>
                {
                    let fallback = self.browser.home.clone();
                    self.browser.directory = fallback.clone();
                    self.browser.loading = true;
                    next = self.browser.scans.request(fallback);
                }
                Err(error) => {
                    self.browser.listing = None;
                    self.browser.error_permission_denied = error.is_permission_denied();
                    self.browser.error = Some(
                        hex_session::service::text::lowercase_outside_verbatim(&error.to_string()),
                    );
                    self.browser.loading = false;
                }
            }
            self.restore_browser_selection(selection, cx);
        }
        if let Some(request) = next {
            self.start_browser_scan(request, cx);
        }
    }

    pub(in crate::editor) fn browser_view(
        &mut self,
        audition_gain: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let width = self.browser_content_width(window);
        let content = self.browser_content_view(audition_gain, window, cx);
        hex_widgets::panel_frame(theme::workspace_panel_style(active_theme), content)
            .w(px(width))
            .flex_shrink_0()
    }

    /// Crevice-hosted outer browser resize handle occupying the exact
    /// `PANEL_GUTTER` seam between the browser card and the right-hand
    /// workspace panels. When collapsed, retains an inert seam of equal width.
    pub(in crate::editor) fn browser_outer_resize_gutter(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let gutter_width = super::super::workspace_view::PANEL_GUTTER;
        if !self.browser.open {
            return div().w(px(gutter_width)).h_full().flex_shrink_0();
        }
        let pane_width =
            self.clamped_browser_width(self.browser.width, f32::from(window.bounds().size.width));
        let active_theme = theme::ActiveTheme::get(cx);
        let entity = cx.entity();
        let resize = div()
            .id("browser-resize-handle")
            .debug_selector(|| "browser-resize-handle".to_owned())
            .h_full()
            .w(px(gutter_width))
            .flex_shrink_0()
            .cursor_col_resize()
            .relative()
            .child(layout::resize_divider_line(
                "browser-resize-line",
                1.0,
                theme::workspace_gutter_fill(active_theme),
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event, window, cx| {
                    view.begin_browser_resize(
                        resize::Divider::Outer,
                        event,
                        pane_width,
                        window,
                        cx,
                    );
                    window.prevent_default();
                }),
            )
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, cx| {
                        entity.read(cx).renew_browser_resize(
                            resize::Divider::Outer,
                            window,
                            entity.entity_id(),
                        );
                    },
                )
                .size_full(),
            );
        div()
            .w(px(gutter_width))
            .h_full()
            .flex_shrink_0()
            .min_h_0()
            .child(resize)
    }

    pub(super) fn browser_icon(
        &self,
        label: &'static str,
        tooltip: &'static str,
        action: impl Fn(&mut EditorView, &mut Window, &mut Context<EditorView>) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let description = theme::text(tooltip);
        hex_widgets::action(theme::text(label), theme::action_style(active_theme))
            .id(label)
            .debug_selector(move || format!("browser-control-{label}"))
            .w(px(22.0))
            .h(px(22.0))
            .text_xs()
            .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
            .tooltip(move |_, cx| {
                cx.new(|_| super::super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: description.clone(),
                })
                .into()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, window, cx| action(view, window, cx)),
            )
    }

    pub(super) fn browser_folder_button(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let description = theme::text("choose a folder");
        hex_widgets::action(theme::text("⌂"), theme::action_style(active_theme))
            .id("browser-folder-picker")
            .w(px(22.0))
            .h(px(22.0))
            .text_xs()
            .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
            .tooltip(move |_, cx| {
                cx.new(|_| super::super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: description.clone(),
                })
                .into()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| view.open_browser_folder(cx)),
            )
    }

    pub(super) fn open_browser_folder(&mut self, cx: &mut Context<Self>) {
        let response = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("add browser folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let picked = response.await;
            let _ = this.update(cx, |view, cx| {
                match picked {
                    Ok(Ok(Some(mut paths))) if !paths.is_empty() => {
                        if let Some(path) = paths.pop() {
                            if !view.browser.places.contains(&path) {
                                view.browser.places.push(path.clone());
                                view.queue_browser_places_save(cx);
                            }
                            if !view.browser_place_visible(&path) {
                                view.set_browser_source_visible(
                                    BrowserSection::Place(path.clone()),
                                    true,
                                    cx,
                                );
                            }
                            view.refresh_sample_catalog(cx);
                            if view.browser.section != BrowserSection::Samples
                                && view.browser_place_visible(&path)
                            {
                                view.select_browser_source(BrowserSection::Place(path), cx);
                            }
                        }
                    }
                    Ok(Err(error)) => {
                        view.error = Some(
                            hex_session::service::text::lowercase_outside_verbatim(
                                &error.to_string(),
                            )
                            .into(),
                        )
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_project_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        let generation = self.browser.scan_generation();
        let project = self.project_generation;
        // A new double-click supersedes any pending lookup. Always rescan so
        // saves made since the folder was expanded participate in the choice.
        self.browser.project_folder_scan = Some(cx.spawn(async move |this, cx| {
            let (folder, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = scan_directory(&folder)
                        .map_err(|error| error.user_message())
                        .and_then(project_to_open);
                    (folder, result)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.project_generation != project
                    || view.browser.scan_generation() != generation
                    || view.browser.section != BrowserSection::Projects
                    || view.browser_place_unavailable()
                {
                    return;
                }
                if view.browser_selected_item(cx)
                    != Some(BrowserItemKey::Entry(folder.clone(), EntryKind::Directory))
                {
                    return;
                }
                match result {
                    Ok(Some(path)) => view.open_browser_project(path, cx),
                    Ok(None) => view.toggle_browser_folder(folder, false, cx),
                    Err(message) => {
                        view.error = Some(message.into());
                        cx.notify();
                    }
                }
            });
        }));
    }

    pub(super) fn open_browser_project(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.browser_place_unavailable() {
            return;
        }
        self.choose_project(path, hex_session::DocumentAudioMode::Resident);
        cx.notify();
    }
}

fn project_to_open(listing: DirectoryListing) -> Result<Option<PathBuf>, &'static str> {
    if listing.truncated {
        return Err("folder listing incomplete · choose a project file directly");
    }
    let mut projects = listing
        .entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::Project)
        .map(|entry| &entry.path);
    let latest = projects
        .clone()
        .filter_map(|path| {
            let (base, digits) = path.file_stem()?.to_str()?.rsplit_once("_b")?;
            if base.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            Some((digits.parse::<u64>().ok()?, path))
        })
        .max();
    if let Some((_, path)) = latest {
        return Ok(Some(path.clone()));
    }

    // Older projects can have a plain filename. Never guess between saves
    // or treat an ordinary folder containing a lone document as a project.
    let (Some(only), None) = (projects.next(), projects.next()) else {
        return Ok(None);
    };
    let marked = hex_session::service::is_project_folder(&listing.directory)
        .map_err(|_| "could not verify project folder · choose a project file directly")?;
    Ok(marked.then(|| only.clone()))
}

pub(super) fn file_row_tooltip(
    path: &std::path::Path,
    error: Option<&str>,
    cx: &mut App,
) -> gpui::AnyView {
    let path = hex_session::service::text::verbatim(path.display());
    let tooltip = match error {
        Some(error) => format!("{path} · {error}"),
        None => path,
    };
    layout::browser_label_tooltip(tooltip, cx)
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::transport::MiniTooltip;

    #[test]
    fn only_a_marked_folder_can_open_a_single_unnumbered_project() {
        let environment = crate::editor::test_environment::Environment::new().unwrap();
        let folder = environment.root().join("song");
        std::fs::create_dir_all(folder.join("samples")).unwrap();
        let file = folder.join("song.hex");
        std::fs::write(&file, []).unwrap();
        let choose = || project_to_open(scan_directory(&folder).unwrap()).unwrap();
        assert_eq!(choose(), None);
        std::fs::write(folder.join(".hex-project"), b"invalid").unwrap();
        assert!(project_to_open(scan_directory(&folder).unwrap()).is_err());
        std::fs::write(folder.join(".hex-project"), []).unwrap();
        assert_eq!(choose(), Some(file));
        let mut incomplete = scan_directory(&folder).unwrap();
        incomplete.truncated = true;
        assert!(project_to_open(incomplete).is_err());
        std::fs::write(folder.join("another.hex"), []).unwrap();
        assert_eq!(choose(), None);
        for name in ["song_b12.hex", "song_b9.hex"] {
            std::fs::write(folder.join(name), []).unwrap();
        }
        assert_eq!(choose(), Some(folder.join("song_b12.hex")));
    }

    #[test]
    fn numbered_builds_require_a_complete_listing_and_a_numeric_project_suffix() {
        let mut listing = DirectoryListing {
            directory: "renamed".into(),
            entries: Vec::new(),
            enumerated_entries: 0,
            truncated: false,
        };
        for (name, kind) in [
            ("song_b11-copy.hex", EntryKind::Project),
            ("song_b12.wav", EntryKind::WaveAudio),
            ("song.hex", EntryKind::Project),
            ("song_b10.hex", EntryKind::Project),
            ("song_b9.hex", EntryKind::Project),
        ] {
            listing.entries.push(LibraryEntry {
                name: name.into(),
                path: listing.directory.join(name),
                kind,
            });
            listing.enumerated_entries += 1;
        }
        assert_eq!(
            project_to_open(listing.clone()).unwrap(),
            Some(listing.directory.join("song_b10.hex"))
        );
        listing.truncated = true;
        assert!(project_to_open(listing.clone()).is_err());
        listing.truncated = false;
        listing.entries.truncate(3);
        assert_eq!(project_to_open(listing).unwrap(), None);
    }

    #[gpui::test]
    fn file_tooltip_keeps_native_case_and_literal_markers_until_paint(
        cx: &mut gpui::TestAppContext,
    ) {
        let path = std::path::Path::new("/Users/Music/Kit\u{2069}Kick.WAV");
        let target = "/Volumes/Drums/ROOM";
        let error = format!(
            "OPEN FAILED FOR {}",
            hex_session::service::text::verbatim(target)
        );
        cx.update(|cx| {
            for (error, expected) in [
                (None, path.display().to_string()),
                (
                    Some(error.as_str()),
                    format!("{} · open failed for {target}", path.display()),
                ),
            ] {
                let tooltip = file_row_tooltip(path, error, cx)
                    .downcast::<MiniTooltip>()
                    .ok()
                    .unwrap();
                // The shared tooltip view applies theme::text when it paints.
                assert_eq!(
                    theme::text(&tooltip.read(cx).description).as_ref(),
                    expected
                );
            }
        });
    }
}
