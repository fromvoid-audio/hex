//! Disclosure headers, toolbars, beats-mode controls, and action buttons for musical audio controls.
use super::*;

pub(super) fn disclosure_header(
    theme: impl theme::ThemeSource,
    id: &'static str,
    open: bool,
    label: String,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<Div> {
    let active_theme = theme.active_theme();
    let arrow = if open { "▾" } else { "▸" };
    div()
        .id(id)
        .h(px(20.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(4.0))
        .px(px(2.0))
        .rounded(px(3.0))
        .cursor_pointer()
        .text_xs()
        .text_color(rgb(theme::action_style(active_theme).text))
        .hover(move |s| s.bg(rgb(active_theme.color(theme::PaletteRole::Surface))))
        .on_click(on_click)
        .debug_selector(move || id.into())
        .child(theme::text(format!("{arrow} {label}")))
}

pub(super) fn point_toolbar(
    capture: Capture,
    add_label: &str,
    add_action: Action,
    count: usize,
    page: usize,
    cx: &mut Context<EditorView>,
) -> Div {
    let active_theme = theme::ActiveTheme::get(cx);
    let pages = count.saturating_sub(1) / PAGE + 1;
    let mut row = div()
        .flex()
        .items_center()
        .gap(px(4.0))
        .flex_shrink_0()
        .child(
            button(capture, add_label, add_action, false, cx)
                .h(px(18.0))
                .min_h(px(18.0))
                .flex_1()
                .justify_center()
                .border_1()
                .border_color(rgb(active_theme.color(theme::PaletteRole::Border))),
        );
    if pages > 1 {
        row = row
            .child(
                button(capture, "‹", Action::Page(-1), page == 0, cx)
                    .h(px(18.0))
                    .min_h(px(18.0))
                    .px(px(4.0)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text(format!("{}/{pages}", page + 1))),
            )
            .child(
                button(capture, "›", Action::Page(1), page + 1 >= pages, cx)
                    .h(px(18.0))
                    .min_h(px(18.0))
                    .px(px(4.0)),
            );
    }
    row
}

pub(super) fn seed_row(capture: Capture, seed: u64, cx: &mut Context<EditorView>) -> Div {
    let active_theme = theme::ActiveTheme::get(cx);
    div()
        .h(px(20.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(4.0))
        .child(
            div()
                .w(px(54.0))
                .flex_shrink_0()
                .text_xs()
                .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                .child(theme::text("seed")),
        )
        .child(
            button(capture, &format!("{seed} · next"), Action::Seed, false, cx)
                .h(px(18.0))
                .min_h(px(18.0))
                .flex_1()
                .justify_center()
                .border_1()
                .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                .tooltip(|_, cx| {
                    cx.new(|_| crate::editor::transport::MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description: theme::text("advance texture grain randomization seed"),
                    })
                    .into()
                })
                .debug_selector(|| "audio-clip-warp-seed".into()),
        )
}

fn format_preserve(preserve: BeatsPreserve) -> String {
    match preserve {
        BeatsPreserve::Transients => "transients".into(),
        BeatsPreserve::Division(beat) => {
            let one = BeatTime::ONE.raw();
            let raw = beat.raw();
            if raw == one / 4 {
                "1/4 beat".into()
            } else if raw == one / 2 {
                "1/2 beat".into()
            } else if raw == one {
                "1 beat".into()
            } else if raw == one * 2 {
                "2 beats".into()
            } else {
                format!("{:.3} beats", raw as f64 / one as f64)
            }
        }
    }
}

/// The existing canonical Beats bindings live directly below the mode picker,
/// above tone/level and timing fields; no second state or DSP path.
pub(super) fn beats_controls(
    view: &mut EditorView,
    clip_id: ClipId,
    capture: Capture,
    preserve: BeatsPreserve,
    selected: BeatsTail,
    envelope: u8,
    cx: &mut Context<EditorView>,
) -> Div {
    let active_theme = theme::ActiveTheme::get(cx);
    let preserve_label = format_preserve(preserve);
    let mut choices = div().flex().gap(px(2.0)).flex_shrink_0();
    for (tail, label, selector) in [
        (BeatsTail::Off, "stop", "audio-clip-beats-stop"),
        (BeatsTail::Forward, "forward", "audio-clip-beats-forward"),
        (
            BeatsTail::Alternating,
            "back / forth",
            "audio-clip-beats-alternating",
        ),
    ] {
        let active = tail == selected;
        choices = choices.child(
            button(capture, label, Action::SelectTail(tail), false, cx)
                .h(px(18.0))
                .min_h(px(18.0))
                .flex_grow()
                .flex_shrink_0()
                .justify_center()
                .border_1()
                .bg(rgb(active_theme.color(if active {
                    theme::PaletteRole::Surface
                } else {
                    theme::PaletteRole::Raised
                })))
                .border_color(rgb(active_theme.color(if active {
                    theme::PaletteRole::Primary
                } else {
                    theme::PaletteRole::Border
                })))
                .text_color(rgb(active_theme.color(if active {
                    theme::PaletteRole::Text
                } else {
                    theme::PaletteRole::Muted
                })))
                .debug_selector(move || selector.into()),
        );
    }
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .flex_shrink_0()
        .child(
            div()
                .h(px(20.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .w(px(54.0))
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                        .child(theme::text("preserve")),
                )
                .child(
                    button(capture, &preserve_label, Action::Preserve, false, cx)
                        .h(px(18.0))
                        .min_h(px(18.0))
                        .flex_1()
                        .justify_center()
                        .border_1()
                        .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                        .debug_selector(|| "audio-clip-beats-preserve".into()),
                ),
        )
        .child(choices)
        .child(sliders::beats_envelope_row(view, clip_id, envelope, cx))
}

pub(super) fn clamped_page(page: usize, count: usize) -> usize {
    page.min(count.saturating_sub(1) / PAGE)
}

// Busy admission is checked at input time; only semantic unavailability dims.
pub(super) fn button(
    capture: Capture,
    value: &str,
    action: Action,
    disabled: bool,
    cx: &mut Context<EditorView>,
) -> gpui::Stateful<Div> {
    let style = theme::action_style(&*cx);
    let surface = if matches!(action, Action::Warp) {
        hex_widgets::toggle_action(theme::text(value), style)
    } else {
        hex_widgets::action(theme::text(value), style)
    };
    surface
        .id(gpui::ElementId::Name(
            format!("musical-{}-{}", capture.clip.value(), action_key(action)).into(),
        ))
        .min_h(px(20.0))
        .px(px(3.0))
        .text_xs()
        .opacity(if disabled { 0.4 } else { 1.0 })
        .on_click(cx.listener(move |view, _, _, cx| {
            if disabled
                || view.edit_pending()
                || view.project_generation != capture.generation
                || view.detail_clip_id() != Some(capture.clip)
            {
                return;
            }
            let Some(state) = view
                .state
                .as_ref()
                .filter(|state| state.revision == capture.revision)
            else {
                return;
            };
            if let Action::Page(direction) = action {
                let count = state
                    .project
                    .editable_audio_clip(capture.clip)
                    .and_then(|clip| clip.audio_edit())
                    .map_or(0, |edit| {
                        edit.domain
                            .source_gain
                            .len()
                            .max(if edit.domain.warp_enabled {
                                edit.domain
                                    .warp
                                    .as_ref()
                                    .map_or(0, |warp| warp.markers.len())
                            } else {
                                0
                            })
                    });
                view.surfaces.clip_detail.update(cx, |surface, cx| {
                    let current = clamped_page(surface.state.point_page, count);
                    surface.state.point_page = clamped_page(
                        if direction < 0 {
                            current.saturating_sub(1)
                        } else {
                            current.saturating_add(1)
                        },
                        count,
                    );
                    cx.notify();
                });
                return;
            }
            // The envelope belongs to the whole clip even while the sample
            // controls target an individual event.
            if !matches!(action, Action::EnvelopeAdd | Action::EnvelopeRemove(_))
                && view.processing_event(capture.clip) != capture.event
            {
                return;
            }
            let intent = if let Some(target) = capture.event {
                actions::event_command(capture.clip, target, action)
            } else if view.selected_clip_count() > 1 {
                actions::selection_command(&state.project, capture.clip, action)
            } else {
                command(&state.project, capture.clip, action)
            };
            match intent {
                Ok(command) => {
                    if matches!(
                        action,
                        Action::MarkerAdd
                            | Action::MarkerRemove(_)
                            | Action::EnvelopeAdd
                            | Action::EnvelopeRemove(_)
                    ) {
                        view.enqueue_focused_source_edit(command);
                    } else {
                        view.enqueue(hex_session::service::Request::Edit(command));
                    }
                }
                Err(error) => view.error = Some(error.0.into()),
            };
            cx.notify();
        }))
}

fn action_key(action: Action) -> String {
    match action {
        Action::SelectMode(index) => format!("mode-{index}"),
        Action::SelectTail(tail) => format!(
            "tail-{}",
            match tail {
                BeatsTail::Off => 0,
                BeatsTail::Forward => 1,
                BeatsTail::Alternating => 2,
            }
        ),
        Action::MarkerRemove(i) => format!("marker-remove-{i}"),
        Action::EnvelopeRemove(i) => format!("env-remove-{i}"),
        _ => format!(
            "{}",
            match action {
                Action::Pitch(v) =>
                    if v < 0 {
                        0
                    } else {
                        1
                    },
                Action::Warp => 3,
                Action::Grain(v) =>
                    if v < 0 {
                        6
                    } else {
                        7
                    },
                Action::Fluctuation(v) =>
                    if v < 0 {
                        8
                    } else {
                        9
                    },
                Action::Seed => 10,
                Action::Preserve => 11,
                Action::Decay(v) =>
                    if v < 0 {
                        13
                    } else {
                        14
                    },
                Action::Formants(v) =>
                    if v < 0 {
                        15
                    } else {
                        16
                    },
                Action::Resolution(v) =>
                    if v < 0 {
                        17
                    } else {
                        18
                    },
                Action::MarkerAdd => 19,
                Action::EnvelopeAdd => 20,
                Action::Page(v) =>
                    if v < 0 {
                        21
                    } else {
                        22
                    },
                _ => 23,
            }
        ),
    }
}
