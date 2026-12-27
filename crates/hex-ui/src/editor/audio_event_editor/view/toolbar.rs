//! Audio event editor toolbar and retained-source navigation controls.

use super::super::*;
use crate::editor::{clip_chrome, waveform, zoom_fit};
use crate::theme;
use gpui::{Context, Div, div, prelude::*, px, rgb};

fn event_edit_tools(
    view: &EditorView,
    preview: &hex_project::AudioEvents,
    cx: &mut Context<EditorView>,
) -> gpui::Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let retained = view
        .audio_detail
        .event
        .selected
        .and_then(|id| preview.events.iter().find(|event| event.id == id))
        .and_then(|event| preview.sources.iter().find(|root| root.id == event.source));
    let retained_label = view
        .audio_detail
        .event
        .retained_selection
        .as_ref()
        .and_then(|(path, id)| {
            let root = retained.filter(|root| Some(&root.id) == path.first())?;
            let events = retained_events(&root.clip, &path[1..])?;
            let event = events.events.iter().find(|event| event.id == *id)?;
            Some(format!(
                "source level {} · event {} · {}",
                path.len(),
                id,
                if event.active { "active" } else { "inactive" }
            ))
        });
    let retained_controls = retained.map(|_| {
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                waveform::button(
                    active_theme,
                    "layers",
                    "select retained source events · / toggles activation",
                    ("audio-retained-source", 0),
                )
                .w(px(54.))
                .debug_selector(|| "audio-retained-source".into())
                .on_click(cx.listener(|view, _, window, cx| {
                    view.audio_detail.focus.focus(window);
                    if view.activation_gesture_blocked()
                        || view.audio_detail.event.pending.is_some()
                        || view.audio_detail.event.gesture.is_some()
                    {
                        return;
                    }
                    if view.audio_detail.event.retained_selection.is_some() {
                        view.audio_detail.event.retained_selection = None;
                    } else {
                        view.event_retained_step(true);
                    }
                    cx.notify();
                })),
            )
            .children(retained_label.as_ref().map(|label| {
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        waveform::button(
                            active_theme,
                            "↑",
                            "parent retained source",
                            ("audio-retained-up", 0),
                        )
                        .debug_selector(|| "audio-retained-up".into())
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.audio_detail.focus.focus(window);
                            view.event_retained_depth(false);
                            cx.notify();
                        })),
                    )
                    .child(
                        waveform::button(
                            active_theme,
                            "‹",
                            "previous retained source event",
                            ("audio-retained-prev", 0),
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.audio_detail.focus.focus(window);
                            view.event_retained_step(false);
                            cx.notify();
                        })),
                    )
                    .child(
                        waveform::button(
                            active_theme,
                            "↓",
                            "open retained source",
                            ("audio-retained-down", 0),
                        )
                        .debug_selector(|| "audio-retained-down".into())
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.audio_detail.focus.focus(window);
                            view.event_retained_depth(true);
                            cx.notify();
                        })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                            .child(theme::text(label.clone())),
                    )
                    .child(
                        waveform::button(
                            active_theme,
                            "›",
                            "next retained source event",
                            ("audio-retained-next", 0),
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.audio_detail.focus.focus(window);
                            view.event_retained_step(true);
                            cx.notify();
                        })),
                    )
            }))
    });
    let has_retained = retained_controls.is_some();
    clip_chrome::toolbar("audio-event-edit-tools", 22.)
        .gap(px(2.))
        .children(view.event_replace_button().map(|active| {
            waveform::toggle_button_with_style(
                "↻",
                "replace event sample · select to audition · double-click to apply · escape to cancel",
                ("audio-event-replace", 0),
                clip_chrome::mode_style(active_theme, active),
            )
            .w(px(24.))
            .debug_selector(|| "audio-event-replace".into())
            .on_click(cx.listener(|view, _, window, cx| view.toggle_event_replacement(window, cx)))
        }))
        .children(retained_controls)
        .when(has_retained, |row| {
            row.child(clip_chrome::divider(active_theme))
        })
        .child(
            waveform::button(
                active_theme,
                "split",
                "split audio event · e",
                ("audio-event-split", 0),
            )
            .rounded(px(2.))
            .w(px(44.))
            .debug_selector(|| "audio-event-split".into())
            .on_click(cx.listener(|view, _, window, cx| {
                view.audio_detail.focus.focus(window);
                view.event_split();
                cx.notify();
            })),
        )
        .child(
            waveform::button(
                active_theme,
                "delete",
                "delete audio event or time range",
                ("audio-event-delete", 0),
            )
            .rounded(px(2.))
            .w(px(52.0))
            .on_click(cx.listener(|view, _, window, cx| {
                view.audio_detail.focus.focus(window);
                view.event_delete();
                cx.notify();
            })),
        )
}

