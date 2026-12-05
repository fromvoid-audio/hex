//! Thin typed bindings for Arrangement musical audio editing.
use super::EditorView;
use crate::theme;
use gpui::{Context, Div, div, prelude::*, px, rgb};
use hex_project::{BeatTime, BeatsPreserve, BeatsTail, ClipId, WarpMode};
mod actions;
pub(crate) mod sample_bpm;
mod sections;
pub(crate) mod sliders;
use actions::{Action, command, mode_name, modes};
#[cfg(test)]
use hex_project::Command;
use sections::{beats_controls, button, clamped_page, disclosure_header, point_toolbar, seed_row};

const PAGE: usize = 8;

#[derive(Clone, Copy)]
struct Capture {
    clip: ClipId,
    revision: u64,
    generation: u64,
}

pub(super) fn warp_command(
    view: &EditorView,
    clip: ClipId,
) -> Result<hex_project::Command, hex_project::Invalid> {
    let state = view
        .state
        .as_ref()
        .ok_or(hex_project::Invalid("project unavailable"))?;
    if view.selected_clip_count() > 1 {
        actions::selection_command(&state.project, clip, Action::Warp)
    } else {
        command(&state.project, clip, Action::Warp)
    }
}

/// A numeric pitch draft preserves the former relative selected-clip semantics.
/// Project/session retain canonical validation and audio preparation; this UI
/// constructs their existing commands without owning a separate pitch model.
pub(super) fn pitch_command(
    project: &hex_project::Project,
    clip: ClipId,
    value: f64,
    multiple: bool,
) -> Result<hex_project::Command, hex_project::Invalid> {
    if !value.is_finite() || value.fract() != 0. || !(-4800.0..=4800.0).contains(&value) {
        return Err(hex_project::Invalid(
            "pitch must be whole cents between -4800 and 4800",
        ));
    }
    let source = project
        .clip(clip)
        .ok_or(hex_project::Invalid("audio clip no longer exists"))?;
    let current = source.audio_edit().map_or(0, |e| e.domain.pitch_cents);
    let delta = (value as i16)
        .checked_sub(current)
        .ok_or(hex_project::Invalid(
            "pitch change is outside the supported range",
        ))?;
    if multiple {
        actions::selection_command(project, clip, Action::Pitch(delta))
    } else {
        command(project, clip, Action::Pitch(delta))
    }
}

/// Compact anchor mode pill (`beats` or `frames`) for the pinned clip header.
pub(super) fn anchor_toggle(
    view: &EditorView,
    clip_id: ClipId,
    cx: &mut Context<EditorView>,
) -> Div {
    let Some(state) = view.state.as_ref() else {
        return div();
    };
    let Some(clip) = state.project.clip(clip_id) else {
        return div();
    };
    let capture = Capture {
        clip: clip_id,
        revision: state.revision,
        generation: view.project_generation,
    };
    let musical = clip
        .audio_edit()
        .is_some_and(|e| e.live_musical_start().is_some());
    let tooltip = if musical {
        "anchor: beats · clip follows tempo changes · click for frames"
    } else {
        "anchor: frames · clip stays fixed in samples · click for beats"
    };
    let active_theme = theme::ActiveTheme::get(cx);
    div().flex_1().min_w_0().child(
        button(
            capture,
            if musical { "beats" } else { "frames" },
            Action::Anchor,
            false,
            cx,
        )
        .h(px(20.0))
        .w_full()
        .justify_center()
        .border_1()
        .border_color(rgb(active_theme.color(if musical {
            theme::PaletteRole::Primary
        } else {
            theme::PaletteRole::Border
        })))
        .text_color(rgb(active_theme.color(if musical {
            theme::PaletteRole::Text
        } else {
            theme::PaletteRole::SecondaryText
        })))
        .tooltip(move |_, cx| {
            cx.new(|_| super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: theme::text(tooltip),
            })
            .into()
        })
        .debug_selector(|| "audio-clip-anchor-toggle".into()),
    )
}

