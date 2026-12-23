//! Browser plugin scan settings, folder picker, scan launcher, and plugin row rendering.
use super::*;

impl EditorView {
    pub(in crate::editor::browser) fn plugin_scan_settings(&self, cx: &mut Context<Self>) -> Div {
        let scan = self.browser.source_preferences.vst3_scan_sources();
        let mut panel = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .gap_1()
            .px_1()
            .text_xs()
            .child(theme::text("vst3 scan sources"));
        for (name, active) in [
            ("system", scan.system),
            ("user", scan.user),
            ("custom", scan.custom_enabled),
        ] {
            panel = panel.child(
                div()
                    .id(gpui::ElementId::Name(
                        format!("vst3-scan-source-{name}").into(),
                    ))
                    .debug_selector(move || format!("browser-vst3-source-{name}"))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _, cx| {
                            if view.browser.preferences_loading
                                || !view.browser.preferences_writable
                            {
                                return;
                            }
                            let scan = view.browser.source_preferences.vst3_scan_sources();
                            let next = !match name {
                                "system" => scan.system,
                                "user" => scan.user,
                                _ => scan.custom_enabled,
                            };
                            match name {
                                "system" => {
                                    view.browser.source_preferences.set_vst3_scan_system(next)
                                }
                                "user" => view.browser.source_preferences.set_vst3_scan_user(next),
                                _ => view
                                    .browser
                                    .source_preferences
                                    .set_vst3_scan_custom_enabled(next),
                            }
                            view.queue_browser_places_save(cx);
                            cx.notify();
                        }),
                    )
                    .child(theme::text(format!(
                        "{} {name}",
                        if active { "☑" } else { "□" }
                    ))),
            );
        }
        let folder = scan
            .custom_folder
            .as_deref()
            .and_then(std::path::Path::file_name);
        let folder_label = folder.map_or_else(
            || "choose vst3 folder…".into(),
            |name| hex_session::service::text::verbatim(name.to_string_lossy()),
        );
        panel
            .child(
                div()
                    .id("choose-vst3-folder")
                    .debug_selector(|| "browser-vst3-choose-folder".into())
                    .cursor_pointer()
                    .truncate()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, _, cx| view.pick_plugin_scan_folder(cx)),
                    )
                    .child(theme::text(folder_label)),
            )
            .child(
                div()
                    .id("reload-plugin-catalog")
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, _, cx| view.start_plugin_catalog(cx)),
                    )
                    .child(theme::text("reload catalog")),
            )
            .child(div().child(theme::text("scan runs trusted plugin code")))
    }

    fn pick_plugin_scan_folder(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.browser.plugins;
        if state.picking || self.browser.preferences_loading || !self.browser.preferences_writable {
            return;
        }
        state.picking = true;
        let response = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("choose vst3 scan folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let picked = response.await;
            let _ = this.update(cx, |view, cx| {
                view.browser.plugins.picking = false;
                match picked {
                    Ok(Ok(Some(paths))) if paths.len() == 1 => {
                        if let Err(err) = view
                            .browser
                            .source_preferences
                            .set_vst3_scan_custom_folder(paths.into_iter().next())
                        {
                            view.browser.plugins.report(err.to_string(), cx);
                        } else {
                            view.browser
                                .source_preferences
                                .set_vst3_scan_custom_enabled(true);
                            view.queue_browser_places_save(cx);
                        }
                    }
                    Ok(Ok(_)) => {}
                    _ => view
                        .browser
                        .plugins
                        .report("plugin selection failed".into(), cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    #[cfg(all(
        test,
        feature = "ui-test-support",
        target_os = "macos",
        target_arch = "aarch64"
    ))]
    pub(in crate::editor::browser) fn scan_trusted_plugin(
        &mut self,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.start_plugin_scan(PluginScan::Selected(path), cx);
    }

    pub(super) fn scan_configured_plugins(&mut self, full_scan: bool, cx: &mut Context<Self>) {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            let mode = if full_scan {
                ScanMode::Full
            } else {
                ScanMode::Incremental
            };
            #[cfg(all(test, feature = "ui-test-support"))]
            if let Some(roots) = self.browser.plugins.test_roots.clone() {
                self.start_plugin_scan(PluginScan::TestFolders(roots, mode), cx);
                return;
            }
            let scan = self.browser.source_preferences.vst3_scan_sources().clone();
            self.start_plugin_scan(PluginScan::Configured(scan, mode), cx);
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let _ = (full_scan, cx);
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn start_plugin_scan(&mut self, request: PluginScan, cx: &mut Context<Self>) {
        {
            use hex_plugin_catalog::worker::{self, Cancellation, ScanDeadline};
            if self.browser.plugins.loading {
                self.browser.plugins.queued_scan = Some(request);
                cx.notify();
                return;
            }
            if self.browser.plugins.busy
                || !self.browser.plugins.writable
                || self.browser.plugins.picking
            {
                return;
            }
            let app = self.browser.plugins.app.clone();
            if request.is_full() && app.is_none() {
                self.browser.plugins.report(
                    "full discovery unavailable · start hex with ./launch".into(),
                    cx,
                );
                cx.notify();
                return;
            }
            let Some(catalog) = self.plugin_catalog_path() else {
                self.browser.plugins.writable = false;
                self.browser.plugins.report(
                    "plugin catalog unavailable · home directory is unset".into(),
                    cx,
                );
                return;
            };
            let cancellation = Cancellation::default();
            let token = cancellation.token();
            self.browser.plugins.cancellation = Some(cancellation);
            self.browser.plugins.scan_progress = Some(cx.spawn(async move |this, cx| {
                let mut previous = None;
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(150))
                        .await;
                    if !this
                        .update(cx, |view, cx| {
                            let Some(scan) = &view.browser.plugins.cancellation else {
                                return false;
                            };
                            let current = scan.current_module();
                            if current != previous {
                                previous = current;
                                cx.notify();
                            }
                            true
                        })
                        .unwrap_or(false)
                    {
                        break;
                    }
                }
            }));
            self.browser.plugins.busy = true;
            self.browser.plugins.diagnostics = None;
            let format = if matches!(request, PluginScan::Clap) {
                PluginFormat::Clap
            } else {
                PluginFormat::Vst3
            };
            self.browser.plugins.active_format = Some(format);
            let status = if request.is_full() {
                "rescanning all vst3…".into()
            } else {
                scan_progress_text(format, None)
            };
            self.browser.plugins.report(status, cx);
            let this = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                let (result, helper_error) = cx
                    .background_executor()
                    .spawn(async move {
                        let scan_folders = |roots: &[PathBuf], mode, token| match app.as_deref() {
                            Some(app) => worker::scan_folders_with_mode(
                                &catalog,
                                app,
                                roots,
                                token,
                                ScanDeadline::interactive(),
                                mode,
                            ),
                            None => worker::refresh_vst3_folders(&catalog, roots, token),
                        };
                        let mut helper_error = None;
                        let mut update = match request {
                            PluginScan::Clap => match worker::clap_helper_path() {
                                Ok(helper) => {
                                    worker::discover_clap_standard(&catalog, &helper, token)
                                }
                                Err(status) => {
                                    helper_error = Some(status.clone());
                                    worker::Update {
                                        catalog: None,
                                        diagnostics: None,
                                        status,
                                    }
                                }
                            },
                            #[cfg(all(test, feature = "ui-test-support"))]
                            PluginScan::Selected(path) => worker::scan_with_deadline(
                                &catalog,
                                app.as_deref()
                                    .expect("selected scan fixture requires an app"),
                                path,
                                token,
                                ScanDeadline::interactive(),
                            ),
                            PluginScan::Configured(scan, mode) => {
                                let folder = scan.custom_folder.filter(|_| scan.custom_enabled);
                                match hex_plugin_catalog::roots::macos_scan_paths(
                                    scan.system,
                                    scan.user,
                                    folder,
                                ) {
                                    Ok(roots) => scan_folders(&roots, mode, token),
                                    Err(status) => worker::Update {
                                        catalog: None,
                                        diagnostics: None,
                                        status,
                                    },
                                }
                            }
                            #[cfg(all(test, feature = "ui-test-support"))]
                            PluginScan::TestFolders(roots, mode) => {
                                scan_folders(&roots, mode, token)
                            }
                        };
                        if let Some(catalog) = &mut update.catalog
                            && let Err(error) = catalog.refresh_sources()
                        {
                            update.catalog = None;
                            update.status = format!("plugin source inspection failed · {error}");
                        }
                        (update, helper_error)
                    })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    view.browser.plugins.busy = false;
                    view.browser.plugins.active_format = None;
                    view.browser.plugins.scan_progress = None;
                    view.browser.plugins.cancellation = None;
                    view.browser.plugins.diagnostics = result.diagnostics;
                    if let Some(catalog) = result.catalog {
                        view.apply_plugin_catalog(catalog, cx);
                    }
                    if let Some(error) = helper_error {
                        view.error = Some(error.into());
                    }
                    view.browser.plugins.report(result.status, cx);
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
        }
    }
    pub(in crate::editor) fn vst3_device_title(
        &self,
        device: &hex_project::Device,
    ) -> gpui::SharedString {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if device.state().type_id() == hex_lattice_contract::CLAP_DEVICE_TYPE_ID {
            if let Ok(saved) = hex_audio::plugin_effects::clap_state::decode(device.state()) {
                let id = saved.identity.plugin_id;
                let descriptor = self
                    .browser
                    .plugins
                    .catalog
                    .clap_entries
                    .iter()
                    .flat_map(|entry| &entry.descriptors)
                    .find(|d| d.id == id);
                return theme::text(descriptor.map_or(id, |d| d.name.as_str()));
            }
            return theme::text("clap");
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Ok(identity) =
            hex_audio::plugin_effects::Hosting::saved_identity_on_control(device.state())
            && let Some(name) = self.browser.plugins.catalog.saved_class_name(
                identity.class.bytes(),
                identity.binary.executable_sha256,
                identity.binary.info_sha256,
            )
        {
            return theme::text(name);
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let _ = device;
        theme::text("vst3")
    }

    pub(in crate::editor::browser) fn browser_plugin_row(
        &mut self,
        index: usize,
        row: Row,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let key = BrowserItemKey::Plugin(row.module.clone(), row.class.clone());
        let payload = self
            .state
            .as_ref()
            .zip(row.selection.map(drag::PluginDrag::Vst3).or_else(|| {
                let hex_plugin_catalog::RowClass::Clap(id) = &row.class else {
                    return None;
                };
                self.browser
                    .plugins
                    .catalog
                    .select_clap_effect(&row.module, id)
                    .ok()
                    .map(|selection| drag::PluginDrag::Clap(std::sync::Arc::new(selection)))
            }))
            .map(|(state, selection)| drag::NativeDeviceDrag {
                project_generation: self.project_generation,
                revision: state.revision,
                source: drag::NativeDeviceDragSource::PluginEffect(selection),
                destination: Rc::new(Cell::new(None)),
                return_destination: Rc::new(Cell::new(None)),
            });
        let (format_label, tooltip) = plugin_labels(&row.module, &row.status);
        let active_theme = theme::ActiveTheme::get(cx);
        let selected = self.browser_row_selected(index);
        let row = result_row(active_theme, selected)
            .id(("browser-vst3", index))
            .debug_selector(move || format!("browser-vst3-row-{index}"))
            .tooltip(move |_, cx| layout::browser_label_tooltip(&tooltip, cx))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    let Some(current) = view.browser_history_index(&key, cx) else {
                        return;
                    };
                    view.checkpoint_browser_history(cx);
                    view.browser.random_context_sample = None;
                    view.select_browser_row(current, event.modifiers);
                    view.browser.results_focus.focus(window);
                    window.prevent_default();
                    if event.click_count >= 2
                        && !event.modifiers.shift
                        && !event.modifiers.secondary()
                    {
                        view.browser_activate(window, cx);
                    }
                    cx.notify();
                }),
            )
            .child(
                result_icon(
                    active_theme,
                    selected,
                    result_icons::plugin_icon(row.reported_role),
                )
                .debug_selector(move || format!("browser-vst3-icon-{index}")),
            )
            .child(
                result_label(
                    active_theme,
                    hex_session::service::text::verbatim(&row.name),
                    selected,
                    theme::PaletteRole::Text,
                )
                .debug_selector(move || format!("browser-vst3-name-{index}")),
            )
            .child(
                result_label(
                    active_theme,
                    format_label,
                    selected,
                    theme::PaletteRole::Muted,
                )
                .debug_selector(move || format!("browser-vst3-status-{index}")),
            );
        Self::with_browser_device_drag(row, payload, cx)
    }
}

/// Catalog paths have validated format extensions, even for failed scans.
fn plugin_labels<'a>(module: &'a std::path::Path, status: &str) -> (&'a str, String) {
    let format_label = module
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("plugin");
    let path = hex_session::service::text::verbatim(module.display());
    (format_label, format!("{path}\n{status}"))
}

#[cfg(test)]
mod compact_status_tests {
    use super::plugin_labels;
    use std::path::Path;

    #[test]
    fn rows_show_only_the_format_and_tooltips_keep_the_full_status() {
        for (module, status, expected) in [
            (
                "Keys.vst3",
                "vst3 instrument · drag or enter to insert",
                "vst3",
            ),
            ("Echo.vst3", "vst3 effect · hosting unavailable", "vst3"),
            ("Echo.vst3", "last good · scan failed · vst3 effect", "vst3"),
            ("Keys.clap", "clap instrument · discovered", "clap"),
            ("Echo.clap", "clap effect · discovered", "clap"),
            ("Missing.clap", "scan failed", "clap"),
        ] {
            let (label, tooltip) = plugin_labels(Path::new(module), status);
            assert_eq!(label, expected);
            assert_eq!(
                crate::theme::text(tooltip).as_ref(),
                format!("{module}\n{status}")
            );
        }
    }
}
