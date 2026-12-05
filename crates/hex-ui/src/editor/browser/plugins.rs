//! Explicit trusted VST3 discovery. Blocking process/catalog work stays off UI.
//!
//! One browser owner selects a trusted bundle or explicitly scans standard user/system
//! folders through the bounded catalog worker. Cancellation discards pending folder
//! results; skipped links and per-module failures remain visible. Startup restores
//! metadata without executing plugin code. Source bytes remain unchanged; display
//! passes through `theme::text`. Rows retain foreign UID/module identities and support
//! search/history in vst3/all. Explicit effect activation copies exact metadata
//! into Session's insertion request; discovery itself never admits a source.
//! Custom folders use the same explicit, bounded batch worker as standard folders;
//! their results persist in the catalog, without automatic startup execution.
//! Native interaction acceptance remains separate.
use super::*;
use gpui::AnimationExt;
use hex_plugin_catalog::{Catalog, PluginRole, Row};
use hex_preferences::BrowserCollectionPlugin;
use std::{cell::OnceCell, collections::HashSet};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use hex_plugin_catalog::worker::ScanMode;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
enum PluginScan {
    #[cfg(all(test, feature = "ui-test-support"))]
    Selected(PathBuf),
    Configured(hex_preferences::Vst3ScanSources, ScanMode),
    #[cfg(all(test, feature = "ui-test-support"))]
    TestFolders(Vec<PathBuf>, ScanMode),
}

#[derive(Default)]
pub(super) struct Plugins {
    catalog: Catalog,
    projection: RefCell<Option<PluginProjection>>,
    collection_classes: OnceCell<HashSet<BrowserCollectionPlugin>>,
    pub(super) status: String,
    pub(super) loading: bool,
    pub(super) busy: bool,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) diagnostics: Option<hex_plugin_catalog::worker::ScanDiagnostics>,
    picking: bool,
    writable: bool,
    app: Option<PathBuf>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    cancellation: Option<hex_plugin_catalog::worker::Cancellation>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    scan_progress: Option<gpui::Task<()>>,
    #[cfg(all(
        test,
        feature = "ui-test-support",
        target_os = "macos",
        target_arch = "aarch64"
    ))]
    test_roots: Option<Vec<PathBuf>>,
}

struct PluginProjection {
    // Holding the collection snapshot makes identity comparison valid across copy-on-write edits.
    members: Option<Arc<Vec<BrowserCollectionPlugin>>>,
    query: String,
    grouped: bool,
    rows: Arc<Vec<Row>>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum PluginGroup {
    Instruments,
    Effects,
    Other,
}

impl PluginGroup {
    const ALL: [Self; 3] = [Self::Instruments, Self::Effects, Self::Other];

    fn of(row: &Row) -> Self {
        match row.selection.as_ref().map(|selection| selection.role) {
            Some(PluginRole::Instrument) => Self::Instruments,
            Some(PluginRole::Effect) => Self::Effects,
            None => Self::Other,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Instruments => "instruments",
            Self::Effects => "effects",
            Self::Other => "other vst3",
        }
    }
}

pub(super) enum PluginLine {
    Heading(PluginGroup, usize),
    Plugin(usize),
}

/// Headers occupy physical list rows but never enter the keyboard selection
/// or browser history's logical item order.
pub(super) struct PluginGroups([usize; 3]);

impl PluginGroups {
    pub(super) fn new(rows: &[Row]) -> Self {
        let instruments =
            rows.partition_point(|row| matches!(PluginGroup::of(row), PluginGroup::Instruments));
        let effects_end =
            rows.partition_point(|row| !matches!(PluginGroup::of(row), PluginGroup::Other));
        Self([
            instruments,
            effects_end - instruments,
            rows.len() - effects_end,
        ])
    }

    pub(super) fn heading_count(&self) -> usize {
        self.0.iter().filter(|&&count| count != 0).count()
    }

    pub(super) fn line(&self, index: usize) -> Option<PluginLine> {
        let (mut visual, mut logical) = (0, 0);
        for (group, count) in PluginGroup::ALL.into_iter().zip(self.0) {
            if count == 0 {
                continue;
            }
            if index == visual {
                return Some(PluginLine::Heading(group, logical));
            }
            if index <= visual + count {
                return Some(PluginLine::Plugin(logical + index - visual - 1));
            }
            visual += count + 1;
            logical += count;
        }
        None
    }

