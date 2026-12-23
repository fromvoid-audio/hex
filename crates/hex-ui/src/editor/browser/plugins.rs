//! Explicit trusted VST3 and CLAP discovery. Blocking process/catalog work stays off UI.
//!
//! One browser owner selects a trusted bundle or explicitly scans standard user/system
//! folders through the bounded catalog worker. Cancellation discards pending folder
//! results. Scan reports go to the session log and live progress to the status bar.
//! Startup restores metadata without executing plugin code. Source bytes remain unchanged; display
//! passes through `theme::text`. Rows retain foreign UID/module identities and support
//! search/history in vst3/all. Explicit effect activation copies exact metadata
//! into Session's insertion request; discovery itself never admits a source.
//! Custom folders use the same explicit, bounded batch worker as standard folders;
//! their results persist in the catalog, without automatic startup execution.
//! Native interaction acceptance remains separate.
use super::*;
use gpui::AnimationExt;
use hex_plugin_catalog::{Catalog, PluginFormat, PluginRole, Row};
use hex_preferences::BrowserCollectionPlugin;
use std::{cell::OnceCell, collections::HashSet};

mod scan_ui;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use hex_plugin_catalog::worker::ScanMode;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
enum PluginScan {
    Clap,
    #[cfg(all(test, feature = "ui-test-support"))]
    Selected(PathBuf),
    Configured(hex_preferences::Vst3ScanSources, ScanMode),
    #[cfg(all(test, feature = "ui-test-support"))]
    TestFolders(Vec<PathBuf>, ScanMode),
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl PluginScan {
    fn is_full(&self) -> bool {
        match self {
            Self::Configured(_, ScanMode::Full) => true,
            #[cfg(all(test, feature = "ui-test-support"))]
            Self::TestFolders(_, ScanMode::Full) => true,
            _ => false,
        }
    }
}

#[derive(Default)]
pub(super) struct Plugins {
    catalog: Catalog,
    projection: RefCell<Option<PluginProjection>>,
    collection_classes: OnceCell<HashSet<BrowserCollectionPlugin>>,
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) status: String,
    pub(super) loading: bool,
    pub(super) busy: bool,
    active_format: Option<PluginFormat>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) diagnostics: Option<hex_plugin_catalog::worker::ScanDiagnostics>,
    picking: bool,
    writable: bool,
    app: Option<PathBuf>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    queued_scan: Option<PluginScan>,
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
    fn report(&mut self, status: String, cx: &App) {
        crate::diagnostics::record_plugin_scan(cx, &status);
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.status = status;
        }
    }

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

fn scan_button_label(busy: bool, can_scan: bool, option_held: bool) -> &'static str {
    if busy {
        "cancel scan"
    } else if can_scan && option_held {
        "rescan all vst3"
    } else {
        "scan vst3"
    }
}

