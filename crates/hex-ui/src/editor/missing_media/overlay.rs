//! Missing media recovery modal overlay and row rendering.
use super::*;

impl EditorView {
    pub(in crate::editor) fn missing_media_overlay(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let focus = {
            let panel = self.settings.missing_media.as_mut()?;
            let focus = panel.focus.get_or_insert_with(|| cx.focus_handle()).clone();
            if !panel.focused_once {
                panel.focused_once = true;
                window.focus(&focus);
            }
            focus
        };
        let panel = self.settings.missing_media.as_ref()?;
        let active_theme = theme::ActiveTheme::get(cx);
        let muted = rgb(active_theme.color(PaletteRole::Muted));
        let mut list = div()
            .id("missing-media-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col();
        for (index, row) in panel.rows.iter().enumerate() {
            let media = &row.media;
            let (status, detail) = match &row.resolution {
                Resolution::Missing => ("missing", None),
                Resolution::Found(path, CandidateFit::Unverified(_)) => (
                    "found · unverified",
                    Some(hex_session::service::text::verbatim(path.display())),
                ),
                Resolution::Found(path, _) => (
                    "found",
                    Some(hex_session::service::text::verbatim(path.display())),
                ),
                Resolution::Choices(paths) if paths.len() == 1 => (
                    "confirm match",
                    Some("select the file below to confirm".to_owned()),
                ),
                Resolution::Choices(paths) => {
                    ("several matches", Some(format!("{} files", paths.len())))
                }
                Resolution::Mismatch(path, reason) => (
                    "mismatch",
                    Some(format!(
                        "{} · {reason}",
                        hex_session::service::text::verbatim(path.display())
                    )),
                ),
            };
            let mut entry = div()
                .id(("missing-media-row", index))
                .px_2()
                .py_1()
                .flex()
                .flex_col()
                .border_b_1()
                .border_color(rgb(active_theme.color(PaletteRole::Border)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().truncate().child(theme::text(
                            hex_session::service::text::verbatim(media.file_name()),
                        )))
                        .child(div().text_color(muted).child(theme::text(status)))
                        .child(
                            button(active_theme, ("missing-media-locate", index), "locate…")
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.missing_media_locate(index, cx)
                                })),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .truncate()
                        .child(theme::text(hex_session::service::text::verbatim(
                            media.expected_path.display(),
                        ))),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .truncate()
                        .child(theme::text(usage_label(media))),
                );
            if let Some(detail) = detail {
                entry = entry.child(
                    div()
                        .text_xs()
                        .truncate()
                        .child(theme::text(format!("→ {detail}"))),
                );
            }
            if let Resolution::Choices(paths) = &row.resolution {
                for (choice, path) in paths.iter().enumerate() {
                    let owner = Arc::clone(&panel.catalog_lookup.cancel);
                    let path: Arc<Path> = Arc::from(path.as_path());
                    let candidate_label = hex_session::service::text::verbatim(path.display());
                    let full_path = candidate_label.clone();
                    let preview_path = Arc::clone(&path);
                    let preview_owner = Arc::clone(&owner);
                    let playing = panel.audition_path.as_deref() == Some(path.as_ref())
                        && self.relink_candidate_playing(&path);
                    entry = entry.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id(Arc::clone(&path))
                                    .debug_selector(move || {
                                        format!("missing-media-choice-{index}-{choice}")
                                    })
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .truncate()
                                    .cursor_pointer()
                                    .hover(move |s| {
                                        s.bg(rgb(active_theme.color(PaletteRole::Hover)))
                                    })
                                    .child(theme::text(format!("use {candidate_label}")))
                                    .tooltip(move |_, cx| {
                                        cx.new(|_| crate::editor::transport::MiniTooltip {
                                            kind: crate::tooltips::Kind::Identification,
                                            description: full_path.clone().into(),
                                        })
                                        .into()
                                    })
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.missing_media_choose(&owner, index, &path, cx)
                                    })),
                            )
                            .child(
                                button(
                                    active_theme,
                                    (
                                        gpui::ElementId::Path(Arc::clone(&preview_path)),
                                        format!("missing-media-audition-{index}"),
                                    ),
                                    if playing { "stop" } else { "audition" },
                                )
                                .debug_selector(move || {
                                    format!("missing-media-audition-{index}-{choice}")
                                })
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        view.missing_media_audition(
                                            &preview_owner,
                                            index,
                                            &preview_path,
                                            cx,
                                        )
                                    },
                                )),
                            ),
                    );
                }
            }
            list = list.children([entry]);
        }
        let found = panel
            .rows
            .iter()
            .filter(|row| matches!(row.resolution, Resolution::Found(..)))
            .count();
        let footer_note = match &panel.search {
            Some(search) => Some(format!(
                "searching · {} entries",
                search.progress.load(Ordering::Relaxed)
            )),
            None => panel.note.clone(),
        };
        let search_button = if panel.search.is_some() {
            button(active_theme, "missing-media-cancel-search", "cancel search").on_click(
                cx.listener(|view, _, _, cx| {
                    if let Some(search) = view
                        .settings
                        .missing_media
                        .as_ref()
                        .and_then(|p| p.search.as_ref())
                    {
                        search.cancel.store(true, Ordering::Relaxed);
                    }
                    cx.notify();
                }),
            )
        } else {
            button(active_theme, "missing-media-search", "search folders…")
                .on_click(cx.listener(|view, _, _, cx| view.missing_media_search(cx)))
        };
        let locate_project = (panel.search.is_none()
            && panel.rows.iter().any(|row| {
                row.media.project_relative_path.is_some()
                    && !matches!(row.resolution, Resolution::Found(..))
            }))
        .then(|| {
            button(
                active_theme,
                "missing-media-locate-project-folder",
                "locate project folder…",
            )
            .debug_selector(|| "missing-media-locate-project-folder".into())
            .on_click(cx.listener(|view, _, _, cx| view.missing_media_locate_project_folder(cx)))
        });
        let relinking = matches!(panel.target, Target::Relink);
        let catalog_button = panel.catalog.as_ref().and_then(|offer| {
            let (unique, several) = offer.counts(&panel.rows);
            (unique + several > 0).then(|| {
                let mut label = format!("relink all found ({unique})");
                if several > 0 {
                    label = format!("relink all found ({unique}) · {several} to choose");
                }
                match offer.coverage {
                    CatalogCoverage::Scanning => label.push_str(" · catalog still scanning"),
                    CatalogCoverage::Limited => label.push_str(" · sample scan limit reached"),
                    CatalogCoverage::Complete => {}
                }
                button(active_theme, "missing-media-relink-catalog", label)
                    .on_click(cx.listener(|view, _, _, cx| view.missing_media_relink_catalog(cx)))
            })
        });
        let can_open = panel.complete() && panel.search.is_none();
        let offline_button =
            (!relinking && !panel.complete() && panel.search.is_none()).then(|| {
                button(
                    active_theme,
                    "missing-media-open-offline",
                    "open with missing offline",
                )
                .on_click(cx.listener(|view, _, _, cx| view.missing_media_open_with(true, cx)))
            });
        let open_button = if relinking {
            let can_relink = found > 0 && panel.search.is_none();
            button(active_theme, "missing-media-relink", "relink")
                .when(!can_relink, |button| {
                    button.text_color(muted).cursor_default()
                })
                .on_click(cx.listener(|view, _, _, cx| view.missing_media_relink(cx)))
        } else {
            button(active_theme, "missing-media-open", "open")
                .when(!can_open, |button| {
                    button.text_color(muted).cursor_default()
                })
                .on_click(cx.listener(|view, _, _, cx| view.missing_media_open(cx)))
        };
        let hint = if relinking {
            "relink found files as one undoable edit; the rest stay offline"
        } else {
            "open once every file is found, or open with missing files offline"
        };
        Some(
            div()
                .modal_mouse()
                .id((
                    "missing-media-overlay",
                    Arc::as_ptr(&panel.catalog_lookup.cancel) as usize,
                ))
                .debug_selector(|| "missing-media-overlay".into())
                .absolute()
                .inset_0()
                .pt(px(crate::editor::header::WINDOW_CONTROL_HEIGHT))
                .flex()
                .justify_center()
                .bg(rgb(active_theme.color(PaletteRole::Background)))
                .track_focus(&focus)
                .key_context("hex_missing_media")
                .on_key_down(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(gpui::MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(gpui::MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .w_full()
                        .max_w(px(720.0))
                        .min_w_0()
                        .h_full()
                        .px_3()
                        .py_2()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .text_sm()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().font_weight(gpui::FontWeight::BOLD).child(
                                    theme::text(format!(
                                        "missing files: {}",
                                        panel.rows.len() - found
                                    )),
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(theme::text(hint)),
                                ),
                        )
                        .children([list])
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .flex_wrap()
                                .children(catalog_button)
                                .children(locate_project)
                                .children([search_button])
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(muted)
                                        .children(footer_note.map(theme::text)),
                                )
                                .child(
                                    button(
                                        active_theme,
                                        "missing-media-dismiss",
                                        if relinking { "close" } else { "cancel" },
                                    )
                                    .on_click(
                                        cx.listener(|view, _, _, cx| {
                                            view.missing_media_dismiss(cx)
                                        }),
                                    ),
                                )
                                .children(offline_button)
                                .children([open_button]),
                        ),
                ),
        )
    }
}

pub(super) fn usage_label(media: &MissingMedia) -> String {
    let mut label = if media.usage_count == 0 {
        "unused".to_owned()
    } else {
        let mut uses = media
            .usages
            .iter()
            .map(|usage| usage.describe())
            .collect::<Vec<_>>()
            .join(", ");
        if media.usage_count > media.usages.len() {
            uses.push_str(&format!(" +{}", media.usage_count - media.usages.len()));
        }
        format!("used in {}", hex_session::service::text::verbatim(uses))
    };
    if media.device_original {
        label.push_str(" · device original");
    }
    label
}

fn button(
    theme: impl theme::ThemeSource,
    id: impl Into<gpui::ElementId>,
    label: impl AsRef<str>,
) -> Stateful<Div> {
    let hover = theme::color_in(theme, PaletteRole::Hover);
    div()
        .id(id)
        .flex_shrink_0()
        .px_2()
        .cursor_pointer()
        .hover(move |s| s.bg(rgb(hover)))
        .child(theme::text(label))
}