    pub(super) fn visual_index(&self, index: usize) -> usize {
        let (mut start, mut headings) = (0, 0);
        for count in self.0.into_iter().filter(|&count| count != 0) {
            if index < start + count {
                // Put a group's heading in view when selecting its first row.
                return index + headings + usize::from(index != start);
            }
            start += count;
            headings += 1;
        }
        index
    }
}
impl Plugins {
    #[cfg(all(
        test,
        feature = "ui-test-support",
        target_os = "macos",
        target_arch = "aarch64"
    ))]
    pub(super) fn scan_evidence(&self) -> impl std::fmt::Debug + '_ {
        (&self.status, &self.diagnostics, &self.catalog)
    }
    fn replace(&mut self, catalog: Catalog) {
        self.catalog = catalog;
        self.projection.borrow_mut().take();
        self.collection_classes.take();
    }

    pub(super) fn available_collection_plugins(&self, saved: &[BrowserCollectionPlugin]) -> usize {
        if saved.is_empty() {
            return 0;
        }
        let classes = self.collection_classes.get_or_init(|| {
            self.catalog
                .rows("")
                .into_iter()
                .filter_map(|row| {
                    Some(BrowserCollectionPlugin {
                        cid: row.class.vst3_cid()?,
                        module: row.module,
                    })
                })
                .collect()
        });
        saved.iter().filter(|key| classes.contains(*key)).count()
    }

    fn rows(
        &self,
        query: &str,
        grouped: bool,
        members: Option<&Arc<Vec<BrowserCollectionPlugin>>>,
    ) -> Arc<Vec<Row>> {
        let mut cached = self.projection.borrow_mut();
        if cached.as_ref().is_none_or(|previous| {
            previous.query != query
                || previous.grouped != grouped
                || previous.members.as_ref().map(Arc::as_ptr) != members.map(Arc::as_ptr)
        }) {
            let mut rows = self.catalog.rows(query);
            if let Some(members) = members {
                let allowed: HashSet<_> = members
                    .iter()
                    .map(|member| (member.module.as_path(), member.cid))
                    .collect();
                rows.retain(|row| {
                    row.class
                        .vst3_cid()
                        .is_some_and(|cid| allowed.contains(&(row.module.as_path(), cid)))
                });
            }
            if grouped {
                rows.sort_by_key(PluginGroup::of);
            }
            *cached = Some(PluginProjection {
                members: members.cloned(),
                query: query.into(),
                grouped,
                rows: Arc::new(rows),
            });
        }
        cached.as_ref().map_or_else(
            || Arc::new(Vec::new()),
            |projection| Arc::clone(&projection.rows),
        )
    }
}

fn scan_progress_text(module: Option<&std::path::Path>) -> String {
    match module.and_then(std::path::Path::file_stem) {
        Some(name) => format!(
            "scanning vst3 · {}",
            hex_session::service::text::verbatim(name.to_string_lossy())
        ),
        None => "scanning vst3…".into(),
    }
}

impl EditorView {
    /// Read-only projection of discovered VST3 catalog rows without disturbing
    /// the browser's active query cache.
    pub(in crate::editor) fn vst3_catalog_rows(&self) -> Vec<Row> {
        self.browser
            .plugins
            .catalog
            .rows_for(hex_plugin_catalog::PluginFormat::Vst3, "")
    }