fn scan_progress_text(format: PluginFormat, module: Option<&std::path::Path>) -> String {
    match module.and_then(std::path::Path::file_stem) {
        Some(name) => format!(
            "scanning {} · {}",
            format.as_str(),
            hex_session::service::text::verbatim(name.to_string_lossy())
        ),
        None => format!("scanning {}…", format.as_str()),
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
        Some(scan_progress_text(
            state.active_format.unwrap_or(PluginFormat::Vst3),
            module.as_deref(),
        ))
    }

    pub(super) fn activate_browser_plugin(
        &mut self,
        module: &std::path::Path,
        class: &hex_plugin_catalog::RowClass,
        cx: &App,
    ) {
        if let hex_plugin_catalog::RowClass::Clap(id) = class {
            match self.browser.plugins.catalog.select_clap_effect(module, id) {
                Ok(selection) => self.insert_browser_clap_effect(selection, cx),
                Err(error) => self.error = Some(error.into()),
            }
            return;
        }
        let selected = class
            .vst3_cid()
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
            self.browser.plugins.report(
                "plugin catalog unavailable · home directory is unset".into(),
                cx,
            );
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
                let mut status = match loaded {
                    Ok(catalog) => {
                        view.apply_plugin_catalog(catalog, cx);
                        view.browser.plugins.writable = true;
                        "plugin catalog restored".to_owned()
                    }
                    Err(error) => {
                        view.browser.plugins.writable = false;
                        format!("plugin catalog unavailable · {error}")
                    }
                };
                match app {
                    Ok(path) => view.browser.plugins.app = Some(path),
                    Err(error) => {
                        view.browser.plugins.app = None;
                        status = format!("{status} · {error}");
                    }
                }
                view.browser.plugins.report(status, cx);
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                if let Some(request) = view.browser.plugins.queued_scan.take()
                    && view.browser.plugins.writable
                {
                    view.start_plugin_scan(request, cx);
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
    pub(super) fn set_plugin_test_app(
        &mut self,
        app: impl Into<Option<PathBuf>>,
        preferences: PathBuf,
    ) {
        self.browser.preferences_path = Some(preferences);
        self.browser.plugins.app = app.into();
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
        let query = self.browser.search.read(cx).text();
        let filter = self.browser.samples.filter(query);
        let active_tag = self.browser.samples.tag_filter.as_deref();
        let has_tag_filter = self.browser.samples.has_active_tags()
            || filter.has_content()
            || query.contains("tag:");
        // When tag filters or tag search are active, query all plugin rows and
        // let `item_matches_query` match both plugin names and assigned tags.
        let catalog_query =
            if has_tag_filter || !self.browser.samples.catalog.tagged_items().is_empty() {
                ""
            } else {
                query
            };
        let base = match self.browser.section {
            BrowserSection::Plugins | BrowserSection::All => self.browser.plugins.rows(
                catalog_query,
                self.browser.section == BrowserSection::Plugins,
                None,
            ),
            BrowserSection::Collection(index) => {
                let Some(item) = self.browser.layout.collections.get(index) else {
                    return Arc::new(Vec::new());
                };
                if item.plugins.is_empty() {
                    return Arc::new(Vec::new());
                }
                self.browser
                    .plugins
                    .rows(catalog_query, false, Some(&item.plugins))
            }
            _ => return Arc::new(Vec::new()),
        };
        if !has_tag_filter && catalog_query == query {
            return base;
        }
        Arc::new(
            base.iter()
                .filter(|row| {
                    let Some(groups) = filter.groups(
                        content::plugin(&row.class, &row.module),
                        row.reported_role.map(content::plugin_role),
                    ) else {
                        return false;
                    };
                    let key = plugin_tag_key(&row.module, &row.class);
                    self.browser.samples.catalog.item_matches_query(
                        &key,
                        &row.name,
                        &filter.text,
                        active_tag,
                        groups,
                    )
                })
                .cloned()
                .collect(),
        )
    }

    pub(super) fn browser_scroll_row(&self, index: usize, cx: &App) -> usize {
        if self.browser.section == BrowserSection::Plugins {
            PluginGroups::new(&self.browser_visible_plugins(cx)).visual_index(index)
        } else if self.browser.expansion.is_some() {
            let children = self.saved_rows(&self.browser_visible_entries(cx));
            if index >= children.start {
                index + children.len()
            } else {
                index
            }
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
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let queued = state.queued_scan.is_some();
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let queued = false;
        let can_scan = cfg!(all(target_os = "macos", target_arch = "aarch64"))
            && (state.loading || state.writable)
            && !state.busy
            && !state.picking
            && !self.browser.preferences_loading
            && self.browser.preferences_writable
            && has_source;
        let cancelling = state.busy || queued;
        let scan_label = scan_button_label(cancelling, can_scan, self.interaction.option_held);
        let cleanup_only = !state.loading && state.app.is_none() && can_scan;
        let scan_button = div()
            .id("scan-vst3")
            .debug_selector(|| "browser-vst3-scan".into())
            .text_xs()
            .cursor_pointer()
            .when(!cleanup_only || cancelling, |button| {
                button.tooltip(move |_, cx| {
                    let hint = if cancelling {
                        "cancel scan"
                    } else {
                        shortcut!(
                            "scan for new or changed vst3 · ",
                            option,
                            "-click to rescan all · executes trusted plugin code"
                        )
                    };
                    layout::browser_label_tooltip(hint, cx)
                })
            })
            .text_color(rgb(active_theme.color(if can_scan || cancelling {
                theme::PaletteRole::Text
            } else {
                theme::PaletteRole::Muted
            })))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &gpui::MouseDownEvent, _, cx| {
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    if view.browser.plugins.queued_scan.take().is_some() {
                        cx.notify();
                        return;
                    }
                    if view.browser.plugins.busy {
                        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                        if let Some(cancel) = &view.browser.plugins.cancellation {
                            let status = if cancel.cancel() {
                                "cancel requested · waiting for scanner cleanup".into()
                            } else {
                                "finishing catalog update".into()
                            };
                            view.browser.plugins.report(status, cx);
                            cx.notify();
                        }
                    } else if can_scan {
                        view.scan_configured_plugins(event.modifiers.alt, cx);
                    }
                }),
            )
            .child(theme::text(scan_label));
        div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_2()
            .px_1()
            .py_1()
            .child(scan_button)
            .when(
                cfg!(all(target_os = "macos", target_arch = "aarch64")) && !cancelling,
                |row| {
                    let enabled = (state.loading || state.writable) && !state.picking;
                    let button = div()
                        .id("scan-clap")
                        .debug_selector(|| "browser-clap-scan".into())
                        .text_xs()
                        .tooltip(|_, cx| {
                            layout::browser_label_tooltip(
                                "scan standard clap folders · executes trusted plugin code",
                                cx,
                            )
                        })
                        .text_color(rgb(active_theme.color(if enabled {
                            theme::PaletteRole::Text
                        } else {
                            theme::PaletteRole::Muted
                        })))
                        .when(enabled, |button| {
                            button.cursor_pointer().on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_view, _, _, _cx| {
                                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                                    _view.start_plugin_scan(PluginScan::Clap, _cx);
                                }),
                            )
                        });
                    row.child(button.child(theme::text("scan clap")))
                },
            )
            .when(state.busy, |row| {
                row.children([div()
                    .debug_selector(|| "browser-vst3-scan-activity".into())
                    .text_xs()
                    .child(theme::text("●"))
                    .with_animation(
                        "vst3-scan-pulse",
                        gpui::Animation::new(std::time::Duration::from_millis(900)).repeat(),
                        |dot, progress| {
                            dot.opacity(0.35 + 0.65 * (1.0 - (2.0 * progress - 1.0).abs()))
                        },
                    )])
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn scan_button_label_reflects_option_modifier_and_busy_state() {
        assert_eq!(scan_button_label(false, true, false), "scan vst3");
        assert_eq!(scan_button_label(false, true, true), "rescan all vst3");
        assert_eq!(scan_button_label(false, false, true), "scan vst3");
        assert_eq!(scan_button_label(true, true, true), "cancel scan");
        assert_eq!(scan_button_label(true, false, false), "cancel scan");
    }

    #[test]
    fn scan_progress_preserves_native_module_names_at_final_display() {
        let path = Path::new("PlugIns/MiXeD\u{2068}Room\u{2069}.vst3");
        assert_eq!(
            theme::text(scan_progress_text(PluginFormat::Vst3, Some(path))).as_ref(),
            "scanning vst3 · MiXeD\u{2068}Room\u{2069}"
        );
        assert_eq!(
            scan_progress_text(PluginFormat::Clap, None),
            "scanning clap…"
        );
        for module in [None, Some(Path::new("/"))] {
            assert_eq!(
                theme::text(scan_progress_text(PluginFormat::Vst3, module)).as_ref(),
                "scanning vst3…"
            );
        }
    }
}
