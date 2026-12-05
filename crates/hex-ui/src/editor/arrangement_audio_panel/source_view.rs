//! Waveform panel, source/events tab bar, time ruler, markers, and interactive source canvas.

use super::{ClipWindow, format_frame_time};
use crate::editor::{
    EditorView, FitTimeline, PanTimelineLeft, PanTimelineRight, ZoomIn, ZoomOut,
    audio_event_editor, playback_subviews, signed_frame_viewport::SignedFrameViewport,
    timeline_strip, waveform, zoom_fit,
};
use crate::theme;
use gpui::{Context, Div, div, prelude::*, px, relative, rgb};
use hex_project::{Clip, ClipGain, ClipId};
use hex_session::service::ViewState;
use std::sync::Arc;

pub(super) struct WaveformPanelSpec<'a> {
    pub state: &'a Arc<ViewState>,
    pub clip_id: ClipId,
    pub clip: &'a Clip,
    pub window: ClipWindow,
    pub display_gain: ClipGain,
    pub waveform_ink: u32,
    pub event_ink: u32,
    pub grouped_audio: bool,
}

pub(super) fn waveform_panel(
    view: &mut EditorView,
    render_window: &gpui::Window,
    spec: WaveformPanelSpec<'_>,
    cx: &mut Context<EditorView>,
) -> Option<gpui::Stateful<Div>> {
    let active_theme = theme::ActiveTheme::get(cx);
    let WaveformPanelSpec {
        state,
        clip_id,
        clip,
        window,
        display_gain,
        waveform_ink,
        event_ink,
        grouped_audio,
    } = spec;
    let waveform_data = (!grouped_audio)
        .then(|| state.waveforms.get(&window.asset).cloned())
        .flatten();
    let mut panel = div()
        .id("arrangement-audio-waveform-panel")
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_col()
        .p(px(4.0))
        .gap(px(2.0))
        .debug_selector(|| "arrangement-audio-waveform-panel".into());
    view.sync_audio_navigation();
    if grouped_audio && view.audio_detail.event.source_view {
        view.audio_detail.event.source_view = false;
    }
    let source_view = view.audio_detail.event.source_view;
    let decibels = view.audio_detail.waveform_geometry_cache.amplitude_scale()
        == waveform::WaveformAmplitudeScale::Decibel;
    let control = if grouped_audio {
        div()
            .id("audio-source-tab")
            .w(px(56.0))
            .h(px(20.0))
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::SecondaryText,
            )))
            .tooltip(|_, cx| {
                cx.new(|_| waveform::ClipTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    name: "source view unavailable for grouped audio".into(),
                })
                .into()
            })
            .child(theme::text("n/a"))
            .debug_selector(|| "audio-source-tab-unavailable".into())
    } else {
        waveform::button(
            active_theme,
            "source",
            "inspect original source and warp markers",
            ("audio-source-tab", 0),
        )
        .w(px(56.0))
        .bg(rgb(theme::color_in(
            active_theme,
            if source_view {
                theme::PaletteRole::Raised
            } else {
                theme::PaletteRole::Surface
            },
        )))
        .border_color(rgb(theme::color_in(
            active_theme,
            if source_view {
                theme::PaletteRole::Primary
            } else {
                theme::PaletteRole::Border
            },
        )))
        .text_color(rgb(theme::color_in(
            active_theme,
            if source_view {
                theme::PaletteRole::Text
            } else {
                theme::PaletteRole::SecondaryText
            },
        )))
        .debug_selector(|| "audio-source-tab".into())
        .on_click(cx.listener(|view, _, window, cx| {
            view.audio_detail.event.gesture = None;
            view.audio_detail.event.source_view = true;
            view.audio_detail.focus.focus(window);
            cx.notify();
        }))
    };
    let divider = || {
        div()
            .w(px(1.0))
            .h(px(12.0))
            .mx(px(2.0))
            .flex_shrink_0()
            .bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Border,
            )))
    };
    panel = panel.child(
        div()
            .h(px(22.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(3.0))
            .child(
                waveform::button(
                    active_theme,
                    "events",
                    "edit audio events",
                    ("audio-events-tab", 0),
                )
                .w(px(56.0))
                .bg(rgb(theme::color_in(
                    active_theme,
                    if !source_view {
                        theme::PaletteRole::Raised
                    } else {
                        theme::PaletteRole::Surface
                    },
                )))
                .border_color(rgb(theme::color_in(
                    active_theme,
                    if !source_view {
                        theme::PaletteRole::Primary
                    } else {
                        theme::PaletteRole::Border
                    },
                )))
                .text_color(rgb(theme::color_in(
                    active_theme,
                    if !source_view {
                        theme::PaletteRole::Text
                    } else {
                        theme::PaletteRole::SecondaryText
                    },
                )))
                .debug_selector(|| "audio-events-tab".into())
                .on_click(cx.listener(|view, _, window, cx| {
                    view.audio_detail.event.source_view = false;
                    view.audio_detail.focus.focus(window);
                    cx.notify();
                })),
            )
            .child(control)
            .child(divider())
            .child(
                waveform::button(
                    active_theme,
                    if decibels { "db" } else { "linear" },
                    if decibels {
                        "waveform scale · switch to linear"
                    } else {
                        "waveform scale · switch to db"
                    },
                    ("audio-waveform-scale", 0),
                )
                .w(px(52.0))
                .debug_selector(|| "audio-waveform-scale".into())
                .on_click(cx.listener(|view, _, _, cx| {
                    let decibels = view.audio_detail.waveform_geometry_cache.amplitude_scale()
                        != waveform::WaveformAmplitudeScale::Decibel;
                    view.audio_detail
                        .waveform_geometry_cache
                        .set_amplitude_scale(waveform::WaveformAmplitudeScale::from_decibels(
                            decibels,
                        ));
                    cx.notify();
                })),
            )
            .when(source_view, |row| row.child(divider()))
            .children(source_view.then(|| source_navigation(view, cx))),
    );
    if !source_view {
        panel = panel.child(audio_event_editor::view(
            view,
            render_window,
            cx,
            event_ink,
        )?);
        return Some(panel);
    }
    if let Some(prepared) = state.audio_clip_waveforms.get(&clip_id) {
        panel = panel.child(div().h(px(52.0)).flex_shrink_0().child(
            waveform::prepared_waveform_view_cached(
                prepared,
                clip,
                display_gain,
                std::rc::Rc::clone(&view.audio_detail.waveform_geometry_cache),
                waveform_ink,
            ),
        ));
        panel = panel.child(div().text_xs().child(theme::text(
            "audible output · source and warp markers below",
        )));
    }
    let viewport = view.audio_source_viewport();
    panel = panel.child(time_ruler(active_theme, window, viewport));
    let mut canvas_region = div()
        .id("arrangement-audio-waveform")
        .on_mouse_down(
            gpui::MouseButton::Middle,
            cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
                if view.begin_audio_pan(true, event.position, window, cx) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }),
        )
        .on_scroll_wheel(cx.listener(|view, event, window, cx| {
            if view.audio_navigation_wheel(event, true, window, cx) {
                cx.stop_propagation();
                cx.notify();
            }
        }))
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Surface,
        )))
        .border_1()
        .border_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Border,
        )))
        .debug_selector(|| "arrangement-audio-waveform".into())
        .track_focus(&view.audio_detail.focus)
        .on_action(cx.listener(|view, _: &ZoomIn, _, cx| {
            view.event_zoom(true);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.listener(|view, _: &ZoomOut, _, cx| {
            view.event_zoom(false);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.listener(|view, _: &PanTimelineLeft, _, cx| {
            view.event_pan(false);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.listener(|view, _: &PanTimelineRight, _, cx| {
            view.event_pan(true);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.listener(|view, _: &FitTimeline, _, cx| {
            view.audio_fit_all();
            cx.stop_propagation();
            cx.notify();
        }))
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|view, _, window, _| view.audio_detail.focus.focus(window)),
        );
    let measure = cx.entity().clone();
    canvas_region = canvas_region.children([gpui::canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            measure.update(cx, |view, _| {
                view.audio_detail.event.source_bounds = Some(bounds);
                view.renew_audio_pan(true, bounds, window, measure.entity_id());
            });
        },
    )
    .absolute()
    .inset_0()]);
    if let Some(waveform_data) = waveform_data {
        if let Some((first, end)) = viewport.intersect(0, window.asset_frames)
            && let Some(left) = viewport.fraction(i128::from(first))
        {
            let (display_waveform, display_origin, exact_detail) =
                if waveform_data.bounded_samples(0..1, 1).is_none()
                    && let Some(hex_session::AudioSourceBinding::VerifiedFile(file)) = state
                        .canonical_audio_source
                        .as_ref()
                        .and_then(|sources| sources.sources().get(&window.asset))
                    && let Some((detail_start, detail_waveform)) = view
                        .timeline_caches
                        .waveform_detail_cache
                        .borrow()
                        .lookup_covering(file.waveform_detail_identity(), first, end)
                {
                    (detail_waveform, detail_start, true)
                } else {
                    (waveform_data, 0, false)
                };
            let visible = waveform::waveform_source_segment_gain_view_cached(
                display_waveform,
                display_origin,
                first..end,
                display_gain.linear(),
                exact_detail,
                std::rc::Rc::clone(&view.audio_detail.waveform_geometry_cache),
                waveform_ink,
            );
            canvas_region = canvas_region.child(
                div()
                    .absolute()
                    .left(relative(left as f32))
                    .top_0()
                    .bottom_0()
                    .w(relative((end - first) as f32 / viewport.length as f32))
                    .overflow_hidden()
                    .debug_selector(|| "audio-source-visible-waveform".into())
                    .children([visible]),
            );
        }
    } else {
        canvas_region = canvas_region.child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Muted,
                )))
                .child(theme::text("waveform unavailable")),
        );
    }
    let display_source_start = view
        .audio_detail
        .clip_controls
        .play_start_preview_clip(view, clip_id)
        .map_or(window.source_start, Clip::source_offset);
    let display_play_start = view
        .audio_detail
        .clip_controls
        .play_start_source_frame(view, clip_id)
        .unwrap_or_else(|| window.source_start.saturating_add(window.source_phase));
    if window.asset_frames > 0 {
        canvas_region = canvas_region
            .children(source_marker(
                display_source_start,
                viewport,
                "source-start-marker",
                theme::color_in(active_theme, theme::PaletteRole::Primary),
            ))
            .children(source_marker(
                window.source_end,
                viewport,
                "source-end-marker",
                theme::color_in(active_theme, theme::PaletteRole::Primary),
            ))
            .children(source_marker(
                display_play_start,
                viewport,
                "play-start-marker",
                theme::color_in(active_theme, theme::PaletteRole::Secondary),
            ));
    }
    if let Some(edit) = clip.audio_edit() {
        if let Some(warp) = edit.domain.warp.as_ref() {
            for marker in &warp.markers {
                canvas_region = canvas_region.children(source_marker(
                    marker.source_frame,
                    viewport,
                    "warp-source-marker",
                    theme::color_in(active_theme, theme::PaletteRole::Secondary),
                ));
            }
        }
        for point in &edit.domain.source_gain {
            canvas_region = canvas_region.children(source_marker(
                point.frame,
                viewport,
                "source-gain-point",
                theme::color_in(active_theme, theme::PaletteRole::Primary),
            ));
        }
    }
    if view.uses_sibling_playback_overlay() {
        let slots = std::rc::Rc::clone(&view.audio_pub.playback_subviews.slots);
        let color = theme::color_in(active_theme, theme::PaletteRole::Text);
        canvas_region = canvas_region.child(
            gpui::canvas(
                move |bounds, window, _| {
                    if let Ok(mut slots) = slots.try_borrow_mut() {
                        slots.audio_detail_playhead =
                            Some(playback_subviews::AudioDetailPlayheadSlot {
                                selector: "audio-source-playback-position",
                                bounds,
                                clip_mask: window.content_mask().bounds,
                                color,
                                clamp_right_edge: true,
                            });
                    }
                },
                |_, _, _, _| (),
            )
            .absolute()
            .inset_0(),
        );
    } else if let Some(position) = view
        .audio_playhead_media_frame()
        .filter(|frame| *frame < window.asset_frames)
    {
        canvas_region = canvas_region.children(source_marker(
            position,
            viewport,
            "audio-source-playback-position",
            theme::color_in(active_theme, theme::PaletteRole::Text),
        ));
    }
    panel = panel.child(canvas_region).child(
        div()
            .h(px(16.0))
            .flex_shrink_0()
            .text_xs()
            .text_color(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Muted,
            )))
            .debug_selector(|| "arrangement-audio-source-range".into())
            .child(theme::text(format!(
                "source {}–{} / {} frames · play at {}{}",
                display_source_start,
                window.source_end,
                window.asset_frames,
                display_play_start,
                if window.source_looping {
                    " · loop on"
                } else {
                    ""
                }
            ))),
    );
    Some(panel)
}

