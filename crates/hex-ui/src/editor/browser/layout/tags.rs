//! Browser tag filter selector, universal item tag editor drawer, and taxonomy management UI.
use super::*;
use hex_library::catalog::{AudioCodec, CatalogSort};
use samples::DurationFilter;
use std::collections::{BTreeMap, BTreeSet};

const SORT_OPTIONS: [(CatalogSort, &str, &str); 8] = [
    (CatalogSort::NameAsc, "name-asc", "name ↑"),
    (CatalogSort::NameDesc, "name-desc", "name ↓"),
    (CatalogSort::DurationAsc, "duration-asc", "dur ↑"),
    (CatalogSort::DurationDesc, "duration-desc", "dur ↓"),
    (CatalogSort::SampleRateDesc, "rate-desc", "rate ↓"),
    (CatalogSort::SampleRateAsc, "rate-asc", "rate ↑"),
    (CatalogSort::BitDepthDesc, "bits-desc", "bits ↓"),
    (CatalogSort::SizeDesc, "size-desc", "size ↓"),
];

const CODEC_OPTIONS: [(AudioCodec, &str, &str); 4] = [
    (AudioCodec::WavPcm, "wav", "wav"),
    (AudioCodec::WavFloat, "wav-f", "wav-f"),
    (AudioCodec::AiffPcm, "aiff", "aiff"),
    (AudioCodec::Flac, "flac", "flac"),
];

const SAMPLE_RATE_OPTIONS: [(u32, &str, &str); 4] = [
    (44_100, "44100", "44.1k"),
    (48_000, "48000", "48k"),
    (88_200, "88200", "88.2k"),
    (96_000, "96000", "96k"),
];

const CHANNEL_OPTIONS: [(u16, &str, &str); 2] = [(1, "1", "mono"), (2, "2", "stereo")];

static PRESET_TAGS: std::sync::LazyLock<BTreeSet<&'static str>> = std::sync::LazyLock::new(|| {
    TAG_GROUPS
        .iter()
        .flat_map(|(_, tags)| tags.iter().copied())
        .collect()
});

#[derive(Clone, Copy, PartialEq, Eq)]
enum TagAssignState {
    None,
    Partial,
    All,
}

impl TagAssignState {
    fn glyph(self) -> &'static str {
        match self {
            Self::None => "☐",
            Self::Partial => "⊟",
            Self::All => "☑",
        }
    }
}

struct CustomTagRow {
    name: String,
    parent: Option<String>,
    depth: usize,
}

/// Orders all non-preset tags (plus any taxonomy-defined tags whose parent or
/// children are custom) in deterministic pre-order tree traversal so nested
/// tags render directly below their parent.
fn ordered_custom_tags(
    all_tags: &[String],
    taxonomy: &BTreeMap<String, Option<String>>,
) -> Vec<CustomTagRow> {
    let custom_set: BTreeSet<&str> = all_tags
        .iter()
        .map(String::as_str)
        .filter(|tag| !PRESET_TAGS.contains(*tag))
        .collect();
    if custom_set.is_empty() {
        return Vec::new();
    }
    let mut children_by_parent: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut roots: Vec<&str> = Vec::new();
    for &tag in &custom_set {
        let parent = taxonomy.get(tag).and_then(|p| p.as_deref());
        if let Some(parent_name) = parent
            && custom_set.contains(parent_name)
        {
            children_by_parent.entry(parent_name).or_default().push(tag);
        } else {
            roots.push(tag);
        }
    }
    roots.sort_unstable();
    for kids in children_by_parent.values_mut() {
        kids.sort_unstable();
    }
    let mut out = Vec::with_capacity(custom_set.len());
    let mut visited = BTreeSet::new();
    fn visit<'a>(
        node: &'a str,
        depth: usize,
        taxonomy: &BTreeMap<String, Option<String>>,
        children: &BTreeMap<&'a str, Vec<&'a str>>,
        visited: &mut BTreeSet<&'a str>,
        out: &mut Vec<CustomTagRow>,
    ) {
        if !visited.insert(node) || depth > hex_library::boundary::MAX_TAXONOMY_DEPTH {
            return;
        }
        let parent = taxonomy.get(node).and_then(|p| p.clone());
        out.push(CustomTagRow {
            name: node.to_owned(),
            parent,
            depth,
        });
        if let Some(kids) = children.get(node) {
            for &kid in kids {
                visit(kid, depth + 1, taxonomy, children, visited, out);
            }
        }
    }
    for root in roots {
        visit(
            root,
            0,
            taxonomy,
            &children_by_parent,
            &mut visited,
            &mut out,
        );
    }
    // Defensive fallback for any remaining entry.
    for tag in custom_set {
        if visited.insert(tag) {
            out.push(CustomTagRow {
                name: tag.to_owned(),
                parent: taxonomy.get(tag).and_then(|p| p.clone()),
                depth: 0,
            });
        }
    }
    out
}