impl EditorView {
    pub(in crate::editor) fn event_gain_controls(&self, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let step = |label, tooltip, id: &'static str, delta: i32| {
            waveform::button(active_theme, label, tooltip, (id, 0))
                .rounded(px(2.))
                .w(px(20.))
                .debug_selector(move || id.into())
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.audio_detail.focus.focus(window);
                    let amount = &mut view.audio_detail.random_gain_millidb;
                    *amount = (*amount + delta).clamp(0, random_gain::MAX_AMOUNT);
                    cx.notify();
                }))
        };
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(2.))
            .h(px(22.))
            .child(
                waveform::button(
                    active_theme,
                    "random gain",
                    "vary each selected event by up to the displayed amount · one undo",
                    ("audio-event-random-gain", 0),
                )
                .rounded(px(2.))
                .w(px(84.))
                .debug_selector(|| "audio-event-random-gain".into())
                .on_click(cx.listener(|view, _, window, cx| {
                    view.audio_detail.focus.focus(window);
                    view.randomize_event_gain();
                    cx.notify();
                })),
            )
            .child(step(
                "−",
                "decrease random gain range · minimum 0 db",
                "audio-event-random-less",
                -500,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_center()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                    .child(theme::text(format!(
                        "±{:.1} db",
                        f64::from(self.audio_detail.random_gain_millidb) / 1000.
                    ))),
            )
            .child(step(
                "+",
                "increase random gain range · maximum 24 db",
                "audio-event-random-more",
                500,
            ))
    }
}

pub(super) fn event_controls(
    view: &EditorView,
    preview: &hex_project::AudioEvents,
    cx: &mut Context<EditorView>,
) -> Div {
    let active_theme = theme::ActiveTheme::get(cx);
    let grid = view.audio_detail.event.grid;
    // Keep seam and timeline navigation stationary as editing tools change.
    let editing = view
        .automation_tools(cx)
        .unwrap_or_else(|| event_edit_tools(view, preview, cx));
    div()
        .h(px(22.0))
        .flex_1()
        // Below this width let the outer toolbar scroll instead of
        // squeezing the editing group behind the navigation buttons.
        .min_w(px(398.))
        .flex()
        .items_center()
        .gap(px(2.0))
        .child(
            waveform::button(
                active_theme,
                if view.seam_active() { "stop" } else { "seam" },
                "repeat scope end into scope start",
                ("audio-seam", 0),
            )
            .rounded(px(2.))
            .w(px(42.))
            .debug_selector(|| "audio-seam".into())
            .on_click(cx.listener(|view, _, window, cx| {
                view.audio_detail.focus.focus(window);
                view.toggle_seam(cx);
            })),
        )
        .child(editing.flex_1().min_w_0())
        .child(
            waveform::button(
                active_theme,
                grid.label(),
                shortcut!(
                    "event grid · ",
                    cmd,
                    "+4 toggle · hold ",
                    cmd,
                    " to invert snap"
                ),
                ("audio-event-grid", 0),
            )
            .rounded(px(2.))
            .w(px(72.0))
            .debug_selector(|| "audio-event-grid".into())
            .on_click(cx.listener(|view, _, window, cx| {
                view.audio_detail.focus.focus(window);
                view.audio_detail.event.grid = view.audio_detail.event.grid.toggled();
                view.audio_detail.event.gesture = None;
                cx.notify();
            })),
        )
        .child(clip_chrome::divider(active_theme))
        .child(
            waveform::button(
                active_theme,
                "−",
                shortcut!("zoom out audio events · ", cmd, "+minus"),
                ("audio-event-zoom-out", 0),
            )
            .rounded(px(2.))
            .on_click(cx.listener(|view, _, window, cx| {
                view.audio_detail.focus.focus(window);
                view.event_zoom(false);
                cx.notify();
            })),
        )
        .child(
            waveform::button(
                active_theme,
                "+",
                shortcut!("zoom audio events · ", cmd, "+plus"),
                ("audio-event-zoom-in", 0),
            )
            .rounded(px(2.))
            .on_click(cx.listener(|view, _, window, cx| {
                view.audio_detail.focus.focus(window);
                view.event_zoom(true);
                cx.notify();
            })),
        )
        .child(
            view.zoom_fit_button(zoom_fit::Target::Audio, false, cx)
                .rounded(px(2.)),
        )
        .child(
            view.zoom_fit_button(zoom_fit::Target::Audio, true, cx)
                .rounded(px(2.)),
        )
}