/// Selected-clip warp section: `bpm`, algorithm picker, and active algorithm
/// parameters grouped together directly above tone/level and timing controls.
pub(super) fn warp_header(
    view: &mut EditorView,
    clip_id: ClipId,
    cx: &mut Context<EditorView>,
) -> Div {
    let mut controls = div().flex().flex_col().gap(px(3.0)).flex_shrink_0();
    let Some(state) = view.state.as_ref() else {
        return controls;
    };
    let Some(clip) = state.project.clip(clip_id) else {
        return controls;
    };
    let capture = Capture {
        clip: clip_id,
        revision: state.revision,
        generation: view.project_generation,
    };
    let domain = clip.audio_edit().map(|edit| edit.domain.as_ref());
    let active = domain.is_some_and(|domain| domain.warp_enabled);
    let mode = domain
        .and_then(|domain| domain.warp.as_ref())
        .map_or(modes()[0], |warp| warp.mode);
    controls = controls.child(sample_bpm::field(view, clip_id, cx));
    if !active {
        return controls;
    }

    // Direct 2x3 algorithm picker backed by existing worker modes.
    let active_theme = theme::ActiveTheme::get(cx);
    let mut grid = div().flex().flex_col().gap(px(2.0)).flex_shrink_0();
    for (row_index, choices) in modes().chunks(2).enumerate() {
        let mut row = div().flex().gap(px(2.0));
        for (column, choice) in choices.iter().enumerate() {
            let index = (row_index * 2 + column) as u8;
            let selected = std::mem::discriminant(choice) == std::mem::discriminant(&mode);
            row = row.child(
                button(
                    capture,
                    mode_name(*choice),
                    Action::SelectMode(index),
                    false,
                    cx,
                )
                .h(px(18.0))
                .min_h(px(18.0))
                .flex_1()
                .justify_center()
                .border_1()
                .bg(rgb(active_theme.color(if selected {
                    theme::PaletteRole::Surface
                } else {
                    theme::PaletteRole::Raised
                })))
                .border_color(rgb(active_theme.color(if selected {
                    theme::PaletteRole::Primary
                } else {
                    theme::PaletteRole::Border
                })))
                .text_color(rgb(active_theme.color(if selected {
                    theme::PaletteRole::Text
                } else {
                    theme::PaletteRole::SecondaryText
                })))
                .debug_selector(move || format!("audio-clip-warp-mode-{index}")),
            );
        }
        grid = grid.child(row);
    }
    controls = controls.child(grid);

    // Active algorithm parameters live directly underneath the picker.
    match mode {
        WarpMode::Beats {
            preserve,
            tail,
            decay,
        } => {
            controls = controls.child(beats_controls(
                view, clip_id, capture, preserve, tail, decay, cx,
            ));
        }
        WarpMode::RePitch => {
            controls = controls.child(
                div()
                    .h(px(18.0))
                    .flex()
                    .items_center()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text("tempo controls pitch")),
            );
        }
        WarpMode::Tones { grain_ms } => {
            controls = controls.child(sliders::grain_row(view, clip_id, grain_ms, cx));
        }
        WarpMode::Texture {
            grain_ms,
            fluctuation,
            seed,
        } => {
            controls = controls
                .child(sliders::grain_row(view, clip_id, grain_ms, cx))
                .child(sliders::jitter_row(view, clip_id, fluctuation, cx))
                .child(seed_row(capture, seed, cx));
        }
        WarpMode::Complex => {}
        WarpMode::ComplexPro { formants, envelope } => {
            controls = controls
                .child(sliders::formants_row(view, clip_id, formants, cx))
                .child(sliders::complex_envelope_row(view, clip_id, envelope, cx));
        }
    }
    controls
}