fn render_tag_chip(
    active_theme: theme::ActiveTheme,
    id: (&'static str, usize),
    selector: String,
    label: String,
    active: bool,
    on_click: impl Fn(&mut EditorView, &MouseDownEvent, &mut Window, &mut Context<EditorView>) + 'static,
    cx: &mut Context<EditorView>,
) -> gpui::Stateful<Div> {
    let chip_bg = if active {
        active_theme.color(theme::PaletteRole::Secondary)
    } else {
        active_theme.color(theme::PaletteRole::Background)
    };
    let chip_ink = if active {
        theme::readable_text(chip_bg, active_theme.color(theme::PaletteRole::Background))
    } else {
        active_theme.color(theme::PaletteRole::Text)
    };
    div()
        .id(id)
        .debug_selector(move || selector.clone())
        .cursor_pointer()
        .px_1()
        .py(px(1.0))
        .rounded(px(2.0))
        .border_1()
        .border_color(rgb(active_theme.color(if active {
            theme::PaletteRole::Secondary
        } else {
            theme::PaletteRole::Border
        })))
        .bg(rgb(chip_bg))
        .text_xs()
        .text_color(rgb(chip_ink))
        .on_mouse_down(MouseButton::Left, cx.listener(on_click))
        .child(theme::text(label))
}

fn mini_action(
    active_theme: theme::ActiveTheme,
    id: (&'static str, usize),
    selector: String,
    glyph: &'static str,
    tooltip: &'static str,
    on_click: impl Fn(&mut EditorView, &MouseDownEvent, &mut Window, &mut Context<EditorView>) + 'static,
    cx: &mut Context<EditorView>,
) -> gpui::Stateful<Div> {
    let description = theme::text(tooltip);
    div()
        .id(id)
        .debug_selector(move || selector.clone())
        .cursor_pointer()
        .px(px(2.0))
        .rounded(px(2.0))
        .text_xs()
        .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
        .hover(move |s| {
            s.bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
                .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
        })
        .tooltip(move |_, cx| {
            cx.new(|_| super::super::super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: description.clone(),
            })
            .into()
        })
        .on_mouse_down(MouseButton::Left, cx.listener(on_click))
        .child(theme::text(glyph))
}

impl EditorView {
    pub(in crate::editor::browser) fn browser_tag_selector(&self, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        if !self.browser.layout.tags_visible {
            return div();
        }
        let mut outer = div()
            .id("browser-tag-selector")
            .max_h(px(180.0))
            .flex_shrink_0()
            .min_h_0()
            .flex()
            .flex_col()
            .debug_selector(|| "browser-tag-selector".to_owned());
        let active_count = self.browser.samples.active_filter_count();
        if active_count > 0 {
            let matching = self.browser_result_count(cx);
            outer = outer.child(
                div()
                    .flex_shrink_0()
                    .px_2()
                    .py(px(2.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .border_b_1()
                    .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                    .child(
                        browser_caption(format!("{active_count} active · {matching} matching"))
                            .text_color(rgb(active_theme.color(theme::PaletteRole::Muted))),
                    )
                    .child(
                        div()
                            .id("browser-tag-clear")
                            .debug_selector(|| "browser-tag-clear".to_owned())
                            .cursor_pointer()
                            .px_1()
                            .rounded(px(2.0))
                            .bg(rgb(active_theme.color(theme::PaletteRole::Raised)))
                            .hover(move |s| {
                                s.bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
                            })
                            .text_xs()
                            .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|view, _, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    view.browser.samples.clear_active_filters();
                                    view.reset_browser_filter_selection();
                                    cx.notify();
                                }),
                            )
                            .child(theme::text("clear")),
                    ),
            );
        }
        let mut tags = div()
            .id("browser-tag-selector-groups")
            .debug_selector(|| "browser-tag-selector-groups".to_owned())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        for (index, (name, values)) in TAG_GROUPS.into_iter().enumerate() {
            let open = self.browser.layout.group_open[index];
            let selected_in_group = self.browser.samples.group_tag_count(index);
            let heading = if selected_in_group > 0 {
                format!(
                    "{name} ({selected_in_group}) {}",
                    if open { "▾" } else { "▸" }
                )
            } else {
                format!("{name} {}", if open { "▾" } else { "▸" })
            };
            let mut group = browser_divider(active_theme).child(
                div()
                    .id(("browser-tag-group", index))
                    .debug_selector(move || format!("browser-tag-group-{index}"))
                    .cursor_pointer()
                    .px_2()
                    .py(px(2.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _, cx| {
                            view.browser.layout.group_open[index] =
                                !view.browser.layout.group_open[index];
                            cx.notify();
                        }),
                    )
                    .child(browser_caption(heading)),
            );
            if open {
                group = group.child(div().px_2().pb_1().flex().flex_wrap().gap_1().children(
                    values.iter().enumerate().map(|(value_idx, &value)| {
                        let active = self.browser.samples.is_group_tag_active(index, value);
                        render_tag_chip(
                            active_theme,
                            ("browser-tag-chip", index * 32 + value_idx),
                            format!("browser-tag-chip-{index}-{value}"),
                            value.to_owned(),
                            active,
                            move |view, _, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                view.browser.samples.toggle_group_tag(index, value);
                                view.browser.random_context_sample = None;
                                view.browser.selected_index = 0;
                                view.browser.selected_indices.clear();
                                cx.notify();
                            },
                            cx,
                        )
                    }),
                ));
            }
            tags = tags.child(group);
        }
        let custom_rows = ordered_custom_tags(
            self.browser.samples.tag_names(),
            self.browser.samples.catalog.tag_taxonomy(),
        );
        if !custom_rows.is_empty() {
            let group_idx = samples::CUSTOM_TAG_GROUP;
            let open = self.browser.layout.group_open[group_idx];
            let selected_in_group = self.browser.samples.group_tag_count(group_idx);
            let heading = if selected_in_group > 0 {
                format!(
                    "custom ({selected_in_group}) {}",
                    if open { "▾" } else { "▸" }
                )
            } else {
                format!("custom {}", if open { "▾" } else { "▸" })
            };
            let mut group = browser_divider(active_theme).child(
                div()
                    .id(("browser-tag-group", group_idx))
                    .debug_selector(move || format!("browser-tag-group-{group_idx}"))
                    .cursor_pointer()
                    .px_2()
                    .py(px(2.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _, cx| {
                            view.browser.layout.group_open[group_idx] =
                                !view.browser.layout.group_open[group_idx];
                            cx.notify();
                        }),
                    )
                    .child(browser_caption(heading)),
            );
            if open {
                group = group.child(div().px_2().pb_1().flex().flex_wrap().gap_1().children(
                    custom_rows.into_iter().enumerate().map(|(val_idx, row)| {
                        let active = self
                            .browser
                            .samples
                            .is_group_tag_active(group_idx, &row.name);
                        let label = match row.parent.as_deref() {
                            Some(parent) => format!("{parent} › {}", row.name),
                            None => row.name.clone(),
                        };
                        let tag_click = row.name.clone();
                        render_tag_chip(
                            active_theme,
                            ("browser-tag-chip-custom", val_idx),
                            format!("browser-tag-chip-{group_idx}-{}", row.name),
                            label,
                            active,
                            move |view, _, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                view.browser.samples.toggle_group_tag(group_idx, &tag_click);
                                view.browser.random_context_sample = None;
                                view.browser.selected_index = 0;
                                view.browser.selected_indices.clear();
                                cx.notify();
                            },
                            cx,
                        )
                    }),
                ));
            }
            tags = tags.child(group);
        }
        tags = tags.child(self.browser_metadata_and_sort_group(active_theme, cx));
        div().child(outer.child(tags))
    }

    fn reset_browser_filter_selection(&mut self) {
        self.browser.random_context_sample = None;
        self.browser.selected_index = 0;
        self.browser.selected_indices.clear();
    }

    fn browser_metadata_and_sort_group(
        &self,
        active_theme: theme::ActiveTheme,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self.browser.layout.metadata_filters_open;
        let active_meta = self.browser.samples.active_metadata_and_sort_count();
        let heading = if active_meta > 0 {
            format!(
                "audio & sort ({active_meta}) {}",
                if open { "▾" } else { "▸" }
            )
        } else {
            format!("audio & sort {}", if open { "▾" } else { "▸" })
        };
        let mut group = browser_divider(active_theme).child(
            div()
                .id("browser-metadata-group")
                .debug_selector(|| "browser-metadata-group".to_owned())
                .cursor_pointer()
                .px_2()
                .py(px(2.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.browser.layout.metadata_filters_open =
                            !view.browser.layout.metadata_filters_open;
                        cx.notify();
                    }),
                )
                .child(browser_caption(heading)),
        );
        if !open {
            return group;
        }
        fn metadata_chip_row<T: Copy + 'static>(
            active_theme: theme::ActiveTheme,
            (title, id_prefix, selector_prefix): (&'static str, &'static str, &'static str),
            options: impl IntoIterator<Item = (T, &'static str, &'static str)>,
            is_active: impl Fn(T) -> bool,
            apply: fn(&mut samples::SampleBrowser, T),
            cx: &mut Context<EditorView>,
        ) -> Div {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                        .child(theme::text(title)),
                )
                .children(
                    options
                        .into_iter()
                        .enumerate()
                        .map(|(idx, (value, slug, label))| {
                            render_tag_chip(
                                active_theme,
                                (id_prefix, idx),
                                format!("{selector_prefix}-{slug}"),
                                label.to_owned(),
                                is_active(value),
                                move |view, _, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    apply(&mut view.browser.samples, value);
                                    view.reset_browser_filter_selection();
                                    cx.notify();
                                },
                                cx,
                            )
                        }),
                )
        }
        let sort_row = metadata_chip_row(
            active_theme,
            ("sort", "browser-sort-chip", "browser-sort"),
            SORT_OPTIONS,
            |sort| self.browser.samples.sort == sort,
            samples::SampleBrowser::set_sort,
            cx,
        );
        let codec_row = metadata_chip_row(
            active_theme,
            ("codec", "browser-meta-codec-chip", "browser-meta-codec"),
            CODEC_OPTIONS,
            |codec| self.browser.samples.codec_filter == Some(codec),
            samples::SampleBrowser::toggle_codec_filter,
            cx,
        );
        let rate_row = metadata_chip_row(
            active_theme,
            ("rate", "browser-meta-rate-chip", "browser-meta-rate"),
            SAMPLE_RATE_OPTIONS,
            |rate| self.browser.samples.sample_rate_filter == Some(rate),
            samples::SampleBrowser::toggle_sample_rate_filter,
            cx,
        );
        let ch_row = metadata_chip_row(
            active_theme,
            ("ch", "browser-meta-ch-chip", "browser-meta-ch"),
            CHANNEL_OPTIONS,
            |channels| self.browser.samples.channels_filter == Some(channels),
            samples::SampleBrowser::toggle_channels_filter,
            cx,
        );
        let dur_row = metadata_chip_row(
            active_theme,
            ("len", "browser-meta-dur-chip", "browser-meta-dur"),
            DurationFilter::ALL
                .into_iter()
                .map(|d| (d, d.selector_id(), d.label())),
            |duration| self.browser.samples.duration_filter == Some(duration),
            samples::SampleBrowser::toggle_duration_filter,
            cx,
        );
        group = group.child(
            div()
                .px_2()
                .pb_1()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(sort_row)
                .child(codec_row)
                .child(rate_row)
                .child(ch_row)
                .child(dur_row),
        );
        group
    }

    pub(super) fn browser_tag_target_sample(&self, cx: &App) -> Option<PathBuf> {
        if self.browser.section == BrowserSection::Instruments {
            return None;
        }
        self.browser_selected_sample(cx)
    }

    fn browser_collection_assignment_target(&self, cx: &App) -> Option<BrowserItemKey> {
        if let Some(path) = self.browser_tag_target_sample(cx) {
            return Some(BrowserItemKey::Entry(path, EntryKind::WaveAudio));
        }
        self.browser_selected_item(cx).filter(|item| {
            matches!(
                item,
                BrowserItemKey::Device(..)
                    | BrowserItemKey::Plugin(_, hex_plugin_catalog::RowClass::Vst3(_))
            )
        })
    }

    fn tag_assign_state(&self, targets: &[BrowserTagTarget], tag: &str) -> TagAssignState {
        if targets.is_empty() {
            return TagAssignState::None;
        }
        let count = targets
            .iter()
            .filter(|target| {
                self.tags_for_browser_target(target)
                    .is_some_and(|set| set.contains(tag))
            })
            .count();
        if count == 0 {
            TagAssignState::None
        } else if count == targets.len() {
            TagAssignState::All
        } else {
            TagAssignState::Partial
        }
    }

    pub(in crate::editor::browser) fn browser_tag_editor(
        &self,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.browser.layout.editor_visible {
            return None;
        }
        let active_theme = theme::ActiveTheme::get(cx);
        let collection_target = self.browser_collection_assignment_target(cx).map(Rc::new);
        let targets = Rc::new(self.browser_selected_tag_targets(cx));
        let header_status = match targets.len() {
            0 => "select an item to edit tags".into(),
            1 => {
                let count = self
                    .tags_for_browser_target(&targets[0])
                    .map_or(0, BTreeSet::len);
                format!("{count} assigned")
            }
            n => format!("{n} items selected"),
        };
        let mut editor = div()
            .id("browser-tag-editor")
            .w(px(self.browser.layout.editor_width(width)))
            .flex_shrink_0()
            .min_h_0()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .debug_selector(|| "browser-tag-editor".to_owned())
            .child(
                div()
                    .h(px(26.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
                    .child(browser_caption("tag editor").px_1().flex_1())
                    .child(self.browser_icon(
                        "⊗",
                        "close tag editor",
                        |view, _, cx| {
                            view.browser.layout.editor_visible = false;
                            cx.notify();
                        },
                        cx,
                    )),
            )
            .child(browser_heading(active_theme, &header_status))
            .child(
                browser_caption(if self.browser.results_focused {
                    self.browser_selected_label(cx)
                } else {
                    "no item selected".into()
                })
                .px_2()
                .overflow_hidden()
                .text_ellipsis(),
            );
        let mut groups = div()
            .id("browser-tag-editor-groups")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        if !self.browser.layout.collections.is_empty() {
            groups = groups.child(self.browser_tag_editor_collections(
                active_theme,
                collection_target,
                cx,
            ));
        }
        let automatic = self.selected_content_tag(cx);
        for (group_idx, (name, values)) in TAG_GROUPS.into_iter().enumerate() {
            let open = self.browser.layout.editor_group_open[group_idx];
            let mut section = browser_divider(active_theme).child(
                div()
                    .id(("browser-tag-editor-group", group_idx))
                    .debug_selector(move || format!("browser-tag-editor-group-{group_idx}"))
                    .cursor_pointer()
                    .px_2()
                    .py(px(2.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _, cx| {
                            view.browser.layout.editor_group_open[group_idx] =
                                !view.browser.layout.editor_group_open[group_idx];
                            cx.notify();
                        }),
                    )
                    .child(browser_caption(format!(
                        "{name} {}",
                        if open { "▾" } else { "▸" }
                    ))),
            );
            if open {
                for (val_idx, &value) in values.iter().enumerate() {
                    let state = self.tag_assign_state(&targets, value);
                    let inferred = group_idx == 0 && automatic == Some(value);
                    if !inferred
                        && content::AUTOMATIC.contains(&value)
                        && matches!(state, TagAssignState::None)
                    {
                        continue;
                    }
                    let targets_for_click = Rc::clone(&targets);
                    let label = if inferred {
                        format!("☑ {value} · auto")
                    } else {
                        format!("{} {value}", state.glyph())
                    };
                    let enabled = !targets_for_click.is_empty() && !inferred;
                    section = section.child(
                        div()
                            .id(("browser-tag-editor-row", group_idx * 32 + val_idx))
                            .debug_selector(move || {
                                format!("browser-tag-editor-toggle-{group_idx}-{value}")
                            })
                            .px_2()
                            .py(px(2.0))
                            .when(enabled, |row| {
                                row.cursor_pointer().hover(move |s| {
                                    s.bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
                                })
                            })
                            .text_xs()
                            .text_color(rgb(active_theme.color(match state {
                                TagAssignState::All => theme::PaletteRole::Secondary,
                                TagAssignState::Partial => theme::PaletteRole::Primary,
                                TagAssignState::None if enabled => theme::PaletteRole::Text,
                                TagAssignState::None => theme::PaletteRole::Muted,
                            })))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |view, _, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    if enabled
                                        && view.browser_selected_tag_targets(cx)
                                            == *targets_for_click
                                        && let Err(err) = view.bulk_toggle_browser_targets_tag(
                                            &targets_for_click,
                                            value,
                                            cx,
                                        )
                                    {
                                        view.browser.layout.mini_tag_error = Some(err.into());
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(theme::text(label)),
                    );
                }
            }
            groups = groups.child(section);
        }
        groups = groups.child(self.browser_tag_editor_custom_taxonomy(active_theme, targets, cx));
        editor = editor.child(groups);
        Some(div().flex().flex_shrink_0().min_h_0().child(editor))
    }

    fn browser_tag_editor_collections(
        &self,
        active_theme: theme::ActiveTheme,
        target: Option<Rc<BrowserItemKey>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut col_section =
            browser_divider(active_theme).child(browser_heading(active_theme, "collections"));
        for (idx, item) in self
            .browser
            .layout
            .collections
            .iter()
            .enumerate()
            .filter(|(_, item)| item.enabled)
            .take(MAX_EDITABLE_COLLECTIONS)
        {
            let destination = item.target(idx);
            let col_name = &destination.name;
            let col_color = item.color;
            let assigned = match target.as_deref() {
                Some(BrowserItemKey::Entry(path, EntryKind::WaveAudio)) => self
                    .browser
                    .samples
                    .catalog
                    .collection_members(col_name)
                    .is_some_and(|members| members.contains(path)),
                Some(BrowserItemKey::Device(class, id)) => collection_device_key(*class, *id)
                    .is_some_and(|key| item.devices.contains(&key)),
                Some(BrowserItemKey::Plugin(module, hex_plugin_catalog::RowClass::Vst3(cid))) => {
                    item.plugins
                        .iter()
                        .any(|saved| &saved.module == module && &saved.cid == cid)
                }
                _ => false,
            };
            let painted_target = target.clone();
            let enabled = painted_target.is_some();
            let label = format!("{} {col_name}", if assigned { "☑" } else { "☐" });
            col_section = col_section.child(
                div()
                    .id(("browser-collection-assign", idx))
                    .debug_selector(move || format!("browser-collection-assign-{idx}"))
                    .px_2()
                    .py(px(2.0))
                    .flex()
                    .items_center()
                    .gap_1()
                    .when(enabled, |row| {
                        row.cursor_pointer().hover(move |s| {
                            s.bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
                        })
                    })
                    .text_xs()
                    .text_color(rgb(active_theme.color(if assigned {
                        theme::PaletteRole::Secondary
                    } else if enabled {
                        theme::PaletteRole::Text
                    } else {
                        theme::PaletteRole::Muted
                    })))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            if view
                                .browser
                                .layout
                                .collection_at_target(&destination)
                                .is_none_or(|item| !item.enabled)
                            {
                                return;
                            }
                            let current = view.browser_collection_assignment_target(cx);
                            if current.as_ref() != painted_target.as_deref() {
                                return;
                            }
                            let outcome = match current {
                                Some(BrowserItemKey::Entry(path, EntryKind::WaveAudio)) => {
                                    view.toggle_sample_collection(&path, &destination.name, cx)
                                }
                                Some(BrowserItemKey::Device(class, id)) => {
                                    view.toggle_device_collection(class, id, idx, cx)
                                }
                                Some(BrowserItemKey::Plugin(
                                    module,
                                    hex_plugin_catalog::RowClass::Vst3(cid),
                                )) => view.toggle_plugin_collection(module, cid, idx, cx),
                                _ => return,
                            };
                            if let Err(err) = outcome {
                                view.browser.layout.mini_tag_error = Some(err.into());
                            }
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .size(px(6.0))
                            .flex_shrink_0()
                            .bg(rgb(theme::element_colors(active_theme, col_color).accent)),
                    )
                    .child(theme::text(label)),
            );
        }
        if let Some(input) = self.browser.layout.collection_add_input.clone() {
            let input_for_keys = input.clone();
            col_section = col_section.child(
                div()
                    .id("browser-collection-add-input")
                    .debug_selector(|| "browser-collection-add-input".to_owned())
                    .px_2()
                    .py(px(2.0))
                    .on_key_down(cx.listener(
                        move |view, event: &gpui::KeyDownEvent, window, cx| {
                            if event.keystroke.modifiers.modified() {
                                return;
                            }
                            match event.keystroke.key.as_str() {
                                "enter" => {
                                    let raw = input_for_keys.read(cx).text().to_owned();
                                    match view.create_browser_collection(
                                        &raw,
                                        hex_project::ElementColor::Amber,
                                        cx,
                                    ) {
                                        Ok(_) => {
                                            view.browser.layout.mini_tag_error = None;
                                            view.browser.layout.collection_add_input = None;
                                            view.browser.results_focus.focus(window);
                                        }
                                        Err(err) => {
                                            view.browser.layout.mini_tag_error = Some(err.into());
                                        }
                                    }
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                                "escape" => {
                                    view.browser.layout.collection_add_input = None;
                                    view.browser.results_focus.focus(window);
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                                _ => {}
                            }
                        },
                    ))
                    .child(input),
            );
        } else if self.browser.layout.collections.len() < MAX_EDITABLE_COLLECTIONS {
            col_section = col_section.child(
                div()
                    .id("browser-collection-add")
                    .debug_selector(|| "browser-collection-add".to_owned())
                    .px_2()
                    .py(px(2.0))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            let input = cx.new(|cx| browser_input::collection_name_input(None, cx));
                            let focus = input.read(cx).focus_handle().clone();
                            view.browser.layout.collection_add_input = Some(input);
                            focus.focus(window);
                            cx.notify();
                        }),
                    )
                    .child(theme::text("+ new collection…")),
            );
        }
        col_section
    }

    fn browser_tag_editor_custom_taxonomy(
        &self,
        active_theme: theme::ActiveTheme,
        targets: Rc<Vec<BrowserTagTarget>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let custom_rows = ordered_custom_tags(
            self.browser.samples.tag_names(),
            self.browser.samples.catalog.tag_taxonomy(),
        );
        let mut custom =
            browser_divider(active_theme).child(browser_heading(active_theme, "custom tags"));
        let all_tag_names = self.browser.samples.tag_names().to_vec();

        for (idx, row) in custom_rows.into_iter().enumerate() {
            let tag = row.name;
            let state = self.tag_assign_state(&targets, &tag);
            let enabled = !targets.is_empty();
            let renaming_this = self
                .browser
                .layout
                .tag_rename_input
                .as_ref()
                .is_some_and(|(old, _)| old == &tag);
            if renaming_this
                && let Some((old_name, input)) = self.browser.layout.tag_rename_input.clone()
            {
                let input_for_keys = input.clone();
                custom = custom.child(
                    div()
                        .id("browser-tag-rename-input")
                        .debug_selector(|| "browser-tag-rename-input".to_owned())
                        .px_2()
                        .py(px(2.0))
                        .on_key_down(cx.listener(
                            move |view, event: &gpui::KeyDownEvent, window, cx| {
                                if event.keystroke.modifiers.modified() {
                                    return;
                                }
                                match event.keystroke.key.as_str() {
                                    "enter" => {
                                        let raw = input_for_keys.read(cx).text().to_owned();
                                        match view.rename_browser_tag(&old_name, &raw, cx) {
                                            Ok(_) => {
                                                view.browser.layout.mini_tag_error = None;
                                                view.browser.layout.tag_rename_input = None;
                                                view.browser.results_focus.focus(window);
                                            }
                                            Err(err) => {
                                                view.browser.layout.mini_tag_error =
                                                    Some(err.into());
                                            }
                                        }
                                        cx.stop_propagation();
                                        cx.notify();
                                    }
                                    "escape" => {
                                        view.browser.layout.tag_rename_input = None;
                                        view.browser.results_focus.focus(window);
                                        cx.stop_propagation();
                                        cx.notify();
                                    }
                                    _ => {}
                                }
                            },
                        ))
                        .child(input),
                );
                continue;
            }
            let indent = "  ".repeat(row.depth);
            let branch = if row.depth > 0 { "↳ " } else { "" };
            let label = format!("{indent}{branch}{} {tag}", state.glyph());
            let targets_for_click = Rc::clone(&targets);
            let tag_toggle = tag.clone();
            let tag_selector = tag.clone();
            let tag_child = tag.clone();
            let tag_child_sel = tag.clone();
            let tag_rename = tag.clone();
            let tag_rename_sel = tag.clone();
            let tag_reparent = tag.clone();
            let tag_reparent_sel = tag.clone();
            let tag_merge = tag.clone();
            let tag_merge_sel = tag.clone();
            let tag_delete = tag.clone();
            let tag_delete_sel = tag.clone();

            custom = custom.child(
                div()
                    .px_2()
                    .py(px(1.0))
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(
                        div()
                            .id(("browser-tag-editor-custom", idx))
                            .debug_selector(move || {
                                format!("browser-tag-editor-custom-{tag_selector}")
                            })
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .when(enabled, |r| {
                                r.cursor_pointer().hover(move |s| {
                                    s.bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
                                })
                            })
                            .text_xs()
                            .text_color(rgb(active_theme.color(match state {
                                TagAssignState::All => theme::PaletteRole::Secondary,
                                TagAssignState::Partial => theme::PaletteRole::Primary,
                                TagAssignState::None if enabled => theme::PaletteRole::Text,
                                TagAssignState::None => theme::PaletteRole::Muted,
                            })))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |view, _, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    if enabled
                                        && view.browser_selected_tag_targets(cx)
                                            == *targets_for_click
                                        && let Err(err) = view.bulk_toggle_browser_targets_tag(
                                            &targets_for_click,
                                            &tag_toggle,
                                            cx,
                                        )
                                    {
                                        view.browser.layout.mini_tag_error = Some(err.into());
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(theme::text(label)),
                    )
                    .child(mini_action(
                        active_theme,
                        ("browser-tag-add-child", idx),
                        format!("browser-tag-add-child-{tag_child_sel}"),
                        "+",
                        "add child tag",
                        move |view, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            let input = cx
                                .new(|cx| browser_input::taxonomy_tag_input(None, "child tag", cx));
                            let focus = input.read(cx).focus_handle().clone();
                            view.browser.layout.tag_rename_input = None;
                            view.browser.layout.tag_reparent_source = None;
                            view.browser.layout.tag_merge_source = None;
                            view.browser.layout.tag_create_input =
                                Some((Some(tag_child.clone()), input));
                            focus.focus(window);
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(mini_action(
                        active_theme,
                        ("browser-tag-rename", idx),
                        format!("browser-tag-rename-{tag_rename_sel}"),
                        "✎",
                        "rename tag",
                        move |view, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            let input = cx.new(|cx| {
                                browser_input::taxonomy_tag_input(Some(&tag_rename), "tag name", cx)
                            });
                            let focus = input.read(cx).focus_handle().clone();
                            view.browser.layout.tag_create_input = None;
                            view.browser.layout.tag_reparent_source = None;
                            view.browser.layout.tag_merge_source = None;
                            view.browser.layout.tag_rename_input =
                                Some((tag_rename.clone(), input));
                            focus.focus(window);
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(mini_action(
                        active_theme,
                        ("browser-tag-reparent", idx),
                        format!("browser-tag-reparent-{tag_reparent_sel}"),
                        "⤴",
                        "move under parent tag",
                        move |view, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            view.browser.layout.tag_merge_source = None;
                            view.browser.layout.tag_reparent_source =
                                if view.browser.layout.tag_reparent_source.as_deref()
                                    == Some(tag_reparent.as_str())
                                {
                                    None
                                } else {
                                    Some(tag_reparent.clone())
                                };
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(mini_action(
                        active_theme,
                        ("browser-tag-merge", idx),
                        format!("browser-tag-merge-{tag_merge_sel}"),
                        "⑂",
                        "merge into another tag",
                        move |view, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            view.browser.layout.tag_reparent_source = None;
                            view.browser.layout.tag_merge_source =
                                if view.browser.layout.tag_merge_source.as_deref()
                                    == Some(tag_merge.as_str())
                                {
                                    None
                                } else {
                                    Some(tag_merge.clone())
                                };
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(mini_action(
                        active_theme,
                        ("browser-tag-delete", idx),
                        format!("browser-tag-delete-{tag_delete_sel}"),
                        "×",
                        "delete tag",
                        move |view, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            if view.browser.layout.tag_reparent_source.as_deref()
                                == Some(tag_delete.as_str())
                            {
                                view.browser.layout.tag_reparent_source = None;
                            }
                            if view.browser.layout.tag_merge_source.as_deref()
                                == Some(tag_delete.as_str())
                            {
                                view.browser.layout.tag_merge_source = None;
                            }
                            view.delete_browser_tag(&tag_delete, cx);
                            cx.notify();
                        },
                        cx,
                    )),
            );

            if self.browser.layout.tag_reparent_source.as_deref() == Some(tag.as_str()) {
                custom = custom.child(self.browser_tag_reparent_picker(
                    active_theme,
                    &tag,
                    &all_tag_names,
                    cx,
                ));
            }
            if self.browser.layout.tag_merge_source.as_deref() == Some(tag.as_str()) {
                custom = custom.child(self.browser_tag_merge_picker(
                    active_theme,
                    &tag,
                    &all_tag_names,
                    cx,
                ));
            }
        }

        if let Some((parent, input)) = self.browser.layout.tag_create_input.clone() {
            let input_for_keys = input.clone();
            let caption = match parent.as_deref() {
                Some(p) => format!("new child under {p}:"),
                None => "new tag (or parent/child):".into(),
            };
            custom = custom.child(
                div()
                    .id("browser-tag-create-input")
                    .debug_selector(|| "browser-tag-create-input".to_owned())
                    .px_2()
                    .py(px(2.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        browser_caption(caption)
                            .text_color(rgb(active_theme.color(theme::PaletteRole::Muted))),
                    )
                    .on_key_down(cx.listener(
                        move |view, event: &gpui::KeyDownEvent, window, cx| {
                            if event.keystroke.modifiers.modified() {
                                return;
                            }
                            match event.keystroke.key.as_str() {
                                "enter" => {
                                    let raw = input_for_keys.read(cx).text().to_owned();
                                    let outcome = if let Some(explicit_parent) = parent.as_deref() {
                                        view.define_browser_tag(&raw, Some(explicit_parent), cx)
                                    } else if let Some((p, c)) = raw.split_once('/') {
                                        view.define_browser_tag(p, None, cx)
                                            .and_then(|_| view.define_browser_tag(c, Some(p), cx))
                                    } else {
                                        view.define_browser_tag(&raw, None, cx)
                                    };
                                    match outcome {
                                        Ok(_) => {
                                            view.browser.layout.mini_tag_error = None;
                                            view.browser.layout.tag_create_input = None;
                                            view.browser.results_focus.focus(window);
                                        }
                                        Err(err) => {
                                            view.browser.layout.mini_tag_error = Some(err.into());
                                        }
                                    }
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                                "escape" => {
                                    view.browser.layout.tag_create_input = None;
                                    view.browser.results_focus.focus(window);
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                                _ => {}
                            }
                        },
                    ))
                    .child(input),
            );
        } else {
            custom = custom.child(
                div()
                    .id("browser-tag-create")
                    .debug_selector(|| "browser-tag-create".to_owned())
                    .px_2()
                    .py(px(2.0))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            let input = cx.new(|cx| {
                                browser_input::taxonomy_tag_input(None, "tag or parent/child", cx)
                            });
                            let focus = input.read(cx).focus_handle().clone();
                            view.browser.layout.tag_rename_input = None;
                            view.browser.layout.tag_reparent_source = None;
                            view.browser.layout.tag_merge_source = None;
                            view.browser.layout.tag_create_input = Some((None, input));
                            focus.focus(window);
                            cx.notify();
                        }),
                    )
                    .child(theme::text("+ new tag…")),
            );
        }
        custom
    }

    fn browser_tag_reparent_picker(
        &self,
        active_theme: theme::ActiveTheme,
        source: &str,
        all_tags: &[String],
        cx: &mut Context<Self>,
    ) -> Div {
        let blocked = self.browser.samples.catalog.tag_descendants(source);
        let source_root = source.to_owned();
        let mut picker = div()
            .mx_2()
            .my(px(2.0))
            .p_1()
            .rounded(px(2.0))
            .bg(rgb(active_theme.color(theme::PaletteRole::Background)))
            .border_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .flex()
            .flex_wrap()
            .gap(px(3.0))
            .child(
                browser_caption(format!("parent for {source}:"))
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted))),
            )
            .child(render_tag_chip(
                active_theme,
                ("browser-tag-reparent-root", 0),
                "browser-tag-reparent-root".into(),
                "top level".into(),
                false,
                move |view, _, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    if let Err(err) = view.define_browser_tag(&source_root, None, cx) {
                        view.browser.layout.mini_tag_error = Some(err.into());
                    } else {
                        view.browser.layout.mini_tag_error = None;
                        view.browser.layout.tag_reparent_source = None;
                    }
                    cx.notify();
                },
                cx,
            ));
        for (idx, candidate) in all_tags
            .iter()
            .filter(|name| !blocked.contains(name.as_str()))
            .enumerate()
        {
            let source_move = source.to_owned();
            let parent_name = candidate.clone();
            let selector = format!("browser-tag-reparent-to-{candidate}");
            picker = picker.child(render_tag_chip(
                active_theme,
                ("browser-tag-reparent-opt", idx),
                selector,
                candidate.clone(),
                false,
                move |view, _, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    if let Err(err) = view.define_browser_tag(&source_move, Some(&parent_name), cx)
                    {
                        view.browser.layout.mini_tag_error = Some(err.into());
                    } else {
                        view.browser.layout.mini_tag_error = None;
                        view.browser.layout.tag_reparent_source = None;
                    }
                    cx.notify();
                },
                cx,
            ));
        }
        picker
    }

    fn browser_tag_merge_picker(
        &self,
        active_theme: theme::ActiveTheme,
        source: &str,
        all_tags: &[String],
        cx: &mut Context<Self>,
    ) -> Div {
        let blocked = self.browser.samples.catalog.tag_descendants(source);
        let mut picker = div()
            .mx_2()
            .my(px(2.0))
            .p_1()
            .rounded(px(2.0))
            .bg(rgb(active_theme.color(theme::PaletteRole::Background)))
            .border_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .flex()
            .flex_wrap()
            .gap(px(3.0))
            .child(
                browser_caption(format!("merge {source} into:"))
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted))),
            );
        for (idx, candidate) in all_tags
            .iter()
            .filter(|name| !blocked.contains(name.as_str()))
            .enumerate()
        {
            let source_merge = source.to_owned();
            let target_name = candidate.clone();
            let selector = format!("browser-tag-merge-to-{candidate}");
            picker = picker.child(render_tag_chip(
                active_theme,
                ("browser-tag-merge-opt", idx),
                selector,
                candidate.clone(),
                false,
                move |view, _, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    if let Err(err) = view.merge_browser_tag(&source_merge, &target_name, cx) {
                        view.browser.layout.mini_tag_error = Some(err.into());
                    } else {
                        view.browser.layout.mini_tag_error = None;
                        view.browser.layout.tag_merge_source = None;
                    }
                    cx.notify();
                },
                cx,
            ));
        }
        picker
    }
}