    pub(in crate::editor) fn plugin_scan_status(&self) -> Option<String> {
        let state = &self.browser.plugins;
        if !state.busy {
            return None;
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let module = state
            .cancellation
            .as_ref()
            .and_then(|scan| scan.current_module());
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let module: Option<PathBuf> = None;
        Some(scan_progress_text(module.as_deref()))
    }

    pub(super) fn activate_browser_plugin(
        &mut self,
        module: &std::path::Path,
        cid: Option<[u8; 16]>,
        cx: &App,
    ) {
        let selected = cid
            .ok_or_else(|| "select an available vst3 class".to_string())
            .and_then(|cid| self.browser.plugins.catalog.select_plugin(module, cid));
        match selected {
            Ok(selection) => self.insert_browser_plugin_effect(selection, cx),
            Err(error) => self.error = Some(error.into()),
        }
    }

    fn plugin_catalog_path(&self) -> Option<PathBuf> {
        self.browser
            .preferences_path
            .as_ref()
            .map(|path| path.with_file_name("plugin-catalog.json"))
    }
    pub(in crate::editor) fn apply_plugin_catalog(&mut self, catalog: Catalog, cx: &App) {
        let selected = match self.browser.section {
            // A collapsed random pick owns the sample. Its highlighted folder
            // is only a navigation anchor and is unaffected by plug-in metadata.
            BrowserSection::All if self.browser.random_context_sample.is_some() => None,
            BrowserSection::All | BrowserSection::Plugins => self.browser_selected_item(cx),
            // Collection files and devices precede plug-ins, so only a selected
            // plug-in can move when the catalog changes.
            BrowserSection::Collection(_) => self
                .browser_selected_item(cx)
                .filter(|key| matches!(key, BrowserItemKey::Plugin(..))),
            _ => None,
        };
        self.browser.plugins.replace(catalog);
        if let Some(key) = selected {
            self.restore_browser_selection(Some(key), cx);
        }
    }
    pub(super) fn start_plugin_catalog(&mut self, cx: &mut Context<Self>) {
        if self.browser.plugins.loading || self.browser.plugins.busy {
            return;
        }
        let Some(path) = self.plugin_catalog_path() else {
            self.browser.plugins.writable = false;
            self.browser.plugins.status =
                "plugin catalog unavailable · home directory is unset".into();
            return;
        };
        self.browser.plugins.loading = true;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            self.browser.plugins.diagnostics = None;
        }
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let (loaded, app) = cx
                .background_executor()
                .spawn(async move {
                    let catalog = Catalog::load(&path).and_then(|mut catalog| {
                        catalog.refresh_sources()?;
                        Ok(catalog)
                    });
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    let app = hex_plugin_catalog::worker::available_app();
                    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                    let app: Result<PathBuf, String> =
                        Err("vst3 discovery requires native macos arm64".into());
                    (catalog, app)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.browser.plugins.loading = false;
                match loaded {
                    Ok(catalog) => {
                        view.apply_plugin_catalog(catalog, cx);
                        view.browser.plugins.writable = true;
                        view.browser.plugins.status = "plugin catalog restored".into();
                    }
                    Err(error) => {
                        view.browser.plugins.writable = false;
                        view.browser.plugins.status =
                            format!("plugin catalog unavailable · {error}");
                    }
                }
                match app {
                    Ok(path) => view.browser.plugins.app = Some(path),
                    Err(error) => {
                        view.browser.plugins.app = None;
                        view.browser.plugins.status =
                            format!("{} · {error}", view.browser.plugins.status);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    #[cfg(all(
        test,
        feature = "ui-test-support",
        target_os = "macos",
        target_arch = "aarch64"
    ))]
    pub(super) fn set_plugin_test_app(&mut self, app: PathBuf, preferences: PathBuf) {
        self.browser.preferences_path = Some(preferences);
        self.browser.plugins.app = Some(app);
        self.browser.plugins.writable = true;
    }
    #[cfg(all(
        test,
        feature = "ui-test-support",
        target_os = "macos",
        target_arch = "aarch64"
    ))]
    pub(super) fn set_plugin_test_roots(&mut self, roots: Vec<PathBuf>) {
        self.browser.plugins.test_roots = Some(roots);
    }
    pub(super) fn browser_visible_plugins(&self, cx: &App) -> Arc<Vec<Row>> {
        match self.browser.section {
            BrowserSection::Plugins | BrowserSection::All => self.browser.plugins.rows(
                self.browser.search.read(cx).text(),
                self.browser.section == BrowserSection::Plugins,
                None,
            ),
            BrowserSection::Collection(index) => {
                if self.browser.samples.has_active_tags() {
                    return Arc::new(Vec::new());
                }
                let Some(item) = self.browser.layout.collections.get(index) else {
                    return Arc::new(Vec::new());
                };
                if item.plugins.is_empty() {
                    return Arc::new(Vec::new());
                }
                self.browser.plugins.rows(
                    self.browser.search.read(cx).text(),
                    false,
                    Some(&item.plugins),
                )
            }
            _ => Arc::new(Vec::new()),
        }
    }

    pub(super) fn browser_scroll_row(&self, index: usize, cx: &App) -> usize {
        if self.browser.section == BrowserSection::Plugins {
            PluginGroups::new(&self.browser_visible_plugins(cx)).visual_index(index)
        } else {
            index
        }
    }

    pub(super) fn browser_plugin_heading(
        active_theme: theme::ActiveTheme,
        group: PluginGroup,
    ) -> gpui::Stateful<Div> {
        let label = group.label();
        div()
            .id(("browser-vst3-group", group as usize))
            .debug_selector(move || format!("browser-vst3-group-{label}"))
            .h(px(ROW_HEIGHT))
            .w_full()
            .px_1()
            .flex()
            .items_center()
            .text_size(px(10.0))
            .line_height(px(ROW_HEIGHT))
            .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
            .child(theme::text(label))
    }
    pub(super) fn plugin_controls(&self, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let state = &self.browser.plugins;
        let sources = self.browser.source_preferences.vst3_scan_sources();
        let has_source = sources.system
            || sources.user
            || (sources.custom_enabled && sources.custom_folder.is_some());
        let can_scan = state.app.is_some()
            && state.writable
            && !state.loading
            && !state.busy
            && !state.picking
            && !self.browser.preferences_loading
            && self.browser.preferences_writable
            && has_source;
        let scan_button = div()
            .id("scan-vst3")
            .debug_selector(|| "browser-vst3-scan".into())
            .text_xs()
            .cursor_pointer()
            .tooltip(|_, cx| {
                layout::browser_label_tooltip(
                    "scan for changes · option-click to scan all · executes trusted plugin code",
                    cx,
                )
            })
            .text_color(rgb(active_theme.color(if can_scan || state.busy {
                theme::PaletteRole::Text
            } else {
                theme::PaletteRole::Muted
            })))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &gpui::MouseDownEvent, _, cx| {
                    if view.browser.plugins.busy {
                        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                        if let Some(cancel) = &view.browser.plugins.cancellation {
                            view.browser.plugins.status = if cancel.cancel() {
                                "cancel requested · waiting for scanner cleanup".into()
                            } else {
                                "finishing catalog update".into()
                            };
                            cx.notify();
                        }
                    } else if can_scan {
                        view.scan_configured_plugins(event.modifiers.alt, cx);
                    }
                }),
            )
            .child(theme::text(if state.busy {
                "cancel scan"
            } else {
                "scan vst3"
            }));
        div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_1()
            .px_1()
            .py_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .children([scan_button])
                    .when(state.busy, |row| {
                        row.children([div()
                            .debug_selector(|| "browser-vst3-scan-activity".into())
                            .text_xs()
                            .child(theme::text("●"))
                            .with_animation(
                                "vst3-scan-pulse",
                                gpui::Animation::new(std::time::Duration::from_millis(900))
                                    .repeat(),
                                |dot, progress| {
                                    dot.opacity(0.35 + 0.65 * (1.0 - (2.0 * progress - 1.0).abs()))
                                },
                            )])
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text(if state.loading {
                        "loading plugin catalog…"
                    } else if !has_source && !state.busy {
                        "enable a vst3 scan source in browser settings"
                    } else {
                        &state.status
                    })),
            )
    }

    pub(super) fn plugin_scan_settings(&self, cx: &mut Context<Self>) -> Div {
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
                            view.browser.plugins.status = err.to_string();
                        } else {
                            view.browser
                                .source_preferences
                                .set_vst3_scan_custom_enabled(true);
                            view.queue_browser_places_save(cx);
                        }
                    }
                    Ok(Ok(_)) => {}
                    _ => view.browser.plugins.status = "plugin selection failed".into(),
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
    pub(super) fn scan_trusted_plugin(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.start_plugin_scan(PluginScan::Selected(path), cx);
    }

    fn scan_configured_plugins(&mut self, full_scan: bool, cx: &mut Context<Self>) {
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
    fn start_plugin_scan(&mut self, request: PluginScan, cx: &mut Context<Self>) {
        {
            use hex_plugin_catalog::worker::{self, Cancellation, ScanDeadline};
            if self.browser.plugins.busy
                || self.browser.plugins.loading
                || !self.browser.plugins.writable
                || self.browser.plugins.picking
            {
                return;
            }
            let Some(app) = self.browser.plugins.app.clone() else {
                return;
            };
            let Some(catalog) = self.plugin_catalog_path() else {
                self.browser.plugins.writable = false;
                self.browser.plugins.status =
                    "plugin catalog unavailable · home directory is unset".into();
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
            self.browser.plugins.status = "scanning vst3…".into();
            let this = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let mut update = match request {
                            #[cfg(all(test, feature = "ui-test-support"))]
                            PluginScan::Selected(path) => worker::scan_with_deadline(
                                &catalog,
                                &app,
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
                                    Ok(roots) => worker::scan_folders_with_mode(
                                        &catalog,
                                        &app,
                                        &roots,
                                        token,
                                        ScanDeadline::interactive(),
                                        mode,
                                    ),
                                    Err(status) => worker::Update {
                                        catalog: None,
                                        diagnostics: None,
                                        status,
                                    },
                                }
                            }
                            #[cfg(all(test, feature = "ui-test-support"))]
                            PluginScan::TestFolders(roots, mode) => worker::scan_folders_with_mode(
                                &catalog,
                                &app,
                                &roots,
                                token,
                                ScanDeadline::interactive(),
                                mode,
                            ),
                        };
                        if let Some(catalog) = &mut update.catalog
                            && let Err(error) = catalog.refresh_sources()
                        {
                            update.catalog = None;
                            update.status = format!("plugin source inspection failed · {error}");
                        }
                        update
                    })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    view.browser.plugins.busy = false;
                    view.browser.plugins.scan_progress = None;
                    view.browser.plugins.cancellation = None;
                    view.browser.plugins.diagnostics = result.diagnostics;
                    if let Some(catalog) = result.catalog {
                        view.apply_plugin_catalog(catalog, cx);
                    }
                    view.browser.plugins.status = result.status;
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

    pub(super) fn browser_plugin_row(
        &mut self,
        index: usize,
        row: Row,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let key = BrowserItemKey::Plugin(row.module.clone(), row.class.clone());
        let payload = self
            .state
            .as_ref()
            .zip(row.selection)
            .map(|(state, selection)| drag::NativeDeviceDrag {
                project_generation: self.project_generation,
                revision: state.revision,
                source: drag::NativeDeviceDragSource::PluginEffect(selection),
                destination: Rc::new(Cell::new(None)),
                return_destination: Rc::new(Cell::new(None)),
            });
        let tooltip = format!(
            "{}\n{}",
            hex_session::service::text::verbatim(row.module.display()),
            row.status
        );
        let active_theme = theme::ActiveTheme::get(cx);
        let selected = self.browser.results_focused && self.browser.selected_index == index;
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
                    view.browser.selected_index = current;
                    view.browser.results_focused = true;
                    view.browser.results_focus.focus(window);
                    window.prevent_default();
                    if event.click_count >= 2 {
                        view.browser_activate(window, cx);
                    }
                    cx.notify();
                }),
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
                    row.status,
                    selected,
                    theme::PaletteRole::Muted,
                )
                .debug_selector(move || format!("browser-vst3-status-{index}")),
            );
        Self::with_browser_device_drag(row, payload, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn scan_progress_preserves_native_module_names_at_final_display() {
        let path = Path::new("PlugIns/MiXeD\u{2068}Room\u{2069}.vst3");
        assert_eq!(
            theme::text(scan_progress_text(Some(path))).as_ref(),
            "scanning vst3 · MiXeD\u{2068}Room\u{2069}"
        );
        for module in [None, Some(Path::new("/"))] {
            assert_eq!(
                theme::text(scan_progress_text(module)).as_ref(),
                "scanning vst3…"
            );
        }
    }
}