fn time_ruler(
    active_theme: theme::ActiveTheme,
    window: ClipWindow,
    viewport: SignedFrameViewport,
) -> Div {
    let mut ruler = timeline_strip::ruler_surface(active_theme)
        .w_full()
        .debug_selector(|| "arrangement-audio-time-ruler".into());
    if viewport.length == 0 {
        return ruler;
    }
    for index in 0..=4_u64 {
        let frame = viewport.start + i128::from(viewport.length) * i128::from(index) / 4;
        let x = index as f32 / 4.0;
        ruler = ruler.children(timeline_strip::ruler_tick(
            active_theme,
            x,
            format_frame_time(frame, window.sample_rate),
            index == 0,
            false,
            false,
        ));
    }
    ruler
}

fn source_marker(
    frame: u64,
    viewport: SignedFrameViewport,
    id: &'static str,
    color: u32,
) -> Option<Div> {
    let frame = i128::from(frame);
    if !viewport.contains(frame) {
        return None;
    }
    let fraction = viewport.fraction(frame)? as f32;
    let marker = div().debug_selector(move || id.into()).absolute();
    let marker = if fraction == 1.0 {
        marker.right_0()
    } else {
        marker.left(relative(fraction))
    };
    Some(marker.top_0().bottom_0().w(px(1.0)).bg(rgb(color)))
}

fn source_navigation(view: &EditorView, cx: &mut Context<EditorView>) -> Div {
    let active_theme = theme::ActiveTheme::get(cx);
    let mut toolbar = div()
        .h(px(20.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(4.0));
    for (label, id, inward) in [
        ("+", "audio-source-zoom-in", true),
        ("−", "audio-source-zoom-out", false),
    ] {
        toolbar = toolbar.child(
            waveform::button(active_theme, label, "zoom original audio source", (id, 0)).on_click(
                cx.listener(move |view, _, window, cx| {
                    view.audio_detail.focus.focus(window);
                    view.event_zoom(inward);
                    cx.notify();
                }),
            ),
        );
    }
    toolbar
        .child(view.zoom_fit_button(zoom_fit::Target::Audio, false, cx))
        .child(view.zoom_fit_button(zoom_fit::Target::Audio, true, cx))
}