/// Collapsible advanced sections for warp markers and source gain envelope.
pub(super) fn view(
    view: &mut EditorView,
    clip_id: ClipId,
    clip_detail_state: super::surface_views::ClipDetailSurfaceState,
    cx: &mut Context<EditorView>,
) -> Div {
    let mut controls = div().flex().flex_col().gap(px(5.0)).flex_shrink_0();
    let Some(state) = view.state.as_ref().cloned() else {
        return controls;
    };
    let Some(clip) = state.project.clip(clip_id) else {
        return controls;
    };
    let capture = Capture {
        clip: clip_id,
        revision: state.revision,
        generation: view.project_generation,
    };
    let asset_frames = state
        .project
        .asset(clip.asset())
        .map_or(0, |asset| asset.playback_frames());
    let domain = clip.audio_edit().map(|e| e.domain.as_ref());
    let active = domain.is_some_and(|d| d.warp_enabled);
    let markers: Vec<hex_project::WarpMarker> = if active {
        domain
            .and_then(|d| d.warp.as_ref())
            .map_or_else(Vec::new, |w| w.markers.clone())
    } else {
        Vec::new()
    };
    let source_gain: Vec<hex_project::SourceGainPoint> =
        domain.map_or_else(Vec::new, |d| d.source_gain.clone());

    let point_count = source_gain.len().max(markers.len());
    let page = clamped_page(clip_detail_state.point_page, point_count);
    let first = page.saturating_mul(PAGE);

    let active_theme = theme::ActiveTheme::get(cx);
    if active && !markers.is_empty() {
        let open = clip_detail_state.markers_open;
        let marker_count = markers.len();
        controls = controls.child(disclosure_header(
            active_theme,
            "audio-warp-markers-toggle",
            open,
            format!("warp markers ({marker_count})"),
            cx.listener(|view, _, _, cx| {
                view.surfaces.clip_detail.update(cx, |surface, cx| {
                    surface.state.markers_open = !surface.state.markers_open;
                    cx.notify();
                });
            }),
        ));
        if open {
            let mut body = div().flex().flex_col().gap(px(4.0));
            body = body.child(point_toolbar(
                capture,
                "+ add marker",
                Action::MarkerAdd,
                marker_count,
                page,
                cx,
            ));
            for (offset, marker) in markers.iter().enumerate().skip(first).take(PAGE) {
                let index = offset;
                let interior = index > 0 && index + 1 < markers.len();
                let mut card = div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .p(px(4.0))
                    .rounded(px(3.0))
                    .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
                    .border_1()
                    .border_color(rgb(active_theme.color(theme::PaletteRole::Border)));
                let mut header = div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(active_theme.color(theme::PaletteRole::SecondaryText)))
                            .child(theme::text(if interior {
                                format!("#{index}")
                            } else if index == 0 {
                                format!("#0 · start · {} f", marker.source_frame)
                            } else {
                                format!("#{index} · end · {} f", marker.source_frame)
                            })),
                    );
                if interior {
                    header = header.child(
                        button(capture, "×", Action::MarkerRemove(index), false, cx)
                            .h(px(16.0))
                            .min_h(px(16.0))
                            .px(px(4.0))
                            .tooltip(|_, cx| {
                                cx.new(|_| super::transport::MiniTooltip {
                                    kind: crate::tooltips::Kind::Identification,
                                    description: theme::text("remove warp marker"),
                                })
                                .into()
                            }),
                    );
                }
                card = card.child(header);
                if interior {
                    let min = markers[index - 1].source_frame.saturating_add(1);
                    let max = markers[index + 1].source_frame.saturating_sub(1);
                    card = card.child(sliders::marker_frame_row(
                        view,
                        clip_id,
                        index,
                        marker.source_frame,
                        min,
                        max,
                        cx,
                    ));
                }
                if index > 0 {
                    let prev_beat = markers[index - 1].beat;
                    let next_beat = markers.get(index + 1).map(|next| next.beat);
                    card = card.child(sliders::marker_beat_row(
                        view,
                        clip_id,
                        index,
                        marker.beat,
                        prev_beat,
                        next_beat,
                        cx,
                    ));
                }
                body = body.child(card);
            }
            controls = controls.child(body);
        }
    }

    let gain_open = clip_detail_state.source_gain_open;
    let gain_count = source_gain.len();
    controls = controls.child(disclosure_header(
        active_theme,
        "audio-source-gain-toggle",
        gain_open,
        if gain_count == 0 {
            "gain envelope".into()
        } else {
            format!("gain envelope ({gain_count})")
        },
        cx.listener(|view, _, _, cx| {
            view.surfaces.clip_detail.update(cx, |surface, cx| {
                surface.state.source_gain_open = !surface.state.source_gain_open;
                cx.notify();
            });
        }),
    ));
    if gain_open {
        let mut body = div().flex().flex_col().gap(px(4.0));
        body = body.child(point_toolbar(
            capture,
            "+ add point",
            Action::EnvelopeAdd,
            gain_count,
            page,
            cx,
        ));
        for (index, point) in source_gain.iter().enumerate().skip(first).take(PAGE) {
            let min = index
                .checked_sub(1)
                .and_then(|prev| source_gain.get(prev))
                .map_or(0, |prev| prev.frame.saturating_add(1));
            let max = source_gain
                .get(index + 1)
                .map_or(asset_frames, |next| next.frame.saturating_sub(1))
                .min(asset_frames);
            let card = div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .p(px(4.0))
                .rounded(px(3.0))
                .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
                .border_1()
                .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(
                                    active_theme.color(theme::PaletteRole::SecondaryText)
                                ))
                                .child(theme::text(format!("point {index}"))),
                        )
                        .child(
                            button(capture, "×", Action::EnvelopeRemove(index), false, cx)
                                .h(px(16.0))
                                .min_h(px(16.0))
                                .px(px(4.0))
                                .tooltip(|_, cx| {
                                    cx.new(|_| super::transport::MiniTooltip {
                                        kind: crate::tooltips::Kind::Identification,
                                        description: theme::text("remove gain point"),
                                    })
                                    .into()
                                }),
                        ),
                )
                .child(sliders::envelope_frame_row(
                    view,
                    clip_id,
                    index,
                    point.frame,
                    min,
                    max,
                    cx,
                ))
                .child(sliders::envelope_gain_row(
                    view,
                    clip_id,
                    index,
                    point.gain_q16,
                    cx,
                ));
            body = body.child(card);
        }
        controls = controls.child(body);
    }

    controls
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests;
#[cfg(all(test, feature = "ui-test-support"))]
mod ui_tests;
